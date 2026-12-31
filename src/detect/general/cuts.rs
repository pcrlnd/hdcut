//! From per-frame measurements to cut candidates: volume thresholds, silences, validation of
//! the causes, and the blocks between the cuts.

use super::logo::Intervals;
use super::measure::{ArSegment, Stats};
use super::score::{Block, is_standard};
use super::{Params, Scan};
use std::collections::BTreeMap;

/// Causes of a cut candidate, a bit set.
pub const BLACK: u16 = 1;
pub const UNIFORM: u16 = 2;
pub const RESOLUTION: u16 = 8;
pub const AR: u16 = 16;
pub const SILENCE: u16 = 32;
pub const LOGO: u16 = 64;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Candidate {
    pub brightness: u8,
    pub uniform: u32,
    pub volume: Option<u32>,
    pub causes: u16,
}

pub type Candidates = BTreeMap<u32, Candidate>;

fn add(list: &mut Candidates, scan: &Scan, frame: u32, cause: u16) {
    let s = scan.stats[frame as usize];
    let c = list.entry(frame).or_insert(Candidate {
        brightness: s.brightness,
        uniform: s.uniform,
        volume: scan.volume[frame as usize],
        causes: 0,
    });
    c.causes |= cause;
}

/// Black and uniform pictures and digital silence.
pub fn scanned(p: &Params, scan: &Scan) -> Candidates {
    let mut list = Candidates::new();
    for (n, s) in scan.stats.iter().enumerate() {
        if s.is_black(p, scan.width, scan.height) {
            add(&mut list, scan, n as u32, BLACK);
        } else if s.is_uniform(p) {
            add(&mut list, scan, n as u32, UNIFORM);
        }
        if scan.volume[n] == Some(0) {
            add(&mut list, scan, n as u32, SILENCE);
        }
    }
    list
}

/// `(max_volume, max_silence)`: the settings, or derived from the quiet plateaus of the file.
pub fn volume_thresholds(p: &Params, volume: &[Option<u32>]) -> (u32, u32) {
    if p.max_volume != 0 {
        return (p.max_volume, p.max_silence);
    }
    let v: Vec<u32> = volume.iter().map(|v| v.unwrap_or(u32::MAX)).collect();
    let mut tolerance = 10;
    while tolerance < 300 {
        let mut plateaus = Vec::new();
        let mut i = 1;
        while i + 1 < v.len() {
            let low = v[i];
            if low <= 300 && v[i - 1] >= low && v[i + 1] >= low {
                let mut a = i;
                while a > 0 && v[a - 1].abs_diff(low) <= tolerance {
                    a -= 1;
                }
                let mut b = i + 1;
                while b < v.len() && v[b].abs_diff(low) <= tolerance {
                    b += 1;
                }
                let around = |centre: Option<usize>| {
                    let c = centre?;
                    let near = v.get(c.saturating_sub(2)..(c + 3).min(v.len()))?;
                    let known: Vec<u64> = near.iter().filter(|&&x| x != u32::MAX).map(|&x| x as u64).collect();
                    (!known.is_empty()).then(|| known.iter().sum::<u64>() / known.len() as u64)
                };
                let loud = |x: Option<u64>| x.is_some_and(|x| x > low as u64 + 220);
                if b - a > 6 && (loud(around(a.checked_sub(6))) || loud(around(Some(b + 6).filter(|&c| c < v.len())))) {
                    plateaus.push(low);
                    i = b;
                    continue;
                }
            }
            i += 1;
        }
        if plateaus.len() >= 5 {
            plateaus.sort_unstable();
            let at = plateaus[(plateaus.len() * 6 / 10).min(plateaus.len() - 1)];
            let mut level = at / 10 * 10;
            if level == 0 && at != 0 {
                level = 10;
            }
            let max = if level < 50 { level * 3 / 2 } else { level * 2 };
            if max > 0 {
                return (max, level);
            }
        }
        tolerance *= 2;
    }
    // The quietest volume that a fair number of frames have.
    let mut bins: BTreeMap<u32, u32> = BTreeMap::new();
    v.iter().filter(|&&x| x != u32::MAX).for_each(|&x| *bins.entry(x / 10 * 10).or_default() += 1);
    let least = (v.len() / 1000).max(5) as u32;
    match bins.iter().find(|b| *b.1 >= least) {
        Some((&bin, _)) => (bin + 200, bin + 20),
        None => (500, 100),
    }
}

