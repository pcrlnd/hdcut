//! The packet index: every video packet of a file in decode order and every frame in display
//! order, read with ffprobe and kept on disk. Frame numbers are what the rest of hdcut edits.

#![allow(dead_code)]

use crate::ffmpeg::{self, Tools};
use crate::i18n::{tr, trf};
use crate::media::{self, Container, MediaInfo};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

/// `Packet::frame` of a picture that cannot be decoded (the lead-in before the first key frame).
pub const NO_FRAME: u32 = u32::MAX;
/// What a cancelled build fails with.
pub const CANCELLED: &str = "cancelled";

/// The range of the MPEG time stamps.
pub const WRAP: i64 = 1 << 33;
/// The same in seconds of the 90 kHz clock.
const WRAP_SECONDS: f64 = WRAP as f64 / 90000.0;
/// Audio packets of all tracks a cache file may hold.
const MOST_AUDIO_PACKETS: u64 = 200_000_000;
/// A jump of the time stamps longer than this is a break in the recording, not a gap.
const JUMP_SECONDS: f64 = 10.0;
/// See `Index::frame_at`.
const FRAME_AT_SLACK: f64 = 0.005;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// A random access point.
    I,
    P,
    /// Shown before an earlier decoded picture.
    B,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Packet {
    /// Unwrapped, in `Index::time_base` units, on the timeline.
    pub pts: i64,
    pub dts: i64,
    /// Byte position in the file, -1 when unknown.
    pub pos: i64,
    pub size: u32,
    pub key: bool,
    pub frame: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub pts: i64,
    /// The first packet.
    pub packet: u32,
    /// 1, or 2 for a frame coded as two fields.
    pub packets: u8,
    pub kind: FrameKind,
}

/// A packet of an audio stream on the timeline (unwrapped, clock jumps taken out like the video's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioPacket {
    pub pts: i64,
    pub duration: u32,
}

/// The packets of one audio stream, sorted by time.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioTrack {
    pub stream_index: usize,
    pub time_base: (u32, u32),
    /// The container start time in seconds.
    start: f64,
    pub packets: Vec<AudioPacket>,
}

impl AudioTrack {
    pub fn new(stream_index: usize, time_base: (u32, u32), start: f64, mut packets: Vec<AudioPacket>) -> AudioTrack {
        packets.sort_by_key(|p| p.pts);
        AudioTrack { stream_index, time_base, start, packets }
    }

    fn tick(&self) -> f64 {
        self.time_base.0.max(1) as f64 / self.time_base.1.max(1) as f64
    }

    fn time_of(&self, p: &AudioPacket) -> f64 {
        p.pts as f64 * self.tick() - self.start
    }

    /// Seconds of packet `i` counted from the container start, as `Index::time`.
    pub fn time(&self, i: usize) -> f64 {
        self.time_of(&self.packets[i])
    }

    pub fn duration(&self, i: usize) -> f64 {
        self.packets[i].duration as f64 * self.tick()
    }

    pub fn middle(&self, i: usize) -> f64 {
        self.time(i) + self.duration(i) / 2.0
    }

    /// The first packet that starts at or after `t`.
    pub fn first_starting(&self, t: f64) -> usize {
        self.packets.partition_point(|p| self.time_of(p) < t)
    }

    /// The first packet whose middle is at or after `t`.
    pub fn first_from(&self, t: f64) -> usize {
        let half = self.tick() / 2.0;
        self.packets.partition_point(|p| self.time_of(p) + p.duration as f64 * half < t)
    }
}

/// Places the packets of an audio stream (file order) on the timeline. `clocks` has the offset of
/// every clock of the recording in seconds, `jumps` the file positions where the next one starts
/// (one fewer), `second` about a second of bytes.
fn place_audio(
    list: &[RawPacket],
    time_base: (u32, u32),
    start: f64,
    wraps: bool,
    clocks: &[f64],
    jumps: &[i64],
    second: i64,
) -> Vec<AudioPacket> {
    let tb = time_base.0.max(1) as f64 / time_base.1.max(1) as f64;
    let longest = (JUMP_SECONDS / tb) as i64;
    let mut out: Vec<AudioPacket> = Vec::with_capacity(list.len());
    // Of the packet before: its duration, its end as the file has it and its position.
    let (mut last, mut end, mut pos) = (0i64, None::<i64>, 0i64);
    for (i, p) in list.iter().enumerate() {
        let Some(pts) = p.pts.or(end).or(p.dts) else { continue };
        let step = list
            .get(i + 1)
            .and_then(|n| n.pts)
            .map(|n| if wraps { (n - pts).rem_euclid(WRAP) } else { n - pts })
            .filter(|&s| s > 0 && s <= longest);
        let duration = p.duration.filter(|&d| d > 0).or(step).unwrap_or(last).clamp(0, u32::MAX as i64);
        if p.pos >= 0 {
            pos = p.pos;
        }
        (last, end) = (duration, Some(pts + duration));
        // The timeline ticks on clock `k`.
        let at = |k: usize| {
            let mut t = pts as f64 * tb - start + clocks[k];
            if wraps {
                t = (t + 3600.0).rem_euclid(WRAP_SECONDS) - 3600.0;
            }
            ((t + start) / tb).round() as i64
        };
        let clock = jumps.partition_point(|&j| j <= pos);
        let mut ticks = at(clock);
        // Just behind a jump, packets from before it may still come.
        if clock > 0
            && pos - jumps[clock - 1] < second
            && let Some(before) = out.last()
        {
            let expected = before.pts + before.duration as i64;
            let old = at(clock - 1);
            if (old - expected).abs() < (ticks - expected).abs() {
                ticks = old;
            }
        }
        out.push(AudioPacket { pts: ticks, duration: duration as u32 });
    }
    out
}

