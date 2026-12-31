//! Channel graphics: the overlays of the four corners (a channel logo, a rating badge, an HD
//! sign), how well a picture shows each, which of them tell programme from adverts, and the
//! intervals they are there.
//!
//! This departs from the specification's edge counters, which need the same edge in 48 of 50
//! samples in a row and so miss half transparent graphics. An overlay is learnt from samples of
//! the whole recording as the gradients that keep one sign (see `detect/overlay.rs`), and a
//! picture is judged by the correlation of its gradients with them.

use super::Params;
use super::measure::Area;
use crate::detect::frames::Gray;
use crate::detect::overlay::gradients;
use std::ops::Range;

/// The size the graphics are looked at.
pub const WIDTH: u32 = 1920;
pub const HEIGHT: u32 = 1080;
/// Margin of the picture that is not searched.
const MARGIN: u32 = 16;
/// Side of the cells that group gradient points into graphics, in gradient points (16 pixels).
const CELL: usize = 8;
/// Fewest gradients of a graphic, and its shortest side in pixels.
const MIN_POINTS: usize = 100;
const MIN_SIDE: u32 = 24;
/// Below this mean square gradient under the template the region is flat: nothing can be said.
const FLAT: f64 = 0.5;

pub const CORNERS: [&str; 4] = ["top left", "top right", "bottom left", "bottom right"];

/// The outer thirds of the picture, in the order of `CORNERS`.
pub fn corners() -> [Area; 4] {
    let area = |left: bool, top: bool| {
        let (x0, x1) = if left { (MARGIN, WIDTH / 3) } else { (WIDTH * 2 / 3, WIDTH - MARGIN) };
        let (y0, y1) = if top { (MARGIN, HEIGHT / 3) } else { (HEIGHT * 2 / 3, HEIGHT - MARGIN) };
        Area { left: x0, top: y0, right: x1, bottom: y1 }
    };
    [area(true, true), area(false, true), area(true, false), area(false, false)]
}

/// Columns and rows of `overlay::gradients` of a picture of this size.
fn grid(width: usize, height: usize) -> (usize, usize) {
    (width.div_ceil(2).saturating_sub(2), height.div_ceil(2).saturating_sub(2))
}

/// One learnt graphic.
#[derive(Clone, Debug, PartialEq)]
pub struct Overlay {
    /// Index into `CORNERS`.
    pub corner: usize,
    /// The box to crop for `score`, in 1920x1080 pixels.
    pub area: Area,
    /// Gradients of a picture of `area`, 0 where the graphic has no edge.
    pub(super) weights: Vec<i8>,
}

/// What a picture shows where the graphic belongs: the correlation (`None` on a flat
/// background, which would show a graphic unless it is as bright) and the mean grey level.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub score: Option<f32>,
    pub mean: u8,
}

impl Reading {
    /// Present, absent, or `None` when the picture cannot tell.
    pub fn seen(&self, p: &Params) -> Option<bool> {
        let Some(score) = self.score.map(f64::from) else {
            return (self.mean <= p.overlay_bright).then_some(false);
        };
        if score >= p.overlay_present {
            Some(true)
        } else if score < p.overlay_absent && self.mean <= p.overlay_bright {
            Some(false)
        } else {
            None
        }
    }
}

impl Overlay {
    /// Correlation of these gradients (by index into `weights`) with the template's.
    fn correlate(&self, gradient: impl Fn(usize) -> i64, mean: u8) -> Reading {
        let (mut dot, mut seen, mut own, mut n) = (0i64, 0i64, 0i64, 0i64);
        for (i, &t) in self.weights.iter().enumerate() {
            if t != 0 {
                let (g, t) = (gradient(i), t as i64);
                dot += g * t;
                seen += g * g;
                own += t * t;
                n += 1;
            }
        }
        let flat = n == 0 || (seen as f64) < FLAT * n as f64;
        Reading { score: (!flat).then(|| (dot as f64 / ((seen * own) as f64).sqrt().max(1.0)) as f32), mean }
    }

