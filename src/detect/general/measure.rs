//! The measurements of one picture (brightness, flatness, histogram, borders) and the aspect
//! ratio segments of a file.

use super::Params;

/// A rectangle in 1920x1080 pixels, right and bottom excluded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// What one picture measures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    /// Mean grey level.
    pub brightness: u8,
    /// Small means flat.
    pub uniform: u32,
    /// Distinct grey levels above `max_brightness`.
    pub bright_levels: u16,
    /// Many pixels a little brighter than black.
    pub dim: bool,
    /// Percent of the histogram shared with the picture before.
    pub similarity: u8,
    /// Width over height of the picture inside the black borders, when it is believable.
    pub ratio: Option<f32>,
}

impl Stats {
    pub fn is_black(&self, p: &Params, width: u32, height: u32) -> bool {
        let limit = p.maxbright as u64 * (width as u64 * height as u64) / (720 * 480);
        self.brightness <= p.max_avg_brightness && self.bright_levels as u64 <= limit && !self.dim
    }

    pub fn is_uniform(&self, p: &Params) -> bool {
        p.non_uniformity > 0 && self.uniform < p.non_uniformity && (self.brightness <= p.max_avg_brightness || self.brightness < 250)
    }
}

/// Measures pictures one after the other (the similarity needs the one before).
pub struct Meter {
    previous: Option<[u32; 256]>,
    /// Size of the picture the pictures were scaled from.
    width: u32,
    height: u32,
}

impl Meter {
    pub fn new(width: u32, height: u32) -> Meter {
        Meter { previous: None, width, height }
    }

    /// `data` is a gray picture of `w` x `h`; `skip` (the channel graphics) is left out.
    pub fn measure(&mut self, p: &Params, data: &[u8], w: usize, h: usize, skip: &[Area]) -> Stats {
        let (sx, sy) = (1920.0 / w as f32, 1080.0 / h as f32);
        let mx = ((p.border as f32 / sx).round() as usize).min(w / 4);
        let my = ((p.border as f32 / sy).round() as usize).min(h / 4);
        let boxes: Vec<(usize, usize, usize, usize)> = skip
            .iter()
            .map(|a| {
                (
                    (a.left.saturating_sub(5) as f32 / sx) as usize,
                    (a.top.saturating_sub(5) as f32 / sy) as usize,
                    ((a.right + 5) as f32 / sx).ceil() as usize,
                    ((a.bottom + 5) as f32 / sy).ceil() as usize,
                )
            })
            .collect();
        let mut hist = [0u32; 256];
        for y in my..h - my {
            let row = &data[y * w..(y + 1) * w];
            if boxes.iter().any(|b| y >= b.1 && y < b.3) {
                for (x, &v) in row.iter().enumerate().take(w - mx).skip(mx) {
                    if !boxes.iter().any(|b| y >= b.1 && y < b.3 && x >= b.0 && x < b.2) {
                        hist[v as usize] += 1;
                    }
                }
            } else {
                row[mx..w - mx].iter().for_each(|&v| hist[v as usize] += 1);
            }
        }
        let count: u64 = hist.iter().map(|&c| c as u64).sum::<u64>().max(1);
        let brightness = (hist.iter().enumerate().map(|(v, &c)| v as u64 * c as u64).sum::<u64>() / count) as u8;
        let spread: u64 = hist
            .iter()
            .enumerate()
            .map(|(v, &c)| {
                let d = (v as i32 - brightness as i32).unsigned_abs();
                if d > p.noise_level as u32 { d as u64 * c as u64 } else { 0 }
            })
            .sum();
        let bright_levels = hist[p.max_brightness as usize + 1..].iter().filter(|&&c| c > 0).count() as u16;
        let dim_count: u64 = hist[p.test_brightness as usize + 1..=p.max_brightness as usize].iter().map(|&c| c as u64).sum();
        // Compared with the number of measured pixels, not with the whole picture.
        let dim = dim_count * 100 > count * 5 && dim_count * 100 < count * 35;
        let similarity = match &self.previous {
            Some(prev) => (hist.iter().zip(prev).map(|(&a, &b)| a.min(b) as u64).sum::<u64>() * 100 / count).min(100) as u8,
            None => 100,
        };
        self.previous = Some(hist);
        let ratio = borders(p, data, w, h, mx, my).ratio(self.width, self.height);
        Stats { brightness, uniform: (spread * 730 / count) as u32, bright_levels, dim, similarity, ratio }
    }
}

