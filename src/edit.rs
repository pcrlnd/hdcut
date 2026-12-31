//! The removed parts: a sorted list of frame ranges and the editing operations on it.
//! Removing a part only marks it; the export leaves it out.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::ops::Range;

/// Where a part comes from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
    #[default]
    Manual,
    Detected,
}

/// One marked range of frames, `start..end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub start: u32,
    /// Exclusive.
    pub end: u32,
    /// Switched off: kept in the list but not removed.
    pub on: bool,
    pub origin: Origin,
}

/// The parts, sorted by their start and never overlapping (they may touch).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CutList {
    parts: Vec<Part>,
}

impl CutList {
    pub fn parts(&self) -> &[Part] {
        &self.parts
    }

    pub fn len(&self) -> usize {
        self.parts.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parts.is_empty()
    }

    pub fn clear(&mut self) {
        self.parts.clear();
    }

    /// Marks `start..end`. Switched-on parts it overlaps or touches become one with it (manual
    /// wins over detected); switched-off parts give up the overlapped frames. Returns the index
    /// of the new part, `None` for an empty range.
    pub fn add(&mut self, start: u32, end: u32, origin: Origin) -> Option<usize> {
        if start >= end {
            return None;
        }
        let (mut start, mut end, mut origin) = (start, end, origin);
        // Merging can reach further parts, so grow the range first.
        for p in &self.parts {
            if p.on && p.start <= end && p.end >= start {
                start = start.min(p.start);
                end = end.max(p.end);
                if p.origin == Origin::Manual {
                    origin = Origin::Manual;
                }
            }
        }
        self.parts.retain(|p| !(p.on && p.start >= start && p.end <= end));
        self.keep_range(start, end);
        let at = self.parts.partition_point(|p| p.start < start);
        self.parts.insert(at, Part { start, end, on: true, origin });
        Some(at)
    }

    /// Takes part `i` out of the list.
    pub fn remove(&mut self, i: usize) {
        if i < self.parts.len() {
            self.parts.remove(i);
        }
    }

    /// Moves the start of part `i`, no further than the part before and one frame before its
    /// end. A part that is moved counts as manual, so that a new detection keeps it.
    pub fn set_start(&mut self, i: usize, frame: u32) {
        if i >= self.parts.len() {
            return;
        }
        let low = if i == 0 { 0 } else { self.parts[i - 1].end };
        let p = &mut self.parts[i];
        let value = frame.clamp(low, p.end - 1);
        if value != p.start {
            p.start = value;
            p.origin = Origin::Manual;
        }
    }

    /// Moves the (exclusive) end of part `i`, no further than the next part and one frame after
    /// its start.
    pub fn set_end(&mut self, i: usize, frame: u32) {
        if i >= self.parts.len() {
            return;
        }
        let high = self.parts.get(i + 1).map_or(u32::MAX, |n| n.start);
        let p = &mut self.parts[i];
        let value = frame.clamp(p.start + 1, high);
        if value != p.end {
            p.end = value;
            p.origin = Origin::Manual;
        }
    }

    /// Splits part `i` in two at `frame`, which must lie inside it.
    pub fn split(&mut self, i: usize, frame: u32) -> bool {
        let Some(p) = self.parts.get(i).copied() else { return false };
        if frame <= p.start || frame >= p.end {
            return false;
        }
        self.parts[i].end = frame;
        self.parts.insert(i + 1, Part { start: frame, ..p });
        true
    }

    /// Switches part `i` on or off.
    pub fn toggle(&mut self, i: usize) {
        if let Some(p) = self.parts.get_mut(i) {
            p.on = !p.on;
            // The user's decision: a new detection keeps it.
            p.origin = Origin::Manual;
        }
    }

    /// The part (on or off) that holds `frame`.
    pub fn part_at(&self, frame: u32) -> Option<usize> {
        let i = self.parts.partition_point(|p| p.end <= frame);
        (i < self.parts.len() && self.parts[i].start <= frame).then_some(i)
    }

    /// Replaces the detected parts by `found`. Manual parts, switched on or off, stay exactly as
    /// they are: they are cut out of the found ranges, and what is then left of a range is dropped
    /// when it is shorter than `min_frames` (a fine-tuned part is so not grown back). A found
    /// range that only touches a manual part stays a part of its own.
    pub fn replace_detected(&mut self, mut found: Vec<(u32, u32)>, min_frames: u32) {
        self.parts.retain(|p| p.origin == Origin::Manual);
        let manual = self.parts.clone();
        found.sort_unstable();
        found.retain(|&(start, end)| start < end);
        // `dedup_by` keeps `last` and drops `next` when they are one range.
        found.dedup_by(|next, last| {
            let one = next.0 <= last.1;
            if one {
                last.1 = last.1.max(next.1);
            }
            one
        });
        let detected = |start, end| Part { start, end, on: true, origin: Origin::Detected };
        for (start, end) in found {
            let (mut at, mut cut) = (start, false);
            for m in manual.iter().filter(|m| m.start < end && m.end > start) {
                cut = true;
                if m.start > at && m.start - at >= min_frames {
                    self.parts.push(detected(at, m.start));
                }
                at = m.end;
            }
            if at < end && (!cut || end - at >= min_frames) {
                self.parts.push(detected(at, end));
            }
        }
        self.parts.sort_by_key(|p| p.start);
    }

