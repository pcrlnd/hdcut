//! Scoring the blocks (1.0 at the start; lower is programme, higher is advert), the heuristics
//! and the list of commercial breaks.

use super::cuts::{AR, BLACK, RESOLUTION, SILENCE, UNIFORM};
use super::measure::{ArSegment, dominant_ratio};
use super::{Params, Scan};
use std::ops::Range;

/// The highest score of the capped rules.
const CAP: f64 = 99.99;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block {
    /// Frames, end excluded.
    pub start: u32,
    pub end: u32,
    /// Frames of the dark run at its two ends.
    pub head: u32,
    pub tail: u32,
    /// The causes of the cut that closes it.
    pub cause: u16,
    pub score: f64,
    /// 2 strict length, 1 non strict, 0 neither.
    pub strict: u8,
    pub combined: u32,
    /// Share of its frames with the logo.
    pub logo: f64,
    pub ratio: Option<f32>,
    pub channels: Option<u32>,
}

impl Default for Block {
    fn default() -> Block {
        Block { start: 0, end: 0, head: 0, tail: 0, cause: 0, score: 1.0, strict: 0, combined: 0, logo: 0.0, ratio: None, channels: None }
    }
}

const STRICT: [f64; 11] = [10.0, 15.0, 20.0, 25.0, 30.0, 45.0, 60.0, 90.0, 120.0, 150.0, 180.0];
const LOOSE: [f64; 6] = [5.0, 35.0, 40.0, 50.0, 70.0, 75.0];

/// Whether `length` seconds is a usual length of an advert.
pub fn is_standard(p: &Params, length: f64, tolerance: f64, strict: bool, fps: f64) -> bool {
    let tolerance = (tolerance.clamp(0.5, 1.0) * fps) as i64;
    let length = ((length + 0.11) * fps) as i64;
    let loose = if strict { &[][..] } else { &LOOSE[..] };
    STRICT
        .iter()
        .chain(loose)
        .filter(|&&s| s < p.min_show_segment_length - 3.0)
        .any(|&s| (length - (s * fps) as i64).abs() <= tolerance)
}

fn overlap(a: &Range<u32>, b: &Range<u32>) -> u32 {
    a.end.min(b.end).saturating_sub(a.start.max(b.start))
}

/// The ratio of the segment that shares the most frames with `start..end`.
pub fn ratio_of(ar: &[ArSegment], start: u32, end: u32) -> Option<f32> {
    ar.iter().max_by_key(|s| overlap(&(s.start..s.end), &(start..end))).and_then(|s| s.ratio)
}

/// Fills in logo share, aspect ratio and channel count.
pub fn describe(scan: &Scan, blocks: &mut [Block], ar: &[ArSegment]) {
    let len = scan.stats.len() as u32;
    for b in blocks {
        let r = b.start..b.end;
        if let Some(logo) = &scan.logo {
            b.logo = logo.trimmed.iter().map(|i| overlap(i, &r) as f64).sum::<f64>() / (b.end - b.start).max(1) as f64;
        }
        b.ratio = ratio_of(ar, b.start, b.end);
        b.channels = (0..scan.channels.len())
            .max_by_key(|&i| overlap(&(scan.channels[i].0..scan.channels.get(i + 1).map_or(len, |c| c.0)), &r))
            .map(|i| scan.channels[i].1);
    }
}

fn multiply(b: &mut Block, factor: f64) {
    b.score = (b.score * factor).min(CAP);
}

/// The length of a block in seconds.
fn length(scan: &Scan, b: &Block) -> f64 {
    let end = scan.times.get(b.end as usize).copied().unwrap_or_else(|| scan.times.last().copied().unwrap_or(0.0) + 1.0 / scan.fps);
    end - scan.times[b.start as usize]
}

fn pure_dark(cause: u16) -> bool {
    cause == BLACK || cause == UNIFORM
}