/// Silence candidates: every frame of a quiet run that looks like the pause between two spots.
pub fn silence_candidates(p: &Params, scan: &Scan, max_volume: u32, max_silence: u32, list: &mut Candidates) {
    let n = scan.volume.len();
    let v = &scan.volume;
    for (i, x) in v.iter().enumerate() {
        if x.is_some_and(|x| x < 6) {
            add(list, scan, i as u32, SILENCE);
        }
    }
    let around = (2.5 * scan.fps).round() as usize;
    let mean = |r: std::ops::Range<usize>| {
        let known: Vec<u64> = v[r].iter().filter_map(|x| x.map(u64::from)).collect();
        if known.is_empty() { 0 } else { known.iter().sum::<u64>() / known.len() as u64 }
    };
    let mut i = 0;
    while i < n {
        if !v[i].is_some_and(|x| x < max_silence) {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && v[i].is_some_and(|x| x < max_silence) {
            i += 1;
        }
        let len = i - start;
        if len <= p.min_silence as usize || len as f64 >= 5.0 * scan.fps {
            continue;
        }
        let quiet = v[start..i].iter().filter(|x| x.is_some_and(|x| x < 9)).count();
        let flat = |s: &Stats| s.similarity < 90 || s.uniform < p.non_uniformity;
        let eventful = quiet * 10 > len * 7
            || scan.stats[start..i].iter().any(flat)
            || scan.stats.get(i).is_some_and(|s| s.similarity < 90);
        if !eventful {
            continue;
        }
        let a = mean(start.saturating_sub(around)..start);
        let b = mean(i..(i + around).min(n));
        let max = max_volume as u64;
        let long = len > p.min_silence as usize;
        let accept = (a * 10 > max * 9 && b * 10 > max * 9 && long)
            || (a > 2 * max && b > 2 * max)
            || a > 4 * max
            || b > 4 * max
            || quiet > p.min_silence as usize;
        if accept {
            (start..i).for_each(|f| add(list, scan, f as u32, SILENCE));
        }
    }
}

/// Consecutive candidates sharing `cause`, as (first, last).
fn runs(list: &Candidates, cause: u16) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for (&f, _) in list.iter().filter(|(_, c)| c.causes & cause != 0) {
        match out.last_mut() {
            Some(r) if r.1 + 1 == f => r.1 = f,
            _ => out.push((f, f)),
        }
    }
    out
}

/// Whether the places of `cause` make sense as break boundaries.
pub fn cause_holds(p: &Params, scan: &Scan, list: &Candidates, cause: u16, ratio: f64, unreliable_logo: bool) -> bool {
    let runs = runs(list, cause);
    let time = |f: u32| scan.times[f as usize];
    let duration = scan.times.last().copied().unwrap_or(0.0);

    // Test A: breaks of a plausible length.
    let (mut inside, mut length, mut negative) = (false, 0.0, 0);
    let mut previous: Option<f64> = None;
    for &(a, b) in &runs {
        let t = time((a + b) / 2);
        if let Some(prev) = previous {
            let gap = t - prev;
            if gap > 120.0 {
                if inside && (4.7..=20.0).contains(&length) && t < duration * 6.0 / 7.0 && prev > duration / 7.0 {
                    negative += 1;
                }
                (inside, length) = (false, 0.0);
            } else {
                length += gap;
                if inside && length > 600.0 {
                    if t < duration * 6.0 / 7.0 {
                        negative += 1;
                    }
                } else {
                    inside = true;
                }
            }
        }
        previous = Some(t);
    }
    if unreliable_logo && negative > 1 {
        return false;
    }

    // Test B: distances of a standard advert length.
    let (mut count, mut strict) = (0u32, 0u32);
    for &(a, b) in runs.iter().skip(1) {
        let Some((&before, _)) = list.range(..a).next_back() else { continue };
        let gap = time((a + b) / 2) - time(before);
        if gap > 1.0 && gap < 120.0 {
            count += 1;
            let tolerance = (b - a + 1) as f64 / scan.fps + 0.8;
            strict += is_standard(p, gap, tolerance, false, scan.fps) as u32;
        }
    }
    !(strict < 2 || (strict as f64 / count.max(1) as f64) < 1.0 / ratio)
}

fn remove_cause(list: &mut Candidates, cause: u16) {
    list.retain(|_, c| {
        c.causes &= !cause;
        c.causes != 0
    });
}

