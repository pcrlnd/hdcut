//! Keyboard shortcuts. The list in the Shortcuts window (windows.rs) follows this.

use super::CutApp;
use crate::config::RemovedParts;
use crate::i18n::tr;
use eframe::egui::{self, Key, Modifiers};

/// Whether the editing keys, Esc included, act: not under an open window, and not while a menu or
/// dropdown is open (it takes Esc itself). Asked before the frame draws, so a menu that this
/// frame's Esc closes still counts as open.
fn editing_keys_act(ctx: &egui::Context, window_open: bool) -> bool {
    !window_open && !egui::Popup::is_any_open(ctx)
}

impl CutApp {
    pub(super) fn handle_keys(&mut self, ctx: &egui::Context) {
        // Text fields keep their keys; a question on the screen waits for its answer.
        if ctx.egui_wants_keyboard_input() || self.pending.is_some() {
            return;
        }
        // Shift and Alt are ignored by `consume_key` unless asked for, so the longer
        // combinations come first.
        let pressed = |modifiers: Modifiers, key: Key| ctx.input_mut(|i| i.consume_key(modifiers, key));
        let ctrl = Modifiers::COMMAND;
        let shift = Modifiers::SHIFT;
        let none = Modifiers::NONE;
        let ctrl_shift = ctrl | shift;

        if pressed(ctrl, Key::O) {
            self.open_dialog();
        }
        if pressed(none, Key::F1) {
            self.show_shortcuts = !self.show_shortcuts;
        }
        // Esc closes an open window before anything else (an open menu takes it first).
        if self.window_open() && !egui::Popup::is_any_open(ctx) && pressed(none, Key::Escape) {
            self.close_top_window();
        }
        if self.doc.is_none() || self.opening.is_some() {
            return;
        }
        if pressed(ctrl_shift, Key::S) {
            self.save_project_as();
        }
        if pressed(ctrl, Key::S) {
            self.save_project();
        }
        if pressed(ctrl, Key::E) {
            self.open_export();
        }
        // The export window covers the editor.
        if self.export.is_open() {
            return;
        }
        if pressed(none, Key::Space) {
            self.toggle_play();
        }
        if pressed(shift, Key::C) {
            self.play_around_cuts(true);
        }
        if pressed(none, Key::C) {
            self.play_around_cuts(false);
        }
        for (key, sign) in [(Key::ArrowLeft, -1i64), (Key::ArrowRight, 1)] {
            if pressed(ctrl, key) {
                self.step_seconds(10.0 * sign as f64);
            }
            if pressed(shift, key) {
                self.step_seconds(sign as f64);
            }
            if pressed(none, key) {
                self.step(sign);
            }
        }
        if pressed(none, Key::ArrowUp) {
            self.jump_key(false);
        }
        if pressed(none, Key::ArrowDown) {
            self.jump_key(true);
        }
        if pressed(none, Key::PageUp) {
            self.jump_edge(false);
        }
        if pressed(none, Key::PageDown) {
            self.jump_edge(true);
        }
        if pressed(none, Key::Home) {
            self.stop_play();
            self.seek(0);
        }
        if pressed(none, Key::End) {
            self.stop_play();
            self.seek(u32::MAX);
        }
        let zoom_in = pressed(none, Key::Plus) || pressed(none, Key::Equals);
        let zoom_out = pressed(none, Key::Minus);
        if zoom_in {
            self.zoom_timeline(1.5);
        }
        if zoom_out {
            self.zoom_timeline(1.0 / 1.5);
        }
        if pressed(none, Key::F) {
            self.timeline.fit();
        }
        if pressed(none, Key::M) {
            self.toggle_mute();
        }
        if pressed(none, Key::S) {
            self.toggle_skip();
        }
        if !editing_keys_act(ctx, self.window_open()) {
            return;
        }
        if pressed(ctrl_shift, Key::Z) || pressed(ctrl, Key::Y) {
            self.redo();
        }
        if pressed(ctrl, Key::Z) {
            self.undo();
        }
        if pressed(none, Key::I) {
            self.set_mark_start(self.pos);
        }
        if pressed(none, Key::O) {
            self.set_mark_end(self.pos);
        }
        if pressed(none, Key::Delete) || pressed(none, Key::X) {
            self.delete_key();
        }
        if pressed(none, Key::R) {
            self.restore();
        }
        if pressed(none, Key::Escape) {
            self.clear_marks();
            self.selected_part = None;
        }
        if pressed(none, Key::D) {
            let last = self.detector_id();
            self.start_detect(&last);
        }
    }

    pub(super) fn zoom_timeline(&mut self, factor: f64) {
        if let Some(doc) = &self.doc {
            self.timeline.zoom(factor, self.pos, doc.index.len());
        }
    }

    pub(super) fn toggle_skip(&mut self) {
        let (next, text) = match self.cfg.removed_parts {
            RemovedParts::Skip => (RemovedParts::Play, tr("Playback plays the removed parts and labels them (S)")),
            RemovedParts::Play => (RemovedParts::Skip, tr("Playback jumps over the removed parts (S)")),
        };
        self.cfg.removed_parts = next;
        self.info(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One frame as in the app: the keys first, then a button with a context menu. Returns
    /// whether the editing keys act and whether Esc was left for the menu.
    fn frame(ctx: &egui::Context, events: Vec<egui::Event>, open: bool) -> (bool, bool) {
        let raw = egui::RawInput { events, ..Default::default() };
        let mut seen = (false, false);
        let mut out = ctx.run_ui(raw, |ui| {
            seen = (editing_keys_act(ui.ctx(), false), ui.input(|i| i.key_pressed(Key::Escape)));
            let button = ui.button("x");
            let id = egui::Popup::default_response_id(&button);
            if open {
                egui::Popup::open_id(ui.ctx(), id);
            }
            egui::Popup::menu(&button).show(|ui| ui.label("entry"));
        });
        out.textures_delta.clear();
        seen
    }

    #[test]
    fn esc_that_closes_a_menu_is_not_an_editing_key() {
        let ctx = egui::Context::default();
        assert!(frame(&ctx, vec![], false).0);
        frame(&ctx, vec![], true);
        assert!(!frame(&ctx, vec![], false).0);
        let esc = egui::Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        assert_eq!(frame(&ctx, vec![esc], false), (false, true));
        assert!(frame(&ctx, vec![], false).0);
    }
}
