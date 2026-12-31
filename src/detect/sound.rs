//! The sound of a file as detectors see it: the volume of every video frame, the silences and the
//! channel count over time, from one ffmpeg run that decodes one audio stream.
//!
//! The volume is the mean absolute amplitude of the mono downmix over the frame's time, on the
//! scale where full scale is `SCALE` whatever the codec is.

#![allow(dead_code)]

use crate::detect::{CANCELLED, Context};
use crate::ffmpeg;
use crate::i18n::{tr, trf};
use std::io::{BufRead, BufReader, Read};
use std::ops::Range;
use std::process::{Child, Stdio};
use std::sync::atomic::Ordering;
use std::time::Duration;

/// The volume of a full scale signal.
pub const SCALE: f32 = 64000.0;
/// The rate the sound is measured at: enough for a mean amplitude.
const RATE: u32 = 16000;

/// What `analyse` measured.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Sound {
    /// Per video frame; `None` where the stream has no sound.
    pub volume: Vec<Option<u32>>,
    /// (first frame, channel count) of every stretch with one channel count, ascending.
    pub channels: Vec<(u32, u32)>,
}

impl Sound {
    /// The channel count most frames have.
    pub fn dominant_channels(&self) -> Option<u32> {
        dominant(&self.channels, self.volume.len() as u32)
    }

    /// The channel count at `frame`.
    pub fn channels_at(&self, frame: u32) -> Option<u32> {
        let i = self.channels.partition_point(|c| c.0 <= frame);
        self.channels.get(i.saturating_sub(1)).map(|c| c.1)
    }
}

/// The count of the stretches `(first frame, count)` that covers the most of `0..len`.
pub fn dominant(changes: &[(u32, u32)], len: u32) -> Option<u32> {
    let mut totals: Vec<(u32, u64)> = Vec::new();
    for (i, &(start, count)) in changes.iter().enumerate() {
        let end = changes.get(i + 1).map_or(len, |c| c.0);
        let frames = end.saturating_sub(start) as u64;
        match totals.iter_mut().find(|t| t.0 == count) {
            Some(t) => t.1 += frames,
            None => totals.push((count, frames)),
        }
    }
    totals.iter().max_by_key(|t| t.1).map(|t| t.0)
}