/// Volumes, filtering, the aspect and channel cuts, validation and the closing candidate.
pub fn prepare(p: &Params, scan: &Scan, mut list: Candidates, ar: &mut [ArSegment], max_volume: u32) -> Candidates {
    let n = scan.stats.len() as u32;
    if n == 0 {
        return list;
    }
    let mut bins: BTreeMap<u32, u32> = BTreeMap::new();
    // Frames that were not measured have the largest value.
    let measured = || scan.stats.iter().filter(|s| s.uniform != u32::MAX);
    measured().for_each(|s| *bins.entry(s.uniform / 100).or_default() += 1);
    let least = (measured().count() as u32 / 1000).max(5);
    let non_uniformity = bins.iter().find(|b| *b.1 >= least).map_or(p.non_uniformity, |b| p.non_uniformity.max(b.0 * 100 + 100));

    for (&f, c) in list.iter_mut() {
        let from = f.saturating_sub(p.volume_slip);
        let to = f.saturating_add(p.volume_slip + 1).min(n);
        let quietest = scan.volume[from as usize..to as usize].iter().flatten().min().copied();
        c.volume = c.volume.into_iter().chain(quietest).min();
    }
    // Each aspect change moves to the quietest frame near it.
    for i in 0..ar.len().saturating_sub(1) {
        let end = ar[i].end;
        let from = end.saturating_sub(40).max(ar[i].start + 1);
        let to = (end + 40).min(ar[i + 1].end.saturating_sub(1)).min(n);
        let quietest = (from..to).filter_map(|f| scan.volume[f as usize].map(|v| (v, f.abs_diff(end), f))).min();
        if let Some((_, _, f)) = quietest {
            ar[i].end = f;
            ar[i + 1].start = f;
        }
    }
    list.retain(|_, c| {
        !(c.volume.is_some_and(|v| v > max_volume)
            || (c.causes & RESOLUTION == 0 && c.causes & BLACK != 0 && c.brightness > p.max_avg_brightness)
            || (c.causes & RESOLUTION == 0 && c.causes & UNIFORM != 0 && c.uniform > non_uniformity))
    });
    if p.cut_on_ar_change && scan.logo.is_some() {
        for pair in ar.windows(2) {
            if pair[0].ratio.is_some() && pair[1].ratio.is_some() && pair[0].end < n {
                add(&mut list, scan, pair[0].end, AR);
            }
        }
    }
    if p.cut_on_ac_change {
        for &(f, _) in scan.channels.iter().skip(1) {
            if f < n {
                add(&mut list, scan, f, RESOLUTION);
            }
        }
    }
    let unreliable = match &scan.logo {
        Some(l) => {
            let c = l.coverage(n);
            !(0.40..=0.92).contains(&c)
        }
        None => true,
    };
    // Black is only diagnostic and never dropped.
    for (cause, ratio) in [(UNIFORM, if unreliable { 1.2 } else { 3.0 }), (SILENCE, 3.0)] {
        if !cause_holds(p, scan, &list, cause, ratio, unreliable) {
            remove_cause(&mut list, cause);
        }
    }
    add(&mut list, scan, n - 1, BLACK);
    list
}

/// Candidates where the logo appears or goes, at the strongest scene change near it. Not part of
/// the specification: for channels that cut hard, without black or silence.
pub fn logo_candidates(p: &Params, scan: &Scan, logo: &Intervals, list: &mut Candidates) {
    let n = scan.stats.len() as u32;
    let window = (p.logo_cut_window * scan.fps).round() as u32;
    let edges = logo.raw.iter().flat_map(|r| [r.start, r.end]);
    for edge in edges {
        if edge <= window || edge + window >= n {
            continue;
        }
        let range = edge - window..edge + window;
        // A black or silent cut there already is the better boundary.
        if list.range(range.clone()).any(|(_, c)| c.causes & (BLACK | SILENCE) != 0) {
            continue;
        }
        let best = range.min_by_key(|&f| (scan.stats[f as usize].similarity, f.abs_diff(edge)));
        if let Some(f) = best.filter(|&f| scan.stats[f as usize].similarity < 90) {
            add(list, scan, f, LOGO);
        }
    }
}

