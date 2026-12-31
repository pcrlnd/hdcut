//! Changing the parts: the marks, the operations on parts and undo/redo. Every change of
//! the cut list goes through here, so that it is in the history and the plan follows it.

use super::{CutApp, Document};
use crate::edit::{CutList, Origin, SelectionMode};
use crate::history::Kind;
use crate::i18n::{tr, trf};
use std::ops::Range;
use std::time::Instant;

/// The start and end marks that are waiting to become a part.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Marks {
    pub start: Option<u32>,
    /// Exclusive.
    pub end: Option<u32>,
}

impl Marks {
    /// Sets the start at `frame`; an end at or before it is dropped.
    pub fn set_start(&mut self, frame: u32) {
        self.start = Some(frame);
        if self.end.is_some_and(|e| e <= frame) {
            self.end = None;
        }
    }

    /// Ends the range after `frame` (that frame is included); a start past it is dropped.
    pub fn set_end(&mut self, frame: u32) {
        let end = frame.saturating_add(1);
        self.end = Some(end);
        if self.start.is_some_and(|s| s >= end) {
            self.start = None;
        }
    }

    pub fn range(&self) -> Option<Range<u32>> {
        match (self.start, self.end) {
            (Some(s), Some(e)) if s < e => Some(s..e),
            _ => None,
        }
    }
}

impl Document {
    /// Recomputes what follows from the cut list.
    pub fn replan(&mut self) {
        self.plan = crate::plan::plan(&self.index, &self.cuts);
    }

    pub fn dirty(&self) -> bool {
        // Two empty lists differ only in the mode: nothing to save.
        self.cuts != self.saved && !(self.cuts.is_empty() && self.saved.is_empty())
    }
}

impl CutApp {
    /// Applies `change` as a history step of its own. Returns whether it changed anything.
    pub(super) fn edit(&mut self, kind: Kind, change: impl FnOnce(&mut CutList)) -> bool {
        let Some(doc) = &mut self.doc else { return false };
        let before = doc.cuts.clone();
        change(&mut doc.cuts);
        if doc.cuts == before {
            return false;
        }
        doc.history.record_new(kind, &before);
        doc.replan();
        self.list_changed();
        true
    }

    /// Like `edit`, but changes of one gesture (`held`: a drag) or in quick succession are one step.
    pub(super) fn edit_merged(&mut self, kind: Kind, held: bool, change: impl FnOnce(&mut CutList)) {
        let Some(doc) = &mut self.doc else { return };
        let before = doc.cuts.clone();
        change(&mut doc.cuts);
        if doc.cuts != before {
            doc.history.record(kind, Instant::now(), &before, held);
            doc.replan();
        }
    }

    /// Drops what names a part by its place in the list. Moving an edge keeps the places.
    fn list_changed(&mut self) {
        self.parts_ui.editing = None;
        self.timeline.drop_edge();
    }

    pub(super) fn undo(&mut self) {
        let Some(doc) = &mut self.doc else { return };
        let Some((cuts, kind)) = doc.history.undo(&doc.cuts) else { return };
        doc.cuts = cuts;
        doc.replan();
        self.selected_part = None;
        self.list_changed();
        self.info(trf!("Undone: {what}", what = kind.label()));
    }

    pub(super) fn redo(&mut self) {
        let Some(doc) = &mut self.doc else { return };
        let Some((cuts, kind)) = doc.history.redo(&doc.cuts) else { return };
        doc.cuts = cuts;
        doc.replan();
        self.selected_part = None;
        self.list_changed();
        self.info(trf!("Redone: {what}", what = kind.label()));
    }

    fn marks_changed(&mut self) {
        self.selection = self.marks.range();
    }

    pub(super) fn set_mark_start(&mut self, frame: u32) {
        if self.doc.is_some() {
            self.marks.set_start(frame);
            self.marks_changed();
        }
    }

    pub(super) fn set_mark_end(&mut self, frame: u32) {
        if self.doc.is_some() {
            self.marks.set_end(frame);
            self.marks_changed();
        }
    }

