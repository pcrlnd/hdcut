//! The video of one export: every piece's ffmpeg, the pictures read back from it, matched to the
//! index by their exact time stamps and made to join.

use super::bits::{nals, push_nal};
use super::ts::{AccessUnit, Reader};
use super::{Fail, encode, h264, hevc, mpeg2};
use crate::feed::{Feed, FeedSpec};
use crate::ffmpeg::{self, Tools};
use crate::i18n::{tr, trf};
use crate::index::{Index, NO_FRAME, WRAP};
use crate::media::{Container, MediaInfo};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::io::Read;
use std::ops::Range;
use std::process::{ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
    Mpeg2,
}

impl Codec {
    pub fn of(name: &str) -> Option<Codec> {
        match name {
            "h264" => Some(Codec::H264),
            "hevc" => Some(Codec::Hevc),
            "mpeg2video" => Some(Codec::Mpeg2),
            _ => None,
        }
    }
}

/// The parameter sets of the source, read from its first key picture.
#[derive(Clone, Debug, Default)]
pub struct SourceSets {
    pub h264: h264::Params,
    pub hevc: hevc::Params,
    pub mpeg2: Vec<u8>,
}

pub struct Source<'a> {
    pub tools: &'a Tools,
    pub media: &'a MediaInfo,
    pub index: &'a Index,
    pub codec: Codec,
    pub cancel: &'a AtomicBool,
}

/// One coded frame for the output, in Annex B form.
pub struct Picture {
    pub frame: u32,
    pub key: bool,
    pub data: Vec<u8>,
}

/// A running piece: the pictures of its ffmpeg, read on a thread so that cancelling is heard.
struct Run {
    units: Receiver<std::io::Result<AccessUnit>>,
    errors: Option<std::thread::JoinHandle<String>>,
    feed: Feed,
}

/// The last lines a child writes to `stderr`, read on a thread.
pub fn tail(stderr: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut tail = Vec::new();
        let mut reader = stderr;
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > 8192 {
                tail.drain(..tail.len() - 4096);
            }
        }
        let text = String::from_utf8_lossy(&tail);
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        lines[lines.len().saturating_sub(4)..].join(" / ")
    })
}

fn pipe(stdout: ChildStdout) -> Receiver<std::io::Result<AccessUnit>> {
    let (tx, rx) = crossbeam_channel::bounded(8);
    std::thread::spawn(move || {
        let mut reader = Reader::new(stdout);
        loop {
            match reader.next_unit() {
                Ok(Some(u)) => {
                    if tx.send(Ok(u)).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    break;
                }
            }
        }
    });
    rx
}

impl Run {
    fn start(src: &Source, spec: &FeedSpec, options: &[String]) -> Result<Run, Fail> {
        let video = &src.media.video;
        let mut command: Command = ffmpeg::command(&src.tools.ffmpeg);
        command.args(["-hide_banner", "-nostdin", "-v", "error"]);
        command.args(spec.input_args());
        command.arg("-map").arg(spec.map(video.stream_index, video.stream_id));
        command.args(["-an", "-sn", "-dn"]);
        command.args(options);
        // The mp4 and mkv time stamps start below zero with B pictures: moved, no picture
        // would be found by its pts.
        command.args(["-avoid_negative_ts", "disabled"]);
        command.args(["-muxdelay", "0", "-muxpreload", "0", "-mpegts_copyts", "1", "-f", "mpegts", "pipe:1"]);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        ffmpeg::own_group(&mut command);
        let mut feed = spec
            .spawn(command, video.stream_id)
            .map_err(|e| Fail::Other(trf!("Could not run ffmpeg: {error}", error = e)))?;
        let (Some(stdout), Some(stderr)) = (feed.child.stdout.take(), feed.child.stderr.take()) else {
            return Err(Fail::Other(trf!("Could not run ffmpeg: {error}", error = "no pipe")));
        };
        Ok(Run { units: pipe(stdout), errors: Some(tail(stderr)), feed })
    }