fn single_length(p: &Params, scan: &Scan, blocks: &mut [Block], i: usize) {
    let fps = scan.fps;
    let head = |k: usize| blocks.get(k).map_or(0, |b| b.head) as f64;
    let (h0, h1) = (head(i), head(i + 1));
    let mut l = length(scan, &blocks[i]);
    if i > 0 && pure_dark(blocks[i - 1].cause) {
        l -= h0 / fps / 4.0;
    }
    if pure_dark(blocks[i].cause) {
        l -= h1 / fps / 4.0;
    }
    l -= (h0 + h1) / fps / 4.0;
    let tolerance = (h0 + h1 + 4.0) / fps;
    if is_standard(p, l, tolerance, true, fps) {
        blocks[i].strict = 2;
        blocks[i].score *= p.length_strict_modifier;
    } else if is_standard(p, l, tolerance, false, fps) {
        blocks[i].strict = 1;
        multiply(&mut blocks[i], p.length_nonstrict_modifier);
    }
}

fn combined_lengths(p: &Params, scan: &Scan, blocks: &mut [Block], i: usize) {
    if blocks[i].combined >= 25 {
        return;
    }
    let fps = scan.fps;
    let head = |b: &[Block], k: usize| b.get(k).map_or(0, |b| b.head) as f64;
    let dark = |b: &[Block], k: usize| b.get(k).map_or(0, |b| b.head + b.tail) as f64;
    let apply = |blocks: &mut [Block], from: usize, to: usize, j: usize, total: f64, tolerance: f64| {
        let factor = if is_standard(p, total, tolerance, true, fps) {
            p.combined_length_strict_modifier
        } else if is_standard(p, total, tolerance, false, fps) {
            p.combined_length_nonstrict_modifier
        } else {
            return;
        };
        for b in &mut blocks[from..=to] {
            multiply(b, 1.0 + factor / (2.0 * (j + 1) as f64));
            b.combined += 1;
        }
    };
    for j in 1.. {
        if i + j >= blocks.len() || blocks[i + j].combined > 25 {
            break;
        }
        let total: f64 = blocks[i..=i + j].iter().map(|b| length(scan, b)).sum();
        let tolerance = (dark(blocks, i) + dark(blocks, i + j + 1) + 2.0) / fps;
        if total > p.max_commercial_size + tolerance {
            break;
        }
        let tested = total - (head(blocks, i) + head(blocks, i + j + 1)) / fps;
        apply(blocks, i, i + j, j, tested, tolerance);
    }
    for j in 1..i {
        let total: f64 = blocks[i - j..=i].iter().map(|b| length(scan, b)).sum();
        if total >= p.max_commercial_size {
            break;
        }
        let tolerance = (dark(blocks, i + 1) + dark(blocks, i - j) + 2.0) / fps;
        let tested = total - (head(blocks, i + 1) + head(blocks, i - j)) / fps;
        apply(blocks, i - j, i, j, tested, tolerance);
    }
}

/// Scores all blocks, then runs the heuristics.
pub fn score(p: &Params, scan: &Scan, blocks: &mut [Block], ar: &[ArSegment]) {
    let n = scan.stats.len() as u32;
    let coverage = scan.logo.as_ref().map_or(0.0, |l| l.coverage(n));
    let ratio = dominant_ratio(ar, p.ar_delta);
    let channels = crate::detect::sound::dominant(&scan.channels, n);
    for i in 0..blocks.len() {
        single_length(p, scan, blocks, i);
        combined_lengths(p, scan, blocks, i);
        let len = length(scan, &blocks[i]);
        let b = &mut blocks[i];
        if scan.logo.is_some() {
            if b.logo > 0.25 {
                multiply(b, p.logo_present_modifier);
            } else if b.logo < 0.25 && coverage > 0.40 {
                multiply(b, p.no_logo_modifier);
            }
        }
        if len > 2.0 * p.min_show_segment_length {
            b.score *= p.excessive_length_modifier * p.excessive_length_modifier;
        } else if len > p.min_show_segment_length {
            b.score *= p.excessive_length_modifier;
        }
        if let (Some(a), Some(d)) = (b.ratio, ratio)
            && (a - d).abs() >= p.ar_delta
        {
            b.score *= p.ar_wrong_modifier;
        }
        if b.channels.is_some() && b.channels != channels {
            b.score *= p.ac_wrong_modifier;
        }
    }
    heuristics(p, scan, blocks, coverage);
}