#[derive(Clone, Debug, PartialEq)]
pub struct Index {
    pub time_base: (u32, u32),
    pub fps: (u32, u32),
    /// The container start time in seconds; `time` counts from it.
    pub start: f64,
    /// Decode order.
    pub packets: Vec<Packet>,
    /// Display order.
    pub frames: Vec<Frame>,
    /// The audio streams.
    pub audio: Vec<AudioTrack>,
    /// The pts of every packet as the file has it.
    raw: Vec<i64>,
    /// (pts as the file has it, frame), sorted.
    lookup: Vec<(i64, u32)>,
    /// Time stamps are modulo 2^33.
    wraps: bool,
}

/// One line of ffprobe's packet list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawPacket {
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub size: u32,
    pub pos: i64,
    pub key: bool,
    /// Decoded but never shown (mp4 edit lists).
    pub discard: bool,
}

/// `pts,dts,duration,size,pos,flags`.
pub fn parse_line(line: &str) -> Option<RawPacket> {
    let mut f = line.trim().split(',');
    let pts = f.next()?;
    let dts = f.next()?;
    let duration = f.next()?;
    let size = f.next()?.parse().ok()?;
    let pos = f.next()?;
    let flags = f.next()?;
    Some(RawPacket {
        pts: pts.parse().ok(),
        dts: dts.parse().ok(),
        duration: duration.parse().ok(),
        size,
        pos: pos.parse().unwrap_or(-1),
        key: flags.starts_with('K'),
        discard: flags.as_bytes().get(1) == Some(&b'D'),
    })
}

/// `value` plus the multiple of 2^33 that brings it closest to `near`.
fn unwrap_near(value: i64, near: i64) -> i64 {
    value + (near - value + WRAP / 2).div_euclid(WRAP) * WRAP
}

impl Index {
    /// The index of the listed packets (decode order). `start` is the container start in
    /// seconds, `wraps` whether the time stamps are 33 bit (MPEG-TS).
    pub fn from_raw(list: &[RawPacket], time_base: (u32, u32), fps: (u32, u32), start: f64, wraps: bool) -> Index {
        Index::from_stream(list, time_base, fps, start, wraps, false)
    }

    /// As `from_raw`; `interlaced` is what ffprobe says of the stream.
    pub fn from_stream(
        list: &[RawPacket],
        time_base: (u32, u32),
        fps: (u32, u32),
        start: f64,
        wraps: bool,
        interlaced: bool,
    ) -> Index {
        let tb = time_base.0.max(1) as f64 / time_base.1.max(1) as f64;
        let frame_ticks = (fps.1.max(1) as f64 / fps.0.max(1) as f64 / tb).max(1.0);
        let frame_dur = (frame_ticks.round() as i64).max(1);
        let jump = (JUMP_SECONDS / tb) as i64;

        let mut packets = Vec::with_capacity(list.len());
        let mut raw = Vec::with_capacity(list.len());
        // Added to the unwrapped values after a jump.
        let mut offset = 0i64;
        // The last decode time, unwrapped but without `offset`.
        let mut last: Option<i64> = None;
        let mut reference = (start / tb).round() as i64;
        for p in list {
            let expected = last.map_or(reference, |l| l + frame_dur);
            let dts_in = p.dts.or(p.pts);
            let dts_un = match dts_in {
                Some(v) if wraps => unwrap_near(v, reference),
                Some(v) => v,
                None => expected,
            };
            let pts_un = match p.pts {
                Some(v) if wraps => unwrap_near(v, dts_un),
                Some(v) => v,
                None => dts_un,
            };
            // Only the clock of a broadcast jumps: in mp4 and mkv a long step is a long picture.
            if wraps
                && let Some(l) = last
                && (dts_un - l).abs() > jump
            {
                offset += l + frame_dur - dts_un;
            }
            last = Some(dts_un);
            reference = dts_un;
            raw.push(p.pts.or(p.dts).unwrap_or(dts_un));
            packets.push(Packet {
                pts: pts_un + offset,
                dts: dts_un + offset,
                pos: p.pos,
                size: p.size,
                key: p.key,
                frame: NO_FRAME,
            });
        }

        // Frames in decode order. Two adjacent packets half a frame apart are two fields, if the
        // stream is interlaced; of a transport stream also where ffprobe's parser gives both half
        // a frame's duration. A progressive stream of variable rate has such steps too.
        let half = frame_ticks / 2.0;
        let slack = (frame_ticks / 20.0).max(1.0);
        // A trimmed mp4 keeps the key frame before its start, marked to be decoded and not shown.
        let first_key = packets.iter().position(|p| p.key);
        let mut frames: Vec<Frame> = Vec::with_capacity(packets.len());
        let mut key_pts = 0;
        let mut max_pts = i64::MIN;
        let mut i = first_key.unwrap_or(packets.len());
        while i < packets.len() {
            let p = packets[i];
            let is_half = |ticks: i64| (ticks as f64 - half).abs() <= slack;
            let is_field = |k: usize| list[k].duration.is_some_and(is_half);
            let pair = packets.get(i + 1).is_some_and(|n| is_half(n.pts - p.pts))
                && (interlaced || (wraps && is_field(i) && is_field(i + 1)));
            let count: u8 = if pair { 2 } else { 1 };
            if Some(i) == first_key {
                key_pts = p.pts;
            }
            if p.pts >= key_pts && !list[i].discard {
                let kind = if p.key {
                    FrameKind::I
                } else if p.pts < max_pts {
                    FrameKind::B
                } else {
                    FrameKind::P
                };
                max_pts = max_pts.max(p.pts);
                frames.push(Frame { pts: p.pts, packet: i as u32, packets: count, kind });
            }
            i += count as usize;
        }
        frames.sort_by_key(|f| (f.pts, f.packet));
        // Duplicate time stamps would make two frames one.
        for n in 1..frames.len() {
            if frames[n].pts <= frames[n - 1].pts {
                frames[n].pts = frames[n - 1].pts + 1;
            }
        }
        for (n, f) in frames.iter().enumerate() {
            for k in 0..f.packets as usize {
                packets[f.packet as usize + k].frame = n as u32;
            }
        }
        Index::from_parts(time_base, fps, start, packets, frames, raw, wraps)
    }

