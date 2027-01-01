//! Where the audio is cut. Its packets are copied whole and joined end to end: the first one of a
//! kept stretch is chosen with the error the stretches before left, so the audio is never more than
//! half a packet off the video, however many cuts there are. Every audio stream has packets of its
//! own, so this is worked out for each.

use crate::index::{AudioTrack, Index};
use std::ops::Range;

/// Seconds the half packet limits are widened by, for rounded time stamps.
const SLACK: f64 = 0.001;

/// The audio packets of one kept range of frames.
#[derive(Clone, Debug, PartialEq)]
pub struct Stretch {
    pub packets: Range<usize>,
    /// Timeline times that part these packets from the others, halfway between two packets' middles;
    /// infinite at the ends of the file.
    pub from: f64,
    pub to: f64,
    /// Added to the shift of the video: how late (positive) the source time of a packet is taken.
    pub extra: f64,
}

/// The timeline times where a kept range of frames begins and ends.
pub fn kept_times(index: &Index, range: &Range<u32>) -> (f64, f64) {
    let from = if range.start == 0 { index.time(0).min(0.0) } else { index.time(range.start) };
    let to = if range.end < index.len() { index.time(range.end) } else { index.end_time() };
    (from, to)
}

/// One for each of `kept`.
pub fn stretches(index: &Index, track: &AudioTrack, kept: &[Range<u32>]) -> Vec<Stretch> {
    let count = track.packets.len();
    // Halfway between the middles of packet `i` and the one before it.
    let border = |i: usize| (track.middle(i - 1) + track.middle(i)) / 2.0;
    let mut out = Vec::with_capacity(kept.len());
    // Seconds of output before the range.
    let mut done = 0.0;
    // Behind the last packet taken.
    let mut floor = 0;
    // The output time where the stretch before ends and half of its last packet.
    let mut before: Option<(f64, f64)> = None;
    for range in kept {
        let (from, to) = kept_times(index, range);
        let shift = from - done;
        let mut first = if range.start == 0 { 0 } else { track.first_from(from) }.max(floor);
        let mut extra = 0.0;
        // Without a hole in the sound right before the cut, the next packet follows on.
        if let Some((end, half)) = before
            && (end - done).abs() <= half + SLACK
        {
            let wanted = end + shift;
            let at = track.first_starting(wanted);
            let nearest = [at.saturating_sub(1).max(floor), at.max(floor)]
                .into_iter()
                .filter(|&i| i < count)
                .min_by(|&a, &b| (track.time(a) - wanted).abs().total_cmp(&(track.time(b) - wanted).abs()));
            if let Some(i) = nearest
                && (track.time(i) - wanted).abs() <= track.duration(i) / 2.0 + SLACK
            {
                first = i;
                extra = track.time(i) - wanted;
            }
        }
        done += to - from;
        let last = if range.end < index.len() { track.first_from(to + extra).max(first) } else { count.max(first) };
        if first == last {
            before = None;
            out.push(Stretch { packets: first..last, from, to: from, extra: 0.0 });
            continue;
        }
        before = Some((track.time(last - 1) + track.duration(last - 1) - shift - extra, track.duration(last - 1) / 2.0));
        floor = last;
        out.push(Stretch {
            packets: first..last,
            from: if first == 0 { f64::NEG_INFINITY } else { border(first) },
            to: if last == count { f64::INFINITY } else { border(last) },
            extra,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{AudioPacket, Frame, FrameKind, Packet};

    /// Ticks of a frame at 25 fps.
    const F: i64 = 3600;
    const TICK: f64 = 1.0 / 90000.0;

    fn index(frames: u32) -> Index {
        let packets = (0..frames)
            .map(|n| Packet { pts: n as i64 * F, dts: n as i64 * F, pos: 0, size: 1, key: true, frame: n })
            .collect();
        let frames = (0..frames).map(|n| Frame { pts: n as i64 * F, packet: n, packets: 1, kind: FrameKind::I }).collect();
        Index::from_parts((1, 90000), (25, 1), 0.0, packets, frames, Vec::new(), false)
    }

    /// Packets of `ticks` from 0 to `seconds`, without those that start inside `holes` (ms).
    fn sound(ticks: u32, seconds: f64, holes: &[(i64, i64)]) -> AudioTrack {
        let n = (seconds * 90000.0 / ticks as f64).ceil() as i64;
        let packets = (0..n)
            .map(|i| AudioPacket { pts: i * ticks as i64, duration: ticks })
            .filter(|p| !holes.iter().any(|&(a, b)| (a * 90..b * 90).contains(&p.pts)))
            .collect();
        AudioTrack::new(1, (1, 90000), 0.0, packets)
    }

    /// Where the first packet of a stretch starts in the output and where its last one ends.
    fn placed(track: &AudioTrack, s: &Stretch, shift: f64) -> (f64, f64) {
        let last = s.packets.end - 1;
        (track.time(s.packets.start) - shift - s.extra, track.time(last) + track.duration(last) - shift - s.extra)
    }

    /// The video's shift of every range and the output time where it ends.
    fn shifts(index: &Index, kept: &[Range<u32>]) -> Vec<(f64, f64)> {
        let mut done = 0.0;
        kept.iter()
            .map(|r| {
                let (from, to) = kept_times(index, r);
                let shift = from - done;
                done += to - from;
                (shift, done)
            })
            .collect()
    }

    #[test]
    fn many_cuts_never_add_up() {
        let index = index(20_000);
        let mut seed = 1u64;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as u32 % below
        };
        let mut kept = Vec::new();
        let mut at = 0;
        for _ in 0..80 {
            let start = at + 1 + random(100);
            let end = start + 2 + random(100);
            kept.push(start..end);
            at = end;
        }
        // Everything is behind a removed beginning.
        assert!(kept[0].start > 0 && at < index.len());
        for ticks in [2160, 2880, 1920] {
            let track = sound(ticks, 800.0, &[]);
            let half = ticks as f64 * TICK / 2.0;
            let out = stretches(&index, &track, &kept);
            assert_eq!(out.len(), kept.len());
            let mut end: Option<f64> = None;
            for (s, &(shift, done)) in out.iter().zip(&shifts(&index, &kept)) {
                assert!(!s.packets.is_empty() && s.extra.abs() <= half + 0.001, "{ticks}: {s:?}");
                let (a, b) = placed(&track, s, shift);
                if let Some(end) = end {
                    assert!((a - end).abs() <= TICK, "{ticks}: {a} {end}");
                }
                assert!((b - done).abs() <= half + 0.001, "{ticks}: {b} {done}");
                end = Some(b);
            }
        }
    }

    #[test]
    fn the_next_stretch_makes_up_for_the_one_before() {
        let index = index(100);
        let track = sound(2160, 4.0, &[]);
        let out = stretches(&index, &track, &[0..25, 50..100]);
        assert!((track.time(out[0].packets.end) - 1.008).abs() < 1e-9);
        assert!((track.time(out[1].packets.start) - 2.016).abs() < 1e-9);
        assert!((out[1].extra - 0.008).abs() < 1e-9);
        assert_eq!((out[0].from, out[1].to), (f64::NEG_INFINITY, f64::INFINITY));
        assert!(out[0].to > track.middle(out[0].packets.end - 1) && out[0].to < track.middle(out[0].packets.end));
    }

    #[test]
    fn holes_stay() {
        let index = index(500);
        // Inside the first stretch, and right before the cut at 4 s.
        let track = sound(2160, 20.0, &[(1000, 1500), (3500, 4000)]);
        let kept = [0..100, 150..400];
        let out = stretches(&index, &track, &kept);
        // All of a stretch moves alike.
        assert!(out[0].packets.clone().any(|i| i > 0 && track.time(i) - track.time(i - 1) > 0.4));
        assert_eq!(out[1].extra, 0.0);
        assert_eq!(out[1].packets.start, track.first_from(6.0));
        // Right behind a cut.
        let track = sound(2160, 20.0, &[(6000, 6500)]);
        let out = stretches(&index, &track, &kept);
        assert_eq!(out[1].extra, 0.0);
        assert!(placed(&track, &out[1], 2.0).0 > 4.4);
    }
}
