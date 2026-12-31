//! The list of the parts at the right: switch them on and off, jump to them, type or
//! nudge their times, and the totals.

use super::colors::Palette;
use super::toolbar::glyph;
use super::{CutApp, rows, time};
use crate::edit::{Origin, Part, SelectionMode};
use crate::i18n::{tr, trf};
use crate::icons;
use eframe::egui::{self, Align, Key, Layout, RichText, Sense, Ui, UiBuilder};

#[derive(Default)]
pub struct PartsUi {
    /// The time being typed: the part, whether it is its start, the text.
    pub(super) editing: Option<(usize, bool, String)>,
    /// The field was just opened.
    focus: bool,
    /// Scrolls to the selected part when it changes.
    shown: Option<usize>,
    /// The width the user gave the panel.
    pub(super) width: Option<f32>,
    /// Height of the totals area as last shown.
    totals_height: f32,
}

/// What a row was asked to do.
enum Action {
    Select(usize, u32),
    Toggle(usize),
    Delete(usize),
    Edit(usize, bool, String),
    Commit(usize, bool, String),
    CancelEdit,
}

impl CutApp {
    pub(super) fn parts_ui(&mut self, ui: &mut Ui) {
        ui.add(egui::Label::new(RichText::new(tr("Parts")).strong()).truncate());
        ui.separator();
        // In a low window the list and the totals share the room.
        let most = (ui.available_height() * 0.6).max(40.0);
        // The divider is painted here: the panel's own one stops at the side panel's margins.
        let across = ui.clip_rect().x_range();
        let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
        let frame = egui::Frame::NONE.inner_margin(egui::Margin { top: 9, bottom: 4, ..egui::Margin::ZERO });
        let totals = egui::Panel::bottom("parts_totals").resizable(false).show_separator_line(false).frame(frame).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("totals").max_height(most).min_scrolled_height(most).show(ui, |ui| {
                self.nudge_ui(ui);
                self.totals_ui(ui);
            });
        });
        let area = totals.response.rect;
        ui.painter().hline(across, area.top() + stroke.width / 2.0, stroke);
        // The panel is as high as its content was in the pass before.
        if (area.height() - self.parts_ui.totals_height).abs() > 0.5 {
            self.parts_ui.totals_height = area.height();
            rows::redo(ui.ctx());
        }
        let Some(doc) = &self.doc else { return };
        if doc.cuts.is_empty() {
            let text = if doc.cuts.mode() == SelectionMode::Keep {
                tr("No parts yet, so the whole recording is kept. Mark a start (I) and an end (O), then keep the part, or detect the commercials.")
            } else {
                tr("No parts yet. Mark a start (I) and an end (O), then remove the part, or detect the commercials.")
            };
            ui.add(egui::Label::new(RichText::new(text).weak()).wrap());
            return;
        }
        let palette = Palette::new(ui.visuals());
        let parts: Vec<Part> = doc.cuts.parts().to_vec();
        let selected = self.active_part();
        let scroll_to = if selected != self.parts_ui.shown { selected } else { None };
        self.parts_ui.shown = selected;
        let mut action = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).min_scrolled_height(20.0).show(ui, |ui| {
            for (i, part) in parts.iter().enumerate() {
                let response = self.part_row(ui, i, part, selected == Some(i), &palette, &mut action);
                if scroll_to == Some(i) {
                    response.scroll_to_me(None);
                }
            }
        });
        match action {
            Some(Action::Select(i, frame)) => {
                self.selected_part = Some(i);
                self.parts_ui.shown = Some(i);
                self.stop_play();
                self.seek(frame);
            }
            Some(Action::Toggle(i)) => self.toggle_part(i),
            Some(Action::Delete(i)) => {
                self.parts_ui.editing = None;
                self.delete_part(i);
            }
            Some(Action::Edit(i, start, text)) => {
                self.selected_part = Some(i);
                self.parts_ui.editing = Some((i, start, text));
                self.parts_ui.focus = true;
            }
            Some(Action::Commit(i, start, text)) => {
                self.parts_ui.editing = None;
                self.commit_time(i, start, &text);
            }
            Some(Action::CancelEdit) => self.parts_ui.editing = None,
            None => {}
        }
    }

    fn commit_time(&mut self, i: usize, start: bool, text: &str) {
        let Some(doc) = &self.doc else { return };
        match time::parse(text) {
            Some(target) => {
                let frame = time::boundary(&doc.index, target);
                if let Some(at) = self.move_edge(i, start, frame, false) {
                    self.seek(at);
                }
            }
            None => self.error(trf!("Not a time: {text} (use H:MM:SS.ss, seconds or #frame)", text)),
        }
    }

    fn part_row(&mut self, ui: &mut Ui, i: usize, part: &Part, selected: bool, palette: &Palette, action: &mut Option<Action>) -> egui::Response {
        let (start, end) = match &self.doc {
            Some(doc) => (time::of(&doc.index, part.start), time::of(&doc.index, part.end)),
            None => (0.0, 0.0),
        };
        let fill = if selected { palette.selection_fill } else { egui::Color32::TRANSPARENT };
        let stroke = if selected { egui::Stroke::new(1.0, palette.selection) } else { egui::Stroke::new(1.0, egui::Color32::TRANSPARENT) };
        let keeps = self.keeps();
        let number = self.doc.as_ref().and_then(|d| d.cuts.number(i)).map(|n| format!("{n}."));
        let row = ui.scope_builder(UiBuilder::new().id_salt(i).sense(Sense::click()), |ui| {
            egui::Frame::new().fill(fill).stroke(stroke).corner_radius(4.0).inner_margin(egui::Margin::symmetric(4, 3)).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let mut on = part.on;
                    let hint = if keeps { tr("Keep this part at export") } else { tr("Remove this part at export") };
                    if ui.checkbox(&mut on, "").on_hover_text(hint).changed() {
                        *action = Some(Action::Toggle(i));
                    }
                    self.time_cell(ui, i, true, part.start, start, action);
                    ui.label("\u{2013}");
                    self.time_cell(ui, i, false, part.end, end, action);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let trash = if icons::icons_shown() { icons::TRASH.to_owned() } else { "\u{d7}".to_owned() };
                        if ui.small_button(trash).on_hover_text(tr("Delete from the list")).clicked() {
                            *action = Some(Action::Delete(i));
                        }
                    });
                });
                ui.horizontal(|ui| {
                    ui.add_space(ui.spacing().icon_width + 4.0);
                    let (mark, name) = match part.origin {
                        Origin::Detected => (glyph::SCAN_SEARCH, tr("Detected")),
                        Origin::Manual => (glyph::HAND, tr("Manual")),
                    };
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let off = (!part.on).then(|| if keeps { tr("Removed") } else { tr("Kept") }.to_owned());
                    for text in [number, Some(time::format(end - start)), Some(icons::prefixed(mark, name)), off].into_iter().flatten() {
                        ui.add(egui::Label::new(RichText::new(text).small().weak()).truncate());
                    }
                });
            });
        });
        let response = row.response;
        if response.clicked() && action.is_none() {
            *action = Some(Action::Select(i, part.start));
        }
        response
    }

    /// The start or end time of a part: a click jumps to the part's start, a double click types a
    /// new time.
    fn time_cell(&mut self, ui: &mut Ui, i: usize, is_start: bool, frame: u32, seconds: f64, action: &mut Option<Action>) {
        if let Some((part, start, text)) = &mut self.parts_ui.editing
            && *part == i
            && *start == is_start
        {
            // Esc stays with the field, else egui drops the focus before it is seen.
            let filter = egui::EventFilter { horizontal_arrows: true, vertical_arrows: true, tab: false, escape: true };
            let response = ui.add(egui::TextEdit::singleline(text).desired_width(76.0).font(egui::TextStyle::Body).event_filter(filter));
            if self.parts_ui.focus {
                response.request_focus();
                self.parts_ui.focus = false;
            } else if response.has_focus() && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape)) {
                response.surrender_focus();
                *action = Some(Action::CancelEdit);
            } else if response.lost_focus() {
                *action = Some(Action::Commit(i, is_start, text.clone()));
            }
            return;
        }
        let text = time::format(seconds);
        let response = ui
            .add(egui::Label::new(text.as_str()).sense(Sense::click()).selectable(false))
            .on_hover_text(format!("#{frame}\n{}", tr("Double click to type a time")));
        if response.double_clicked() {
            *action = Some(Action::Edit(i, is_start, text));
        } else if response.clicked() {
            let part_start = self.doc.as_ref().and_then(|d| d.cuts.parts().get(i)).map_or(frame, |p| p.start);
            *action = Some(Action::Select(i, part_start));
        }
    }

    fn nudge_ui(&mut self, ui: &mut Ui) {
        if self.active_part().is_none() {
            return;
        }
        let mut nudge = None;
        ui.horizontal_wrapped(|ui| {
            for (start, name) in [(true, tr("Start")), (false, tr("End"))] {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.label(name);
                    for (by, label) in [(-1i64, "\u{2212}1"), (1, "+1")] {
                        if ui.button(label).on_hover_text(tr("Move by one frame")).clicked() {
                            nudge = Some((start, by));
                        }
                    }
                    ui.add_space(6.0);
                });
            }
        });
        if let Some((start, by)) = nudge {
            self.nudge(start, by);
        }
        // As much room below the buttons as above them.
        ui.add_space(2.0);
        ui.separator();
    }

    fn totals_ui(&mut self, ui: &mut Ui) {
        let Some(doc) = &self.doc else { return };
        let length = |ranges: &[std::ops::Range<u32>]| -> f64 {
            ranges.iter().map(|r| time::of(&doc.index, r.end) - time::of(&doc.index, r.start)).sum()
        };
        let kept = length(&doc.plan.kept);
        let removed = length(&doc.cuts.removed(doc.index.len()));
        egui::Grid::new("totals_grid").num_columns(2).spacing([10.0, 1.0]).show(ui, |ui| {
            for (name, value) in [
                (tr("Kept"), time::format(kept)),
                (tr("Removed"), time::format(removed)),
                (tr("Frames copied"), doc.plan.copied.to_string()),
                (tr("Frames re-encoded"), doc.plan.reencoded.to_string()),
            ] {
                ui.label(RichText::new(name).weak());
                ui.label(value);
                ui.end_row();
            }
        });
    }
}
