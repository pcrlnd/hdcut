//! The general commercial detection, for any channel: black and flat frames, silences and the
//! channel graphics mark the cuts, the blocks between them are scored, and the high ones are
//! adverts.
//!
//! The sound of the whole file and its key frames are measured first (the graphics are learnt
//! and read from the key frames); every frame is decoded only in windows around quiet sound and
//! around the places the logo appears or goes. Everything after that works on those numbers.

mod cuts;
mod logo;
mod measure;
mod params;
mod score;

pub use params::Params;

use crate::detect::frames::{self, Decode, Rect, What};
use crate::detect::{CANCELLED, Context, Detector, Found, sound};
use crate::i18n::{tr, trf};
use logo::{Intervals, Learner, Overlay, Reading, Thumb};
use measure::{Area, Meter, Stats};
use score::Block;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

/// Everything that is measured, per frame.
#[derive(Clone, Debug, Default)]
pub struct Scan {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Seconds of every frame.
    pub times: Vec<f64>,
    pub stats: Vec<Stats>,
    pub volume: Vec<Option<u32>>,
    /// (first frame, channel count).
    pub channels: Vec<(u32, u32)>,
    /// `None` when the logo is no help.
    pub logo: Option<Intervals>,
}

/// The breaks and what led to them.
pub struct Analysis {
    pub blocks: Vec<Block>,
    /// Frames, half open.
    pub breaks: Vec<Range<u32>>,
    /// `(max_volume, max_silence)`.
    pub thresholds: (u32, u32),
    /// A break was too long and was shortened or dropped.
    pub too_long: bool,
}

/// Cuts, blocks, scores and the list of breaks from the measurements.
pub fn analyse(p: &Params, scan: &Scan) -> Analysis {
    let thresholds = cuts::volume_thresholds(p, &scan.volume);
    if scan.stats.is_empty() {
        return Analysis { blocks: Vec::new(), breaks: Vec::new(), thresholds, too_long: false };
    }
    let ratios: Vec<Option<f32>> = scan.stats.iter().map(|s| s.ratio).collect();
    let present = |f: u32| scan.logo.as_ref().is_some_and(|l| l.present(f));
    let logo: Option<&dyn Fn(u32) -> bool> = if scan.logo.is_some() { Some(&present) } else { None };
    let mut ar = measure::clean_ar(p, measure::ar_segments(p, &ratios, scan.fps), logo);

    let mut list = cuts::scanned(p, scan);
    cuts::silence_candidates(p, scan, thresholds.0, thresholds.1, &mut list);
    let mut list = cuts::prepare(p, scan, list, &mut ar, thresholds.0);
    if let Some(logo) = scan.logo.as_ref().filter(|_| p.logo_cuts) {
        cuts::logo_candidates(p, scan, logo, &mut list);
    }
    let mut blocks = cuts::blocks(p, scan, &cuts::group(p, scan, &list));
    cuts::refine(p, scan, &mut blocks, &ar);
    score::describe(scan, &mut blocks, &ar);
    score::score(p, scan, &mut blocks, &ar);
    let (mut breaks, too_long) = score::breaks(p, scan, &blocks);
    if let Some(logo) = scan.logo.as_ref().filter(|_| p.keep_logo_frames) {
        breaks = without(&breaks, &logo.raw, (p.min_commercialbreak * scan.fps) as u32);
    }
    if scan.logo.is_some() {
        breaks.retain(|b| (b.end - b.start) as f64 >= p.min_logo_break * scan.fps);
    }
    let logo_frames = scan.logo.as_ref().map_or(&[][..], |l| &l.raw[..]);
    let slack = (p.edge_slack * scan.fps) as u32;
    take_edges(&mut breaks, logo_frames, scan.stats.len() as u32, slack);
    Analysis { blocks, breaks, thresholds, too_long }
}