    /// Puts an index together; `raw` (the pts of every packet as the file has it) may be empty,
    /// then the packets' own pts are used.
    pub fn from_parts(
        time_base: (u32, u32),
        fps: (u32, u32),
        start: f64,
        packets: Vec<Packet>,
        frames: Vec<Frame>,
        mut raw: Vec<i64>,
        wraps: bool,
    ) -> Index {
        if raw.len() != packets.len() {
            raw = packets.iter().map(|p| p.pts).collect();
        }
        let mut lookup: Vec<(i64, u32)> = frames
            .iter()
            .enumerate()
            .map(|(n, f)| {
                let v = raw.get(f.packet as usize).copied().unwrap_or(f.pts);
                (if wraps { v.rem_euclid(WRAP) } else { v }, n as u32)
            })
            .collect();
        lookup.sort_unstable();
        Index { time_base, fps, start, packets, frames, audio: Vec::new(), raw, lookup, wraps }
    }

    /// The packets of an audio stream, `None` when there are none.
    pub fn audio_track(&self, stream_index: usize) -> Option<&AudioTrack> {
        self.audio.iter().find(|t| t.stream_index == stream_index && !t.packets.is_empty())
    }

    /// The time of the index minus the file's own time at frame `n` in seconds, whole turns of the
    /// clock taken out. Not zero where the clock of the recording jumped before.
    pub fn clock_offset(&self, n: u32) -> f64 {
        let tick = self.tick();
        let wrap = WRAP as f64 * tick;
        let raw = self.raw_pts(n) as f64 * tick;
        let d = self.frames[n as usize].pts as f64 * tick - raw;
        if self.wraps { d - (d / wrap).round() * wrap } else { d }
    }

    /// The first frame of every clock but the first one.
    pub fn clock_jumps(&self) -> Vec<u32> {
        (1..self.len()).filter(|&n| (self.clock_offset(n) - self.clock_offset(n - 1)).abs() >= 0.5).collect()
    }