    /// Takes the frames `start..end` out of all parts.
    pub fn keep_range(&mut self, start: u32, end: u32) {
        if start >= end {
            return;
        }
        let mut out = Vec::with_capacity(self.parts.len() + 1);
        for p in &self.parts {
            if p.end <= start || p.start >= end {
                out.push(*p);
                continue;
            }
            if p.start < start {
                out.push(Part { end: start, origin: Origin::Manual, ..*p });
            }
            if p.end > end {
                out.push(Part { start: end, origin: Origin::Manual, ..*p });
            }
        }
        self.parts = out;
    }

    /// Whether the export leaves `frame` out.
    pub fn is_removed(&self, frame: u32) -> bool {
        self.part_at(frame).is_some_and(|i| self.parts[i].on)
    }

    /// The removed ranges, sorted, touching ones joined.
    pub fn removed(&self) -> Vec<Range<u32>> {
        let mut out: Vec<Range<u32>> = Vec::new();
        for p in self.parts.iter().filter(|p| p.on) {
            match out.last_mut() {
                Some(last) if last.end >= p.start => last.end = last.end.max(p.end),
                _ => out.push(p.start..p.end),
            }
        }
        out
    }

    /// The ranges of `0..total` that stay.
    pub fn kept(&self, total: u32) -> Vec<Range<u32>> {
        let mut out = Vec::new();
        let mut at = 0;
        for r in self.removed() {
            if r.start >= total {
                break;
            }
            if r.start > at {
                out.push(at..r.start);
            }
            at = r.end;
        }
        if at < total {
            out.push(at..total);
        }
        out
    }

    /// The first start or end of a part after `frame`.
    pub fn next_edge(&self, frame: u32) -> Option<u32> {
        self.parts.iter().flat_map(|p| [p.start, p.end]).find(|&e| e > frame)
    }

    /// The last start or end of a part before `frame`.
    pub fn prev_edge(&self, frame: u32) -> Option<u32> {
        self.parts.iter().rev().flat_map(|p| [p.end, p.start]).find(|&e| e < frame)
    }