/// A few seconds left at the start or end of the file, without the logo, go with the break
/// next to them.
fn take_edges(breaks: &mut [Range<u32>], logo: &[Range<u32>], len: u32, slack: u32) {
    let free = |r: Range<u32>| !logo.iter().any(|l| l.start < r.end && l.end > r.start);
    if let Some(first) = breaks.first_mut()
        && first.start <= slack
        && free(0..first.start)
    {
        first.start = 0;
    }
    if let Some(last) = breaks.last_mut()
        && len.saturating_sub(last.end) <= slack
        && free(last.end..len)
    {
        last.end = len;
    }
}

/// `breaks` without the frames of `keep` (ascending); pieces left shorter than `least` go.
fn without(breaks: &[Range<u32>], keep: &[Range<u32>], least: u32) -> Vec<Range<u32>> {
    let mut out = Vec::new();
    for b in breaks {
        let mut start = b.start;
        let mut cut = false;
        for k in keep.iter().filter(|k| k.start < b.end && k.end > b.start) {
            if k.start.saturating_sub(start) >= least {
                out.push(start..k.start);
            }
            start = start.max(k.end);
            cut = true;
        }
        if start < b.end && (!cut || b.end - start >= least) {
            out.push(start..b.end);
        }
    }
    out
}

fn rect(a: Area) -> Rect {
    Rect { x: a.left, y: a.top, width: a.right - a.left, height: a.bottom - a.top }
}

/// The key frames: their measurements, the learnt graphics and their readings.
struct Keys {
    stats: Vec<(u32, Stats)>,
    graphics: Graphics,
}

/// Decodes the key frames, one per `logo_interval`.
fn key_pass(p: &Params, cx: &Context) -> Result<Keys, String> {
    let video = &cx.media.video;
    let mut meter = Meter::new(video.width, video.height);
    let mut learner = Learner::new();
    let mut stats = Vec::new();
    let mut thumbs = Vec::new();
    let regions = logo::corners().map(rect);
    let mut next = f64::MIN;
    let len = cx.index.len().max(1);
    frames::scan(cx, What::KeyFrames, &regions, &mut |picture| {
        cx.report(0, 300, picture.frame as f64 / len as f64);
        let time = cx.index.time(picture.frame);
        if time >= next {
            next = time + p.logo_interval - 0.01;
            let small = &picture.small;
            stats.push((picture.frame, meter.measure(p, &small.data, small.width, small.height, &[])));
            learner.push(p, &picture.crops);
            thumbs.push((picture.frame, Thumb::new(&picture.crops)));
        }
    })?;
    let overlays = learner.finish(p);
    let samples = if overlays.is_empty() {
        Vec::new()
    } else {
        thumbs.iter().map(|(f, t)| (*f, overlays.iter().map(|o| o.read(t)).collect())).collect()
    };
    Ok(Keys { stats, graphics: Graphics { overlays, samples } })
}

/// Frames that are not decoded: they look like the key frame before them to the aspect and dark
/// tail rules and are neither black, flat nor a scene change.
fn fill(p: &Params, len: u32, keys: &[(u32, Stats)]) -> Vec<Stats> {
    let nothing = Stats { brightness: 128, uniform: u32::MAX, bright_levels: u16::MAX, dim: false, similarity: 100, ratio: None };
    let mut out = vec![nothing; len as usize];
    for (i, &(frame, s)) in keys.iter().enumerate() {
        let next = keys.get(i + 1);
        // One key frame alone says too little about the aspect of the seconds after it.
        let agreed = next.and_then(|n| n.1.ratio).zip(s.ratio).is_some_and(|(a, b)| (a - b).abs() <= p.ar_delta);
        let end = next.map_or(len, |n| n.0).min(len);
        for f in frame.min(len)..end {
            out[f as usize] = Stats { brightness: s.brightness, ratio: s.ratio.filter(|_| agreed), ..nothing };
        }
        if frame < len {
            out[frame as usize] = Stats { similarity: 100, ..s };
        }
    }
    out
}