/// Candidates closer than `group_gap` as one cut: (first, last frame, causes).
pub fn group(p: &Params, scan: &Scan, list: &Candidates) -> Vec<(u32, u32, u16)> {
    const HARD: u16 = BLACK | UNIFORM | RESOLUTION;
    let mut out = Vec::new();
    let mut it = list.iter().peekable();
    while let Some((&first, c)) = it.next() {
        let (mut start, mut end, mut causes) = (first, first, c.causes);
        let (mut hard, mut silent) = (0u32, 0u32);
        let mut hard_span = (c.causes & HARD != 0).then_some((first, first));
        while let Some(&(&f, next)) = it.peek() {
            if scan.times[f as usize] - scan.times[end as usize] >= p.group_gap {
                break;
            }
            it.next();
            if causes == AR {
                (start, end) = (f, f);
            } else if !(next.causes == AR && causes & BLACK != 0) {
                end = f;
            }
            causes |= next.causes;
            if next.causes & HARD != 0 {
                hard += 1;
                hard_span = Some((hard_span.map_or(f, |s| s.0), f));
            }
            silent += (next.causes & SILENCE != 0) as u32;
        }
        match hard_span {
            Some(span) if hard > 0 && silent * 2 > hard * 3 => (start, end) = span,
            _ if hard == 0 && silent > 5 => {
                let shrink = (silent / 2 - 1).min((end - start) / 2);
                start += shrink;
                end -= shrink;
            }
            _ => {}
        }
        out.push((start, end, causes));
    }
    out
}

/// The blocks between the cuts; the boundary is the middle of the black or silent run. The last
/// cut must be at the last frame.
pub fn blocks(p: &Params, scan: &Scan, cuts: &[(u32, u32, u16)]) -> Vec<Block> {
    let n = scan.stats.len() as u32;
    let mut out: Vec<Block> = Vec::new();
    let (mut start, mut head) = (0u32, 0u32);
    for (i, &(a, b, causes)) in cuts.iter().enumerate() {
        let len = b - a + 1;
        let half = len / 2;
        let end = if i + 1 == cuts.len() { n } else { a + half };
        if end > start {
            out.push(Block { start, end, head, tail: half, cause: causes, ..Block::default() });
            start = end;
        }
        head = len - half;
    }
    // A first piece of a second or less belongs to what follows.
    if out.len() > 1 && scan.times[out[0].end as usize] - scan.times[0] <= 1.0 {
        out[1].start = out[0].start;
        out.remove(0);
    }
    let mut i = 1;
    while i < out.len() {
        if out[i - 1].tail + out[i].head < p.min_black_frames_for_break && out[i - 1].cause == BLACK {
            join(&mut out, i - 1, i);
        } else {
            i += 1;
        }
    }
    out
}

/// Blocks `from..=to` become one, with the later cut.
fn join(blocks: &mut Vec<Block>, from: usize, to: usize) {
    let last = blocks[to];
    let b = &mut blocks[from];
    (b.end, b.tail, b.cause) = (last.end, last.tail, last.cause);
    blocks.drain(from + 1..=to);
}