fn enabled(p: &Params, n: u32) -> bool {
    p.disable_heuristics & (1 << (n - 1)) == 0
}

fn long_show(p: &Params, scan: &Scan, b: Option<&Block>) -> bool {
    b.is_some_and(|b| length(scan, b) > p.min_show_segment_length && b.score < 1.0)
}

/// Tiny pieces between an advert of a standard length and the programme.
fn bridge(p: &Params, scan: &Scan, blocks: &mut [Block]) {
    const HARD: u16 = BLACK | UNIFORM | SILENCE | RESOLUTION;
    const PLAIN: u16 = BLACK | UNIFORM | RESOLUTION;
    for i in 0..blocks.len() {
        if length(scan, &blocks[i]) >= 4.8 || blocks[i].score <= p.global_threshold {
            continue;
        }
        let previous = i.checked_sub(1).map(|k| blocks[k]);
        let next = blocks.get(i + 1).copied();
        let strict = |b: Option<Block>| b.is_some_and(|b| b.strict == 2);
        let (show_before, show_after) = (long_show(p, scan, previous.as_ref()), long_show(p, scan, next.as_ref()));
        let before = previous.map_or(0, |b| b.cause);
        let own = blocks[i].cause;
        if (strict(previous) && before & HARD != 0 && show_after)
            || (strict(next) && own & HARD != 0 && show_before)
            || (before & PLAIN != 0 && own & AR != 0 && show_after)
            || (before & AR != 0 && own & PLAIN != 0 && show_before)
        {
            blocks[i].score = 0.5;
        }
    }
}

/// Short unscored islands inside a break.
fn islands(p: &Params, scan: &Scan, blocks: &mut [Block]) {
    let first = p.added_recording;
    let last = scan.times.last().copied().unwrap_or(0.0) - p.added_recording;
    // (neighbour score, (longest total, least mean) twice, always below this total)
    for (neighbour, limits, always) in [(1.4, [(60.0, 0.9), (40.0, 0.3)], 20.0), (1.1, [(30.0, 0.9), (20.0, 0.3)], 10.0)] {
        for i in 0..blocks.len() {
            if blocks[i].score <= neighbour {
                continue;
            }
            let (mut total, mut weighted, mut j) = (0.0, 0.0, i + 1);
            while j < blocks.len() && blocks[j].score > 0.0 && blocks[j].score <= p.global_threshold {
                let l = length(scan, &blocks[j]);
                if total + l >= 120.0 {
                    break;
                }
                total += l;
                weighted += l * blocks[j].score;
                j += 1;
            }
            if j == i + 1 || j >= blocks.len() || blocks[j].score <= neighbour {
                continue;
            }
            let mean = weighted / total.max(1e-9);
            let short = limits.iter().any(|&(t, w)| total < t && mean > w);
            let inside = scan.times[blocks[i].start as usize] > first && scan.times[blocks[j].end as usize - 1] < last;
            if short && (total < always || inside) {
                blocks[i + 1..j].iter_mut().for_each(|b| b.score = CAP);
            }
        }
    }
}

/// A block that ends in more than 5 s of darkness belongs to the programme.
fn dark_tail(p: &Params, scan: &Scan, blocks: &mut [Block]) {
    for i in 0..blocks.len() {
        let b = blocks[i];
        if b.cause & (BLACK | UNIFORM) == 0
            || b.score <= p.global_threshold
            || length(scan, &b) >= p.min_show_segment_length
            || (i > 0 && blocks[i - 1].score >= 1.0)
        {
            continue;
        }
        let dark = (b.start..b.end).rev().take_while(|&f| scan.stats[f as usize].brightness < 16).count();
        if dark > 10 && dark as f64 > 5.0 * scan.fps {
            blocks[i].score = 0.5;
        }
    }
}

