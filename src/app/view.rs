//! The arithmetic of the timeline: frames to pixels and back, zooming, ruler steps and hit
//! testing. No drawing here.

use crate::edit::Part;

/// Widest a frame is drawn, in points.
pub const MAX_PPF: f64 = 44.0;

/// The visible window: the frame (fractional) at the left edge and the points per frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View {
    pub first: f64,
    pub ppf: f64,
}

impl View {
    /// All `len` frames in `width`.
    pub fn fit(width: f64, len: u32) -> View {
        View { first: 0.0, ppf: width.max(1.0) / len.max(1) as f64 }
    }

    /// Distance of `frame` (its left edge) from the left edge of the window.
    pub fn x(&self, frame: f64) -> f64 {
        (frame - self.first) * self.ppf
    }

    /// The frame position under `x`.
    pub fn frame(&self, x: f64) -> f64 {
        self.first + x / self.ppf
    }

    /// How many frames `width` shows.
    pub fn visible(&self, width: f64) -> f64 {
        width / self.ppf
    }

    /// Keeps the zoom between "everything" and `MAX_PPF`, and the window inside the video.
    pub fn clamped(mut self, width: f64, len: u32) -> View {
        let min = View::fit(width, len).ppf;
        self.ppf = if self.ppf.is_finite() { self.ppf.clamp(min, MAX_PPF.max(min)) } else { min };
        let most = (len as f64 - self.visible(width)).max(0.0);
        self.first = if self.first.is_finite() { self.first.clamp(0.0, most) } else { 0.0 };
        self
    }

    /// Zooms by `factor`, the frame under `x` staying there.
    pub fn zoomed(self, factor: f64, x: f64, width: f64, len: u32) -> View {
        let anchor = self.frame(x);
        let ppf = View { ppf: self.ppf * factor, ..self }.clamped(width, len).ppf;
        View { first: anchor - x / ppf, ppf }.clamped(width, len)
    }

    /// `frame` in the middle of the window.
    #[cfg(any(debug_assertions, test))]
    pub fn centered(self, frame: f64, width: f64, len: u32) -> View {
        View { first: frame - self.visible(width) / 2.0, ..self }.clamped(width, len)
    }

    pub fn shows(&self, frame: u32, width: f64) -> bool {
        let x = self.x(frame as f64 + 0.5);
        (0.0..=width).contains(&x)
    }
}

/// The distance of the ruler's labelled ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Frames(u32),
    Seconds(u32),
}

/// The smallest step that leaves `spacing` points between two ticks.
pub fn tick_step(ppf: f64, fps: f64, spacing: f64) -> Step {
    for n in [1u32, 2, 5, 10] {
        // Whole seconds read better from about half a second on.
        if (n as f64) < fps / 2.0 && n as f64 * ppf >= spacing {
            return Step::Frames(n);
        }
    }
    for s in [1u32, 2, 5, 10, 15, 30, 60, 120, 300, 600, 900, 1800, 3600] {
        if s as f64 * fps * ppf >= spacing {
            return Step::Seconds(s);
        }
    }
    Step::Seconds(7200)
}

/// The edge of a part within `reach` points of `x`: the part and whether it is its start. Where
/// two parts touch, the side of the pointer decides.
pub fn edge_at(parts: &[Part], view: &View, x: f64, reach: f64) -> Option<(usize, bool)> {
    let mut best: Option<(f64, usize, bool)> = None;
    for (i, part) in parts.iter().enumerate() {
        for (frame, start) in [(part.start, true), (part.end, false)] {
            let at = view.x(frame as f64);
            let distance = (at - x).abs();
            // A start is grabbed from inside (right of it), an end from inside (left of it).
            let inside = if start { x >= at } else { x < at };
            let score = distance - if inside { 0.01 } else { 0.0 };
            if distance <= reach && best.is_none_or(|b| score < b.0) {
                best = Some((score, i, start));
            }
        }
    }
    best.map(|b| (b.1, b.2))
}

/// The value of the sorted `keys` nearest to `frame`; `len` (the end of the video) counts too.
pub fn nearest_key(keys: &[u32], frame: u32, len: u32) -> u32 {
    let i = keys.partition_point(|&k| k < frame);
    let after = keys.get(i).copied().unwrap_or(len);
    let before = i.checked_sub(1).and_then(|i| keys.get(i)).copied().unwrap_or(after);
    if frame.abs_diff(before) <= after.abs_diff(frame) { before } else { after }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Origin;

    #[test]
    fn pixels_and_frames() {
        let v = View { first: 100.0, ppf: 2.0 };
        assert_eq!(v.x(100.0), 0.0);
        assert_eq!(v.x(150.0), 100.0);
        assert_eq!(v.frame(100.0), 150.0);
        assert_eq!(v.visible(800.0), 400.0);
        assert!(v.shows(100, 800.0) && !v.shows(99, 800.0) && !v.shows(500, 800.0));
    }

    #[test]
    fn zoom_keeps_the_frame_under_the_pointer_and_clamps() {
        let v = View::fit(1000.0, 100_000).zoomed(10.0, 500.0, 1000.0, 100_000);
        assert!((v.frame(500.0) - 50_000.0).abs() < 1e-6);
        assert_eq!(v.zoomed(1e-9, 0.0, 1000.0, 100_000), View::fit(1000.0, 100_000));
        assert_eq!(v.zoomed(1e9, 0.0, 1000.0, 100_000).ppf, MAX_PPF);
        assert_eq!(v.centered(0.0, 1000.0, 100_000).first, 0.0);
        assert_eq!(v.centered(100_000.0, 1000.0, 100_000).first, 90_000.0);
        // Fewer frames than would fill the window at the closest zoom.
        let short = View { first: 5.0, ppf: 100.0 }.clamped(1000.0, 10);
        assert_eq!((short.first, short.ppf), (0.0, 100.0));
    }

    #[test]
    fn ticks() {
        assert_eq!(tick_step(44.0, 25.0, 90.0), Step::Frames(5));
        assert_eq!(tick_step(9.0, 25.0, 90.0), Step::Frames(10));
        assert_eq!(tick_step(4.0, 25.0, 90.0), Step::Seconds(1));
        assert_eq!(tick_step(0.1, 25.0, 90.0), Step::Seconds(60));
        assert_eq!(tick_step(1e-9, 25.0, 90.0), Step::Seconds(7200));
    }

    #[test]
    fn edges_under_the_pointer() {
        let part = |start, end| Part { start, end, on: true, origin: Origin::Manual };
        let parts = [part(10, 20), part(20, 30)];
        let v = View { first: 0.0, ppf: 10.0 };
        assert_eq!(edge_at(&parts, &v, 101.0, 5.0), Some((0, true)));
        assert_eq!(edge_at(&parts, &v, 198.0, 5.0), Some((0, false)));
        assert_eq!(edge_at(&parts, &v, 202.0, 5.0), Some((1, true)));
        assert_eq!(edge_at(&parts, &v, 150.0, 5.0), None);
    }

    #[test]
    fn nearest_i_frame() {
        let keys = [0, 25, 50];
        assert_eq!(nearest_key(&keys, 12, 70), 0);
        assert_eq!(nearest_key(&keys, 13, 70), 25);
        assert_eq!(nearest_key(&keys, 25, 70), 25);
        assert_eq!(nearest_key(&keys, 62, 70), 70);
        assert_eq!(nearest_key(&keys, 55, 70), 50);
    }
}
