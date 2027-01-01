//! Writing the cut file. Every piece of the plan comes from its own small ffmpeg (copying or
//! encoding), the pictures are joined here and streamed as Matroska into one final ffmpeg,
//! which takes audio and subtitles straight from the source and writes the target. No video
//! is written to disk twice.

#![allow(dead_code)]

mod bits;
mod encode;
mod h264;
mod hevc;
mod mkv;
mod mpeg2;
mod remux;
mod ts;
mod video;
#[cfg(test)]
mod tests;

use crate::audio_cut::{self, Stretch};
use crate::ffmpeg::{self, Tools};
use crate::i18n::{tr, trf};
use crate::index::{self, Index};
use crate::media::{Container, MediaInfo};
use crate::plan::{ExportPlan, Piece};
use crossbeam_channel::{Receiver, SendTimeoutError};
use remux::{Fit, Jump, OPEN, Span, WRAP_SECONDS};
use serde_json::Value;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use video::{Codec, Picture, Source};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub container: Container,
    /// CRF-like quality of the encoded frames (lower is better).
    pub quality: f32,
    pub output: PathBuf,
    /// Stream indices of the audio streams to write; `None`: all.
    pub audio: Option<Vec<usize>>,
    /// The same for subtitles.
    pub subtitles: Option<Vec<usize>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    pub copied: u32,
    pub reencoded: u32,
    pub removed: u32,
    /// Seconds of the video written.
    pub duration: f64,
    pub warnings: Vec<String>,
}

/// An export on its way.
pub struct Running {
    /// 0..=1000.
    pub progress: Arc<AtomicU32>,
    /// What is being done, translated.
    pub stage: Arc<Mutex<String>>,
    pub cancel: Arc<AtomicBool>,
    /// The one result.
    pub result: Receiver<Result<Report, String>>,
}

/// Whether this video can be cut at all.
pub fn supported(media: &MediaInfo) -> Result<(), String> {
    match Codec::of(&media.video.codec) {
        Some(_) => Ok(()),
        None => Err(trf!(
            "The video is {codec}; only H.264, HEVC and MPEG-2 video can be cut",
            codec = media.video.codec
        )),
    }
}

/// The container to write for what the user chose.
pub fn resolve(chosen: crate::config::ExportContainer, source: Container) -> Container {
    match chosen {
        crate::config::ExportContainer::Source => source,
        crate::config::ExportContainer::Mkv => Container::Mkv,
        crate::config::ExportContainer::Mp4 => Container::Mp4,
        crate::config::ExportContainer::Ts => Container::Ts,
    }
}

pub fn extension(container: Container) -> &'static str {
    match container {
        Container::Mp4 => "mp4",
        Container::Mkv => "mkv",
        Container::Ts => "ts",
    }
}

/// Runs the export on a thread of its own.
pub fn start(tools: Tools, media: Arc<MediaInfo>, index: Arc<Index>, plan: ExportPlan, settings: Settings) -> Running {
    let progress = Arc::new(AtomicU32::new(0));
    let stage = Arc::new(Mutex::new(String::new()));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = crossbeam_channel::bounded(1);
    let job = Job { tools, media, index, plan, settings, progress: progress.clone(), stage: stage.clone(), cancel: cancel.clone() };
    std::thread::spawn(move || {
        let _ = tx.send(job.run());
    });
    Running { progress, stage, cancel, result: rx }
}

/// Why an attempt ended.
enum Fail {
    Cancelled,
    /// The copied pieces that cannot be joined as they are, and why.
    Rewrite(Vec<(usize, String)>),
    Other(String),
}

struct Job {
    tools: Tools,
    media: Arc<MediaInfo>,
    index: Arc<Index>,
    plan: ExportPlan,
    settings: Settings,
    progress: Arc<AtomicU32>,
    stage: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
}

/// Removes its file unless it was renamed away.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    let full = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_owned());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return (x.dev(), x.ino()) == (y.dev(), y.ino());
        }
    }
    full(a) == full(b)
}

/// A new, empty `<name>.hdcut-part` next to the output (numbered when that is there): only a
/// file made here is written and removed.
fn create_temporary(output: &Path) -> std::io::Result<Temporary> {
    let name = output.file_name().map(OsString::from).unwrap_or_default();
    let mut number = 0;
    loop {
        let mut name = name.clone();
        if number > 0 {
            name.push(format!(".{number}"));
        }
        name.push(".hdcut-part");
        let path = output.with_file_name(name);
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(Temporary(path)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && number < 1000 => number += 1,
            Err(e) => return Err(e),
        }
    }
}