    /// Makes a list read from a file fit a video of `total` frames: parts are cut to the video,
    /// sorted, and never overlap (the earlier one wins).
    pub fn validate(&mut self, total: u32) {
        self.parts.sort_by_key(|p| (p.start, p.end));
        let mut at = 0;
        self.parts.retain_mut(|p| {
            p.start = p.start.max(at);
            p.end = p.end.min(total);
            let keep = p.start < p.end;
            if keep {
                at = p.end;
            }
            keep
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Origin::{Detected, Manual};

    fn ranges(c: &CutList) -> Vec<(u32, u32, bool, Origin)> {
        c.parts().iter().map(|p| (p.start, p.end, p.on, p.origin)).collect()
    }

    #[test]
    fn add_merges_overlapping_and_touching() {
        let mut c = CutList::default();
        assert_eq!(c.add(10, 20, Detected), Some(0));
        assert_eq!(c.add(30, 40, Detected), Some(1));
        assert_eq!(c.add(5, 5, Manual), None);
        assert_eq!(c.add(20, 25, Manual), Some(0));
        assert_eq!(ranges(&c), [(10, 25, true, Manual), (30, 40, true, Detected)]);
        c.add(0, 100, Detected);
        assert_eq!(ranges(&c), [(0, 100, true, Manual)]);
    }

    #[test]
    fn add_cuts_into_switched_off_parts() {
        let mut c = CutList::default();
        c.add(10, 50, Manual);
        c.toggle(0);
        c.add(20, 30, Manual);
        assert_eq!(ranges(&c), [(10, 20, false, Manual), (20, 30, true, Manual), (30, 50, false, Manual)]);
        assert_eq!(c.removed(), [20..30]);
        assert!(c.is_removed(20) && !c.is_removed(30) && !c.is_removed(15));
        assert_eq!(c.part_at(15), Some(0));
        assert_eq!(c.part_at(50), None);
    }

    #[test]
    fn edges_are_clamped_by_neighbours() {
        let mut c = CutList::default();
        c.add(10, 20, Detected);
        c.add(30, 40, Detected);
        c.set_start(1, 0);
        assert_eq!(c.parts()[1].start, 20);
        c.set_start(1, 99);
        assert_eq!(c.parts()[1].start, 39);
        c.set_end(0, 99);
        assert_eq!(c.parts()[0].end, 39);
        c.set_end(0, 0);
        assert_eq!(c.parts()[0].end, 11);
        assert_eq!(c.parts()[0].origin, Manual);
        c.set_start(7, 1);
        c.set_end(7, 1);
    }

    #[test]
    fn split_toggle_remove() {
        let mut c = CutList::default();
        c.add(10, 20, Manual);
        assert!(!c.split(0, 10) && !c.split(0, 20) && !c.split(3, 15));
        assert!(c.split(0, 15));
        assert_eq!(c.removed(), [10..20]);
        c.toggle(1);
        assert_eq!(c.removed(), [10..15]);
        c.remove(0);
        c.remove(9);
        assert_eq!(ranges(&c), [(15, 20, false, Manual)]);
    }

    #[test]
    fn keep_range_and_kept() {
        let mut c = CutList::default();
        assert_eq!(c.kept(100), [0..100]);
        c.add(0, 100, Manual);
        assert!(c.kept(100).is_empty());
        c.keep_range(20, 30);
        c.keep_range(90, 200);
        c.keep_range(50, 50);
        assert_eq!(c.removed(), [0..20, 30..90]);
        assert_eq!(c.kept(100), [20..30, 90..100]);
        assert_eq!(c.kept(50), [20..30]);
        assert_eq!(c.kept(0), Vec::<Range<u32>>::new());
    }

    #[test]
    fn detected_parts_are_replaced_manual_ones_stay() {
        let mut c = CutList::default();
        c.add(10, 20, Manual);
        c.add(40, 50, Detected);
        c.add(200, 300, Detected);
        c.replace_detected(vec![(55, 80), (90, 95)], 10);
        // A short range that no manual part cut into stays.
        assert_eq!(ranges(&c), [(10, 20, true, Manual), (55, 80, true, Detected), (90, 95, true, Detected)]);
    }

    #[test]
    fn a_fine_tuned_part_survives_the_same_detection() {
        let mut c = CutList::default();
        c.replace_detected(vec![(100, 500), (1000, 1400)], 25);
        c.set_start(0, 110);
        c.set_end(1, 1390);
        let tuned = c.clone();
        c.replace_detected(vec![(100, 500), (1000, 1400)], 25);
        assert_eq!(c, tuned);
        // A leftover of exactly the minimum is kept, apart from the manual part it touches.
        c.replace_detected(vec![(85, 500)], 25);
        assert_eq!(ranges(&c)[..2], [(85, 110, true, Detected), (110, 500, true, Manual)]);
    }

    #[test]
    fn a_manual_part_inside_a_found_break_stays() {
        let mut c = CutList::default();
        c.add(300, 320, Manual);
        c.replace_detected(vec![(100, 600)], 25);
        assert_eq!(ranges(&c), [(100, 300, true, Detected), (300, 320, true, Manual), (320, 600, true, Detected)]);
    }

    #[test]
    fn a_new_detection_respects_rejected_parts() {
        let mut c = CutList::default();
        c.replace_detected(vec![(100, 500), (1000, 1400), (2000, 2400)], 25);
        c.toggle(0);
        c.keep_range(1100, 1200);
        c.replace_detected(vec![(100, 500), (1000, 1400), (2000, 2400)], 25);
        assert_eq!(
            ranges(&c),
            [(100, 500, false, Manual), (1000, 1100, true, Manual), (1100, 1200, true, Detected), (1200, 1400, true, Manual), (2000, 2400, true, Detected)]
        );
    }

    #[test]
    fn a_switched_off_manual_part_stays_off() {
        let mut c = CutList::default();
        c.add(60, 70, Manual);
        c.toggle(0);
        c.replace_detected(vec![(20, 100)], 10);
        assert_eq!(ranges(&c), [(20, 60, true, Detected), (60, 70, false, Manual), (70, 100, true, Detected)]);
        c.replace_detected(vec![(55, 75)], 10);
        assert_eq!(ranges(&c), [(60, 70, false, Manual)]);
    }

    #[test]
    fn edges() {
        let mut c = CutList::default();
        c.add(10, 20, Manual);
        c.add(30, 40, Manual);
        assert_eq!(c.next_edge(0), Some(10));
        assert_eq!(c.next_edge(10), Some(20));
        assert_eq!(c.next_edge(40), None);
        assert_eq!(c.prev_edge(40), Some(30));
        assert_eq!(c.prev_edge(25), Some(20));
        assert_eq!(c.prev_edge(10), None);
    }

    #[test]
    fn validate_fits_the_video() {
        let mut c = CutList {
            parts: vec![
                Part { start: 50, end: 500, on: true, origin: Manual },
                Part { start: 10, end: 60, on: true, origin: Manual },
                Part { start: 200, end: 300, on: true, origin: Manual },
                Part { start: 70, end: 70, on: true, origin: Manual },
            ],
        };
        c.validate(100);
        assert_eq!(ranges(&c), [(10, 60, true, Manual), (60, 100, true, Manual)]);
        assert_eq!(c.removed(), [10..100]);
    }
}
