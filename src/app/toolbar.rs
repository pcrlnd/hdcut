//! The toolbar above the preview.

use super::menus::rich;
use super::player::cut_seconds_slider;
use super::rows::{self, Item};
use super::CutApp;
use crate::config::RemovedParts;
use crate::edit::SelectionMode;
use crate::i18n::tr;
use crate::icons;
use eframe::egui;

/// Lucide glyphs that icons.rs does not name.
pub(super) mod glyph {
    pub const SAVE: &str = "\u{e14d}";
    pub const UNDO: &str = "\u{e2a1}";
    pub const REDO: &str = "\u{e2a0}";
    pub const SCAN_SEARCH: &str = "\u{e537}";
    pub const CHEVRON_DOWN: &str = "\u{e06d}";
    pub const PAUSE: &str = "\u{e12e}";
    pub const SKIP: &str = "\u{e160}";
    pub const MARK_START: &str = "\u{e459}";
    pub const MARK_END: &str = "\u{e457}";
    pub const CHECK: &str = "\u{e06c}";
    pub const HAND: &str = "\u{e1d7}";
}

/// The id of the detector dropdown, so that debug screenshots can open it.
pub(super) fn detect_popup_id() -> egui::Id {
    egui::Id::unique("detect_menu")
}

/// A button that switches between two states (glyph, colour, text) and is as wide for both.
/// Returns whether it was clicked.
fn switch(ui: &mut egui::Ui, states: [(&str, egui::Color32, String); 2], second: bool, hover: &str) -> bool {
    let texts = states.map(|(glyph, color, text)| rich(glyph, color, &text, ui));
    let widest = texts
        .iter()
        .map(|t| t.clone().into_galley(ui, Some(egui::TextWrapMode::Extend), f32::INFINITY, egui::TextStyle::Button).size().x)
        .fold(0.0, f32::max);
    let size = egui::vec2(widest + 2.0 * ui.spacing().button_padding.x, 0.0);
    let [first, other] = texts;
    let button = egui::Button::new(if second { other } else { first }).min_size(size);
    ui.add(button).on_hover_text(hover).clicked()
}