    /// What the stored sample shows in this overlay's box.
    pub fn read(&self, thumb: &Thumb) -> Reading {
        let corner = corners()[self.corner];
        let (cw, ch) = grid((corner.right - corner.left) as usize, (corner.bottom - corner.top) as usize);
        let (bw, bh) = grid((self.area.right - self.area.left) as usize, (self.area.bottom - self.area.top) as usize);
        let (ox, oy) = (((self.area.left - corner.left) / 2) as usize, ((self.area.top - corner.top) / 2) as usize);
        let packed = &thumb.gradients[self.corner];
        let gradient = |i: usize| {
            let (plane, i) = (i / (bw * bh), i % (bw * bh));
            let (x, y) = (i % bw + ox, i / bw + oy);
            if x >= cw || y >= ch {
                return 0;
            }
            let k = plane * cw * ch + y * cw + x;
            let nibble = packed.get(k / 2).map_or(8, |&b| (b >> (4 * (k % 2))) & 15);
            (nibble as i64 - 8) * STEP as i64
        };
        // Mean grey level of the blocks the box touches.
        let columns = ((corner.right - corner.left) as usize).div_ceil(BLOCK);
        let blocks = &thumb.means[self.corner];
        let (mut sum, mut n) = (0u32, 0u32);
        for by in (self.area.top - corner.top) as usize / BLOCK..=(self.area.bottom - corner.top - 1) as usize / BLOCK {
            for bx in (self.area.left - corner.left) as usize / BLOCK..=(self.area.right - corner.left - 1) as usize / BLOCK {
                if let Some(&v) = blocks.get(by * columns + bx) {
                    sum += v as u32;
                    n += 1;
                }
            }
        }
        self.correlate(gradient, (sum / n.max(1)) as u8)
    }
}

/// Step of the stored gradients, and side of the blocks whose mean is stored.
const STEP: i32 = 4;
const BLOCK: usize = 16;

/// The corners of one sample picture, small enough to keep thousands of: the gradients in 4 bits
/// each and coarse mean grey levels. The overlays are read from them once they are learnt.
#[derive(Clone, Debug, Default)]
pub struct Thumb {
    gradients: [Vec<u8>; 4],
    means: [Vec<u8>; 4],
}

impl Thumb {
    pub fn new(crops: &[Gray]) -> Thumb {
        let mut out = Thumb::default();
        for (c, crop) in crops.iter().enumerate().take(4) {
            let g = gradients(crop);
            let nibble = |v: i8| ((v as i32 + STEP / 2).div_euclid(STEP).clamp(-7, 7) + 8) as u8;
            out.gradients[c] = g.chunks(2).map(|p| nibble(p[0]) | nibble(p.get(1).copied().unwrap_or(0)) << 4).collect();
            let columns = crop.width.div_ceil(BLOCK);
            let mut sums = vec![(0u32, 0u32); columns * crop.height.div_ceil(BLOCK)];
            for (i, &v) in crop.data.iter().enumerate() {
                let s = &mut sums[i / crop.width / BLOCK * columns + i % crop.width / BLOCK];
                (s.0, s.1) = (s.0 + v as u32, s.1 + 1);
            }
            out.means[c] = sums.iter().map(|s| (s.0 / s.1.max(1)) as u8).collect();
        }
        out
    }
}

/// How often one gradient was clearly positive or negative, and the sums of those values.
#[derive(Clone, Copy, Default)]
struct Tally {
    up: u32,
    down: u32,
    up_sum: u32,
    down_sum: u32,
}

/// Learns the graphics from samples spread over the whole recording.
pub struct Learner {
    tallies: [Vec<Tally>; 4],
    samples: u32,
}

impl Default for Learner {
    fn default() -> Learner {
        Learner::new()
    }
}

impl Learner {
    pub fn new() -> Learner {
        let tallies = corners().map(|a| {
            let (w, h) = grid((a.right - a.left) as usize, (a.bottom - a.top) as usize);
            vec![Tally::default(); 2 * w * h]
        });
        Learner { tallies, samples: 0 }
    }

    /// One sample: the pictures of the four corners.
    pub fn push(&mut self, p: &Params, crops: &[Gray]) {
        if crops.len() != 4 {
            return;
        }
        for (tallies, crop) in self.tallies.iter_mut().zip(crops) {
            for (t, g) in tallies.iter_mut().zip(gradients(crop)) {
                if g >= p.overlay_edge {
                    t.up += 1;
                    t.up_sum += g as u32;
                } else if g <= -p.overlay_edge {
                    t.down += 1;
                    t.down_sum += g.unsigned_abs() as u32;
                }
            }
        }
        self.samples += 1;
    }