/// Short pieces with long black gaps next to the programme.
fn black_gaps(scan: &Scan, blocks: &mut [Block]) {
    // Judged by the scores before this pass, so that it does not feed itself.
    let show: Vec<bool> = blocks.iter().map(|b| b.score < 1.0).collect();
    for i in 0..blocks.len() {
        if !show[i] {
            continue;
        }
        if blocks[i].head > 7 && i > 0 && blocks[i - 1].cause == BLACK {
            for k in (i.saturating_sub(5)..i).rev() {
                let b = blocks[k];
                if !(b.head > 7 && length(scan, &b) < 7.0 && b.cause == BLACK) {
                    break;
                }
                blocks[k].score *= 0.1;
            }
        }
        if blocks[i].tail > 7 && blocks[i].cause == BLACK {
            for k in i + 1..blocks.len() {
                let b = blocks[k];
                if !(b.tail > 7 && length(scan, &b) < 7.0 && blocks[k - 1].cause == BLACK) {
                    break;
                }
                blocks[k].score *= 0.1;
            }
        }
    }
}

fn heuristics(p: &Params, scan: &Scan, blocks: &mut [Block], coverage: f64) {
    if enabled(p, 2) {
        bridge(p, scan, blocks);
    }
    if enabled(p, 1) {
        islands(p, scan, blocks);
    }
    if enabled(p, 8) {
        dark_tail(p, scan, blocks);
    }
    if enabled(p, 4) && scan.logo.is_some() && coverage > 0.40 {
        black_gaps(scan, blocks);
    }
}

/// Takes blocks off the less certain end of `r` until it is at most `max` seconds long.
fn shorten(scan: &Scan, blocks: &[Block], r: Range<u32>, max: f64) -> Range<u32> {
    let inside: Vec<&Block> = blocks.iter().filter(|b| b.start >= r.start && b.end <= r.end).collect();
    let (mut a, mut b) = (0, inside.len());
    let seconds = |a: usize, b: usize| inside[a..b].iter().map(|x| length(scan, x)).sum::<f64>();
    while b - a > 1 && seconds(a, b) > max {
        if inside[a].score < inside[b - 1].score {
            a += 1;
        } else {
            b -= 1;
        }
    }
    match inside.get(a..b) {
        Some([first, .., last]) => first.start..last.end,
        Some([only]) => only.start..only.end,
        _ => r,
    }
}