    /// Number of frames.
    pub fn len(&self) -> u32 {
        self.frames.len() as u32
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Whether the time stamps of the file are modulo 2^33.
    pub fn wraps(&self) -> bool {
        self.wraps
    }

    fn tick(&self) -> f64 {
        self.time_base.0 as f64 / self.time_base.1 as f64
    }

    /// Seconds one frame is shown.
    pub fn frame_duration(&self) -> f64 {
        self.fps.1 as f64 / self.fps.0 as f64
    }

    /// Seconds of frame `n` counted from the container start (`n` is clamped).
    pub fn time(&self, n: u32) -> f64 {
        let n = (n as usize).min(self.frames.len().saturating_sub(1));
        self.frames.get(n).map_or(0.0, |f| f.pts as f64 * self.tick() - self.start)
    }

    /// Where the last frame ends.
    pub fn end_time(&self) -> f64 {
        if self.frames.is_empty() { 0.0 } else { self.time(self.len() - 1) + self.frame_duration() }
    }

    /// The last frame with a time <= `t`, clamped to the frames there are. Times are shown and
    /// typed in hundredths, so a frame up to half a hundredth after `t` still counts.
    pub fn frame_at(&self, t: f64) -> u32 {
        let limit = t + FRAME_AT_SLACK + self.start;
        let tick = self.tick();
        self.frames.partition_point(|f| f.pts as f64 * tick <= limit).saturating_sub(1) as u32
    }

    pub fn is_key(&self, n: u32) -> bool {
        self.frames.get(n as usize).is_some_and(|f| f.kind == FrameKind::I)
    }

    /// The last key frame before `n`.
    pub fn prev_key(&self, n: u32) -> Option<u32> {
        (0..n.min(self.len())).rev().find(|&i| self.is_key(i))
    }

    /// The first key frame after `n`.
    pub fn next_key(&self, n: u32) -> Option<u32> {
        (n.saturating_add(1)..self.len()).find(|&i| self.is_key(i))
    }

    /// The key frame to decode from so that frame `n` is right: the last one shown at or before
    /// it. A leading picture of a key frame is shown before it, so it gets the key frame before.
    /// 0 where there is none (the key frame of a trimmed file is not shown): the start of the file.
    pub fn decode_start(&self, n: u32) -> u32 {
        let n = n.min(self.len().saturating_sub(1));
        if self.is_key(n) { n } else { self.prev_key(n).unwrap_or(0) }
    }

    /// The pts of packet `i` as the file has it.
    pub fn packet_raw_pts(&self, i: u32) -> i64 {
        self.raw.get(i as usize).copied().unwrap_or(0)
    }

    /// The pts of frame `n` as the file has it (of its first field).
    pub fn raw_pts(&self, n: u32) -> i64 {
        self.frames.get(n as usize).map_or(0, |f| self.packet_raw_pts(f.packet))
    }

    /// The frame with exactly this pts of the file (modulo 2^33 for TS).
    pub fn frame_of_pts(&self, raw_pts: i64) -> Option<u32> {
        self.frame_of_pts_near(raw_pts, 0)
    }

    /// As `frame_of_pts`; where the clock of a recording started again and the same pts is there
    /// twice, the frame closest to `near`.
    pub fn frame_of_pts_near(&self, raw_pts: i64, near: u32) -> Option<u32> {
        let v = if self.wraps { raw_pts.rem_euclid(WRAP) } else { raw_pts };
        let from = self.lookup.partition_point(|e| e.0 < v);
        self.lookup[from..].iter().take_while(|e| e.0 == v).map(|e| e.1).min_by_key(|n| n.abs_diff(near))
    }
}

/// Lists the video and audio packets with ffprobe. `progress` runs from 0 to 1000.
pub fn build(tools: &Tools, media: &MediaInfo, progress: &AtomicU32, cancel: &AtomicBool) -> Result<Index, String> {
    progress.store(0, Ordering::Relaxed);
    let fail = |e: String| trf!("Could not index the video: {error}", error = e);
    let child = ffmpeg::command(&tools.ffprobe)
        .args(["-v", "error", "-show_entries", "packet=stream_index,pts,dts,duration,size,pos,flags", "-of", "csv=p=0"])
        .arg(&media.path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(e.to_string()))?;
    let mut child = Killed(child);
    let (Some(stdout), Some(stderr)) = (child.0.stdout.take(), child.0.stderr.take()) else {
        return Err(fail("no pipe".to_owned()));
    };
    // ffprobe can print thousands of decoder complaints: read them all, keep the last.
    let errors = std::thread::spawn(move || {
        let mut tail = Vec::new();
        let mut reader = BufReader::new(stderr);
        let mut buf = [0u8; 8192];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > 4096 {
                tail.drain(..tail.len() - 2048);
            }
        }
        String::from_utf8_lossy(&tail).lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_owned()
    });
    // With each packet its audio stream (its place in `media.audio`), `None` for the video.
    let (tx, rx) = crossbeam_channel::bounded::<Vec<(Option<usize>, RawPacket)>>(16);
    let video_stream = media.video.stream_index;
    let audio_streams: Vec<usize> = media.audio.iter().map(|a| a.stream_index).collect();
    std::thread::spawn(move || {
        let mut batch = Vec::with_capacity(512);
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            let Some((stream, rest)) = line.split_once(',') else { continue };
            let Ok(stream) = stream.parse::<usize>() else { continue };
            let audio = audio_streams.iter().position(|&a| a == stream);
            if audio.is_none() && stream != video_stream {
                continue;
            }
            let Some(p) = parse_line(rest) else { continue };
            batch.push((audio, p));
            if batch.len() == 512 && tx.send(std::mem::replace(&mut batch, Vec::with_capacity(512))).is_err() {
                return;
            }
        }
        let _ = tx.send(batch);
    });
    let mut list: Vec<RawPacket> = Vec::new();
    let mut sound: Vec<Vec<RawPacket>> = vec![Vec::new(); media.audio.len()];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_owned());
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(batch) => {
                if let Some((_, p)) = batch.iter().rev().find(|(_, p)| p.pos >= 0) {
                    let done = (p.pos as u64).saturating_mul(1000) / media.size.max(1);
                    progress.fetch_max(done.min(999) as u32, Ordering::Relaxed);
                }
                for (audio, p) in batch {
                    match audio {
                        Some(n) => sound[n].push(p),
                        None => list.push(p),
                    }
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.0.wait().map_err(|e| fail(e.to_string()))?;
    let last = errors.join().unwrap_or_default();
    if !status.success() {
        return Err(fail(last));
    }
    let wraps = media.container == Container::Ts;
    let video = &media.video;
    let mut index = Index::from_stream(&list, video.time_base, video.fps, media.container_start, wraps, video.interlaced);
    if index.is_empty() {
        return Err(tr("The video has no key frame").to_owned());
    }
    let jumped = index.clock_jumps();
    let clocks: Vec<f64> = std::iter::once(0).chain(jumped.iter().copied()).map(|n| index.clock_offset(n)).collect();
    let jumps: Vec<i64> = jumped
        .iter()
        .map(|&n| {
            let from = index.frames[n as usize].packet as usize;
            index.packets[from..].iter().map(|p| p.pos).find(|&p| p >= 0).unwrap_or(i64::MAX)
        })
        .collect();
    // About a second of the file.
    let second = (media.size as f64 / index.end_time().max(1.0)) as i64;
    let start = index.start;
    index.audio = media
        .audio
        .iter()
        .zip(&sound)
        .map(|(a, list)| {
            let packets = place_audio(list, a.time_base, start, wraps, &clocks, &jumps, second);
            AudioTrack::new(a.stream_index, a.time_base, start, packets)
        })
        .collect();
    progress.store(1000, Ordering::Relaxed);
    Ok(index)
}

/// A child that is killed when dropped.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

// --- the cache on disk ---

const MAGIC: &[u8; 8] = b"HDCUTIDX";
/// Raise when the format or the way the index is built changes.
const VERSION: u32 = 3;
const KEEP_FILES: usize = 200;

/// Where hdcut keeps its cache files.
pub fn cache_dir() -> PathBuf {
    std::env::temp_dir().join("hdcut")
}

/// The indexes and waveforms in `dir`, with their sizes. Not the files of a running export, nor
/// those still being written.
fn cache_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .map(|e| (e.path(), e))
        .filter(|(path, _)| path.extension().is_some_and(|x| x == "idx" || x == "peaks"))
        .filter_map(|(path, e)| Some((path, e.metadata().ok().filter(|m| m.is_file())?.len())))
        .collect()
}