    pub(super) fn set_marks(&mut self, range: Range<u32>) {
        self.marks = Marks { start: Some(range.start), end: Some(range.end) };
        self.marks_changed();
    }

    pub(super) fn clear_marks(&mut self) {
        self.marks = Marks::default();
        self.marks_changed();
    }

    /// Whether the parts are what gets removed or what is kept: of the open video, else of the
    /// next one.
    pub(super) fn selection_mode(&self) -> SelectionMode {
        self.doc.as_ref().map_or(self.cfg.selection_mode, |d| d.cuts.mode())
    }

    pub(super) fn keeps(&self) -> bool {
        self.selection_mode() == SelectionMode::Keep
    }

    pub(super) fn set_selection_mode(&mut self, mode: SelectionMode) {
        self.cfg.selection_mode = mode;
        let Some(total) = self.doc.as_ref().map(|d| d.index.len()) else { return };
        if self.edit(Kind::Mode, |c| c.set_mode(mode, total)) {
            self.selected_part = None;
        }
    }

    /// Marks `range` as removed. In Remove mode the part it became is selected.
    fn remove_range(&mut self, range: Range<u32>) {
        if self.keeps() {
            let Some(total) = self.doc.as_ref().map(|d| d.index.len()) else { return };
            self.edit(Kind::Remove, |c| c.drop_range(range.start, range.end, total));
            self.selected_part = None;
        } else {
            let mut at = None;
            self.edit(Kind::Remove, |c| at = c.add(range.start, range.end, Origin::Manual));
            self.selected_part = at;
        }
        self.clear_marks();
    }

    /// Marks `range` as a part to keep (Keep mode) and selects the part it became.
    fn add_kept(&mut self, range: Range<u32>) {
        let mut at = None;
        self.edit(Kind::Keep, |c| at = c.add(range.start, range.end, Origin::Manual));
        self.selected_part = at;
        self.clear_marks();
    }

    /// The part the keys and nudge buttons work on: the selected one.
    pub(super) fn active_part(&self) -> Option<usize> {
        let len = self.doc.as_ref()?.cuts.len();
        self.selected_part.filter(|&i| i < len)
    }

    /// The switched-off part that is meant without marks: the selected one, else the one at the
    /// position.
    fn off_part(&self) -> Option<usize> {
        let doc = self.doc.as_ref()?;
        self.active_part().or_else(|| doc.cuts.part_at(self.pos)).filter(|&i| !doc.cuts.parts()[i].on)
    }

    /// Remove part: cuts the marked range, else (Remove mode) switches a switched off part back on.
    pub(super) fn remove_marked(&mut self) {
        if let Some(range) = self.selection.clone() {
            self.remove_range(range);
            return;
        }
        if self.doc.is_none() {
            return;
        }
        match self.off_part().filter(|_| !self.keeps()) {
            Some(i) => {
                self.edit(Kind::Remove, |c| c.toggle(i));
            }
            None => self.info(tr("Mark a start and an end first (I and O)")),
        }
    }

    /// Delete and X: cuts the marked range, else takes the selected part out of the list.
    pub(super) fn delete_key(&mut self) {
        if self.selection.is_some() {
            self.remove_marked();
        } else if let Some(i) = self.active_part() {
            self.delete_part(i);
        } else {
            self.info(tr("Mark a start and an end first (I and O)"));
        }
    }

    pub(super) fn can_restore(&self) -> bool {
        let Some(doc) = &self.doc else { return false };
        if self.keeps() {
            return self.selection.is_some() || self.off_part().is_some();
        }
        match &self.selection {
            Some(r) => doc.cuts.parts().iter().any(|p| p.start < r.end && p.end > r.start),
            None => self.active_part().is_some() || doc.cuts.part_at(self.pos).is_some(),
        }
    }

