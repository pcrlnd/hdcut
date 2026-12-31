//! Undo history of the parts: snapshots taken before each change, with consecutive changes of
//! the same kind merged into one step while they are part of one gesture.

#![allow(dead_code)] // used by later modules

use crate::i18n::{tr, trf};
use std::time::{Duration, Instant};

/// Most steps kept.
pub const LIMIT: usize = 200;
/// Changes of the same kind closer together than this are one step.
pub const MERGE: Duration = Duration::from_secs(1);

/// What a step did (also the text of "Undo ..." / "Redo ...").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Marked a range as removed.
    Remove,
    /// Took a removed range back.
    Restore,
    /// Marked a part as one to keep.
    Keep,
    /// Moved an edge of part `n` (0-based): keys, drag.
    Adjust(usize),
    /// Took every part out of the list.
    Clear,
    /// Added the parts a commercial detector found.
    Detect,
    /// Changed what the parts are: what to remove or what to keep.
    Mode,
}

impl Kind {
    pub fn label(self) -> String {
        match self {
            Kind::Remove => tr("remove part").to_owned(),
            Kind::Restore => tr("restore part").to_owned(),
            Kind::Keep => tr("keep part").to_owned(),
            Kind::Adjust(k) => trf!("adjust part {number}", number = k + 1),
            Kind::Clear => tr("clear all parts").to_owned(),
            Kind::Detect => tr("detect commercials").to_owned(),
            Kind::Mode => tr("change selection mode").to_owned(),
        }
    }
}

struct Step<T> {
    /// The state to go back to (undo stack) or forward to (redo stack).
    state: T,
    kind: Kind,
}

/// The group the last recorded change belongs to.
struct Group {
    kind: Kind,
    at: Instant,
    /// Merges whatever the time (a drag in progress).
    held: bool,
}

pub struct History<T> {
    undo: Vec<Step<T>>,
    redo: Vec<Step<T>>,
    group: Option<Group>,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self { undo: Vec::new(), redo: Vec::new(), group: None }
    }
}

impl<T: Clone + PartialEq> History<T> {
    /// Call with the state *before* a change. A change of the same kind as the previous one, less than
    /// `MERGE` after it (or any time after it while `held`, e.g. during a drag), joins the previous step.
    pub fn record(&mut self, kind: Kind, now: Instant, before: &T, held: bool) {
        if let Some(g) = &mut self.group {
            if g.kind == kind && (g.held || now.saturating_duration_since(g.at) < MERGE) {
                g.at = now;
                g.held = g.held || held;
                return;
            }
        }
        self.push(kind, before);
        self.group = Some(Group { kind, at: now, held });
    }

    /// A change that is always a step of its own.
    pub fn record_new(&mut self, kind: Kind, before: &T) {
        self.push(kind, before);
        self.group = None;
    }

    fn push(&mut self, kind: Kind, before: &T) {
        self.redo.clear();
        self.undo.push(Step { state: before.clone(), kind });
        if self.undo.len() > LIMIT {
            self.undo.remove(0);
        }
    }

    /// Ends the current group: the next change is a new step (end of a drag, a different action).
    pub fn break_group(&mut self) {
        self.group = None;
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.group = None;
    }

    pub fn undo_kind(&self) -> Option<Kind> {
        self.undo.last().map(|s| s.kind)
    }

    pub fn redo_kind(&self) -> Option<Kind> {
        self.redo.last().map(|s| s.kind)
    }

    /// Steps back from `current`; returns the state to restore. Steps that would change nothing are skipped.
    pub fn undo(&mut self, current: &T) -> Option<(T, Kind)> {
        self.group = None;
        while let Some(step) = self.undo.pop() {
            if step.state == *current {
                continue;
            }
            self.redo.push(Step { state: current.clone(), kind: step.kind });
            return Some((step.state, step.kind));
        }
        None
    }

    /// Steps forward from `current`; returns the state to restore.
    pub fn redo(&mut self, current: &T) -> Option<(T, Kind)> {
        self.group = None;
        while let Some(step) = self.redo.pop() {
            if step.state == *current {
                continue;
            }
            self.undo.push(Step { state: current.clone(), kind: step.kind });
            return Some((step.state, step.kind));
        }
        None
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64, base: Instant) -> Instant {
        base + Duration::from_millis(ms)
    }