fn size_in(dir: &Path) -> u64 {
    cache_files(dir).iter().map(|f| f.1).sum()
}

fn clear_in(dir: &Path) -> (u64, u64) {
    let (mut removed, mut freed) = (0, 0);
    for (path, size) in cache_files(dir) {
        if std::fs::remove_file(path).is_ok() {
            removed += 1;
            freed += size;
        }
    }
    (removed, freed)
}

/// The bytes of the cache files.
pub fn cache_size() -> u64 {
    size_in(&cache_dir())
}

/// Removes the cache files; how many were removed and their bytes.
pub fn clear_cache() -> (u64, u64) {
    clear_in(&cache_dir())
}

/// Binary-unit size label: `512 B`, `1.50 KiB`, `12.34 MiB`, `8.89 GiB`, `1.20 TiB`.
pub fn bytes_label(n: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64 / 1024.0;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.2} {}", UNITS[i])
}

fn fnv(bytes: &[u8], mut h: u64) -> u64 {
    for &b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

const FNV_START: u64 = 0xcbf2_9ce4_8422_2325;

/// What a cache file must have been built from.
fn key_of(media: &MediaInfo) -> Vec<u8> {
    let canonical = std::fs::canonicalize(&media.path).unwrap_or_else(|_| media.path.clone());
    let mut key = canonical.to_string_lossy().into_owned().into_bytes();
    for v in [media.size, media.modified, media.video.stream_index as u64] {
        key.extend_from_slice(&v.to_le_bytes());
    }
    key
}

fn cache_file(dir: &Path, media: &MediaInfo, key: &[u8]) -> PathBuf {
    let stem: String = media.path.file_stem().map(|s| s.to_string_lossy().chars().take(40).collect()).unwrap_or_default();
    dir.join(format!("{stem}-{:016x}.idx", fnv(&VERSION.to_le_bytes(), fnv(key, FNV_START))))
}

fn encode(index: &Index, key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + key.len() + index.packets.len() * 41 + index.frames.len() * 14);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(key.len() as u32).to_le_bytes());
    out.extend_from_slice(key);
    for v in [index.time_base.0, index.time_base.1, index.fps.0, index.fps.1] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&index.start.to_bits().to_le_bytes());
    out.push(index.wraps as u8);
    out.extend_from_slice(&(index.packets.len() as u32).to_le_bytes());
    out.extend_from_slice(&(index.frames.len() as u32).to_le_bytes());
    for (p, raw) in index.packets.iter().zip(&index.raw) {
        for v in [p.pts, p.dts, *raw, p.pos] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&p.size.to_le_bytes());
        out.push(p.key as u8);
        out.extend_from_slice(&p.frame.to_le_bytes());
    }
    for f in &index.frames {
        out.extend_from_slice(&f.pts.to_le_bytes());
        out.extend_from_slice(&f.packet.to_le_bytes());
        out.push(f.packets);
        out.push(match f.kind {
            FrameKind::I => 0,
            FrameKind::P => 1,
            FrameKind::B => 2,
        });
    }
    out.extend_from_slice(&(index.audio.len() as u32).to_le_bytes());
    for track in &index.audio {
        // Runs of (count, step from the packet before, duration).
        let mut runs: Vec<(u32, i64, u32)> = Vec::new();
        let mut before = 0i64;
        for p in &track.packets {
            let delta = p.pts.wrapping_sub(before);
            before = p.pts;
            match runs.last_mut() {
                Some(r) if r.1 == delta && r.2 == p.duration && r.0 < u32::MAX => r.0 += 1,
                _ => runs.push((1, delta, p.duration)),
            }
        }
        for v in [track.stream_index as u32, track.time_base.0, track.time_base.1, runs.len() as u32] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for (count, delta, duration) in runs {
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&delta.to_le_bytes());
            out.extend_from_slice(&duration.to_le_bytes());
        }
    }
    let sum = fnv(&out, FNV_START);
    out.extend_from_slice(&sum.to_le_bytes());
    out
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.array()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.array()?))
    }
}