/// Joins what the cuts should not have parted: a short piece between two aspect cuts, and blocks
/// with the logo on both sides of their cut.
pub fn refine(p: &Params, scan: &Scan, blocks: &mut Vec<Block>, ar: &[ArSegment]) {
    let time = |f: u32| scan.times[f.min(scan.times.len() as u32 - 1) as usize];
    let ratio = |b: &Block| super::score::ratio_of(ar, b.start, b.end);
    let mut i = 1;
    while i + 1 < blocks.len() {
        let middle = blocks[i];
        if blocks[i - 1].cause == AR
            && middle.cause == AR
            && time(middle.end) - time(middle.start) < 3.0
            && ratio(&blocks[i - 1]) == ratio(&blocks[i + 1])
        {
            join(blocks, i - 1, i + 1);
        } else {
            i += 1;
        }
    }
    let Some(logo) = scan.logo.as_ref().filter(|_| p.connect_blocks_with_logo) else { return };
    for i in (1..blocks.len()).rev() {
        if logo.present(blocks[i - 1].end - 1) && logo.present(blocks[i].start) {
            join(blocks, i - 1, i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::general::testing::scan;

    #[test]
    fn a_black_run_is_cut_in_its_middle() {
        let p = Params::default();
        let mut s = scan(1000);
        s.black(400..411);
        let mut list = scanned(&p, &s);
        add(&mut list, &s, 999, BLACK);
        let cuts = group(&p, &s, &list);
        assert_eq!(cuts, [(400, 410, BLACK | UNIFORM & cuts[0].2), (999, 999, BLACK)]);
        let b = blocks(&p, &s, &cuts);
        assert_eq!((b[0].start, b[0].end, b[0].tail), (0, 405, 5));
        assert_eq!((b[1].start, b[1].end, b[1].head), (405, 1000, 6));
    }

    #[test]
    fn candidates_within_a_second_are_one_cut() {
        let p = Params::default();
        let s = scan(1000);
        let mut list = Candidates::new();
        for f in [100, 126, 152, 200] {
            add(&mut list, &s, f, BLACK);
        }
        let cuts = group(&p, &s, &list);
        assert_eq!(cuts.iter().map(|c| (c.0, c.1)).collect::<Vec<_>>(), [(100, 100), (126, 126), (152, 152), (200, 200)]);
        let mut list = Candidates::new();
        for f in [100, 124, 148] {
            add(&mut list, &s, f, BLACK);
        }
        assert_eq!(group(&p, &s, &list), [(100, 148, BLACK)]);
        // A silent run alone is narrowed to its middle.
        let mut list = Candidates::new();
        (300..321).for_each(|f| add(&mut list, &s, f, SILENCE));
        assert_eq!(group(&p, &s, &list), [(309, 311, SILENCE)]);
        // Mostly silent: the span of the hard causes.
        let mut list = Candidates::new();
        (300..321).for_each(|f| add(&mut list, &s, f, SILENCE));
        (310..313).for_each(|f| add(&mut list, &s, f, BLACK));
        assert_eq!(group(&p, &s, &list)[0].0, 310);
    }

    #[test]
    fn loud_and_bright_candidates_are_dropped() {
        let p = Params::default();
        let mut s = scan(5000);
        s.black(1000..1010);
        s.black(2000..2010);
        s.volume[960..1060].fill(Some(100));
        s.volume[1960..2060].fill(Some(3000));
        let out = prepare(&p, &s, scanned(&p, &s), &mut [], 500);
        assert!(out.contains_key(&1005) && !out.contains_key(&2005) && out.contains_key(&4999));
    }

    #[test]
    fn silences_need_sound_around_them() {
        let p = Params::default();
        let mut s = scan(1000);
        s.volume[500..520].fill(Some(3));
        s.volume[700..705].fill(Some(50));
        let mut list = Candidates::new();
        silence_candidates(&p, &s, 500, 100, &mut list);
        assert_eq!(runs(&list, SILENCE), [(500, 519)]);
    }

    #[test]
    fn a_cause_that_never_gives_standard_lengths_is_dropped() {
        let p = Params::default();
        let s = scan(10_000);
        let mut good = Candidates::new();
        let mut bad = Candidates::new();
        for k in 0..8 {
            add(&mut good, &s, 100 + k * 750, SILENCE);
            add(&mut bad, &s, 100 + k * 1077, SILENCE);
        }
        assert!(cause_holds(&p, &s, &good, SILENCE, 3.0, true));
        assert!(!cause_holds(&p, &s, &bad, SILENCE, 3.0, true));
    }

    #[test]
    fn automatic_volume_threshold_from_plateaus() {
        let p = Params { max_volume: 0, ..Params::default() };
        let mut v = vec![Some(2000u32); 2000];
        for k in 0..8 {
            v[100 + k * 200..115 + k * 200].fill(Some(40));
        }
        assert_eq!(volume_thresholds(&p, &v), (60, 40));
    }

    #[test]
    fn logo_on_both_sides_joins_blocks() {
        let p = Params::default();
        let mut s = scan(10_000);
        s.logo = Some(Intervals { raw: vec![0..6000], trimmed: vec![125..5875] });
        let block = |start, end| Block { start, end, cause: BLACK, ..Block::default() };
        let mut b = vec![block(0, 2000), block(2000, 4000), block(4000, 6000), block(6000, 10_000)];
        refine(&p, &s, &mut b, &[]);
        assert_eq!(b.iter().map(|b| (b.start, b.end)).collect::<Vec<_>>(), [(0, 6000), (6000, 10_000)]);
    }

    #[test]
    fn a_logo_edge_without_black_gets_a_cut_at_the_scene_change() {
        let p = Params::default();
        let mut s = scan(3000);
        s.stats[1030].similarity = 20;
        let logo = Intervals { raw: vec![1000..2000], trimmed: vec![1125..1875] };
        let mut list = Candidates::new();
        logo_candidates(&p, &s, &logo, &mut list);
        assert_eq!(list.keys().copied().collect::<Vec<_>>(), [1030]);
    }
}