/// Sorted ranges, with those closer than `gap` joined.
fn merge(mut ranges: Vec<Range<u32>>, gap: u32) -> Vec<Range<u32>> {
    ranges.sort_by_key(|r| r.start);
    let mut out: Vec<Range<u32>> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(l) if r.start <= l.end.saturating_add(gap) => l.end = l.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// The frames whose black or flat pictures could survive the volume filter (step 3.3.4: a
/// candidate gets the quietest volume within `volume_slip` frames and goes when that is above
/// `max_volume`). When they are more than `max_window_share` of the file, the quietest stretches
/// and those at which the key frames change most come first.
fn quiet_windows(p: &Params, scan: &Scan, max_volume: u32) -> Vec<Range<u32>> {
    let len = scan.volume.len() as u32;
    let mut runs: Vec<(u32, Range<u32>)> = Vec::new();
    for (i, v) in scan.volume.iter().enumerate() {
        let Some(v) = v.filter(|&v| v <= max_volume.min(p.window_volume)) else { continue };
        let i = i as u32;
        match runs.last_mut() {
            Some(r) if r.1.end == i => (r.0, r.1.end) = (r.0.min(v), i + 1),
            _ => runs.push((v, i..i + 1)),
        }
    }
    runs.retain(|r| r.1.len() >= p.window_min_frames as usize);
    let widen = |r: &Range<u32>| r.start.saturating_sub(p.window_slip)..(r.end + p.window_slip).min(len);
    let all = merge(runs.iter().map(|r| widen(&r.1)).collect(), 0);
    let budget = (len as f64 * p.max_window_share) as u32;
    if all.iter().map(|r| r.len() as u32).sum::<u32>() <= budget {
        return all;
    }
    // A change between two key frames: the brightness jumps.
    let changes = |r: &Range<u32>| {
        let r = widen(r);
        let a = scan.stats.get(r.start as usize).map_or(0, |s| s.brightness);
        let b = scan.stats.get(r.end.saturating_sub(1) as usize).map_or(0, |s| s.brightness);
        a.abs_diff(b) > 20
    };
    runs.sort_by_key(|r| (!changes(&r.1), r.0, std::cmp::Reverse(r.1.len())));
    let mut taken = Vec::new();
    let mut used = 0;
    for (_, r) in runs {
        if used >= budget {
            break;
        }
        let w = widen(&r);
        // Overlaps count twice, which only makes the budget a little tighter.
        used += w.len() as u32;
        taken.push(w);
    }
    merge(taken, 0)
}

/// Around every place the logo appears or goes; `spacing` is the frames between two samples.
fn logo_windows(p: &Params, scan: &Scan, spacing: u32) -> Vec<Range<u32>> {
    let len = scan.stats.len() as u32;
    let around = spacing + (p.window_margin * scan.fps) as u32;
    let edges = scan.logo.iter().flat_map(|l| l.raw.iter().flat_map(|r| [r.start, r.end]));
    edges.filter(|&e| e > 0 && e < len).map(|e| e.saturating_sub(around)..(e + around).min(len)).collect()
}

/// The graphics of the file and their readings, one set per sample.
#[derive(Clone, Debug, Default)]
pub struct Graphics {
    pub overlays: Vec<Overlay>,
    /// (frame, one reading per overlay).
    pub samples: Vec<(u32, Vec<Reading>)>,
}

/// The median number of frames between two samples.
fn spacing(samples: &[(u32, Vec<Reading>)]) -> u32 {
    let mut gaps: Vec<u32> = samples.windows(2).map(|w| w[1].0 - w[0].0).collect();
    gaps.sort_unstable();
    gaps.get(gaps.len() / 2).copied().unwrap_or(1)
}

/// What the graphics say about the logo: the intervals when they help, and notes for the user.
pub fn logo_intervals(p: &Params, scan: &Scan, graphics: &Graphics, notes: &mut Vec<String>) -> Option<Intervals> {
    if graphics.overlays.is_empty() {
        notes.push(tr("No channel logo was found, so the result is less reliable").to_owned());
        return None;
    }
    let len = scan.stats.len() as u32;
    // Key frames can be further apart than the interval asked for.
    let step = spacing(&graphics.samples).max((p.logo_interval * scan.fps).round() as u32).max(1);
    let p = &Params { logo_interval: step as f64 / scan.fps, ..p.clone() };
    let tracks: Vec<Vec<bool>> = (0..graphics.overlays.len())
        .map(|i| {
            let seen: Vec<Option<bool>> = graphics.samples.iter().map(|s| s.1.get(i).and_then(|r| r.seen(p))).collect();
            logo::bridge(p, &seen)
        })
        .collect();
    // A black or silent frame within 5 s of a sample.
    let window = (5.0 * scan.fps) as u32;
    let boundary = |k: usize| {
        let Some(&(frame, _)) = graphics.samples.get(k) else { return false };
        (frame.saturating_sub(window)..(frame + window).min(len)).any(|f| {
            scan.stats[f as usize].is_black(p, scan.width, scan.height) || scan.volume[f as usize].is_some_and(|v| v < p.max_silence)
        })
    };
    let found = logo::choose(p, &tracks, &boundary).and_then(|choice| {
        let samples: Vec<(u32, bool)> = graphics.samples.iter().map(|s| s.0).zip(choice.present).collect();
        let found = logo::intervals(p, &samples, len, step, scan.fps);
        found.usable(p, len).then_some(found)
    });
    if found.is_none() {
        notes.push(tr("The channel logo was not used: it covers too little or too much of the recording").to_owned());
    }
    found
}

/// The frames of `0..len` cut at key frames into about `parts` ranges.
fn split(cx: &Context, parts: u32) -> Vec<Range<u32>> {
    let len = cx.index.len();
    let mut out = Vec::new();
    let mut start = 0;
    for i in 1..=parts {
        let near = (len as u64 * i as u64 / parts as u64) as u32;
        let end = if i == parts { len } else { cx.index.next_key(near).unwrap_or(len) };
        if end > start {
            out.push(start..end);
            start = end;
        }
    }
    out
}

/// Runs the passes over the file: everything that is measured but the logo intervals. The sound
/// of the whole file and its key frames come first; then every frame is decoded only where the
/// result can depend on it.
fn measure_passes(p: &Params, cx: &Context, notes: &mut Vec<String>) -> Result<(Scan, Graphics), String> {
    let len = cx.index.len();
    let video = &cx.media.video;
    let fps = video.fps.0 as f64 / video.fps.1.max(1) as f64;
    let sound_progress = AtomicU32::new(0);
    let (keys, heard) = std::thread::scope(|scope| {
        let sound = scope.spawn(|| {
            let cx = Context {
                tools: cx.tools,
                media: cx.media,
                index: cx.index,
                decoding: cx.decoding,
                progress: &sound_progress,
                cancel: cx.cancel,
            };
            sound::analyse(&cx, 0, 0, 1000)
        });
        let keys = key_pass(p, cx);
        while !sound.is_finished() {
            cx.report(300, 400, sound_progress.load(Ordering::Relaxed) as f64 / 1000.0);
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        (keys, sound.join().unwrap_or_else(|_| Err(CANCELLED.to_owned())))
    });
    cx.check_cancel()?;
    let keys = keys?;
    let heard = heard.unwrap_or_else(|error| {
        notes.push(trf!("The sound was not used: {error}", error = error));
        sound::Sound { volume: vec![None; len as usize], channels: Vec::new() }
    });
    let mut scan = Scan {
        width: video.width,
        height: video.height,
        fps,
        times: (0..len).map(|n| cx.index.time(n)).collect(),
        stats: fill(p, len, &keys.stats),
        volume: heard.volume,
        channels: heard.channels,
        logo: None,
    };
    let graphics = keys.graphics;

    let windows = if scan.volume.iter().all(Option::is_none) {
        // Without sound every black frame counts.
        split(cx, (len / 1500).clamp(1, p.max_decoders * 3))
    } else {
        let (max_volume, _) = cuts::volume_thresholds(p, &scan.volume);
        let mut windows = quiet_windows(p, &scan, max_volume);
        scan.logo = logo_intervals(p, &scan, &graphics, &mut Vec::new());
        windows.extend(logo_windows(p, &scan, spacing(&graphics.samples)));
        scan.logo = None;
        // Starting a decoder costs about as much as a few seconds of pictures.
        merge(windows, (3.0 * fps) as u32)
    };
    let boxes: Vec<Area> = graphics.overlays.iter().map(|o| o.area).collect();
    for (frame, s) in measure_windows(p, cx, &boxes, &windows)? {
        if let Some(slot) = scan.stats.get_mut(frame as usize) {
            *slot = s;
        }
    }
    Ok((scan, graphics))
}

/// Measures every frame of the windows, several at a time.
fn measure_windows(p: &Params, cx: &Context, boxes: &[Area], windows: &[Range<u32>]) -> Result<Vec<(u32, Stats)>, String> {
    let video = &cx.media.video;
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let workers = (cores / 2).clamp(1, p.max_decoders as usize);
    let total: u64 = windows.iter().map(|r| r.len() as u64).sum::<u64>().max(1);
    let next = AtomicUsize::new(0);
    let done = AtomicU32::new(0);
    let results: Vec<Result<Vec<(u32, Stats)>, String>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut out = Vec::new();
                    while let Some(window) = windows.get(next.fetch_add(1, Ordering::Relaxed)) {
                        let mut meter = Meter::new(video.width, video.height);
                        // Black, flat and similar stay what they are without the loop filter.
                        let decode = Decode { rough: true, threads: 2 };
                        frames::scan_with(cx, What::Range(window.clone()), &[], decode, &mut |picture| {
                            let count = done.fetch_add(1, Ordering::Relaxed) + 1;
                            cx.report(400, 970, count as f64 / total as f64);
                            let small = &picture.small;
                            out.push((picture.frame, meter.measure(p, &small.data, small.width, small.height, boxes)));
                        })?;
                    }
                    Ok(out)
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(CANCELLED.to_owned()))).collect()
    });
    cx.check_cancel()?;
    let mut out = Vec::new();
    for r in results {
        out.extend(r?);
    }
    Ok(out)
}