    /// The largest graphic of every corner that has one.
    pub fn finish(&self, p: &Params) -> Vec<Overlay> {
        if self.samples < p.min_logo_samples {
            return Vec::new();
        }
        let least = (p.overlay_share * self.samples as f64).ceil() as i64;
        (0..4)
            .filter_map(|c| {
                let weights: Vec<i8> = self.tallies[c]
                    .iter()
                    .map(|t| {
                        let lean = t.up as i64 - t.down as i64;
                        if lean >= least {
                            (t.up_sum / t.up) as i8
                        } else if -lean >= least {
                            -((t.down_sum / t.down) as i8)
                        } else {
                            0
                        }
                    })
                    .collect();
                graphic(p, c, &weights)
            })
            .collect()
    }
}

/// The group of neighbouring points with the most gradients that is shaped like a graphic.
fn graphic(p: &Params, corner: usize, weights: &[i8]) -> Option<Overlay> {
    let area = corners()[corner];
    let (w, h) = grid((area.right - area.left) as usize, (area.bottom - area.top) as usize);
    let (cw, ch) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let mut cells = vec![0usize; cw * ch];
    for (i, &v) in weights.iter().enumerate() {
        if v != 0 {
            let i = i % (w * h);
            cells[(i / w) / CELL * cw + (i % w) / CELL] += 1;
        }
    }
    let mut best: Option<(usize, Area)> = None;
    let mut done = vec![false; cw * ch];
    for start in 0..cw * ch {
        // A cell with a stray point or two does not join graphics.
        if done[start] || cells[start] < 4 {
            continue;
        }
        done[start] = true;
        let mut stack = vec![start];
        let (mut count, mut x0, mut x1, mut y0, mut y1) = (0, cw, 0, ch, 0);
        while let Some(i) = stack.pop() {
            let (x, y) = (i % cw, i / cw);
            count += cells[i];
            (x0, x1, y0, y1) = (x0.min(x), x1.max(x + 1), y0.min(y), y1.max(y + 1));
            for ny in y.saturating_sub(1)..(y + 2).min(ch) {
                for nx in x.saturating_sub(1)..(x + 2).min(cw) {
                    let j = ny * cw + nx;
                    if !done[j] && cells[j] >= 4 {
                        done[j] = true;
                        stack.push(j);
                    }
                }
            }
        }
        // The tight box of the points, in gradient points.
        let (mut gx0, mut gx1, mut gy0, mut gy1) = (w, 0, h, 0);
        for y in y0 * CELL..(y1 * CELL).min(h) {
            for x in x0 * CELL..(x1 * CELL).min(w) {
                if weights[y * w + x] != 0 || weights[w * h + y * w + x] != 0 {
                    (gx0, gx1, gy0, gy1) = (gx0.min(x), gx1.max(x + 1), gy0.min(y), gy1.max(y + 1));
                }
            }
        }
        if gx0 >= gx1 {
            continue;
        }
        let (width, height) = (2 * (gx1 - gx0) as u32, 2 * (gy1 - gy0) as u32);
        let share = (width * height) as f64 / (WIDTH * HEIGHT) as f64;
        if count < MIN_POINTS || width < MIN_SIDE || height < MIN_SIDE || share > p.logo_max_percentage_of_screen {
            continue;
        }
        // Gradient point (x, y) is at pixel (2x + 2, 2y + 2); 8 pixels around, on even offsets.
        let pixel = |v: usize| 2 * v as u32 + 2;
        let found = Area {
            left: area.left + pixel(gx0).saturating_sub(8),
            top: area.top + pixel(gy0).saturating_sub(8),
            right: (area.left + pixel(gx1) + 8).min(area.right),
            bottom: (area.top + pixel(gy1) + 8).min(area.bottom),
        };
        if best.is_none_or(|b| count > b.0) {
            best = Some((count, found));
        }
    }
    let (_, found) = best?;
    let (bw, bh) = grid((found.right - found.left) as usize, (found.bottom - found.top) as usize);
    let (ox, oy) = (((found.left - area.left) / 2) as usize, ((found.top - area.top) / 2) as usize);
    let mut cut = Vec::with_capacity(2 * bw * bh);
    for plane in 0..2 {
        for y in 0..bh {
            for x in 0..bw {
                let (cx, cy) = (x + ox, y + oy);
                cut.push(if cx < w && cy < h { weights[plane * w * h + cy * w + cx] } else { 0 });
            }
        }
    }
    Some(Overlay { corner, area: found, weights: cut })
}