/// `None` for anything that is not a whole, unchanged cache file for `key`.
fn decode(bytes: &[u8], key: &[u8]) -> Option<Index> {
    let (body, sum) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
    if u64::from_le_bytes(sum.try_into().ok()?) != fnv(body, FNV_START) {
        return None;
    }
    let mut c = Cursor(body);
    if c.take(8)? != MAGIC || c.u32()? != VERSION {
        return None;
    }
    let key_len = c.u32()? as usize;
    if c.take(key_len)? != key {
        return None;
    }
    let time_base = (c.u32()?, c.u32()?);
    let fps = (c.u32()?, c.u32()?);
    let start = f64::from_bits(c.u64()?);
    let wraps = c.u8()? != 0;
    let (np, nf) = (c.u32()? as usize, c.u32()? as usize);
    if np.checked_mul(41)?.checked_add(nf.checked_mul(14)?)? > c.0.len() {
        return None;
    }
    let mut packets = Vec::with_capacity(np);
    let mut raw = Vec::with_capacity(np);
    for _ in 0..np {
        let (pts, dts) = (c.i64()?, c.i64()?);
        raw.push(c.i64()?);
        let pos = c.i64()?;
        let size = c.u32()?;
        let key = c.u8()? != 0;
        let frame = c.u32()?;
        packets.push(Packet { pts, dts, pos, size, key, frame });
    }
    let mut frames = Vec::with_capacity(nf);
    for _ in 0..nf {
        let pts = c.i64()?;
        let packet = c.u32()?;
        let count = c.u8()?;
        let kind = match c.u8()? {
            0 => FrameKind::I,
            1 => FrameKind::P,
            2 => FrameKind::B,
            _ => return None,
        };
        if packet as usize >= np {
            return None;
        }
        frames.push(Frame { pts, packet, packets: count, kind });
    }
    let mut audio = Vec::new();
    let mut total = 0u64;
    for _ in 0..c.u32()? {
        let stream_index = c.u32()? as usize;
        let audio_base = (c.u32()?, c.u32()?);
        let mut list = Vec::new();
        let mut pts = 0i64;
        for _ in 0..c.u32()? {
            let (count, delta, duration) = (c.u32()?, c.i64()?, c.u32()?);
            total += count as u64;
            if total > MOST_AUDIO_PACKETS {
                return None;
            }
            for _ in 0..count {
                pts = pts.wrapping_add(delta);
                list.push(AudioPacket { pts, duration });
            }
        }
        audio.push(AudioTrack::new(stream_index, audio_base, start, list));
    }
    if !c.0.is_empty() {
        return None;
    }
    let mut index = Index::from_parts(time_base, fps, start, packets, frames, raw, wraps);
    index.audio = audio;
    Some(index)
}

/// Removes the oldest index files beyond the newest `keep`.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<_> = entries
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "idx"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (_, path) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(path);
    }
}

fn store(dir: &Path, file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let part = file.with_extension(format!("part{}", std::process::id()));
    std::fs::File::create(&part)?.write_all(bytes)?;
    std::fs::rename(&part, file)
}

/// The index from the cache, or built now and cached.
pub fn load_or_build(tools: &Tools, media: &MediaInfo, progress: &AtomicU32, cancel: &AtomicBool) -> Result<Index, String> {
    let dir = cache_dir();
    let key = key_of(media);
    let file = cache_file(&dir, media, &key);
    if let Ok(bytes) = std::fs::read(&file)
        && let Some(index) = decode(&bytes, &key)
    {
        progress.store(1000, Ordering::Relaxed);
        return Ok(index);
    }
    let index = build(tools, media, progress, cancel)?;
    // A cache that cannot be written only costs time on the next opening.
    if store(&dir, &file, &encode(&index, &key)).is_ok() {
        prune(&dir, KEEP_FILES);
    }
    Ok(index)
}