/// The picture inside the dark lines that run contiguously from each edge, in 1920x1080 pixels.
fn borders(p: &Params, data: &[u8], w: usize, h: usize, mx: usize, my: usize) -> Area {
    let dark_row = |y: usize| data[y * w + mx..y * w + w - mx].iter().filter(|&&v| v > p.test_brightness).count() < 5;
    let dark_col = |x: usize| (my..h - my).filter(|&y| data[y * w + x] > p.test_brightness).count() < 5;
    let top = (my..h / 2).take_while(|&y| dark_row(y)).count();
    let bottom = (h / 2..h - my).rev().take_while(|&y| dark_row(y)).count();
    let left = (mx..w / 2).take_while(|&x| dark_col(x)).count();
    let right = (w / 2..w - mx).rev().take_while(|&x| dark_col(x)).count();
    // Without a dark line the edge is the limit of the picture.
    let place = |margin: usize, run: usize, scale: f32| if run == 0 { 0 } else { ((margin + run) as f32 * scale) as u32 };
    let (sx, sy) = (1920.0 / w as f32, 1080.0 / h as f32);
    Area {
        left: place(mx, left, sx),
        top: place(my, top, sy),
        right: 1920 - place(mx, right, sx),
        bottom: 1080 - place(my, bottom, sy),
    }
}

impl Area {
    /// Width over height in the pixels of the source, rounded up to hundredths; `None` outside
    /// 0.5 to 3 or when the borders are not symmetric.
    fn ratio(&self, width: u32, height: u32) -> Option<f32> {
        let (top, bottom) = (self.top as i64, 1080 - self.bottom as i64);
        let (left, right) = (self.left as i64, 1920 - self.right as i64);
        if (bottom - top).abs() >= 13 + top / 15 || (right - left).abs() >= 13 + left / 15 || top >= 270 || left >= 480 {
            return None;
        }
        let w = (self.right as f32 - self.left as f32) * width as f32 / 1920.0;
        let h = (self.bottom as f32 - self.top as f32) * height as f32 / 1080.0;
        if h <= 0.0 {
            return None;
        }
        let r = (w / h * 100.0 - 0.001).ceil() / 100.0;
        (0.5..=3.0).contains(&r).then_some(r)
    }
}

/// A stretch of one aspect ratio, `None` where it is undefined.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArSegment {
    pub start: u32,
    pub end: u32,
    pub ratio: Option<f32>,
}

/// Follows the ratios: a new one has to last `ar_persist` seconds; 3 s of disagreement without
/// a new one make it undefined.
pub fn ar_segments(p: &Params, ratios: &[Option<f32>], fps: f64) -> Vec<ArSegment> {
    let persist = ((p.ar_persist * fps).round() as usize).max(1);
    let unsettled = (3.0 * fps).round() as usize;
    let near = |a: f32, b: f32| (a - b).abs() <= p.ar_delta;
    let mut out: Vec<ArSegment> = Vec::new();
    let (mut current, mut start): (Option<f32>, usize) = (None, 0);
    // (ratio, first frame, trusted frames) of the candidate.
    let mut trend: Option<(f32, usize, usize)> = None;
    let mut disagree: Option<usize> = None;
    let mut open = |current: &mut Option<f32>, start: &mut usize, at: usize, ratio: Option<f32>| {
        if at > *start {
            out.push(ArSegment { start: *start as u32, end: at as u32, ratio: *current });
            *start = at;
        }
        *current = ratio;
    };
    for (n, r) in ratios.iter().copied().enumerate() {
        match r {
            None => trend = None,
            Some(r) if current.is_some_and(|c| near(c, r)) => {
                trend = None;
                disagree = None;
            }
            Some(r) => {
                disagree.get_or_insert(n);
                trend = match trend {
                    Some((c, at, k)) if near(c, r) => Some((c, at, k + 1)),
                    _ => Some((r, n, 1)),
                };
                if let Some((c, at, k)) = trend
                    && k >= persist
                {
                    open(&mut current, &mut start, at, Some(c));
                    trend = None;
                    disagree = None;
                }
            }
        }
        if current.is_some() && disagree.is_some_and(|d| n - d > unsettled) {
            open(&mut current, &mut start, n - unsettled, None);
            disagree = None;
        }
    }
    if ratios.len() > start {
        out.push(ArSegment { start: start as u32, end: ratios.len() as u32, ratio: current });
    }
    out
}

/// The ratio that covers the most frames.
pub fn dominant_ratio(segments: &[ArSegment], delta: f32) -> Option<f32> {
    let mut totals: Vec<(f32, u64)> = Vec::new();
    for s in segments {
        let Some(r) = s.ratio else { continue };
        let len = (s.end - s.start) as u64;
        match totals.iter_mut().find(|t| (t.0 - r).abs() <= delta) {
            Some(t) => t.1 += len,
            None => totals.push((r, len)),
        }
    }
    totals.iter().max_by_key(|t| t.1).map(|t| t.0)
}