/// The samples of one graphic with the unknown ones decided: a graphic cannot be seen on a
/// background like itself, which says nothing about its absence.
pub fn bridge(p: &Params, seen: &[Option<bool>]) -> Vec<bool> {
    let samples = |seconds: f64| (seconds / p.logo_interval).round() as usize;
    let mut out: Vec<bool> = seen.iter().map(|s| *s == Some(true)).collect();
    let mut i = 0;
    while i < seen.len() {
        if seen[i].is_some() {
            i += 1;
            continue;
        }
        let start = i;
        while i < seen.len() && seen[i].is_none() {
            i += 1;
        }
        let before = start > 0 && seen[start - 1] == Some(true);
        let after = seen.get(i) == Some(&Some(true));
        let len = i - start;
        if (before && after && len <= samples(p.unknown_bridge)) || ((before || after) && len <= samples(p.one_sided_bridge)) {
            out[start..i].fill(true);
        }
    }
    // A break is never a few seconds long.
    let short = samples(p.logo_off_seconds);
    for gap in runs(&out, false) {
        if gap.len() < short && gap.start > 0 && gap.end < out.len() {
            out[gap].fill(true);
        }
    }
    out
}

/// The maximal stretches of `value`.
fn runs(samples: &[bool], value: bool) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, &s) in samples.iter().enumerate() {
        if s == value {
            match out.last_mut() {
                Some(r) if r.end == i => r.end = i + 1,
                _ => out.push(i..i + 1),
            }
        }
    }
    out
}

/// The graphics that are used and whether "the logo" is there at every sample.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// Indices into the tracks.
    pub used: Vec<usize>,
    pub present: Vec<bool>,
}

fn share(samples: &[bool]) -> f64 {
    samples.iter().filter(|&&s| s).count() as f64 / samples.len().max(1) as f64
}

/// Which graphics tell programme from adverts. `tracks` are bridged samples of the same length;
/// `boundary` says whether something else (black, silence) marks a cut near a sample.
///
/// Graphics that are there a plausible share of the time are used together when they mostly come
/// and go together: programme has all of them, adverts and promos lack one. Otherwise only the
/// one whose absences look most like breaks is used.
pub fn choose(p: &Params, tracks: &[Vec<bool>], boundary: &dyn Fn(usize) -> bool) -> Option<Choice> {
    let coverage: Vec<f64> = tracks.iter().map(|t| share(t)).collect();
    let usable: Vec<usize> =
        (0..tracks.len()).filter(|&i| coverage[i] >= p.logo_fraction - 0.05 && coverage[i] <= p.logo_percentile).collect();
    let alone = |i: usize| Choice { used: vec![i], present: tracks[i].clone() };
    match usable[..] {
        [] => None,
        [i] => Some(alone(i)),
        _ => {
            let joint: Vec<bool> = (0..tracks[usable[0]].len()).map(|k| usable.iter().all(|&i| tracks[i].get(k) == Some(&true))).collect();
            let least = usable.iter().map(|&i| coverage[i]).fold(1.0, f64::min);
            if share(&joint) >= p.joint_share * least && share(&joint) >= p.logo_fraction - 0.05 {
                return Some(Choice { used: usable, present: joint });
            }
            let best = usable.iter().copied().map(|i| (plausibility(p, &tracks[i], boundary), i)).max_by(|a, b| a.0.total_cmp(&b.0))?;
            Some(alone(best.1))
        }
    }
}

/// How much the absences of a graphic look like breaks: the share of the absent time in
/// stretches of 1 to 15 minutes that have a cut at their ends, lower the more stretches there are.
fn plausibility(p: &Params, track: &[bool], boundary: &dyn Fn(usize) -> bool) -> f64 {
    let gaps = runs(track, false);
    let seconds = |r: &Range<usize>| r.len() as f64 * p.logo_interval;
    let total: f64 = gaps.iter().map(seconds).sum();
    let good: f64 = gaps
        .iter()
        .filter(|r| (60.0..=900.0).contains(&seconds(r)))
        .map(|r| {
            let ends = (r.start == 0 || boundary(r.start)) as u32 + (r.end == track.len() || boundary(r.end)) as u32;
            seconds(r) * (1.0 + ends as f64) / 3.0
        })
        .sum();
    let count = gaps.iter().filter(|r| seconds(r) >= 10.0).count() as f64;
    good / total.max(1.0) / (1.0 + count / 10.0)
}