    #[test]
    fn undo_and_redo_walk_the_states() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Remove, &0);
        h.record_new(Kind::Clear, &1);
        assert_eq!(h.undo_kind(), Some(Kind::Clear));
        assert_eq!(h.undo(&2), Some((1, Kind::Clear)));
        assert_eq!(h.undo(&1), Some((0, Kind::Remove)));
        assert_eq!(h.undo(&0), None);
        assert_eq!(h.redo_kind(), Some(Kind::Remove));
        assert_eq!(h.redo(&0), Some((1, Kind::Remove)));
        assert_eq!(h.redo(&1), Some((2, Kind::Clear)));
        assert_eq!(h.redo(&2), None);
        assert!(h.can_undo() && !h.can_redo());
    }

    #[test]
    fn a_new_change_clears_redo() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Remove, &0);
        h.undo(&1);
        assert!(h.can_redo());
        h.record_new(Kind::Restore, &0);
        assert!(!h.can_redo());
    }

    #[test]
    fn same_kind_within_a_second_is_one_step() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Adjust(1), at(0, t), &0, false);
        h.record(Kind::Adjust(1), at(500, t), &1, false);
        h.record(Kind::Adjust(1), at(1200, t), &2, false); // 700 ms after the previous one
        assert_eq!(h.undo(&3), Some((0, Kind::Adjust(1))));
        assert_eq!(h.undo(&0), None);
    }

    #[test]
    fn pause_or_other_kind_starts_a_new_step() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Adjust(1), at(0, t), &0, false);
        h.record(Kind::Adjust(1), at(1500, t), &1, false);
        h.record(Kind::Adjust(2), at(1600, t), &2, false);
        h.record(Kind::Restore, at(1700, t), &3, false);
        assert_eq!(h.undo(&4), Some((3, Kind::Restore)));
        assert_eq!(h.undo(&3), Some((2, Kind::Adjust(2))));
        assert_eq!(h.undo(&2), Some((1, Kind::Adjust(1))));
        assert_eq!(h.undo(&1), Some((0, Kind::Adjust(1))));
    }

    #[test]
    fn held_gestures_merge_until_broken() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Restore, at(0, t), &0, true);
        h.record(Kind::Restore, at(5000, t), &1, true);
        h.break_group();
        h.record(Kind::Restore, at(5100, t), &2, false);
        assert_eq!(h.undo(&3), Some((2, Kind::Restore)));
        assert_eq!(h.undo(&2), Some((0, Kind::Restore)));
        assert_eq!(h.undo(&0), None);
    }

    #[test]
    fn record_new_never_merges() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record_new(Kind::Detect, &0);
        h.record(Kind::Detect, at(10, t), &1, false);
        h.record_new(Kind::Detect, &2);
        h.record_new(Kind::Detect, &3);
        let mut n = 0;
        let mut cur = 4;
        while let Some((s, _)) = h.undo(&cur) {
            cur = s;
            n += 1;
        }
        assert_eq!(n, 4);
    }

    #[test]
    fn undo_ends_the_group() {
        let t = Instant::now();
        let mut h = History::<i32>::default();
        h.record(Kind::Adjust(0), at(0, t), &0, false);
        h.undo(&1);
        h.redo(&0);
        h.record(Kind::Adjust(0), at(100, t), &1, false);
        assert_eq!(h.undo(&2), Some((1, Kind::Adjust(0))));
    }

    #[test]
    fn steps_that_change_nothing_are_skipped() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Remove, &0);
        h.record_new(Kind::Detect, &1);
        assert_eq!(h.undo(&1), Some((0, Kind::Remove)));
    }

    #[test]
    fn limit_drops_the_oldest() {
        let mut h = History::<usize>::default();
        for i in 0..LIMIT + 50 {
            h.record_new(Kind::Remove, &i);
        }
        let mut cur = LIMIT + 50;
        let mut n = 0;
        let mut last = 0;
        while let Some((s, _)) = h.undo(&cur) {
            cur = s;
            last = s;
            n += 1;
        }
        assert_eq!(n, LIMIT);
        assert_eq!(last, 50);
    }

    #[test]
    fn clear_forgets_everything() {
        let mut h = History::<i32>::default();
        h.record_new(Kind::Remove, &0);
        h.undo(&1);
        h.clear();
        assert!(!h.can_undo() && !h.can_redo());
        assert_eq!(h.undo(&0), None);
    }

    #[test]
    fn labels() {
        assert_eq!(Kind::Adjust(1).label(), "adjust part 2");
        assert_eq!(Kind::Remove.label(), "remove part");
    }
}
