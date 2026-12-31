//! The toolbar above the preview.

use super::menus::rich;
use super::rows::{self, Item};
use super::CutApp;
use crate::config::RemovedParts;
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

impl CutApp {
    /// The toolbar panel.
    pub(super) fn toolbar(&mut self, ui: &mut egui::Ui) {
        // Every button is an item of its own; those of a group wrap together.
        let items: [Item; 10] = std::array::from_fn(|key| Item { key, sep: matches!(key, 2 | 6 | 8 | 9), joined: matches!(key, 1 | 3..=5 | 7) });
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
                if tool(ui, has, glyph::MARK_START, icons::SKY, tr("Set start"), "I") {
                    self.set_mark_start(self.pos);
                }
            }
            3 => {
                if tool(ui, has, glyph::MARK_END, icons::SKY, tr("Set end"), "O") {
                    self.set_mark_end(self.pos);
                }
            }
            4 => {
                let removable = self.selection.is_some();
                if tool(ui, removable, icons::SCISSORS, icons::ROSE, tr("Remove part"), "Delete / X") {
                    self.remove_marked();
                }
            }
            5 => {
                let restorable = self.can_restore();
                if tool(ui, restorable, icons::ERASER, icons::TEAL, tr("Restore"), "R") {
                    self.restore();
                }
            }
            6 => {
                let undo = self.doc.as_ref().and_then(|d| d.history.undo_kind());
                let hover = undo.map_or_else(|| "Ctrl+Z".to_owned(), |k| format!("{} (Ctrl+Z)", k.label()));
                if tool(ui, undo.is_some(), glyph::UNDO, icons::ORANGE, tr("Undo"), &hover) {
                    self.undo();
                }
            }
            7 => {
                let redo = self.doc.as_ref().and_then(|d| d.history.redo_kind());
                let hover = redo.map_or_else(|| "Ctrl+Y".to_owned(), |k| format!("{} (Ctrl+Y)", k.label()));
                if tool(ui, redo.is_some(), glyph::REDO, icons::ORANGE, tr("Redo"), &hover) {
                    self.redo();
                }
            }
            8 => self.detect_button(ui),
            _ => {
                ui.label(tr("Removed:"));
                let skip = rich(glyph::SKIP, icons::VIOLET, tr("Skip"), ui);
                ui.selectable_value(&mut self.cfg.removed_parts, RemovedParts::Skip, skip)
                    .on_hover_text(tr("Playback jumps over the removed parts (S)"));
                let play = rich(icons::PLAY, icons::GREEN, tr("Play"), ui);
                ui.selectable_value(&mut self.cfg.removed_parts, RemovedParts::Play, play)
                    .on_hover_text(tr("Playback plays the removed parts and labels them (S)"));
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