    fn next(&mut self, cancel: &AtomicBool) -> Result<Option<AccessUnit>, Fail> {
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(Fail::Cancelled);
            }
            match self.units.recv_timeout(Duration::from_millis(100)) {
                Ok(Ok(u)) => return Ok(Some(u)),
                Ok(Err(e)) => return Err(Fail::Other(trf!("Could not run ffmpeg: {error}", error = e))),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }

    /// What ffmpeg complained about, after it stopped.
    fn complaint(&mut self) -> String {
        self.feed.kill();
        self.errors.take().and_then(|h| h.join().ok()).unwrap_or_default()
    }
}

/// The time stamp `raw` of the file in the 90 kHz of the pipe.
fn ticks90(src: &Source, raw: i64) -> i64 {
    let (n, d) = src.index.time_base;
    ((raw as i128 * n as i128 * 90000 * 2 + d as i128).div_euclid(d as i128 * 2) as i64).rem_euclid(WRAP)
}

/// Whether a picture of the pipe has the time stamp `wanted` (rounding gives a tick or two).
fn matches(got: Option<i64>, wanted: i64) -> bool {
    near(got, wanted, 2)
}

fn near(got: Option<i64>, wanted: i64, slack: i64) -> bool {
    got.is_none_or(|g| {
        let d = (g - wanted).rem_euclid(WRAP);
        d.min(WRAP - d) <= slack
    })
}

fn annexb_options() -> Vec<String> {
    ["-c", "copy", "-copyinkf", "-copypriorss", "1"].map(str::to_owned).to_vec()
}

/// The parameter sets at the start of the file.
pub fn source_sets(src: &Source) -> Result<SourceSets, Fail> {
    let spec = FeedSpec::new(src.media, src.index, 0, Some(1));
    let mut options = annexb_options();
    options.extend(["-frames:v", "4"].map(str::to_owned));
    // Where the file keeps the sets outside the stream (mp4, mkv), they are put in front.
    let filter = match (src.codec, src.media.container) {
        (Codec::Mpeg2, _) => None,
        (_, Container::Ts) => Some("dump_extra=freq=keyframe"),
        (Codec::H264, _) => Some("h264_mp4toannexb,dump_extra=freq=keyframe"),
        (Codec::Hevc, _) => Some("hevc_mp4toannexb,dump_extra=freq=keyframe"),
    };
    if let Some(filter) = filter {
        options.extend(["-bsf:v", filter].map(str::to_owned));
    }
    let mut run = Run::start(src, &spec, &options)?;
    let mut sets = SourceSets::default();
    let mut found = false;
    while let Some(u) = run.next(src.cancel)? {
        match src.codec {
            Codec::H264 => {
                // Later sets of the same id replace earlier ones, so stop at the first.
                sets.h264.learn(&u.data);
                found = !sets.h264.sps.is_empty() && !sets.h264.pps.is_empty();
            }
            Codec::Hevc => {
                sets.hevc.learn(&u.data);
                found = !sets.hevc.is_empty();
            }
            Codec::Mpeg2 => {
                if let Some(h) = mpeg2::sequence_header(&u.data) {
                    sets.mpeg2 = h;
                    found = true;
                }
            }
        }
        if found {
            return Ok(sets);
        }
    }
    let error = run.complaint();
    Err(Fail::Other(trf!("Could not read the video's headers: {error}", error = error)))
}