/// The stretches the logo is there, from samples `(frame, seen)`, in frames.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Intervals {
    /// As sampled.
    pub raw: Vec<Range<u32>>,
    /// With `shrink_logo` taken off both ends; what validation and scoring use.
    pub trimmed: Vec<Range<u32>>,
}

/// `len` is the number of frames, `step` the frames between two samples.
pub fn intervals(p: &Params, samples: &[(u32, bool)], len: u32, step: u32, fps: f64) -> Intervals {
    let on = ((p.logo_on_seconds / p.logo_interval).round() as usize).max(1);
    let trim = (p.shrink_logo * fps).round() as u32;
    let mut out = Intervals::default();
    let mut run: Vec<u32> = Vec::new();
    let mut close = |run: &mut Vec<u32>, end: u32| {
        if run.len() >= on {
            let r = run[0]..end.min(len);
            if r.end.saturating_sub(r.start) > 2 * trim {
                out.trimmed.push(r.start + trim..r.end - trim);
            }
            out.raw.push(r);
        }
        run.clear();
    };
    for &(frame, seen) in samples {
        if seen {
            run.push(frame);
        } else {
            // Up to the last positive sample.
            let end = run.last().map_or(0, |&l| l + 1);
            close(&mut run, end);
        }
    }
    let end = run.last().map_or(0, |&l| l + step);
    close(&mut run, end);
    out
}

impl Intervals {
    /// Share of the frames inside the trimmed intervals.
    pub fn coverage(&self, len: u32) -> f64 {
        self.trimmed.iter().map(|r| (r.end - r.start) as u64).sum::<u64>() as f64 / len.max(1) as f64
    }

    /// Whether the logo can be used at all.
    pub fn usable(&self, p: &Params, len: u32) -> bool {
        let c = self.coverage(len);
        c >= p.logo_fraction - 0.05 && c <= p.logo_percentile
    }

    pub fn present(&self, frame: u32) -> bool {
        let i = self.trimmed.partition_point(|r| r.end <= frame);
        self.trimmed.get(i).is_some_and(|r| r.start <= frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A corner picture: a sloped background that changes with `n`, and a half transparent
    /// striped logo.
    fn corner(area: Area, n: u32, logo: bool) -> Gray {
        let mut data = Vec::new();
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let mut v = 30 + ((n * 7) % 100 + (x * (n % 5) + y * (n % 3)) / 16 % 50) as u8;
                if logo && (1600..1700).contains(&x) && (60..140).contains(&y) && ((x / 12) + (y / 12)) % 2 == 0 {
                    v += 45;
                }
                data.push(v);
            }
        }
        Gray { width: (area.right - area.left) as usize, height: (area.bottom - area.top) as usize, data }
    }

    fn thumb(n: u32, logo: bool) -> Thumb {
        Thumb::new(&corners().map(|a| corner(a, n, logo)))
    }

    #[test]
    fn a_logo_shown_two_thirds_of_the_time_is_learnt() {
        let p = Params::default();
        let mut learner = Learner::new();
        for n in 0..90 {
            let crops: Vec<Gray> = corners().iter().map(|&a| corner(a, n, n % 3 != 0)).collect();
            learner.push(&p, &crops);
        }
        let found = learner.finish(&p);
        assert_eq!(found.len(), 1);
        let o = &found[0];
        assert_eq!(o.corner, 1);
        assert!(o.area.left >= 1570 && o.area.right <= 1730 && o.area.top >= 30 && o.area.bottom <= 170, "{:?}", o.area);
        let with = o.read(&thumb(1, true));
        let without = o.read(&thumb(1, false));
        assert_eq!((with.seen(&p), without.seen(&p)), (Some(true), Some(false)), "{with:?} {without:?}");
        assert_eq!(Reading { score: None, mean: 250 }.seen(&p), None);
    }

