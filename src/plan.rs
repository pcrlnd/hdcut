//! What the export does with every frame: copy it, encode it again or leave it out. Cheap
//! enough to be computed anew after every edit.
//!
//! A kept range is copied from the first key frame in it up to the last key frame it reaches;
//! what is left before and after is encoded.

#![allow(dead_code)]

use crate::edit::CutList;
use crate::index::{FrameKind, Index, NO_FRAME};
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameFate {
    Copied,
    Reencoded,
    Removed,
}

/// One run of the output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// The packets `packets` (decode order) as they are; those of frames outside `frames` are
    /// left out.
    Copy { frames: Range<u32>, packets: Range<u32> },
    Encode { frames: Range<u32> },
}

impl Piece {
    pub fn frames(&self) -> &Range<u32> {
        match self {
            Piece::Copy { frames, .. } | Piece::Encode { frames } => frames,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExportPlan {
    /// Output order.
    pub pieces: Vec<Piece>,
    pub kept: Vec<Range<u32>>,
    pub copied: u32,
    pub reencoded: u32,
    pub removed: u32,
    reencoded_ranges: Vec<Range<u32>>,
}

/// The range of the sorted, disjoint `ranges` that holds `frame`.
fn holds(ranges: &[Range<u32>], frame: u32) -> bool {
    let i = ranges.partition_point(|r| r.end <= frame);
    ranges.get(i).is_some_and(|r| r.start <= frame)
}

impl ExportPlan {
    /// What happens to `frame`.
    pub fn fate(&self, frame: u32) -> FrameFate {
        if !holds(&self.kept, frame) {
            FrameFate::Removed
        } else if holds(&self.reencoded_ranges, frame) {
            FrameFate::Reencoded
        } else {
            FrameFate::Copied
        }
    }

    /// The frames that are encoded again, sorted.
    pub fn reencoded_ranges(&self) -> &[Range<u32>] {
        &self.reencoded_ranges
    }

    fn encode(&mut self, frames: Range<u32>) {
        if frames.is_empty() {
            return;
        }
        self.reencoded += frames.len() as u32;
        self.reencoded_ranges.push(frames.clone());
        self.pieces.push(Piece::Encode { frames });
    }

    fn copy(&mut self, frames: Range<u32>, packets: Range<u32>) {
        self.copied += frames.len() as u32;
        self.pieces.push(Piece::Copy { frames, packets });
    }
}

/// A key frame and what surrounds its first packet in decode order.
struct Key {
    frame: u32,
    packet: u32,
    /// The smallest frame at or after the packet (the key frame's leading pictures).
    first: u32,
    /// Every picture before the packet is shown before the key frame.
    starts_clean: bool,
    /// Every picture before the packet is shown before `first`.
    ends_clean: bool,
}

fn keys(index: &Index) -> Vec<Key> {
    let packets = &index.packets;
    // The smallest frame from each packet on.
    let mut after = vec![u32::MAX; packets.len() + 1];
    for i in (0..packets.len()).rev() {
        // NO_FRAME is the largest value and so never wins.
        after[i] = after[i + 1].min(packets[i].frame);
    }
    // One past the largest frame before each packet.
    let mut before = Vec::with_capacity(packets.len());
    let mut most = 0;
    for p in packets {
        before.push(most);
        if p.frame != NO_FRAME {
            most = most.max(p.frame + 1);
        }
    }
    index
        .frames
        .iter()
        .enumerate()
        .filter(|(_, f)| f.kind == FrameKind::I && (f.packet as usize) < packets.len())
        .map(|(n, f)| {
            let at = f.packet as usize;
            Key {
                frame: n as u32,
                packet: f.packet,
                first: after[at],
                starts_clean: before[at] <= n as u32,
                ends_clean: before[at] <= after[at],
            }
        })
        .collect()
}

/// The segments to export as ranges to keep: touching ones become one.
pub fn joined(ranges: &[Range<u32>]) -> Vec<Range<u32>> {
    let mut out: Vec<Range<u32>> = Vec::new();
    for r in ranges {
        match out.last_mut() {
            Some(last) if last.end >= r.start => last.end = last.end.max(r.end),
            _ => out.push(r.clone()),
        }
    }
    out
}

/// The numbers (from 1) of the `segments` that are exported when none are named: all of them,
/// but not a last one that ends at the end of the file of `total` frames (usually what came after
/// the programme), unless it is the only one or `last_too`.
pub fn default_segments(segments: &[Range<u32>], total: u32, last_too: bool) -> Vec<usize> {
    let mut count = segments.len();
    if !last_too && count > 1 && segments.last().is_some_and(|r| r.end == total) {
        count -= 1;
    }
    (1..=count).collect()
}

/// The plan of exporting `index` without what `cuts` removes.
pub fn plan(index: &Index, cuts: &CutList) -> ExportPlan {
    plan_of(index, cuts.kept(index.len()))
}

/// The plan of exporting the ranges `kept` of `index` (sorted, disjoint and not touching).
pub fn plan_of(index: &Index, kept: Vec<Range<u32>>) -> ExportPlan {
    let total = index.len();
    let all = index.packets.len() as u32;
    let mut out = ExportPlan { removed: total - kept.iter().map(|r| r.len() as u32).sum::<u32>(), ..ExportPlan::default() };
    let keys = keys(index);
    for range in &kept {
        let (s, e) = (range.start, range.end);
        if s == 0 && e == total && index.is_key(0) {
            // The whole file: nothing to join. (A trimmed mp4 starts behind a key frame that is
            // not shown, so its first frames are encoded like any range's.)
            out.copy(0..total, 0..all);
            continue;
        }
        let begin = keys[keys.partition_point(|k| k.frame < s)..]
            .iter()
            .take_while(|k| k.frame < e)
            .find(|k| k.starts_clean);
        let copy = begin.and_then(|k| {
            if e == total {
                return Some((k.frame..total, k.packet..all));
            }
            keys.iter()
                .rev()
                .take_while(|x| x.packet > k.packet)
                .find(|x| x.ends_clean && x.first <= e && x.first > k.frame)
                .map(|x| (k.frame..x.first, k.packet..x.packet))
        });
        match copy {
            Some((frames, packets)) => {
                out.encode(s..frames.start);
                let tail = frames.end..e;
                out.copy(frames, packets);
                out.encode(tail);
            }
            None => out.encode(s..e),
        }
    }
    out.kept = kept;
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::Origin;
    use crate::index::{Frame, Packet};

    /// An index from a picture list in decode order: (display number, key). Two entries with
    /// the same number are the fields of one frame.
    fn index(decode: &[(u32, bool)]) -> Index {
        let packets: Vec<Packet> = decode
            .iter()
            .map(|&(n, key)| {
                let pts = if n == NO_FRAME { -1 } else { n as i64 * 3600 };
                Packet { pts, dts: pts, pos: -1, size: 1, key, frame: n }
            })
            .collect();
        let count = decode.iter().filter(|d| d.0 != NO_FRAME).map(|d| d.0 + 1).max().unwrap_or(0);
        let frames: Vec<Frame> = (0..count)
            .map(|n| {
                let at = decode.iter().position(|d| d.0 == n).unwrap();
                let fields = decode.iter().filter(|d| d.0 == n).count() as u8;
                let kind = if decode[at].1 { FrameKind::I } else { FrameKind::P };
                Frame { pts: n as i64 * 3600, packet: at as u32, packets: fields, kind }
            })
            .collect();
        Index::from_parts((1, 90000), (25, 1), 0.0, packets, frames, Vec::new(), false)
    }

    /// `gops` closed GOPs of `len` frames without B frames.
    fn closed(gops: u32, len: u32) -> Index {
        let list: Vec<_> = (0..gops * len).map(|n| (n, n % len == 0)).collect();
        index(&list)
    }

    /// Open GOPs of 6 with two leading B: decode order I B B P B B, keys shown at 0, 6, 12, ...
    /// The leading pictures of the first key cannot be decoded.
    fn open(gops: u32) -> Index {
        let mut list = vec![(0, true), (NO_FRAME, false), (NO_FRAME, false), (3, false), (1, false), (2, false)];
        for g in 1..gops {
            let k = g * 6;
            list.push((k, true));
            list.extend([(k - 2, false), (k - 1, false), (k + 3, false), (k + 1, false), (k + 2, false)]);
        }
        index(&list)
    }

    fn cut(ranges: &[(u32, u32)]) -> CutList {
        let mut c = CutList::default();
        for &(a, b) in ranges {
            c.add(a, b, Origin::Manual);
        }
        c
    }

    fn copy(f: Range<u32>, p: Range<u32>) -> Piece {
        Piece::Copy { frames: f, packets: p }
    }

    fn encode(f: Range<u32>) -> Piece {
        Piece::Encode { frames: f }
    }

    /// Every kept frame is in exactly one piece, in order, and the counts fit.
    fn check(index: &Index, plan: &ExportPlan) {
        let wanted: Vec<u32> = plan.kept.iter().flat_map(|r| r.clone()).collect();
        let got: Vec<u32> = plan.pieces.iter().flat_map(|p| p.frames().clone()).collect();
        assert_eq!(wanted, got);
        for piece in &plan.pieces {
            let Piece::Copy { frames, packets } = piece else { continue };
            let mut inside: Vec<u32> = index.packets[packets.start as usize..packets.end as usize]
                .iter()
                .map(|p| p.frame)
                .filter(|f| frames.contains(f))
                .collect();
            inside.dedup();
            inside.sort_unstable();
            assert_eq!(inside, frames.clone().collect::<Vec<_>>());
        }
        assert_eq!(plan.copied + plan.reencoded + plan.removed, index.len());
        for n in 0..index.len() {
            let fate = plan.fate(n);
            assert_eq!(fate == FrameFate::Removed, !wanted.contains(&n), "{n}");
            assert_eq!(fate == FrameFate::Reencoded, holds(plan.reencoded_ranges(), n), "{n}");
        }
    }

    #[test]
    fn touching_segments_are_joined() {
        assert_eq!(joined(&[0..10, 10..20, 30..40]), [0..20, 30..40]);
    }

    #[test]
    fn the_last_segment_at_the_end_is_not_a_default_one() {
        assert_eq!(default_segments(&[0..10, 20..30, 40..50], 50, false), [1, 2]);
        assert_eq!(default_segments(&[0..10, 20..30, 40..50], 60, false), [1, 2, 3]);
        assert_eq!(default_segments(&[40..50], 50, false), [1]);
        assert_eq!(default_segments(&[0..10, 40..50], 50, true), [1, 2]);
        assert!(default_segments(&[], 50, false).is_empty());
    }

    #[test]
    fn whole_file_is_one_copy() {
        for i in [closed(3, 10), open(3)] {
            let p = plan(&i, &CutList::default());
            assert_eq!(p.pieces, [copy(0..i.len(), 0..i.packets.len() as u32)]);
            assert_eq!((p.copied, p.reencoded, p.removed), (i.len(), 0, 0));
            check(&i, &p);
        }
    }

    #[test]
    fn everything_removed() {
        let i = closed(2, 10);
        let p = plan(&i, &cut(&[(0, 20)]));
        assert!(p.pieces.is_empty() && p.kept.is_empty());
        assert_eq!(p.removed, 20);
        assert_eq!(p.fate(5), FrameFate::Removed);
        check(&i, &p);
    }

    #[test]
    fn one_of_two_kept_ranges() {
        let i = closed(4, 10);
        let kept = cut(&[(10, 30)]).kept(i.len());
        assert_eq!(kept, [0..10, 30..40]);
        let p = plan_of(&i, vec![kept[1].clone()]);
        assert_eq!(p.pieces, [copy(30..40, 30..40)]);
        assert_eq!((p.copied, p.reencoded, p.removed), (10, 0, 30));
        check(&i, &p);
    }

    #[test]
    fn parts_switched_off_are_kept() {
        let i = closed(2, 10);
        let mut c = cut(&[(3, 8)]);
        c.toggle(0);
        assert_eq!(plan(&i, &c).pieces, [copy(0..20, 0..20)]);
    }

    #[test]
    fn cut_at_key_frames_encodes_nothing() {
        let i = closed(4, 10);
        let p = plan(&i, &cut(&[(10, 30)]));
        assert_eq!(p.pieces, [copy(0..10, 0..10), copy(30..40, 30..40)]);
        assert_eq!(p.reencoded, 0);
        check(&i, &p);
    }

    #[test]
    fn cut_inside_gops() {
        let i = closed(4, 10);
        let p = plan(&i, &cut(&[(15, 25)]));
        // From the previous I frame before the cut, up to the next one after it.
        assert_eq!(p.pieces, [copy(0..10, 0..10), encode(10..15), encode(25..30), copy(30..40, 30..40)]);
        check(&i, &p);
    }

    #[test]
    fn several_cuts_in_one_gop() {
        let i = closed(3, 10);
        let p = plan(&i, &cut(&[(12, 13), (15, 16), (18, 19)]));
        assert_eq!(
            p.pieces,
            [copy(0..10, 0..10), encode(10..12), encode(13..15), encode(16..18), encode(19..20), copy(20..30, 20..30)]
        );
        check(&i, &p);
    }

    #[test]
    fn cuts_at_the_ends_of_the_file() {
        let i = closed(3, 10);
        let p = plan(&i, &cut(&[(0, 5)]));
        assert_eq!(p.pieces, [encode(5..10), copy(10..30, 10..30)]);
        check(&i, &p);
        let p = plan(&i, &cut(&[(25, 30)]));
        assert_eq!(p.pieces, [copy(0..20, 0..20), encode(20..25)]);
        check(&i, &p);
        // Everything after the last key frame is copied at the end of the file.
        let p = plan(&i, &cut(&[(0, 20)]));
        assert_eq!(p.pieces, [copy(20..30, 20..30)]);
        check(&i, &p);
    }

    #[test]
    fn range_without_a_key_frame_is_encoded() {
        let i = closed(3, 10);
        let p = plan(&i, &cut(&[(0, 12), (18, 30)]));
        assert_eq!(p.pieces, [encode(12..18)]);
        // A key frame, but no end to copy up to.
        let p = plan(&i, &cut(&[(0, 10), (15, 30)]));
        assert_eq!(p.pieces, [encode(10..15)]);
        check(&i, &p);
    }

    #[test]
    fn open_gop_with_leading_pictures() {
        let i = open(4);
        assert_eq!(i.len(), 22);
        // Cut at the key frame 12: the part before ends with the leading B (10, 11), which need
        // that key, so they are copied only if the copy goes past it. Encoded from 10 on.
        let p = plan(&i, &cut(&[(12, 18)]));
        assert_eq!(p.pieces, [copy(0..10, 0..12), encode(10..12), copy(18..22, 18..24)]);
        check(&i, &p);
        // Starting on a leading B: encoded up to the key frame, whose leading pictures are
        // dropped from the copy.
        let p = plan(&i, &cut(&[(0, 11)]));
        assert_eq!(p.pieces, [encode(11..12), copy(12..22, 12..24)]);
        check(&i, &p);
        // Ending right before the leading pictures of a key: nothing is encoded at the end.
        let p = plan(&i, &cut(&[(10, 22)]));
        assert_eq!(p.pieces, [copy(0..10, 0..12)]);
        check(&i, &p);
    }

    #[test]
    fn field_pairs() {
        // I I(second field) P P B P | I P, frames 0 and 3 as field pairs.
        let i = index(&[(0, true), (0, false), (2, false), (1, false), (3, false), (3, false), (4, true), (5, false)]);
        assert_eq!(i.len(), 6);
        let p = plan(&i, &cut(&[(1, 3)]));
        assert_eq!(p.pieces, [encode(0..1), encode(3..4), copy(4..6, 6..8)]);
        check(&i, &p);
        let p = plan(&i, &cut(&[(5, 6)]));
        assert_eq!(p.pieces, [copy(0..4, 0..6), encode(4..5)]);
        check(&i, &p);
    }

    #[test]
    fn lead_in_packets_are_no_frames() {
        let i = index(&[(NO_FRAME, false), (NO_FRAME, false), (0, true), (1, false), (2, true), (3, false)]);
        let p = plan(&i, &cut(&[(3, 4)]));
        assert_eq!(p.pieces, [copy(0..2, 2..4), encode(2..3)]);
        check(&i, &p);
    }

    #[test]
    fn many_cuts_are_fast() {
        let i = closed(8000, 25);
        let c = cut(&(0..150).map(|k| (k * 1000 + 3, k * 1000 + 500)).collect::<Vec<_>>());
        let start = std::time::Instant::now();
        let p = plan(&i, &c);
        assert!(start.elapsed().as_millis() < 250, "{:?}", start.elapsed());
        check_counts(&i, &p);
    }

    fn check_counts(index: &Index, plan: &ExportPlan) {
        assert_eq!(plan.copied + plan.reencoded + plan.removed, index.len());
    }
}