/// Copies the pictures of the packets `packets` that belong to `frames`.
#[allow(clippy::too_many_arguments)]
pub fn copy(
    src: &Source,
    sets: &SourceSets,
    frames: &Range<u32>,
    packets: &Range<u32>,
    piece: usize,
    // Nothing comes before the piece and it starts where the source does.
    untouched: bool,
    idr_id: u32,
    reorder: u32,
    sink: &mut dyn FnMut(Picture) -> Result<(), Fail>,
) -> Result<(), Fail> {
    let index = src.index;
    // The pictures from the key frame on; what lies before it is not needed.
    let from = frames.start;
    let start = index.frames[from as usize].packet.max(packets.start);
    let list = &index.packets[start as usize..packets.end as usize];
    let inside = |f: u32| f != NO_FRAME && frames.contains(&f);
    let dropped = {
        let mut out: Vec<u32> = list.iter().map(|p| p.frame).filter(|&f| f != NO_FRAME && f < frames.start).collect();
        out.dedup();
        out.len() as u16
    };
    let until = (frames.end < index.len()).then(|| frames.end + 1);
    let spec = FeedSpec::new(src.media, index, from, until);
    let mut options = annexb_options();
    if src.media.container == Container::Ts {
        // A clock that jumps or wraps inside the piece: decode times are counted and the pts
        // put a whole turn of the clock later, so that the muxer changes neither.
        options.extend(["-bsf:v".to_owned(), format!("setts=dts=N:pts=PTS+{WRAP}")]);
    }
    let mut run = Run::start(src, &spec, &options)?;
    let mut h264 = h264::Rewriter::new(sets.h264.clone(), idr_id);
    let mut hevc = sets.hevc.clone();
    let mut mpeg2 = mpeg2::Rewriter::new(sets.mpeg2.clone());
    let mut at = 0usize;
    // The first field of a frame that waits for its second.
    let mut pending: Option<(Picture, u8)> = None;
    while at < list.len() {
        let Some(unit) = run.next(src.cancel)? else {
            let error = run.complaint();
            return Err(Fail::Other(trf!("ffmpeg stopped while copying: {error}", error = error)));
        };
        let number = start + at as u32;
        let wanted = ticks90(src, index.packet_raw_pts(number));
        if !matches(unit.pts, wanted) {
            if at == 0 {
                continue;
            }
            return Err(Fail::Other(tr("The pictures ffmpeg copies do not fit the index").to_owned()));
        }
        let frame = list[at].frame;
        let keep = inside(frame);
        let first = at == 0;
        at += 1;
        let data = if untouched {
            if src.codec == Codec::H264 && first {
                // The sets of an mp4 or mkv source are not in its pictures.
                let mut params = h264::Params::default();
                params.learn(&unit.data);
                let mut out = Vec::new();
                if params.sps.is_empty() {
                    for (_, nal) in sets.h264.sps.values() {
                        push_nal(&mut out, nal);
                    }
                    for (_, nal) in sets.h264.pps.values() {
                        push_nal(&mut out, nal);
                    }
                }
                out.extend_from_slice(&unit.data);
                keep.then_some(out)
            } else {
                keep.then_some(unit.data)
            }
        } else {
            match src.codec {
                Codec::H264 => h264.push(&unit.data, keep).map_err(|reason| Fail::Rewrite(vec![(piece, reason)]))?,
                Codec::Hevc if first => Some(hevc.start_piece(&unit.data)),
                Codec::Hevc => keep.then_some(unit.data),
                Codec::Mpeg2 => mpeg2.push(&unit.data, keep, dropped),
            }
        };
        let Some(mut data) = data else { continue };
        if src.codec == Codec::H264 {
            data = h264::set_reorder(data, reorder);
        }
        let fields = index.frames[frame as usize].packets;
        match &mut pending {
            Some((picture, left)) if picture.frame == frame => {
                picture.data.extend_from_slice(&data);
                *left -= 1;
            }
            Some(_) => return Err(Fail::Other(tr("A field of a frame is missing").to_owned())),
            None => pending = Some((Picture { frame, key: first || index.is_key(frame), data }, fields.max(1) - 1)),
        }
        if pending.as_ref().is_some_and(|p| p.1 == 0)
            && let Some((picture, _)) = pending.take()
        {
            sink(picture)?;
        }
    }
    if pending.is_some() {
        return Err(Fail::Other(tr("A field of a frame is missing").to_owned()));
    }
    Ok(())
}