/// Maximal runs of at least `min_frames` frames with a known volume below `max`.
pub fn silences(volume: &[Option<u32>], max: u32, min_frames: u32) -> Vec<Range<u32>> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, v) in volume.iter().copied().chain([None]).enumerate() {
        let quiet = v.is_some_and(|v| v < max);
        match (quiet, start) {
            (true, None) => start = Some(i as u32),
            (false, Some(s)) => {
                if i as u32 - s >= min_frames.max(1) {
                    out.push(s..i as u32);
                }
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// One decoded audio frame as `ashowinfo` lists it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AudioFrame {
    /// Seconds from the container start.
    pub time: f64,
    pub duration: f64,
    pub channels: u32,
}

/// An `ashowinfo` line of ffmpeg's log.
pub fn parse_showinfo(line: &str) -> Option<AudioFrame> {
    if !line.contains("Parsed_ashowinfo") {
        return None;
    }
    let field = |name: &str| {
        let at = line.find(name)? + name.len();
        line[at..].split_whitespace().next()
    };
    let time: f64 = field(" pts_time:")?.parse().ok()?;
    let rate: f64 = field(" rate:")?.parse().ok()?;
    let samples: f64 = field(" nb_samples:")?.parse().ok()?;
    let channels = field(" channels:")?.parse().ok()?;
    (rate > 0.0).then(|| AudioFrame { time, duration: samples / rate, channels })
}

/// Sums the samples of the decoded stream into the video frames. `audio` lists the decoded
/// frames in the order their samples arrive.
#[derive(Debug)]
pub struct Placer {
    /// Start of every video frame, ascending, seconds from the container start.
    times: Vec<f64>,
    frame_duration: f64,
    sum: Vec<f64>,
    count: Vec<u32>,
    /// The first video frame that can still get samples.
    next: usize,
}

impl Placer {
    pub fn new(times: Vec<f64>, frame_duration: f64) -> Placer {
        let n = times.len();
        Placer { times, frame_duration, sum: vec![0.0; n], count: vec![0; n], next: 0 }
    }

    /// The samples of one audio frame that starts at `time`.
    pub fn add(&mut self, time: f64, samples: &[f32]) {
        for (i, &s) in samples.iter().enumerate() {
            let t = time + i as f64 / RATE as f64;
            // A jump back (the clock started again) searches anew.
            if self.next > 0 && self.times.get(self.next).is_some_and(|&x| x > t + self.frame_duration) {
                self.next = self.times.partition_point(|&x| x <= t).saturating_sub(1);
            }
            while self.times.get(self.next + 1).is_some_and(|&x| x <= t) {
                self.next += 1;
            }
            let Some(&start) = self.times.get(self.next) else { return };
            if t >= start && t < start + self.frame_duration * 1.5 {
                self.sum[self.next] += s.abs().min(1.0) as f64;
                self.count[self.next] += 1;
            }
        }
    }

    pub fn finish(self) -> Vec<Option<u32>> {
        self.sum
            .iter()
            .zip(&self.count)
            .map(|(&s, &c)| (c > 0).then(|| (s / c as f64 * SCALE as f64) as u32))
            .collect()
    }
}

/// The channel changes of the audio frames, per video frame.
pub fn channel_changes(audio: &[AudioFrame], times: &[f64]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for a in audio {
        if out.last().is_some_and(|l| l.1 == a.channels) {
            continue;
        }
        let frame = if out.is_empty() { 0 } else { times.partition_point(|&t| t < a.time) as u32 };
        match out.last_mut() {
            Some(l) if l.0 >= frame => l.1 = a.channels,
            _ => out.push((frame, a.channels)),
        }
    }
    out.dedup_by_key(|c| c.1);
    out
}

struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Decodes the audio stream number `stream` (0 = the first one) and measures it. A file without
/// that stream gives unknown volumes. Progress moves from `from` to `to`.
pub fn analyse(cx: &Context, stream: usize, from: u32, to: u32) -> Result<Sound, String> {
    cx.check_cancel()?;
    let len = cx.index.len();
    let Some(audio) = cx.media.audio.get(stream).or_else(|| cx.media.audio.first()) else {
        return Ok(Sound { volume: vec![None; len as usize], channels: Vec::new() });
    };
    let times: Vec<f64> = (0..len).map(|n| cx.index.time(n)).collect();
    let fail = |e: String| trf!("Could not analyse the sound: {error}", error = e);
    let filter = format!("ashowinfo,aresample=osr={RATE}:ochl=mono:osf=flt:rematrix_maxval=1.0");
    let child = ffmpeg::command(&cx.tools.ffmpeg)
        .args(["-hide_banner", "-nostats", "-v", "info", "-vn", "-sn", "-dn", "-i"])
        .arg(&cx.media.path)
        .arg("-map")
        .arg(format!("0:{}", audio.stream_index))
        .arg("-af")
        .arg(&filter)
        .args(["-f", "f32le", "-c:a", "pcm_f32le", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| fail(e.to_string()))?;
    let mut child = Killed(child);
    let (Some(mut stdout), Some(stderr)) = (child.0.stdout.take(), child.0.stderr.take()) else {
        return Err(fail("no pipe".to_owned()));
    };

    let (info_tx, info_rx) = crossbeam_channel::unbounded::<AudioFrame>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if let Some(f) = parse_showinfo(&String::from_utf8_lossy(&line))
                && info_tx.send(f).is_err()
            {
                return;
            }
            line.clear();
        }
    });
    let (pcm_tx, pcm_rx) = crossbeam_channel::bounded::<Vec<u8>>(16);
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 1 << 16];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 || pcm_tx.send(buf[..n].to_vec()).is_err() {
                return;
            }
        }
    });

    // Samples belong to the audio frames in order; each is placed at its frame's time.
    let mut placer = Placer::new(times.clone(), cx.index.frame_duration());
    let mut frames: Vec<AudioFrame> = Vec::new();
    let mut bytes: Vec<u8> = Vec::new();
    let mut samples: Vec<f32> = Vec::new();
    let (mut taken, mut used, mut expected) = (0usize, 0u64, 0.0f64);
    let duration = cx.media.duration.max(1.0);
    let mut open = true;
    while open {
        cx.check_cancel()?;
        match pcm_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => {
                bytes.extend_from_slice(&chunk);
                let whole = bytes.len() / 4 * 4;
                samples.extend(bytes[..whole].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])));
                bytes.drain(..whole);
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => open = false,
        }
        // At the end every line has been written: wait for the rest of them.
        if open {
            frames.extend(info_rx.try_iter());
        } else {
            frames.extend(info_rx.iter());
        }
        let mut at = 0;
        while taken < frames.len() {
            let f = frames[taken];
            expected += f.duration * RATE as f64;
            let count = (expected.round() as u64).saturating_sub(used) as usize;
            if at + count > samples.len() && open {
                expected -= f.duration * RATE as f64;
                break;
            }
            let end = (at + count).min(samples.len());
            placer.add(f.time, &samples[at..end]);
            used += count as u64;
            at = end;
            taken += 1;
            cx.report(from, to, f.time / duration);
        }
        samples.drain(..at);
    }
    let status = child.0.wait().map_err(|e| fail(e.to_string()))?;
    if cx.cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.to_owned());
    }
    if frames.is_empty() && !status.success() {
        return Err(fail(tr("ffmpeg failed").to_owned()));
    }
    cx.report(from, to, 1.0);
    Ok(Sound { channels: channel_changes(&frames, &times), volume: placer.finish() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn showinfo_line() {
        let line = "[Parsed_ashowinfo_0 @ 0x1] n:3 pts:3456 pts_time:0.072 fmt:fltp channels:2 chlayout:stereo rate:48000 nb_samples:1152 checksum:0A";
        assert_eq!(parse_showinfo(line), Some(AudioFrame { time: 0.072, duration: 0.024, channels: 2 }));
        assert_eq!(parse_showinfo("size= 1kB time=00:00:01"), None);
    }

    #[test]
    fn samples_go_to_the_frame_of_their_time() {
        // Video starts at 0.1 s, the sound at 0.
        let mut p = Placer::new(vec![0.1, 0.14, 0.18], 0.04);
        let mut s = vec![0.0f32; 1600]; // 0..0.1 s: before the video
        s.extend(vec![0.5f32; 640]); // frame 0
        s.extend(vec![-0.25f32; 640]); // frame 1
        p.add(0.0, &s);
        assert_eq!(p.finish(), [Some(32000), Some(16000), None]);
    }

    #[test]
    fn channel_stretches_and_the_dominant_count() {
        let f = |time, channels| AudioFrame { time, duration: 0.032, channels };
        let times: Vec<f64> = (0..100).map(|i| i as f64 * 0.04).collect();
        let c = channel_changes(&[f(0.0, 2), f(0.5, 2), f(1.0, 6), f(3.6, 2)], &times);
        assert_eq!(c, [(0, 2), (25, 6), (90, 2)]);
        assert_eq!(dominant(&c, 100), Some(6));
        let s = Sound { volume: vec![None; 100], channels: c };
        assert_eq!((s.channels_at(0), s.channels_at(30), s.channels_at(99)), (Some(2), Some(6), Some(2)));
    }

    #[test]
    fn quiet_runs() {
        let v = [Some(5), Some(5), Some(500), Some(3), None, Some(1), Some(1)];
        assert_eq!(silences(&v, 100, 2), [0..2, 5..7]);
        assert_eq!(silences(&v, 100, 1), [0..2, 3..4, 5..7]);
    }
}