/// The oldest ffmpeg that takes options from files (`-/name`) and keeps the decoder's time
/// stamps in the encoder (`-enc_time_base demux`).
const FFMPEG_MAJOR: u32 = 7;

/// The major version in the first line of `ffmpeg -version`; `None` for builds named after a
/// commit, which are newer than any release.
fn major_version(line: &str) -> Option<(u32, &str)> {
    let version = line.split_whitespace().nth(2)?;
    let number = version.strip_prefix('n').unwrap_or(version);
    let (major, _) = number.split_once('.')?;
    Some((major.parse().ok()?, version))
}

fn check_version(tools: &Tools) -> Result<(), String> {
    let out = ffmpeg::own_group(ffmpeg::command(&tools.ffmpeg).arg("-version"))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| trf!("Could not run ffmpeg: {error}", error = e))?;
    match major_version(&String::from_utf8_lossy(&out.stdout)) {
        Some((major, version)) if major < FFMPEG_MAJOR => Err(trf!(
            "Exporting needs ffmpeg 7.0 or newer, this is {version}. It can be downloaded in Tools > Tools setup.",
            version = version
        )),
        _ => Ok(()),
    }
}

/// What ffprobe says about the source beyond `MediaInfo`.
struct Stream {
    index: usize,
    kind: String,
    codec: String,
    id: Option<u32>,
    attached: bool,
    disposition: String,
    language: String,
}