    /// Remove mode: takes the marked range out of all parts, else the selected part or the one at
    /// the position. Keep mode: keeps the marked range, else switches a switched off part back on.
    pub(super) fn restore(&mut self) {
        if self.keeps() {
            if let Some(r) = self.selection.clone() {
                self.add_kept(r);
            } else if let Some(i) = self.off_part() {
                self.toggle_part(i);
            } else {
                self.info(tr("Mark a start and an end first (I and O)"));
            }
        } else if let Some(r) = self.selection.clone() {
            self.edit(Kind::Restore, |c| c.keep_range(r.start, r.end));
            self.selected_part = None;
            self.clear_marks();
        } else if let Some(i) = self.doc.as_ref().and_then(|d| d.cuts.part_at(self.pos)).or_else(|| self.active_part()) {
            self.delete_part(i);
        }
    }

    pub(super) fn delete_part(&mut self, i: usize) {
        let kind = if self.keeps() { Kind::Remove } else { Kind::Restore };
        self.edit(kind, |c| c.remove(i));
        self.selected_part = None;
    }

    pub(super) fn toggle_part(&mut self, i: usize) {
        let on = self.doc.as_ref().is_some_and(|d| d.cuts.parts().get(i).is_some_and(|p| p.on));
        let kind = match (on, self.keeps()) {
            (true, false) => Kind::Restore,
            (false, true) => Kind::Keep,
            (true, true) | (false, false) => Kind::Remove,
        };
        self.edit(kind, |c| c.toggle(i));
    }

    /// Moves the start or the (exclusive) end of part `i` to `frame`; returns where it is then.
    pub(super) fn move_edge(&mut self, i: usize, start: bool, frame: u32, held: bool) -> Option<u32> {
        let len = self.doc.as_ref()?.index.len();
        self.edit_merged(Kind::Adjust(i), held, |c| {
            if start {
                c.set_start(i, frame);
            } else {
                c.set_end(i, frame.min(len));
            }
        });
        let part = self.doc.as_ref()?.cuts.parts().get(i)?;
        Some(if start { part.start } else { part.end })
    }

    /// The nudge buttons: moves an edge of the selected part and shows the frame there.
    pub(super) fn nudge(&mut self, start: bool, by: i64) {
        let Some(i) = self.active_part() else { return };
        let Some(part) = self.doc.as_ref().and_then(|d| d.cuts.parts().get(i).copied()) else { return };
        let at = if start { part.start } else { part.end };
        let to = (at as i64 + by).clamp(0, u32::MAX as i64) as u32;
        if let Some(frame) = self.move_edge(i, start, to, false) {
            self.seek(frame);
        }
    }

    pub(super) fn clear_parts(&mut self) {
        self.edit(Kind::Clear, CutList::clear);
        self.selected_part = None;
    }

    /// The previous (`forward` false) or next I frame.
    pub(super) fn jump_key(&mut self, forward: bool) {
        let Some(doc) = &self.doc else { return };
        let keys = &doc.keys;
        let to = if forward {
            keys.get(keys.partition_point(|&k| k <= self.pos)).copied()
        } else {
            keys.partition_point(|&k| k < self.pos).checked_sub(1).map(|i| keys[i])
        };
        if let Some(to) = to {
            self.stop_play();
            self.seek(to);
        }
    }

    /// The previous or next start or end of a part.
    pub(super) fn jump_edge(&mut self, forward: bool) {
        let Some(doc) = &self.doc else { return };
        let to = if forward { doc.cuts.next_edge(self.pos) } else { doc.cuts.prev_edge(self.pos) };
        if let Some(to) = to {
            self.stop_play();
            self.seek(to);
        }
    }

    /// One second or ten: whole frames of the video's frame rate.
    pub(super) fn step_seconds(&mut self, seconds: f64) {
        if let Some(doc) = &self.doc {
            let frames = (seconds / doc.index.frame_duration()).round() as i64;
            self.step(frames);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks() {
        let mut m = Marks::default();
        m.set_end(20);
        assert_eq!((m.range(), m.end), (None, Some(21)));
        m.set_start(10);
        assert_eq!(m.range(), Some(10..21));
        m.set_start(10);
        m.set_end(10);
        assert_eq!(m.range(), Some(10..11));
        m.set_start(30);
        assert_eq!((m.start, m.end), (Some(30), None));
        m.set_end(5);
        assert_eq!((m.start, m.end), (None, Some(6)));
    }
}
