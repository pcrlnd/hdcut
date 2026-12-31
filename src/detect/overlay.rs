//! Channel graphics (logos, rating badges): a region is described by the gradients of its edges,
//! and a picture scores how well its gradients agree with a template. Gradients ignore the
//! brightness under a half transparent graphic; clipping them keeps a hard edge of the picture
//! behind from outweighing the faint edges of the graphic.

#![allow(dead_code)]

use crate::detect::frames::Gray;

/// Gradients are clipped to this.
const CLIP: i16 = 40;
/// A template keeps the gradients stronger than this.
const KEEP: i8 = 4;
/// A template with fewer gradients than this is no graphic.
const MIN_POINTS: usize = 100;
/// Below this mean square gradient under the template the region is flat: nothing can be said.
const FLAT: f32 = 0.5;
const MAGIC: &[u8; 6] = b"HDTPL1";

/// The size of the gradient pictures of a crop: half the crop, less the border.
fn grid(width: usize, height: usize) -> (usize, usize) {
    (width.div_ceil(2).saturating_sub(2), height.div_ceil(2).saturating_sub(2))
}

/// The clipped central differences of every second pixel: all horizontal ones, then all
/// vertical ones.
pub fn gradients(crop: &Gray) -> Vec<i8> {
    let (w, h) = grid(crop.width, crop.height);
    let mut out = vec![0i8; 2 * w * h];
    if w == 0 || h == 0 || crop.data.len() < crop.width * crop.height {
        return out;
    }
    let at = |x: usize, y: usize| crop.data[2 * y * crop.width + 2 * x] as i16;
    let (gx, gy) = out.split_at_mut(w * h);
    for y in 0..h {
        for x in 0..w {
            gx[y * w + x] = (at(x + 2, y + 1) - at(x, y + 1)).clamp(-CLIP, CLIP) as i8;
            gy[y * w + x] = (at(x + 1, y + 2) - at(x + 1, y)).clamp(-CLIP, CLIP) as i8;
        }
    }
    out
}

/// The gradients of a graphic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template {
    /// The size of the crops it is compared with.
    width: usize,
    height: usize,
    /// As `gradients`; 0 where the graphic has no edge.
    weights: Vec<i8>,
}

impl Template {
    fn new(width: usize, height: usize, weights: Vec<i8>) -> Option<Template> {
        (weights.iter().filter(|&&w| w != 0).count() >= MIN_POINTS).then_some(Template { width, height, weights })
    }

    /// The template of the edges that stay in place over `crops` (the median of every gradient).
    /// `None` when there is no such graphic.
    pub fn learn(crops: &[&Gray]) -> Option<Template> {
        let first = crops.first()?;
        let all: Vec<Vec<i8>> = crops.iter().filter(|c| (c.width, c.height) == (first.width, first.height)).map(|c| gradients(c)).collect();
        let mut column = vec![0i8; all.len()];
        let weights = (0..all[0].len())
            .map(|i| {
                for (v, g) in column.iter_mut().zip(&all) {
                    *v = g[i];
                }
                let mid = column.len() / 2;
                let m = *column.select_nth_unstable(mid).1;
                if m.unsigned_abs() > KEEP as u8 { m } else { 0 }
            })
            .collect();
        Template::new(first.width, first.height, weights)
    }

    pub fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The number of gradients compared.
    pub fn points(&self) -> usize {
        self.weights.iter().filter(|&&w| w != 0).count()
    }

    /// Only the gradients at the crop pixels `keep` accepts.
    pub fn restrict(&self, keep: impl Fn(usize, usize) -> bool) -> Option<Template> {
        let (w, h) = grid(self.width, self.height);
        let weights = self
            .weights
            .iter()
            .enumerate()
            .map(|(i, &v)| {
                let i = i % (w * h);
                if keep(2 * (i % w) + 2, 2 * (i / w) + 2) { v } else { 0 }
            })
            .collect();
        Template::new(self.width, self.height, weights)
    }

    /// The normalised correlation (-1..=1) of the crop's gradients with the template's, over the
    /// template's edges. `None` when the region is flat (a white or black background can hide
    /// the graphic) or the crop has another size.
    pub fn score(&self, crop: &Gray) -> Option<f32> {
        if (crop.width, crop.height) != (self.width, self.height) {
            return None;
        }
        let (mut dot, mut seen, mut own, mut n) = (0i64, 0i64, 0i64, 0i64);
        for (&g, &t) in gradients(crop).iter().zip(&self.weights) {
            if t != 0 {
                let (g, t) = (g as i64, t as i64);
                dot += g * t;
                seen += g * g;
                own += t * t;
                n += 1;
            }
        }
        if (seen as f32) < FLAT * n as f32 {
            return None;
        }
        Some((dot as f64 / ((seen * own) as f64).sqrt().max(1.0)) as f32)
    }

    /// `HDTPL1`, the crop width and height (u16, little endian), then the gradients (i8).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(self.width as u16).to_le_bytes());
        out.extend_from_slice(&(self.height as u16).to_le_bytes());
        out.extend(self.weights.iter().map(|&w| w as u8));
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Template> {
        let rest = bytes.strip_prefix(MAGIC)?;
        let (size, data) = rest.split_at_checked(4)?;
        let width = u16::from_le_bytes([size[0], size[1]]) as usize;
        let height = u16::from_le_bytes([size[2], size[3]]) as usize;
        let (w, h) = grid(width, height);
        if data.len() != 2 * w * h {
            return None;
        }
        Template::new(width, height, data.iter().map(|&b| b as i8).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 96x96 crop: a background from `back` with a brightened square frame on it.
    fn crop(back: impl Fn(usize, usize) -> u8, graphic: bool) -> Gray {
        let data = (0..96 * 96)
            .map(|i| {
                let (x, y) = (i % 96, i / 96);
                let ring = (16..80).contains(&x) && (16..80).contains(&y) && !((24..72).contains(&x) && (24..72).contains(&y));
                back(x, y).saturating_add(if graphic && ring { 60 } else { 0 })
            })
            .collect();
        Gray { width: 96, height: 96, data }
    }

    #[test]
    fn finds_the_graphic_on_any_background() {
        let backs: [fn(usize, usize) -> u8; 3] = [|x, _| x as u8, |_, y| 150 - y as u8, |x, y| ((x * 7 + y * 13) % 23) as u8 * 3];
        let learned: Vec<Gray> = backs.iter().map(|b| crop(b, true)).collect();
        let t = Template::learn(&learned.iter().collect::<Vec<_>>()).unwrap();
        assert!(t.score(&crop(|_, _| 90, true)).unwrap() > 0.9);
        assert!(t.score(&crop(|x, _| x as u8, false)).unwrap().abs() < 0.3);
        assert_eq!(t.score(&crop(|_, _| 255, false)), None);
        assert_eq!(Template::from_bytes(&t.to_bytes()), Some(t.clone()));
        // Only the left half of the frame.
        assert!(t.restrict(|x, _| x < 48).unwrap().points() < t.points());
    }

    #[test]
    fn nothing_to_learn_from_changing_pictures() {
        let a = crop(|x, _| x as u8, false);
        assert_eq!(Template::learn(&[&a, &a, &a]), None);
        assert_eq!(Template::learn(&[]), None);
    }
}