/// Measures the file. The notes are for the user.
pub fn measure_file(p: &Params, cx: &Context) -> Result<(Scan, Vec<String>), String> {
    let mut notes = Vec::new();
    let (mut scan, graphics) = measure_passes(p, cx, &mut notes)?;
    scan.logo = logo_intervals(p, &scan, &graphics, &mut notes);
    Ok((scan, notes))
}

/// The dropdown's first entry.
pub struct General;

impl Detector for General {
    fn id(&self) -> &'static str {
        "general"
    }

    fn name(&self) -> &'static str {
        tr("General")
    }

    fn description(&self) -> &'static str {
        tr("Any channel: black frames, silences and the channel logo")
    }

    fn detect(&self, cx: &Context) -> Result<Found, String> {
        let p = Params::default();
        let (scan, mut notes) = measure_file(&p, cx)?;
        let found = analyse(&p, &scan);
        if found.too_long {
            notes.push(tr("A break was longer than usual and was shortened or left out: check the result").to_owned());
        }
        cx.progress.fetch_max(1000, Ordering::Relaxed);
        Ok(Found { parts: found.breaks.iter().map(|r| (r.start, r.end)).collect(), notes })
    }
}

#[cfg(test)]
mod testing {
    use super::*;

    /// `n` busy frames with sound at 25 per second.
    pub fn scan(n: u32) -> Scan {
        let s = Stats { brightness: 100, uniform: 5000, bright_levels: 190, dim: false, similarity: 100, ratio: Some(1.78) };
        Scan {
            width: 1920,
            height: 1080,
            fps: 25.0,
            times: (0..n).map(|i| i as f64 / 25.0).collect(),
            stats: vec![s; n as usize],
            volume: vec![Some(2000); n as usize],
            channels: vec![(0, 2)],
            logo: None,
        }
    }

    impl Scan {
        pub fn black(&mut self, frames: Range<u32>) {
            for f in frames {
                let s = &mut self.stats[f as usize];
                (s.brightness, s.uniform, s.bright_levels, s.ratio) = (16, 0, 0, None);
            }
        }
    }
}

#[cfg(test)]
mod tests;
