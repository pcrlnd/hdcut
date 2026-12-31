//! The colours of the editor, the same meaning everywhere: red is removed, amber is re-encoded,
//! the neutral accent is copied, green marks the parts to keep.

use crate::index::FrameKind;
use eframe::egui::{Color32, Visuals};

pub struct Palette {
    /// Removed parts: lines, hatching and labels.
    pub removed: Color32,
    pub removed_fill: Color32,
    /// The edges and labels of the parts to keep.
    pub kept: Color32,
    /// Re-encoded frames.
    pub encoded: Color32,
    pub encoded_fill: Color32,
    /// Frames that are copied.
    pub copied_fill: Color32,
    /// The tints of I, P and B frame cells, below the fill of their fate.
    kinds: [Color32; 3],
    /// The background of the lanes.
    pub lane: Color32,
    pub ruler: Color32,
    pub line: Color32,
    pub text: Color32,
    pub weak: Color32,
    pub wave: Color32,
    pub position: Color32,
    /// The range between the marks.
    pub selection: Color32,
    pub selection_fill: Color32,
}

fn alpha(c: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), a)
}

impl Palette {
    pub fn new(visuals: &Visuals) -> Palette {
        let dark = visuals.dark_mode;
        let pick = |d: (u8, u8, u8), l: (u8, u8, u8)| {
            let (r, g, b) = if dark { d } else { l };
            Color32::from_rgb(r, g, b)
        };
        let removed = pick((229, 72, 77), (200, 36, 44));
        let encoded = pick((255, 178, 36), (196, 118, 0));
        let selection = pick((90, 169, 255), (0, 102, 204));
        Palette {
            removed,
            removed_fill: alpha(removed, if dark { 62 } else { 46 }),
            kept: pick((70, 190, 130), (0, 122, 72)),
            encoded,
            encoded_fill: alpha(encoded, if dark { 120 } else { 110 }),
            copied_fill: pick((52, 67, 86), (196, 211, 230)),
            kinds: [
                pick((38, 80, 72), (176, 220, 204)),
                pick((46, 72, 112), (180, 204, 242)),
                pick((86, 54, 92), (230, 200, 230)),
            ],
            lane: pick((24, 27, 32), (243, 245, 248)),
            ruler: pick((34, 37, 43), (228, 231, 236)),
            line: pick((70, 76, 86), (176, 182, 192)),
            text: pick((235, 238, 242), (20, 24, 30)),
            weak: pick((150, 157, 168), (88, 95, 106)),
            wave: pick((118, 152, 190), (78, 112, 156)),
            position: pick((255, 255, 255), (0, 0, 0)),
            selection,
            selection_fill: alpha(selection, if dark { 56 } else { 48 }),
        }
    }
}

impl Palette {
    /// The tint of a frame cell, telling its type when there is no room for the letter.
    pub fn kind_fill(&self, kind: FrameKind) -> Color32 {
        match kind {
            FrameKind::I => self.kinds[0],
            FrameKind::P => self.kinds[1],
            FrameKind::B => self.kinds[2],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color32, b: Color32) -> f32 {
        let luminance = |c: Color32| {
            let part = |v: u8| {
                let v = v as f32 / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(c.r()) + 0.7152 * part(c.g()) + 0.0722 * part(c.b())
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn letters_are_readable_on_the_frame_tints() {
        for visuals in [Visuals::dark(), Visuals::light()] {
            let palette = Palette::new(&visuals);
            for kind in [FrameKind::I, FrameKind::P, FrameKind::B] {
                let fill = palette.kind_fill(kind);
                assert!(contrast(palette.text, fill) >= 4.5, "{kind:?}");
                assert!(contrast(palette.weak, fill) >= 3.0, "{kind:?}");
            }
        }
    }
}