/// The commercial breaks of the scored blocks, in frames, and whether one had to be shortened.
/// With the logo in use a too long break is shortened at its less certain end; without it the
/// specification's rule drops it, except at the ends of the file.
pub fn breaks(p: &Params, scan: &Scan, blocks: &[Block]) -> (Vec<Range<u32>>, bool) {
    let n = scan.stats.len() as u32;
    if n == 0 {
        return (Vec::new(), false);
    }
    let mut out: Vec<Range<u32>> = Vec::new();
    for b in blocks.iter().filter(|b| b.score > p.global_threshold) {
        match out.last_mut() {
            Some(l) if l.end == b.start => l.end = b.end,
            _ => out.push(b.start..b.end),
        }
    }
    let time = |f: u32| scan.times.get(f as usize).copied().unwrap_or_else(|| scan.times[n as usize - 1] + 1.0 / scan.fps);
    let (start, end) = (time(0), time(n));
    if let Some(l) = out.last_mut()
        && end - time(l.end) < p.min_show_segment_length / 2.0
    {
        l.end = n;
    }
    if let (Some(first), [a, b, ..]) = (out.first_mut(), blocks)
        && first.start == b.start
        && time(a.end) - start < 20.0
    {
        first.start = a.start;
    }
    let max = if scan.logo.is_some() { p.max_logo_break } else { p.max_commercialbreak };
    let mut shortened = false;
    if scan.logo.is_some() {
        for r in &mut out {
            if time(r.end) - time(r.start) > max {
                *r = shorten(scan, blocks, r.clone(), max);
                shortened = true;
            }
        }
    }
    let mut i = out.len();
    while i > 0 {
        i -= 1;
        let r = out[i].clone();
        let len = time(r.end) - time(r.start);
        let edge = i == 0 || i + 1 == out.len();
        if (time(r.start) - start > 1.0 || len < 10.2)
            && (len < p.min_commercialbreak || (len > max && !edge))
            && end - time(r.start) > 39.0
            && time(r.end) - start > 39.0
        {
            shortened |= len > max;
            out.remove(i);
        }
    }
    (out, shortened)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::general::logo::Intervals;
    use crate::detect::general::testing::scan;

    /// Blocks of these lengths in frames, cut by black.
    fn blocks(lengths: &[u32]) -> Vec<Block> {
        let mut start = 0;
        lengths
            .iter()
            .map(|&l| {
                let b = Block { start, end: start + l, cause: BLACK, ..Block::default() };
                start += l;
                b
            })
            .collect()
    }

    fn scores(b: &[Block]) -> Vec<f64> {
        b.iter().map(|b| (b.score * 1000.0).round() / 1000.0).collect()
    }

    #[test]
    fn standard_lengths() {
        let p = Params::default();
        let std = |l, strict| is_standard(&p, l, 0.0, strict, 25.0);
        assert!(std(30.0, true) && std(29.5, true) && std(30.35, true) && !std(30.5, true));
        assert!(std(35.0, false) && !std(35.0, true));
        // Entries from min_show_segment_length - 3 on do not count.
        assert!(!std(120.0, false) && std(90.0, true));
        // The tolerance is at most a second.
        assert!(!is_standard(&p, 31.2, 5.0, true, 25.0) && is_standard(&p, 30.8, 5.0, true, 25.0));
    }

    #[test]
    fn single_lengths() {
        let p = Params::default();
        let s = scan(100_000);
        let mut b = blocks(&[750, 875, 1100]);
        for i in 0..3 {
            single_length(&p, &s, &mut b, i);
        }
        assert_eq!(scores(&b), [3.0, 1.5, 1.0]);
        assert_eq!((b[0].strict, b[1].strict, b[2].strict), (2, 1, 0));
    }

    #[test]
    fn combined_lengths_reward_every_block_of_the_group() {
        let p = Params::default();
        let s = scan(100_000);
        // 12 s + 18 s = 30 s.
        let mut b = blocks(&[300, 450]);
        combined_lengths(&p, &s, &mut b, 0);
        assert_eq!(scores(&b), [1.5, 1.5]);
        assert_eq!(b[1].combined, 1);
    }

    #[test]
    fn logo_length_ratio_and_channels() {
        let p = Params { ac_wrong_modifier: 2.0, ..Params::default() };
        let mut s = scan(100_000);
        s.logo = Some(Intervals { raw: vec![0..60_000], trimmed: vec![0..60_000] });
        s.channels = vec![(0, 2), (90_000, 6)];
        let mut b = blocks(&[4000, 8000, 48_000, 30_000, 2000, 8000]);
        let ar = [ArSegment { start: 0, end: 90_000, ratio: Some(1.78) }, ArSegment { start: 90_000, end: 92_000, ratio: Some(1.33) }];
        describe(&s, &mut b, &ar);
        score(&p, &s, &mut b, &ar);
        // 160 s with logo: x0.01 logo, x0.01 length.
        assert_eq!(b[0].score, 0.0001);
        // 320 s with logo: x0.01, x0.0001.
        assert!(b[1].score < 2e-6);
        // Without logo: x2; 80 s.
        assert!(b[4].score >= 2.0);
        assert_eq!((b[4].ratio, b[4].channels), (Some(1.33), Some(6)));
        // Without logo, wrong ratio, wrong channels.
        assert!(b[4].score >= 8.0, "{}", b[4].score);
    }

    #[test]
    fn a_tiny_piece_next_to_the_programme_is_bridged() {
        let p = Params::default();
        let s = scan(100_000);
        let mut b = blocks(&[750, 100, 5000]);
        b[0].strict = 2;
        b[1].score = 2.0;
        b[2].score = 0.01;
        bridge(&p, &s, &mut b);
        assert_eq!(b[1].score, 0.5);
    }

    #[test]
    fn a_short_island_inside_a_break_joins_it() {
        let p = Params::default();
        let s = scan(100_000);
        let mut b = blocks(&[750, 350, 750]);
        (b[0].score, b[1].score, b[2].score) = (3.0, 1.0, 3.0);
        islands(&p, &s, &mut b);
        assert_eq!(b[1].score, CAP);
        // A programme block scored low stays.
        b[1].score = 0.01;
        islands(&p, &s, &mut b);
        assert_eq!(b[1].score, 0.01);
    }

    #[test]
    fn a_long_dark_tail_is_programme() {
        let p = Params::default();
        let mut s = scan(10_000);
        s.black(600..750);
        s.stats[600..750].iter_mut().for_each(|x| x.brightness = 3);
        let mut b = blocks(&[750, 750]);
        b[0].score = 2.0;
        dark_tail(&p, &s, &mut b);
        assert_eq!(b[0].score, 0.5);
    }

    #[test]
    fn black_gaps_next_to_the_programme_lower_short_pieces() {
        let s = scan(10_000);
        let mut b = blocks(&[100, 100, 5000, 100, 100]);
        for x in &mut b {
            (x.head, x.tail) = (10, 10);
        }
        b[2].score = 0.01;
        black_gaps(&s, &mut b);
        assert_eq!(scores(&b), [0.1, 0.1, 0.01, 0.1, 0.1]);
    }

    #[test]
    fn breaks_are_merged_and_implausible_ones_dropped() {
        let p = Params::default();
        let s = scan(100_000);
        // 30 s + 30 s advert, programme, a 10 s blip, programme, a 700 s block, programme, the end.
        let mut b = blocks(&[750, 750, 20_000, 250, 20_000, 17_500, 10_000, 750, 30_000]);
        for (i, x) in b.iter_mut().enumerate() {
            x.score = if [0, 1, 3, 5, 7].contains(&i) { 2.0 } else { 0.1 };
        }
        // The 700 s break in the middle is too long, the 10 s one too short.
        assert_eq!(breaks(&p, &s, &b), (vec![0..1500, 69_250..70_000], true));
    }

    #[test]
    fn short_start_and_end_are_taken_into_the_breaks() {
        let p = Params::default();
        let s = scan(30_000);
        let mut b = blocks(&[300, 2000, 25_000, 2000, 700]);
        (b[1].score, b[3].score) = (2.0, 2.0);
        (b[0].score, b[2].score, b[4].score) = (0.5, 0.01, 0.5);
        assert_eq!(breaks(&p, &s, &b), (vec![0..2300, 27_300..30_000], false));
    }

    /// Blocks between these times in seconds, with these scores.
    fn timed(list: &[(f64, f64, f64)]) -> Vec<Block> {
        let frame = |t: f64| (t * 25.0).round() as u32;
        list.iter().map(|&(a, b, score)| Block { start: frame(a), end: frame(b), score, ..Block::default() }).collect()
    }

    /// The middle break of a real recording, 612 s of blocks without the logo, between the two
    /// other breaks.
    fn middle_break() -> Vec<Block> {
        timed(&[
            (0.0, 317.64, 3.0),
            (317.64, 1582.8, 0.0001),
            (1582.8, 1609.92, 8.8),
            (1609.92, 1756.68, 7.5),
            (1756.68, 1836.52, 99.99),
            (1836.52, 2042.48, 2.0),
            (2042.48, 2194.8, 2.0),
            (2194.8, 3000.0, 0.0001),
            (3000.0, 3353.6, 3.0),
        ])
    }

    #[test]
    fn a_long_break_without_the_logo_stays_whole() {
        let p = Params::default();
        let mut s = scan(3353 * 25 + 15);
        let n = s.stats.len() as u32;
        let (first, middle, last) = (0..7941, 39_570..54_870, 75_000..n);
        s.logo = Some(Intervals::default());
        assert_eq!(breaks(&p, &s, &middle_break()), (vec![first.clone(), middle, last.clone()], false));
        // Without the logo the limit of the specification holds.
        s.logo = None;
        assert_eq!(breaks(&p, &s, &middle_break()), (vec![first.clone(), last.clone()], true));
        // With the logo, a longer one loses blocks at its less certain end and stays.
        s.logo = Some(Intervals::default());
        let p = Params { max_logo_break: 500.0, ..p };
        let (found, shortened) = breaks(&p, &s, &middle_break());
        assert!(shortened);
        assert_eq!(found, [first, 39_570..(2042.48 * 25.0) as u32, last]);
    }
}