#[derive(Default)]
struct Streams {
    list: Vec<Stream>,
    service: Vec<(&'static str, String)>,
}

fn streams(tools: &Tools, path: &Path) -> Result<Streams, String> {
    let out = ffmpeg::own_group(&mut ffmpeg::command(&tools.ffprobe))
        .args(["-v", "error", "-print_format", "json", "-show_streams", "-show_programs"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|e| trf!("Could not run ffprobe: {error}", error = e))?;
    let json: Value = serde_json::from_slice(&out.stdout).map_err(|e| trf!("Could not read the file: {error}", error = e))?;
    let empty = Vec::new();
    let mut result = Streams::default();
    for s in json["streams"].as_array().unwrap_or(&empty) {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let set: Vec<&str> = s["disposition"]
            .as_object()
            .map(|o| o.iter().filter(|(_, v)| v.as_i64() == Some(1)).map(|(k, _)| k.as_str()).collect())
            .unwrap_or_default();
        result.list.push(Stream {
            index: s["index"].as_u64().unwrap_or(0) as usize,
            kind: text(&s["codec_type"]),
            codec: text(&s["codec_name"]),
            id: s["id"].as_str().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok()),
            attached: set.contains(&"attached_pic"),
            disposition: set.join("+"),
            language: text(&s["tags"]["language"]),
        });
    }
    for program in json["programs"].as_array().unwrap_or(&empty) {
        if program["streams"].as_array().is_some_and(|a| !a.is_empty()) {
            for key in ["service_name", "service_provider"] {
                if let Some(v) = program["tags"][key].as_str() {
                    result.service.push((key, v.to_owned()));
                }
            }
            break;
        }
    }
    Ok(result)
}

/// The stretches that stay, for the video (times of the index) and for the other streams
/// (the file's own times), both counted from the container start.
fn spans(index: &Index, plan: &ExportPlan, second: i64) -> (Vec<Span>, Vec<Span>, f64) {
    let total = index.len();
    let mut video = Vec::new();
    let mut done = 0.0;
    for range in &plan.kept {
        let (s, e) = (range.start, range.end);
        let (from, to) = audio_cut::kept_times(index, range);
        let shift = from - done;
        done += to - from;
        let first = if s == 0 { -OPEN } else { from };
        video.push(Span {
            from: first - index.frame_duration() / 2.0,
            to: if e == total { OPEN } else { to - index.frame_duration() / 2.0 },
            shift,
            after: None,
            before: None,
        });
    }
    (video, stream_spans(index, plan, second, None), done)
}

/// The spans of a stream other than the video; with `stretches` (one for each kept range) those of
/// an audio stream, which is cut between its own packets.
fn stream_spans(index: &Index, plan: &ExportPlan, second: i64, stretches: Option<&[Stretch]>) -> Vec<Span> {
    let total = index.len();
    // Where the clock of the recording jumps, the file's times differ from the index's.
    let jumps = index.clock_jumps();
    // The jump at frame `n`, with the time of `frame` on the clock of that frame.
    let jump = |n: u32, frame: u32, length: f64| {
        let packet = index.frames.get(n as usize).and_then(|f| index.packets.get(f.packet as usize));
        let pos = packet.map(|p| p.pos).filter(|&p| p >= 0)?;
        Some(Jump { pos, time: index.time(frame) - index.clock_offset(frame) + length, tail: second })
    };
    let mut out = Vec::new();
    let mut done = 0.0;
    for (k, range) in plan.kept.iter().enumerate() {
        let (s, e) = (range.start, range.end);
        let (from, to) = audio_cut::kept_times(index, range);
        let shift = from - done;
        done += to - from;
        let stretch = stretches.and_then(|all| all.get(k));
        if stretch.is_some_and(|t| t.packets.is_empty()) {
            continue;
        }
        let extra = stretch.map_or(0.0, |t| t.extra);
        let mut begin = s;
        while begin < e {
            let clock = jumps.partition_point(|&j| j <= begin);
            let n = jumps.get(clock).map_or(e, |&j| j.min(e));
            let current = index.clock_offset(begin);
            // (A time of the index is not the file's own time behind a jump.)
            let a = match stretch {
                Some(t) if begin == s => {
                    if t.from.is_finite() { t.from - current } else { -OPEN }
                }
                _ if begin == 0 => -OPEN,
                _ => index.time(begin) - current,
            };
            let b = match stretch {
                Some(t) if n == e => {
                    if t.to.is_finite() { t.to - current } else { OPEN }
                }
                _ if n < e => index.time(n - 1) - current + index.frame_duration(),
                _ if n == total => OPEN,
                _ => to - current,
            };
            // The filters fold a packet's time into one turn of the clock: the span's times go into the same one.
            let turn = if index.wraps() {
                ((index.time(begin) - current + 3600.0) / WRAP_SECONDS).floor() * WRAP_SECONDS
            } else {
                0.0
            };
            let folded = |j: Jump| Jump { time: j.time - turn, ..j };
            out.push(Span {
                from: if a > -OPEN { a - turn } else { a },
                to: if b < OPEN { b - turn } else { b },
                shift: shift - current + extra,
                after: clock.checked_sub(1).and_then(|k| jump(jumps[k], jumps[k], 0.0)).map(folded),
                before: jumps.get(clock).and_then(|&j| jump(j, j - 1, index.frame_duration())).map(folded),
            });
            begin = n;
        }
    }
    out
}

/// The most frames decoded before a frame and shown after it: max_num_reorder_frames.
fn reorder_depth(index: &Index) -> u32 {
    // The last frames in decode order; no stream reorders further than this.
    let mut recent = std::collections::VecDeque::with_capacity(33);
    let mut most = 0;
    let mut last = index::NO_FRAME;
    for p in &index.packets {
        if p.frame == index::NO_FRAME || p.frame == last {
            continue;
        }
        last = p.frame;
        most = most.max(recent.iter().filter(|&&f| f > p.frame).count() as u32);
        if recent.len() == 32 {
            recent.pop_front();
        }
        recent.push_back(p.frame);
    }
    most.min(16)
}

/// How many frames the output's decode times run ahead of its display times.
fn delay(index: &Index, plan: &ExportPlan) -> u32 {
    let mut most = 0i64;
    for piece in &plan.pieces {
        let Piece::Copy { frames, packets } = piece else { continue };
        let mut at = 0i64;
        let mut last = index::NO_FRAME;
        for p in &index.packets[packets.start as usize..packets.end as usize] {
            if !frames.contains(&p.frame) || p.frame == last {
                continue;
            }
            last = p.frame;
            most = most.max(at - (p.frame - frames.start) as i64);
            at += 1;
        }
    }
    most.max(0) as u32
}

fn matroska_colour(media: &MediaInfo) -> [u8; 4] {
    let v = &media.video;
    let code = |name: &str| match name {
        "bt709" => 1,
        "bt470m" => 4,
        "bt470bg" => 5,
        "smpte170m" => 6,
        "smpte240m" => 7,
        "linear" => 8,
        "bt2020nc" => 9,
        "bt2020c" => 10,
        "bt2020" => 9,
        "smpte2084" => 16,
        "arib-std-b67" => 18,
        "bt2020-10" => 14,
        "bt2020-12" => 15,
        _ => 0,
    };
    let range = match v.range.as_str() {
        "tv" => 1,
        "pc" => 2,
        _ => 0,
    };
    [code(&v.matrix), code(&v.transfer), code(&v.primaries), range]
}

/// The pictures in the form the Matroska track says they are.
fn framed(codec: Codec, data: Vec<u8>) -> Vec<u8> {
    if codec == Codec::Mpeg2 {
        return data;
    }
    let mut out = Vec::with_capacity(data.len() + 16);
    for nal in bits::nals(&data) {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    out
}

/// The coded pictures in an access unit: 2 for a field pair.
fn pictures(codec: Codec, data: &[u8]) -> u32 {
    let count = match codec {
        // first_mb_in_slice is 0, which is a single 1 bit.
        Codec::H264 => bits::nals(data)
            .iter()
            .filter(|n| matches!(h264::nal_type(n), h264::SLICE | h264::IDR) && n.get(1).is_some_and(|b| b & 0x80 != 0))
            .count(),
        Codec::Mpeg2 => data.windows(4).filter(|w| *w == [0, 0, 1, 0]).count(),
        Codec::Hevc => 1,
    };
    count.max(1) as u32
}

struct Block {
    time: u64,
    /// How long before its display it is decoded.
    ahead: u64,
    key: bool,
    data: Vec<u8>,
}

/// An argument that may be too long for a command line is passed as a file.
struct LongArgs {
    files: Vec<Temporary>,
}

impl LongArgs {
    fn push(&mut self, command: &mut std::process::Command, option: &str, value: String) -> Result<(), String> {
        if value.len() < 2000 {
            command.arg(format!("-{option}")).arg(value);
            return Ok(());
        }
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let dir = index::cache_dir();
        let name = format!("args-{}-{}.txt", std::process::id(), NUMBER.fetch_add(1, Ordering::Relaxed));
        let path = dir.join(name);
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&path, value))
            .map_err(|e| trf!("Could not write the output: {error}", error = e))?;
        command.arg(format!("-/{option}")).arg(&path);
        self.files.push(Temporary(path));
        Ok(())
    }
}