/// Rare ratios take the near frequent one, then segments are merged until nothing changes.
/// `logo` says whether the logo is there at a frame (`None` without the logo method).
pub fn clean_ar(p: &Params, mut segments: Vec<ArSegment>, logo: Option<&dyn Fn(u32) -> bool>) -> Vec<ArSegment> {
    let mut totals: Vec<(f32, u64)> = Vec::new();
    for s in &segments {
        let Some(r) = s.ratio else { continue };
        let len = (s.end - s.start) as u64;
        match totals.iter_mut().find(|t| t.0 == r) {
            Some(t) => t.1 += len,
            None => totals.push((r, len)),
        }
    }
    totals.sort_by_key(|t| std::cmp::Reverse(t.1));
    for s in &mut segments {
        if let Some(r) = s.ratio {
            s.ratio = totals.iter().find(|t| (t.0 - r).abs() <= p.ar_delta).map(|t| t.0);
        }
    }
    loop {
        let before = segments.len();
        let mut i = 0;
        while i + 1 < segments.len() {
            let (a, b) = (segments[i], segments[i + 1]);
            let same = match (a.ratio, b.ratio) {
                (Some(x), Some(y)) => (x - y).abs() <= p.ar_delta,
                (None, None) => true,
                _ => false,
            };
            let island = b.ratio.is_none()
                && segments.get(i + 2).is_some_and(|c| matches!((a.ratio, c.ratio), (Some(x), Some(y)) if (x - y).abs() <= p.ar_delta));
            let bright = matches!((a.ratio, b.ratio), (Some(x), Some(y)) if y > x)
                && logo.is_some_and(|l| l(b.start.saturating_sub(1)) && l(b.start));
            if same {
                segments[i].end = b.end;
                segments.remove(i + 1);
            } else if island {
                segments[i].end = segments[i + 2].end;
                segments.drain(i + 1..i + 3);
            } else if i == 0 && a.ratio.is_none() {
                segments[1].start = a.start;
                segments.remove(0);
            } else if bright {
                let ratio = if a.end - a.start >= b.end - b.start { a.ratio } else { b.ratio };
                segments[i] = ArSegment { start: a.start, end: b.end, ratio };
                segments.remove(i + 1);
            } else {
                i += 1;
            }
        }
        if segments.len() == before {
            return segments;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(value: impl Fn(usize, usize) -> u8) -> Vec<u8> {
        (0..240 * 135).map(|i| value(i % 240, i / 240)).collect()
    }

    #[test]
    fn black_uniform_and_busy_pictures() {
        let p = Params::default();
        let mut m = Meter::new(1920, 1080);
        let black = m.measure(&p, &picture(|x, _| 16 + (x % 3) as u8), 240, 135, &[]);
        assert!(black.is_black(&p, 1920, 1080) && black.is_uniform(&p));
        let grey = m.measure(&p, &picture(|_, _| 120), 240, 135, &[]);
        assert!(!grey.is_black(&p, 1920, 1080) && grey.is_uniform(&p));
        assert!(grey.similarity < 5);
        let busy = m.measure(&p, &picture(|x, y| (x * 7 + y * 13) as u8), 240, 135, &[]);
        assert!(!busy.is_black(&p, 1920, 1080) && !busy.is_uniform(&p));
        // A dark picture with a few bright things is not black.
        let text = m.measure(&p, &picture(|x, y| if y == 60 && x < 20 { 100 + x as u8 } else { 16 }), 240, 135, &[]);
        assert!(!text.is_black(&p, 1920, 1080));
    }

    #[test]
    fn the_logo_box_is_left_out() {
        let p = Params::default();
        let data = picture(|x, y| if x < 30 && y < 20 { 200 } else { 16 });
        let skip = [Area { left: 0, top: 0, right: 240, bottom: 160 }];
        assert!(Meter::new(1920, 1080).measure(&p, &data, 240, 135, &skip).is_black(&p, 1920, 1080));
    }

    #[test]
    fn letterbox_ratio() {
        let p = Params::default();
        let mut m = Meter::new(1920, 1080);
        let full = m.measure(&p, &picture(|_, _| 100), 240, 135, &[]);
        assert_eq!(full.ratio, Some(1.78));
        let boxed = m.measure(&p, &picture(|_, y| if !(17..118).contains(&y) { 16 } else { 100 }), 240, 135, &[]);
        assert!(boxed.ratio.is_some_and(|r| r > 2.3 && r < 2.45), "{:?}", boxed.ratio);
        let pillar = m.measure(&p, &picture(|x, _| if !(30..210).contains(&x) { 16 } else { 100 }), 240, 135, &[]);
        assert!(pillar.ratio.is_some_and(|r| (r - 1.34).abs() < 0.02), "{:?}", pillar.ratio);
        let black = m.measure(&p, &picture(|_, _| 16), 240, 135, &[]);
        assert_eq!(black.ratio, None);
    }

    #[test]
    fn a_new_ratio_has_to_last() {
        let p = Params::default();
        let mut r = vec![Some(1.78f32); 250];
        r.extend(vec![Some(1.33); 10]);
        r.extend(vec![Some(1.78); 100]);
        r.extend(vec![Some(1.33); 200]);
        let s = ar_segments(&p, &r, 25.0);
        // The first 0.8 s are an undefined segment that the cleaning merges away.
        let s = clean_ar(&p, s, None);
        assert_eq!(s.len(), 2, "{s:?}");
        assert_eq!((s[1].start, s[1].ratio), (360, Some(1.33)));
        assert_eq!(dominant_ratio(&s, p.ar_delta), Some(1.78));
    }
}