impl CutApp {
    /// The toolbar panel.
    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        // Every button is an item of its own; those of a group wrap together.
        let items: [Item; 12] = std::array::from_fn(|key| Item { key, sep: matches!(key, 2 | 7 | 9 | 10), joined: matches!(key, 1 | 3..=6 | 8 | 11) });
        let style = rows::Style {
            frame: egui::Frame::side_top_panel(ui.style()).inner_margin(egui::Margin::symmetric(8, 4)),
            separator_line: true,
            row_h: ui.spacing().interact_size.y + 6.0,
            spacing: 4.0,
        };
        rows::panel(ui, egui::Panel::top("toolbar"), "toolbar", style, &items, |ui, key, _| self.tool(ui, key));
    }

    /// One item of the toolbar.
    fn tool(&mut self, ui: &mut egui::Ui, key: usize) {
        let tool = |ui: &mut egui::Ui, enabled: bool, glyph: &str, color, text: &str, hover: &str| {
            let button = egui::Button::new(rich(glyph, color, text, ui));
            let response = ui.add_enabled(enabled, button);
            if hover.is_empty() { response.clicked() } else { response.on_hover_text(hover).clicked() }
        };
        let has = self.doc.is_some();
        match key {
            0 => {
                if tool(ui, true, icons::FOLDER_OPEN, icons::AMBER, tr("Open"), "Ctrl+O") {
                    self.open_dialog();
                }
            }
            1 => {
                if tool(ui, has, icons::FILE_OUTPUT, icons::LIME, tr("Export"), "Ctrl+E") {
                    self.open_export();
                }
            }
            2 => {
                let keeps = self.keeps();
                let states = [
                    (icons::SCISSORS, icons::ROSE, tr("Selection: Remove").to_owned()),
                    (glyph::CHECK, icons::TEAL, tr("Selection: Keep").to_owned()),
                ];
                let hover = if keeps {
                    tr("The marked parts are kept, the rest is removed. Click to mark what to remove instead")
                } else {
                    tr("The marked parts are removed, the rest is kept. Click to mark what to keep instead")
                };
                if switch(ui, states, keeps, hover) {
                    self.set_selection_mode(if keeps { SelectionMode::Remove } else { SelectionMode::Keep });
                }
            }
            3 => {
                if tool(ui, has, glyph::MARK_START, icons::SKY, tr("Set start"), "I") {
                    self.set_mark_start(self.pos);
                }
            }
            4 => {
                if tool(ui, has, glyph::MARK_END, icons::SKY, tr("Set end"), "O") {
                    self.set_mark_end(self.pos);
                }
            }
            5 => {
                let removable = self.selection.is_some();
                if tool(ui, removable, icons::SCISSORS, icons::ROSE, tr("Remove part"), "Delete / X") {
                    self.remove_marked();
                }
            }
            6 => {
                let restorable = self.can_restore();
                let (icon, text) = if self.keeps() { (glyph::CHECK, tr("Keep part")) } else { (icons::ERASER, tr("Restore")) };
                if tool(ui, restorable, icon, icons::TEAL, text, "R") {
                    self.restore();
                }
            }
            7 => {
                let undo = self.doc.as_ref().and_then(|d| d.history.undo_kind());
                let hover = undo.map_or_else(|| "Ctrl+Z".to_owned(), |k| format!("{} (Ctrl+Z)", k.label()));
                if tool(ui, undo.is_some(), glyph::UNDO, icons::ORANGE, tr("Undo"), &hover) {
                    self.undo();
                }
            }
            8 => {
                let redo = self.doc.as_ref().and_then(|d| d.history.redo_kind());
                let hover = redo.map_or_else(|| "Ctrl+Y".to_owned(), |k| format!("{} (Ctrl+Y)", k.label()));
                if tool(ui, redo.is_some(), glyph::REDO, icons::ORANGE, tr("Redo"), &hover) {
                    self.redo();
                }
            }
            9 => self.detect_button(ui),
            10 => {
                let play = self.cfg.removed_parts == RemovedParts::Play;
                let states = [
                    (glyph::SKIP, icons::VIOLET, format!("{} {}", tr("Removed:"), tr("Skip"))),
                    (icons::PLAY, icons::GREEN, format!("{} {}", tr("Removed:"), tr("Play"))),
                ];
                let hover = if play {
                    tr("Playback plays the removed parts and labels them (S)")
                } else {
                    tr("Playback jumps over the removed parts (S)")
                };
                if switch(ui, states, play, hover) {
                    self.cfg.removed_parts = if play { RemovedParts::Skip } else { RemovedParts::Play };
                }
            }
            _ => {
                let text = rich(icons::SCISSORS, icons::GREEN, tr("Play around the cuts"), ui);
                self.around_cuts_button(ui, egui::Button::new(text));
                cut_seconds_slider(ui, &mut self.cfg.cut_preview_seconds);
            }
        }
    }

    fn detect_button(&mut self, ui: &mut egui::Ui) {
        let enabled = self.doc.is_some() && self.detecting.is_none();
        let mut job = egui::text::LayoutJob::default();
        let font = egui::TextStyle::Button.resolve(ui.style());
        let text = egui::Color32::PLACEHOLDER;
        let format = |color| egui::TextFormat::simple(font.clone(), color);
        if icons::icons_shown() {
            job.append(glyph::SCAN_SEARCH, 0.0, format(icons::icon_color(icons::YELLOW, text)));
            job.append(&format!("  {}  ", tr("Detect commercials")), 0.0, format(text));
            job.append(glyph::CHEVRON_DOWN, 0.0, format(text));
        } else {
            job.append(&format!("{}\u{2026}", tr("Detect commercials")), 0.0, format(text));
        }
        let response = ui.add_enabled(enabled, egui::Button::new(job)).on_hover_text(tr("Choose how to look for commercials (D: the last one again)"));
        let mut chosen = None;
        egui::Popup::menu(&response).id(detect_popup_id()).show(|ui| chosen = self.detector_menu(ui));
        if let Some(id) = chosen {
            self.start_detect(id);
        }
    }
}