impl Job {
    fn stage(&self, text: &str) {
        if let Ok(mut s) = self.stage.lock() {
            text.clone_into(&mut s);
        }
    }

    fn run(&self) -> Result<Report, String> {
        supported(&self.media)?;
        check_version(&self.tools)?;
        if self.plan.pieces.is_empty() {
            return Err(tr("Everything is removed: there is nothing to export").to_owned());
        }
        if same_file(&self.settings.output, &self.media.path) {
            return Err(tr("The output must not be the opened file").to_owned());
        }
        // Copied pieces that turn out not to be joinable are encoded on the next attempt.
        let mut encoded = BTreeSet::new();
        let mut warnings = Vec::new();
        loop {
            match self.attempt(&encoded) {
                Ok(mut report) => {
                    report.warnings.splice(0..0, warnings);
                    return Ok(report);
                }
                Err(Fail::Cancelled) => return Err(index::CANCELLED.to_owned()),
                Err(Fail::Other(e)) => return Err(e),
                Err(Fail::Rewrite(refused)) => {
                    for (piece, reason) in refused {
                        if !encoded.insert(piece) {
                            return Err(trf!("The video cannot be joined: {error}", error = reason));
                        }
                        let frames = self.plan.pieces.get(piece).map_or(0, |p| p.frames().len());
                        warnings.push(trf!(
                            "{n} frames that would be copied are encoded again: {reason}",
                            n = frames,
                            reason = reason
                        ));
                    }
                }
            }
        }
    }