/// The `select` expression for exactly the frames of `frames`.
fn select(src: &Source, frames: &Range<u32>) -> String {
    let index = src.index;
    let tick = index.time_base.0 as f64 / index.time_base.1 as f64;
    let wrap = WRAP as f64 * tick;
    let half = index.frame_duration() / 4.0;
    // Stretches without a break in the time stamps.
    let mut spans: Vec<(f64, f64)> = Vec::new();
    for n in frames.clone() {
        let t = index.raw_pts(n) as f64 * tick;
        match spans.last_mut() {
            Some(last) if t > last.1 && t - last.1 < 5.0 => last.1 = t,
            _ => spans.push((t, t)),
        }
    }
    let terms: Vec<String> = spans
        .iter()
        .map(|&(a, b)| {
            let d = if index.wraps() {
                format!("(mod(t-{a:.6}+{:.6},{wrap:.6})-{:.6})", wrap / 2.0, wrap / 2.0)
            } else {
                format!("(t-{a:.6})")
            };
            format!("between({d},{:.6},{:.6})", -half, b - a + half)
        })
        .collect();
    super::remux::sum(&terms)
}

/// `repeats`: positions (frames of the piece) that the decoder did not deliver and that show
/// the picture before them instead.
fn encode_options(src: &Source, frames: &Range<u32>, quality: f32, id: u32, count: usize, repeats: &[usize]) -> Vec<String> {
    let video = &src.media.video;
    let mut filter = format!("select='{}'", select(src, frames));
    if !repeats.is_empty() {
        for &at in repeats {
            filter.push_str(&format!(",loop=loop=1:size=1:start={}", at.saturating_sub(1)));
        }
        filter.push_str(&format!(",setpts=N*{:.9}/TB", src.index.frame_duration()));
    }
    if let Some(f) = encode::filter(video) {
        filter.push(',');
        filter.push_str(&f);
    }
    let mut a: Vec<String> = vec!["-vf".into(), filter, "-fps_mode".into(), "passthrough".into()];
    // MPEG-2 takes only real frame rates as the encoder's time base; the others keep the
    // source's, so that every pts comes out as it went in.
    let base = if src.codec == Codec::Mpeg2 { format!("{}/{}", video.fps.1, video.fps.0) } else { "demux".to_owned() };
    a.extend(["-enc_time_base".to_owned(), base]);
    a.extend(encode::args(video, quality, id));
    a.extend(["-frames:v".to_owned(), count.to_string()]);
    a
}

fn encode_spec(src: &Source, frames: &Range<u32>, from: u32) -> FeedSpec {
    FeedSpec::new(src.media, src.index, from, Some(frames.end))
}

/// Encoded pictures are held until the piece is known to be whole, so a long piece is encoded
/// in parts of this many frames.
const CHUNK: u32 = 1000;

/// `frames` in parts that are short and have no break in the file's time stamps.
fn chunks(index: &Index, frames: &Range<u32>) -> Vec<Range<u32>> {
    let tick = index.time_base.0 as f64 / index.time_base.1 as f64;
    let mut out = Vec::new();
    let mut start = frames.start;
    for n in frames.start + 1..frames.end {
        let step = (index.raw_pts(n) - index.raw_pts(n - 1)) as f64 * tick;
        let step = if index.wraps() {
            let turn = WRAP as f64 * tick;
            step - (step / turn).round() * turn
        } else {
            step
        };
        if n - start >= CHUNK || !(0.0..5.0).contains(&step) {
            out.push(start..n);
            start = n;
        }
    }
    out.push(start..frames.end);
    out
}

/// One encoder run over `frames`, decoding from key frame `from`: for every frame of the piece
/// its access unit, or `None` when the decoder did not deliver it.
fn run_encoder(
    src: &Source,
    frames: &Range<u32>,
    from: u32,
    quality: f32,
    id: u32,
    repeats: &[usize],
) -> Result<(Vec<Option<Vec<u8>>>, String), Fail> {
    let options = encode_options(src, frames, quality, id, frames.len(), repeats);
    let mut run = Run::start(src, &encode_spec(src, frames, from), &options)?;
    let mut out: Vec<Option<Vec<u8>>> = vec![None; frames.len()];
    let mut at = 0;
    // Rounded to the frame grid by the MPEG-2 encoder.
    let slack = if src.codec == Codec::Mpeg2 { (src.index.frame_duration() * 45000.0) as i64 } else { 2 };
    while at < out.len() {
        let Some(unit) = run.next(src.cancel)? else { break };
        if repeats.is_empty() {
            let found = (at..out.len())
                .find(|&i| near(unit.pts, ticks90(src, src.index.raw_pts(frames.start + i as u32)), slack));
            let Some(found) = found else {
                return Err(Fail::Other(tr("The encoded pictures do not fit the index").to_owned()));
            };
            at = found;
        }
        out[at] = Some(unit.data);
        at += 1;
    }
    let complaint = if out.iter().any(Option::is_none) { run.complaint() } else { String::new() };
    Ok((out, complaint))
}