    /// Samples at one per second from stretches `(seconds, present)`.
    fn track(parts: &[(usize, bool)]) -> Vec<bool> {
        parts.iter().flat_map(|&(n, v)| std::iter::repeat_n(v, n)).collect()
    }

    #[test]
    fn only_a_logo() {
        let logo = track(&[(1200, true), (300, false), (1200, true)]);
        let c = choose(&Params::default(), std::slice::from_ref(&logo), &|_| true).expect("a choice");
        assert_eq!((c.used, c.present), (vec![0], logo));
    }

    #[test]
    fn logo_and_badge_of_the_programme_are_both_needed() {
        // Programme, promo (logo only), adverts (badge only), programme.
        let logo = track(&[(800, true), (200, true), (500, false), (800, true)]);
        let badge = track(&[(800, true), (200, false), (500, true), (800, true)]);
        let c = choose(&Params::default(), &[logo, badge], &|_| true).expect("a choice");
        assert_eq!(c.used, [0, 1]);
        assert_eq!(c.present, track(&[(800, true), (700, false), (800, true)]));
    }

    #[test]
    fn a_badge_after_each_break_is_ignored() {
        let logo = track(&[(30, true), (1200, true), (300, false), (30, true), (1200, true)]);
        let badge = track(&[(30, true), (1200, false), (300, false), (30, true), (1200, false)]);
        let c = choose(&Params::default(), &[badge, logo], &|_| true).expect("a choice");
        assert_eq!(c.used, [1]);
    }

    #[test]
    fn a_badge_at_the_start_of_long_stretches_does_not_join_the_logo() {
        // Covers 40 %, mostly apart from the logo: the logo's absences are the breaks.
        let logo = track(&[(1200, true), (300, false), (1200, true), (300, false), (600, true)]);
        let badge = track(&[(200, true), (700, false), (500, true), (700, false), (700, true), (800, false)]);
        let c = choose(&Params::default(), &[badge, logo], &|_| true).expect("a choice");
        assert_eq!(c.used, [1]);
    }

    #[test]
    fn a_permanent_sign_is_ignored() {
        let logo = track(&[(1200, true), (300, false), (1200, true)]);
        let sign = track(&[(2700, true)]);
        let c = choose(&Params::default(), &[sign.clone(), logo], &|_| true).expect("a choice");
        assert_eq!(c.used, [1]);
        assert_eq!(choose(&Params::default(), &[sign], &|_| true), None);
    }

    #[test]
    fn short_unknown_stretches_are_not_absence() {
        let p = Params::default();
        let (y, n, u) = (Some(true), Some(false), None);
        let seen = |parts: &[(usize, Option<bool>)]| -> Vec<Option<bool>> {
            parts.iter().flat_map(|&(k, v)| std::iter::repeat_n(v, k)).collect()
        };
        // Between two positives, beside one, a long one and a blip.
        assert_eq!(bridge(&p, &seen(&[(20, y), (40, u), (20, y)])), track(&[(80, true)]));
        assert_eq!(bridge(&p, &seen(&[(20, y), (8, u), (30, n)])), track(&[(28, true), (30, false)]));
        assert_eq!(bridge(&p, &seen(&[(20, y), (30, u), (30, n)])), track(&[(20, true), (60, false)]));
        assert_eq!(bridge(&p, &seen(&[(20, y), (3, n), (20, y)])), track(&[(43, true)]));
    }

    #[test]
    fn intervals_need_ten_samples_and_are_trimmed() {
        let p = Params { logo_on_seconds: 10.0, ..Params::default() };
        let mut s: Vec<(u32, bool)> = (0..100).map(|i| (i * 25, (10..19).contains(&i) || (30..80).contains(&i))).collect();
        let v = intervals(&p, &s, 2500, 25, 25.0);
        assert_eq!(v.raw, vec![750..1976]);
        assert_eq!(v.trimmed, vec![875..1851]);
        assert!(v.present(875) && !v.present(874) && !v.present(1851));
        assert!((v.coverage(2500) - 0.39).abs() < 0.001 && v.usable(&p, 2500));
        // Open at the end of the file.
        s.iter_mut().skip(90).for_each(|x| x.1 = true);
        assert_eq!(intervals(&p, &s, 2500, 25, 25.0).raw[1], 2250..2500);
    }
}