    fn attempt(&self, encoded: &BTreeSet<usize>) -> Result<Report, Fail> {
        let (media, index, plan) = (&*self.media, &*self.index, &self.plan);
        let codec = Codec::of(&media.video.codec).ok_or_else(|| Fail::Other(tr("The video cannot be cut").to_owned()))?;
        let src = Source { tools: &self.tools, media, index, codec, cancel: &self.cancel };
        self.stage(tr("Preparing"));
        self.progress.store(0, Ordering::Relaxed);
        let info = streams(&self.tools, &media.path).map_err(Fail::Other)?;
        let mut sets = video::source_sets(&src)?;
        // Every sequence parameter set of the output names the reorder depth of the source.
        let reorder = if codec == Codec::H264 { sets.h264.reorder().max(reorder_depth(index)) } else { 0 };
        sets.h264.set_reorder(reorder);

        let pieces: Vec<Piece> = plan
            .pieces
            .iter()
            .enumerate()
            .map(|(i, p)| if encoded.contains(&i) { Piece::Encode { frames: p.frames().clone() } } else { p.clone() })
            .collect();
        let mut report = Report {
            copied: pieces.iter().filter(|p| matches!(p, Piece::Copy { .. })).map(|p| p.frames().len() as u32).sum(),
            reencoded: pieces.iter().filter(|p| matches!(p, Piece::Encode { .. })).map(|p| p.frames().len() as u32).sum(),
            removed: plan.removed,
            ..Report::default()
        };
        if media.video.interlaced && codec == Codec::Hevc && report.reencoded > 0 {
            report.warnings.push(tr("Re-encoded HEVC frames are not coded as interlaced").to_owned());
        }

        // The parameter sets of the track: the source's and, for H.264, the encoder's.
        let id = sets.h264.free_id();
        let first_encoded = pieces.iter().find(|p| matches!(p, Piece::Encode { .. })).map(|p| p.frames().start);
        let (codec_id, private) = match codec {
            Codec::H264 => {
                let own = match first_encoded {
                    Some(frame) => video::encoder_sets(&src, frame, self.settings.quality, id, reorder)?,
                    None => Default::default(),
                };
                ("V_MPEG4/ISO/AVC", sets.h264.avcc(&own))
            }
            Codec::Hevc => ("V_MPEGH/ISO/HEVC", sets.hevc.hvcc()),
            Codec::Mpeg2 => ("V_MPEG2", Some(sets.mpeg2.clone())),
        };
        let private = private.ok_or_else(|| Fail::Other(tr("The video has no usable headers").to_owned()))?;

        // About a second of the file.
        let second = (media.size as f64 / index.end_time().max(1.0)) as i64;
        let (video_spans, other_spans, duration) = spans(index, plan, second);
        report.duration = duration;
        let frame = index.frame_duration();
        let origin = |f: u32| index.time(f).max(0.0);
        let track = mkv::VideoTrack {
            codec_id,
            private,
            width: media.video.width,
            height: media.video.height,
            sar: media.video.sar,
            frame_ns: (frame * 1e9).round() as u64,
            field_order: match (media.video.interlaced, media.video.top_field_first) {
                (false, _) => 0,
                (true, true) => 1,
                (true, false) => 6,
            },
            colour: matroska_colour(media),
        };

        // The final ffmpeg.
        let target = self.settings.container;
        let mut temporary = create_temporary(&self.settings.output)
            .map_err(|e| Fail::Other(trf!("Could not write the output: {error}", error = e)))?;
        let mut long = LongArgs { files: Vec::new() };
        let delay = delay(index, plan);
        let mut command = ffmpeg::command(&self.tools.ffmpeg);
        command.args(["-hide_banner", "-v", "error", "-y", "-copyts"]);
        command.args(["-f", "matroska", "-i", "pipe:0"]);
        // The other streams' times are counted from the container start, as the video's are.
        command.arg("-itsoffset").arg(format!("{:.6}", -media.container_start)).arg("-i").arg(&media.path);
        let chapter_file = remux::chapters(&media.chapters, &other_spans, media.container_start, media.duration);
        let _chapter_file = match &chapter_file {
            Some(text) => {
                let path = index::cache_dir().join(format!("chapters-{}.txt", std::process::id()));
                std::fs::create_dir_all(index::cache_dir())
                    .and_then(|()| std::fs::write(&path, text))
                    .map_err(|e| Fail::Other(trf!("Could not write the output: {error}", error = e)))?;
                command.args(["-f", "ffmetadata", "-i"]).arg(&path);
                Some(Temporary(path))
            }
            None => None,
        };
        command.args(["-map", "0:v:0"]);
        let wanted = |chosen: &Option<Vec<usize>>, i: usize| chosen.as_ref().is_none_or(|c| c.contains(&i));
        // (source stream, output stream)
        let mut out_streams = vec![media.video.stream_index];
        let mut text_subtitles = Vec::new();
        let mut attachments = Vec::new();
        // The source streams of the output's audio, in its order.
        let mut audio = Vec::new();
        let mut subtitles = 0;
        for s in &info.list {
            let subtitle = s.kind == "subtitle";
            match s.kind.as_str() {
                "audio" if wanted(&self.settings.audio, s.index) => {}
                "subtitle" if wanted(&self.settings.subtitles, s.index) => {}
                "attachment" if target == Container::Mkv => {
                    command.arg("-map").arg(format!("1:{}", s.index));
                    attachments.push(s.index);
                    continue;
                }
                _ => {
                    if s.index != media.video.stream_index && (s.kind == "data" || s.kind == "attachment" || s.attached) {
                        report.warnings.push(trf!("A {codec} stream is left out", codec = s.codec));
                    }
                    continue;
                }
            }
            match remux::fit(target, subtitle, &s.codec) {
                Fit::Leave => {
                    report.warnings.push(trf!(
                        "A {codec} stream is left out: {container} cannot hold it",
                        codec = s.codec,
                        container = extension(target)
                    ));
                    continue;
                }
                fit => {
                    command.arg("-map").arg(format!("1:{}", s.index));
                    if subtitle {
                        if fit == Fit::Text {
                            text_subtitles.push(subtitles);
                        }
                        subtitles += 1;
                    } else {
                        audio.push(s.index);
                    }
                    out_streams.push(s.index);
                }
            }
        }
        command.args(["-c", "copy"]);
        for n in text_subtitles {
            command.arg(format!("-c:s:{n}")).arg("srt");
        }
        command.args(["-map_metadata", "1", "-map_chapters", if chapter_file.is_some() { "2" } else { "-1" }]);
        // Naming one stream's metadata turns the automatic copying off for all: each is named,
        // in the order they were mapped.
        for (n, source) in out_streams.iter().chain(&attachments).enumerate() {
            command.arg(format!("-map_metadata:s:{n}")).arg(format!("1:s:{source}"));
        }
        if let Some(s) = info.list.iter().find(|s| s.index == media.video.stream_index) {
            command.arg("-disposition:v:0").arg(if s.disposition.is_empty() { "0" } else { &s.disposition });
        }
        let filter = remux::video_filter(&video_spans, mkv::AHEAD_BIAS_NS as f64 * 1e-9, frame);
        long.push(&mut command, "bsf:v", filter).map_err(Fail::Other)?;
        let filter = |spans: &[Span]| {
            format!(
                "noise=amount=0:drop='{}',{}",
                remux::drop_expression(spans, index.wraps()),
                remux::shift_filter(spans, index.wraps())
            )
        };
        for (n, &stream) in audio.iter().enumerate() {
            let value = match index.audio_track(stream) {
                Some(track) => {
                    let stretches = audio_cut::stretches(index, track, &plan.kept);
                    filter(&stream_spans(index, plan, second, Some(&stretches)))
                }
                None => filter(&other_spans),
            };
            long.push(&mut command, &format!("bsf:a:{n}"), value).map_err(Fail::Other)?;
        }
        if subtitles > 0 {
            long.push(&mut command, "bsf:s", filter(&other_spans)).map_err(Fail::Other)?;
        }
        command.args(["-max_muxing_queue_size", "4096"]);
        match target {
            Container::Mp4 => {
                let (num, den) = media.video.fps;
                let scale = if den == 1001 { num } else { 90000 };
                command.args(["-movflags", "+faststart", "-video_track_timescale"]).arg(scale.to_string());
                if codec == Codec::Hevc {
                    command.args(["-tag:v", "hvc1"]);
                }
                command.args(["-f", "mp4"]);
            }
            Container::Mkv => {
                command.args(["-f", "matroska"]);
            }
            Container::Ts => {
                // The pids of the source, when it has them.
                let ids: Vec<Option<u32>> = out_streams.iter().map(|i| info.list.iter().find(|s| s.index == *i).and_then(|s| s.id)).collect();
                if media.container == Container::Ts {
                    for (n, id) in ids.iter().enumerate() {
                        if let Some(id) = id.filter(|&id| (0x20..0x1fff).contains(&id)) {
                            command.arg("-streamid").arg(format!("{n}:{id}"));
                        }
                    }
                }
                for (key, value) in &info.service {
                    command.arg("-metadata").arg(format!("{key}={value}"));
                }
                // One frame per PES packet: a packet has one time stamp, and the moves at the
                // cuts would be lost for the frames packed behind it.
                command.args(["-pes_payload_size", "0", "-f", "mpegts"]);
            }
        }
        command.arg(&temporary.0);
        command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = ffmpeg::own_group(&mut command).spawn().map_err(|e| Fail::Other(trf!("Could not run ffmpeg: {error}", error = e)))?;
        let (Some(stdin), Some(stderr)) = (child.stdin.take(), child.stderr.take()) else {
            let _ = child.kill();
            return Err(Fail::Other(trf!("Could not run ffmpeg: {error}", error = "no pipe")));
        };
        let errors = video::tail(stderr);
        let mut final_run = Final(child);

        let (tx, rx) = crossbeam_channel::bounded::<Block>(8);
        let writer = std::thread::spawn(move || -> std::io::Result<()> {
            let mut out = mkv::Writer::new(std::io::BufWriter::with_capacity(1 << 20, stdin), &track)?;
            for b in rx {
                out.block(b.time, b.ahead, b.key, &b.data)?;
            }
            out.finish()
        });

        let total: u32 = pieces.iter().map(|p| p.frames().len() as u32).sum();
        // The output times of the frames in display order: the decode times are these, `delay`
        // frames earlier, so they follow the real times of the source.
        let times: Vec<f64> = plan
            .kept
            .iter()
            .zip(&video_spans)
            .flat_map(|(range, span)| range.clone().map(move |f| origin(f) - span.shift))
            .collect();
        let shown: Vec<u32> = plan.kept.iter().flat_map(Clone::clone).collect();
        let mut written = 0u32;
        let mut pairs = 0u32;
        // One picture is held back: the end of a HEVC sequence belongs to it.
        let mut held: Option<Block> = None;
        let send = |mut block: Block| -> Result<(), Fail> {
            loop {
                if self.cancel.load(Ordering::Relaxed) {
                    return Err(Fail::Cancelled);
                }
                match tx.send_timeout(block, Duration::from_millis(100)) {
                    Ok(()) => return Ok(()),
                    Err(SendTimeoutError::Timeout(b)) => block = b,
                    // The writer stopped: ffmpeg is gone.
                    Err(SendTimeoutError::Disconnected(_)) => return Err(Fail::Other(String::new())),
                }
            }
        };
        let mut result = Ok(());
        let mut refused: Vec<(usize, String)> = Vec::new();
        let mut repeated = 0;
        // Set when a HEVC piece is copied: the picture before it ends its sequence.
        let end_sequence = Cell::new(false);
        for (i, piece) in pieces.iter().enumerate() {
            let mut sink = |p: Picture| -> Result<(), Fail> {
                // Written with the source's times, so that ffmpeg reads both inputs side by
                // side; the filter moves them.
                let time = (origin(p.frame) * 1e9).round() as u64;
                let display = shown.binary_search(&p.frame).unwrap_or(0);
                let decode = written as usize;
                let dts = match decode.checked_sub(delay as usize) {
                    Some(k) => times.get(k).copied().unwrap_or(0.0),
                    None => times.first().copied().unwrap_or(0.0) - (delay as usize - decode) as f64 * frame,
                };
                let ahead = ((times.get(display).copied().unwrap_or(0.0) - dts).max(0.0) * 1e9).round() as u64;
                written += 1;
                // A TS has a packet for every picture, also for two in one of the source.
                pairs += pictures(codec, &p.data).saturating_sub(1);
                self.progress.store((written as u64 * 950 / total.max(1) as u64) as u32, Ordering::Relaxed);
                if let Some(mut done) = held.replace(Block { time, ahead, key: p.key, data: framed(codec, p.data) }) {
                    if end_sequence.replace(false) {
                        done.data.extend_from_slice(&(hevc::END_OF_SEQUENCE.len() as u32).to_be_bytes());
                        done.data.extend_from_slice(&hevc::END_OF_SEQUENCE);
                    }
                    send(done)?;
                }
                Ok(())
            };
            // After a refusal the output is given up; the other copied pieces are still read,
            // so that all that are refused are known at once.
            if !refused.is_empty() {
                if let Piece::Copy { frames, packets } = piece {
                    let mut ignore = |_: Picture| Ok(());
                    match video::copy(&src, &sets, frames, packets, i, false, 1, reorder, &mut ignore) {
                        Err(Fail::Rewrite(more)) => refused.extend(more),
                        Err(e) => {
                            result = Err(e);
                            break;
                        }
                        Ok(()) => {}
                    }
                }
                continue;
            }
            result = match piece {
                Piece::Copy { frames, packets } => {
                    self.stage(tr("Copying"));
                    end_sequence.set(codec == Codec::Hevc && i > 0);
                    let untouched = i == 0 && frames.start == 0;
                    video::copy(&src, &sets, frames, packets, i, untouched, 1 + i as u32 % 2, reorder, &mut sink)
                }
                Piece::Encode { frames } => {
                    self.stage(tr("Encoding"));
                    video::encode_piece(&src, frames, self.settings.quality, id, reorder, &mut sink).map(|n| repeated += n)
                }
            };
            match result {
                Err(Fail::Rewrite(more)) => {
                    refused.extend(more);
                    result = Ok(());
                }
                Err(_) => break,
                Ok(()) => {}
            }
        }
        if !refused.is_empty() && result.is_ok() {
            result = Err(Fail::Rewrite(refused));
        }
        if repeated > 0 {
            report.warnings.push(trf!(
                "{n} pictures could not be decoded: the picture before each is shown again",
                n = repeated
            ));
        }
        if result.is_ok()
            && let Some(last) = held.take()
        {
            result = send(last);
        }
        drop(tx);
        if !matches!(result, Ok(()) | Err(Fail::Other(_))) {
            // Cancelled or to be tried again: the output is not wanted.
            let _ = final_run.0.kill();
            let _ = writer.join();
            return result.map(|()| report);
        }
        self.stage(tr("Finishing the file"));
        let status = loop {
            if self.cancel.load(Ordering::Relaxed) || matches!(result, Err(Fail::Other(ref e)) if !e.is_empty()) {
                let _ = final_run.0.kill();
                let _ = writer.join();
                return Err(match result {
                    Err(e) => e,
                    Ok(()) => Fail::Cancelled,
                });
            }
            match final_run.0.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(Duration::from_millis(100)),
                Err(e) => return Err(Fail::Other(trf!("Could not run ffmpeg: {error}", error = e))),
            }
        };
        let wrote = writer.join();
        let complaint = errors.join().unwrap_or_default();
        if !status.success() || result.is_err() || !matches!(wrote, Ok(Ok(()))) {
            return Err(Fail::Other(trf!("ffmpeg could not write the file: {error}", error = complaint)));
        }