/// Reads what is in the video `path` and its index. Takes long, so call it on a thread.
pub fn read_video(tools: &Tools, path: &Path, progress: &AtomicU32, cancel: &AtomicBool) -> Result<(MediaInfo, Index), String> {
    let media = media::probe(tools, path)?;
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.to_owned());
    }
    let index = load_or_build(tools, &media, progress, cancel)?;
    if index.is_empty() {
        return Err(tr("The file has no video frames").to_owned());
    }
    Ok((media, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TB: (u32, u32) = (1, 90000);
    const FPS: (u32, u32) = (25, 1);
    /// One frame in ticks.
    const F: i64 = 3600;

    fn raw(pts: i64, dts: i64, key: bool) -> RawPacket {
        RawPacket { pts: Some(pts), dts: Some(dts), duration: Some(F), size: 10, pos: 0, key, discard: false }
    }

    /// Packets from (pts in frames, key), in decode order, dts one frame apart.
    fn index(list: &[(i64, bool)]) -> Index {
        let list: Vec<_> = list.iter().enumerate().map(|(i, &(p, k))| raw(p * F, (i as i64 - 1) * F, k)).collect();
        Index::from_raw(&list, TB, FPS, 0.0, false)
    }

    fn shown(i: &Index) -> Vec<i64> {
        i.frames.iter().map(|f| f.pts / F).collect()
    }

    #[test]
    fn size_labels() {
        assert_eq!(bytes_label(0), "0 B");
        assert_eq!(bytes_label(1023), "1023 B");
        assert_eq!(bytes_label(1536), "1.50 KiB");
        assert_eq!(bytes_label(3 << 20), "3.00 MiB");
    }

    #[test]
    fn clearing_the_cache_leaves_other_files() {
        let dir = std::env::temp_dir().join(format!("hdcut-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((size_in(&dir), clear_in(&dir)), (0, (0, 0)));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, size) in [("a.idx", 3), ("b.peaks", 5), ("args-1-0.txt", 7), ("c.part12", 11)] {
            std::fs::write(dir.join(name), vec![0u8; size]).unwrap();
        }
        assert_eq!(size_in(&dir), 8);
        assert_eq!(clear_in(&dir), (2, 8));
        assert!(dir.join("args-1-0.txt").exists() && dir.join("c.part12").exists());
        assert_eq!(clear_in(&dir), (0, 0));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn parses_ffprobe_lines() {
        let p = parse_line("7568806576,7568788576,3600,193572,159988,K__").unwrap();
        assert_eq!((p.pts, p.pos, p.key, p.discard), (Some(7568806576), 159988, true, false));
        let p = parse_line("N/A,100,N/A,5,N/A,_D_,extra").unwrap();
        assert_eq!((p.pts, p.dts, p.pos, p.discard), (None, Some(100), -1, true));
        assert!(parse_line("").is_none());
        assert!(parse_line("side_data").is_none());
    }

    #[test]
    fn frames_in_display_order_with_kinds() {
        let i = index(&[(0, true), (3, false), (1, false), (2, false), (6, false), (4, false), (5, false)]);
        assert_eq!(shown(&i), [0, 1, 2, 3, 4, 5, 6]);
        use FrameKind::{B, I, P};
        assert_eq!(i.frames.iter().map(|f| f.kind).collect::<Vec<_>>(), [I, B, B, P, B, B, P]);
        assert_eq!(i.packets[1].frame, 3);
    }

    #[test]
    fn drops_the_lead_in_and_the_first_leading_pictures() {
        // Two pictures of the GOP before, then a key frame with two leading pictures.
        let i = index(&[(0, false), (1, false), (6, true), (4, false), (5, false), (9, false), (7, false), (8, false)]);
        assert_eq!(shown(&i), [6, 7, 8, 9]);
        assert_eq!(i.packets.iter().map(|p| p.frame).collect::<Vec<_>>(), [NO_FRAME, NO_FRAME, 0, NO_FRAME, NO_FRAME, 3, 1, 2]);
    }

    #[test]
    fn decode_start_handles_leading_pictures() {
        // Frames 4 and 5 lead the key frame shown as 6.
        let i = index(&[
            (0, true), (3, false), (1, false), (2, false), (6, true), (4, false), (5, false), (9, false), (7, false), (8, false),
        ]);
        assert!(i.is_key(0) && i.is_key(6) && !i.is_key(4));
        assert_eq!(i.decode_start(3), 0);
        assert_eq!(i.decode_start(4), 0);
        assert_eq!(i.decode_start(5), 0);
        assert_eq!(i.decode_start(6), 6);
        assert_eq!(i.decode_start(9), 6);
        assert_eq!(i.decode_start(1000), 6);
        assert_eq!(i.prev_key(6), Some(0));
        assert_eq!(i.prev_key(0), None);
        assert_eq!(i.next_key(0), Some(6));
        assert_eq!(i.next_key(6), None);
    }

    #[test]
    fn merges_field_pairs() {
        // A progressive key frame, a frame as two fields, two progressive ones.
        let pts = [0, F, F + F / 2, 2 * F, 3 * F];
        let list: Vec<_> = pts.iter().enumerate().map(|(n, &p)| raw(p, p, n == 0)).collect();
        let i = Index::from_stream(&list, TB, FPS, 0.0, false, true);
        assert_eq!(i.len(), 4);
        assert_eq!(i.frames.iter().map(|f| f.packets).collect::<Vec<_>>(), [1, 2, 1, 1]);
        assert_eq!(i.packets.iter().map(|p| p.frame).collect::<Vec<_>>(), [0, 1, 1, 2, 3]);
        assert_eq!(i.frame_of_pts(F), Some(1));
        assert_eq!(i.frame_of_pts(F + F / 2), None);
        // At 50 frames a second half a frame is another distance.
        let i = Index::from_stream(&list[1..3], TB, (50, 1), 0.0, false, true);
        assert_eq!(i.len(), 0, "no key frame, no frames");
    }

    #[test]
    fn unwraps_33_bits() {
        let first = WRAP - 2 * F;
        let list: Vec<_> = (0..5).map(|n| raw((first + n * F) % WRAP, (first + n * F - F) % WRAP, n == 0)).collect();
        let start = first as f64 / 90000.0;
        let i = Index::from_raw(&list, TB, FPS, start, true);
        assert_eq!(i.frames.iter().map(|f| f.pts - first).collect::<Vec<_>>(), [0, F, 2 * F, 3 * F, 4 * F]);
        assert!((i.time(4) - 0.16).abs() < 1e-9);
        // The file's own pts, and ffmpeg's corrected ones, find the frame.
        assert_eq!(i.frame_of_pts(2 * F), Some(4));
        assert_eq!(i.frame_of_pts(-F), Some(1));
        assert_eq!(i.frame_of_pts(WRAP - F), Some(1));
    }

    #[test]
    fn a_jump_continues_the_timeline() {
        let base = 1_000_000 * F;
        let mut list: Vec<_> = (0..3).map(|n| raw(base + n * F, base + n * F, n == 0)).collect();
        list.extend((0..3).map(|n| raw(n * F, n * F, n == 0)));
        let i = Index::from_raw(&list, TB, FPS, base as f64 / 90000.0, true);
        assert_eq!(i.frames.iter().map(|f| (f.pts - base) / F).collect::<Vec<_>>(), [0, 1, 2, 3, 4, 5]);
        assert_eq!(i.frame_of_pts(0), Some(3));
        assert_eq!(i.raw_pts(4), F);
        // A short gap stays.
        let list = [raw(0, 0, true), raw(2 * F, 2 * F, false)];
        assert_eq!(shown(&Index::from_raw(&list, TB, FPS, 0.0, true)), [0, 2]);
    }

    #[test]
    fn missing_and_duplicate_time_stamps() {
        let mut list = vec![raw(0, 0, true), raw(F, F, false), raw(2 * F, 2 * F, false)];
        list[1].pts = None;
        list[1].dts = None;
        list.push(raw(2 * F, 3 * F, false));
        let i = Index::from_raw(&list, TB, FPS, 0.0, false);
        assert_eq!(i.frames.iter().map(|f| f.pts).collect::<Vec<_>>(), [0, F, 2 * F, 2 * F + 1]);
    }

    #[test]
    fn frame_at_counts_from_the_container_start() {
        // The video starts 0.88 s after the container.
        let list: Vec<_> = (0..4).map(|n| raw(90000 + n * F, 90000 + n * F, n == 0)).collect();
        let i = Index::from_raw(&list, TB, FPS, 0.12, false);
        assert!((i.time(0) - 0.88).abs() < 1e-9);
        assert_eq!(i.frame_at(0.0), 0);
        assert_eq!(i.frame_at(0.92), 1);
        assert_eq!(i.frame_at(0.916), 1);
        assert_eq!(i.frame_at(0.91), 0);
        assert_eq!(i.frame_at(99.0), 3);
        assert!((i.end_time() - 1.04).abs() < 1e-9);
    }

    #[test]
    fn a_trimmed_mp4_starts_behind_its_key_frame() {
        // The key frame and two pictures are only decoded; two more are shown before the next key.
        let mut list: Vec<_> = (0..7).map(|n| raw(n * F, n * F, n == 0 || n == 5)).collect();
        for p in &mut list[..3] {
            p.discard = true;
        }
        let i = Index::from_raw(&list, TB, FPS, 0.12, false);
        assert_eq!(shown(&i), [3, 4, 5, 6]);
        assert!(!i.is_key(0) && i.is_key(2));
        assert_eq!(i.packets[0].frame, NO_FRAME);
        assert_eq!((i.decode_start(0), i.decode_start(1), i.decode_start(3)), (0, 0, 2));
    }

    #[test]
    fn a_long_picture_of_mp4_stays_long() {
        let list = [raw(0, 0, true), raw(F, F, false), raw(400 * F, 400 * F, false), raw(401 * F, 401 * F, false)];
        assert_eq!(shown(&Index::from_raw(&list, TB, FPS, 0.0, false)), [0, 1, 400, 401]);
        assert_eq!(shown(&Index::from_raw(&list, TB, FPS, 0.0, true)), [0, 1, 2, 3]);
    }

    #[test]
    fn a_progressive_stream_of_variable_rate_has_no_fields() {
        let list: Vec<_> = [0, F / 2, F, 3 * F].iter().enumerate().map(|(n, &p)| raw(p, p, n == 0)).collect();
        assert_eq!(Index::from_raw(&list, TB, FPS, 0.0, false).len(), 4);
        assert_eq!(Index::from_raw(&list, TB, FPS, 0.0, true).len(), 4);
        // Fields a transport stream's parser tells of, though the stream is not said to be interlaced.
        let mut fields = list.clone();
        fields[0].duration = Some(F / 2);
        fields[1].duration = Some(F / 2);
        assert_eq!(Index::from_raw(&fields, TB, FPS, 0.0, true).len(), 3);
        assert_eq!(Index::from_raw(&fields, TB, FPS, 0.0, false).len(), 4);
    }

    #[test]
    fn audio_is_placed_over_wraps_and_jumps() {
        let p = |pts: Option<i64>, duration: Option<i64>, pos: i64| RawPacket { pts, dts: None, duration, size: 1, pos, key: true, discard: false };
        let pts = |list: &[AudioPacket]| list.iter().map(|p| p.pts).collect::<Vec<_>>();
        // Over the end of the 33 bits; a missing pts and duration are filled in.
        let first = WRAP - 2160;
        let list = [p(Some(first), Some(2160), 0), p(Some(0), None, -1), p(None, Some(2160), 20), p(Some(4320), None, 30)];
        let out = place_audio(&list, TB, first as f64 / 90000.0, true, &[0.0], &[], 100);
        assert_eq!(pts(&out), [first, WRAP, WRAP + 2160, WRAP + 4320]);
        assert_eq!(out.iter().map(|p| p.duration).collect::<Vec<_>>(), [2160; 4]);
        // The clock starts again at position 1000; one packet of the old clock comes behind it.
        let base = 900_000;
        let list = [
            p(Some(base), Some(2160), 900),
            p(Some(base + 2160), Some(2160), 1010),
            p(Some(0), Some(2160), 1020),
            p(Some(2160), Some(2160), 5000),
        ];
        // The new clock's zero is where the old one's packets end.
        let out = place_audio(&list, TB, 10.0, true, &[0.0, (base + 4320) as f64 / 90000.0], &[1000], 100);
        assert_eq!(pts(&out), [base, base + 2160, base + 4320, base + 6480]);
    }

    #[test]
    fn cache_file_round_trip_and_damage() {
        let mut i = index(&[(0, true), (3, false), (1, false), (2, false)]);
        // Steps of a regular run, a hole, a step back and another duration.
        let sound = [(-900, 2160), (1260, 2160), (3420, 2160), (90_000, 2160), (89_000, 1920), (92_000, 1920)];
        let sound = sound.iter().map(|&(pts, duration)| AudioPacket { pts, duration }).collect();
        i.audio = vec![AudioTrack::new(1, TB, 0.0, sound), AudioTrack::new(2, (1, 1000), 0.0, Vec::new())];
        assert!(i.audio_track(1).is_some() && i.audio_track(2).is_none() && i.audio_track(3).is_none());
        let bytes = encode(&i, b"key");
        assert_eq!(decode(&bytes, b"key"), Some(i));
        assert_eq!(decode(&bytes, b"other"), None);
        assert_eq!(decode(&bytes[..bytes.len() - 1], b"key"), None);
        let mut bad = bytes.clone();
        bad[40] ^= 1;
        assert_eq!(decode(&bad, b"key"), None);
        assert_eq!(decode(b"", b"key"), None);
    }
}