/// Encodes one part of a piece, making up for pictures the decoder does not deliver.
fn encode_chunk(
    src: &Source,
    frames: &Range<u32>,
    quality: f32,
    id: u32,
    repeated: &mut u32,
) -> Result<Vec<Vec<u8>>, Fail> {
    // The key frame before: the leading pictures of a key frame need it.
    let from = src.index.decode_start(frames.start);
    let (mut got, mut complaint) = run_encoder(src, frames, from, quality, id, &[])?;
    let earlier = src.index.prev_key(from).unwrap_or(0);
    if got.iter().any(Option::is_none) && earlier < from {
        (got, complaint) = run_encoder(src, frames, earlier, quality, id, &[])?;
    }
    let missing: Vec<usize> = got.iter().enumerate().filter(|(_, u)| u.is_none()).map(|(i, _)| i).collect();
    if !missing.is_empty() {
        if missing.len() == got.len() || missing.len() > 200 {
            return Err(Fail::Other(trf!("Encoding stopped early: {error}", error = complaint)));
        }
        (got, complaint) = run_encoder(src, frames, earlier, quality, id, &missing)?;
        *repeated += missing.len() as u32;
    }
    got.into_iter()
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| Fail::Other(trf!("Encoding stopped early: {error}", error = complaint)))
}

/// Encodes `frames` again. Returns the number of pictures that could not be decoded and show
/// the one before them.
pub fn encode_piece(
    src: &Source,
    frames: &Range<u32>,
    quality: f32,
    id: u32,
    reorder: u32,
    sink: &mut dyn FnMut(Picture) -> Result<(), Fail>,
) -> Result<u32, Fail> {
    let mut repeated = 0;
    for chunk in chunks(src.index, frames) {
        let units = encode_chunk(src, &chunk, quality, id, &mut repeated)?;
        for (i, unit) in units.into_iter().enumerate() {
            // The access unit delimiter of the pipe's muxer is not needed.
            let data = match src.codec {
                Codec::Mpeg2 => unit,
                _ => {
                    let mut out = Vec::with_capacity(unit.len());
                    for nal in nals(&unit) {
                        let delimiter = match src.codec {
                            Codec::H264 => h264::nal_type(nal) == h264::AUD,
                            _ => hevc::nal_type(nal) == 35,
                        };
                        if !delimiter {
                            push_nal(&mut out, nal);
                        }
                    }
                    if src.codec == Codec::H264 { h264::set_reorder(out, reorder) } else { out }
                }
            };
            sink(Picture { frame: chunk.start + i as u32, key: i == 0, data })?;
        }
    }
    Ok(repeated)
}

/// The parameter sets the H.264 encoder writes, found by encoding one frame.
pub fn encoder_sets(src: &Source, frame: u32, quality: f32, id: u32, reorder: u32) -> Result<h264::Params, Fail> {
    let frames = frame..frame + 1;
    let options = encode_options(src, &frames, quality, id, 1, &[]);
    let from = src.index.decode_start(frame);
    let mut run = Run::start(src, &encode_spec(src, &frames, from), &options)?;
    let Some(unit) = run.next(src.cancel)? else {
        let error = run.complaint();
        return Err(Fail::Other(trf!("Encoding stopped early: {error}", error = error)));
    };
    let mut params = h264::Params::default();
    params.learn(&h264::set_reorder(unit.data, reorder));
    Ok(params)
}