        // Every frame must have arrived.
        let found = self.count(&temporary.0)?;
        let expected = written as u64;
        let fields = expected + pairs as u64;
        let fits = found == expected || (target == Container::Ts && found > expected && found <= fields);
        if written != total || !fits {
            return Err(Fail::Other(trf!(
                "The written file has {found} video frames instead of {expected}",
                found = found,
                expected = total
            )));
        }
        // The last chance to leave what is at the target as it was.
        if self.cancel.load(Ordering::Relaxed) {
            return Err(Fail::Cancelled);
        }
        if let Err(e) = std::fs::rename(&temporary.0, &self.settings.output) {
            // The file is whole (the target may be open in a player): it is not thrown away.
            let kept = std::mem::take(&mut temporary.0);
            return Err(Fail::Other(trf!(
                "The file could not be renamed ({error}). It is kept as {name}",
                error = e,
                name = kept.display()
            )));
        }
        self.progress.store(1000, Ordering::Relaxed);
        Ok(report)
    }

    /// The number of video packets in `path`. An mp4 says it in its header; the others are
    /// read through.
    fn count(&self, path: &Path) -> Result<u64, Fail> {
        let entry: &[&str] = if self.settings.container == Container::Mp4 {
            &["-show_entries", "stream=nb_frames"]
        } else {
            &["-count_packets", "-show_entries", "stream=nb_read_packets"]
        };
        let failed = |e: std::io::Error| Fail::Other(trf!("Could not run ffprobe: {error}", error = e));
        let child = ffmpeg::own_group(&mut ffmpeg::command(&self.tools.ffprobe))
            .args(["-v", "error", "-select_streams", "v:0"])
            .args(entry)
            .args(["-of", "default=nw=1:nk=1"])
            .arg(path)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(failed)?;
        // Killed when the export is cancelled; it prints a few bytes, which fit in the pipe.
        let mut probe = Final(child);
        while probe.0.try_wait().map_err(failed)?.is_none() {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Fail::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let mut text = String::new();
        if let Some(mut out) = probe.0.stdout.take() {
            std::io::Read::read_to_string(&mut out, &mut text).map_err(failed)?;
        }
        // A TS lists the stream once for its program too.
        text.lines()
            .find_map(|l| l.trim().parse().ok())
            .ok_or_else(|| Fail::Other(tr("The written file cannot be read").to_owned()))
    }
}

/// The final ffmpeg, killed when dropped.
struct Final(std::process::Child);

impl Drop for Final {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(test)]
mod version_tests {
    use super::major_version;

    #[test]
    fn versions() {
        assert_eq!(major_version("ffmpeg version n9.1-55-g7b146 Copyright"), Some((9, "n9.1-55-g7b146")));
        assert_eq!(major_version("ffmpeg version 6.1.1-3ubuntu5 Copyright").map(|v| v.0), Some(6));
        assert_eq!(major_version("ffmpeg version N-118000-gabc Copyright"), None);
    }
}
