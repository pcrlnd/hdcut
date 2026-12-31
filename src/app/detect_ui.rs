//! Running a commercial detection: the list of detectors, progress in the message bar and putting
//! the result into the cut list as one undo step.

use super::{CutApp, time};
use crate::detect::{self, Found};
use crate::history::Kind;
use crate::i18n::{tr, trf};
use crate::icons;
use eframe::egui::{self, RichText};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Seconds.
const MIN_LEFTOVER: f64 = 10.0;

pub struct Detecting {
    name: &'static str,
    running: detect::Running,
}

impl Detecting {
    pub fn cancel(&self) {
        self.running.cancel.store(true, Ordering::Relaxed);
    }
}

/// The notes of the last detection, shown until dismissed.
pub struct Notes {
    summary: String,
    notes: Vec<String>,
}

impl CutApp {
    /// The menu entries: every detector with what it does; the one used last is marked. Returns
    /// the chosen one.
    pub(super) fn detector_menu(&mut self, ui: &mut egui::Ui) -> Option<&'static str> {
        let mut chosen = None;
        let last = detect::by_id(&self.detector_id()).id();
        ui.set_max_width(340.0);
        for detector in detect::all() {
            let checked = detector.id() == last;
            let title = if checked && icons::icons_shown() {
                format!("{}   \u{e06c}", detector.name())
            } else if checked {
                format!("{}   \u{2022}", detector.name())
            } else {
                detector.name().to_owned()
            };
            let mut job = egui::text::LayoutJob::default();
            let body = egui::TextStyle::Button.resolve(ui.style());
            let small = egui::TextStyle::Small.resolve(ui.style());
            job.append(&title, 0.0, egui::TextFormat::simple(body, ui.visuals().strong_text_color()));
            job.append(&format!("\n{}", detector.description()), 0.0, egui::TextFormat::simple(small, ui.visuals().weak_text_color()));
            job.wrap.max_width = 320.0;
            if ui.add(egui::Button::new(job).frame_when_inactive(false).wrap_mode(egui::TextWrapMode::Wrap).min_size(egui::vec2(320.0, 0.0))).clicked() {
                chosen = Some(detector.id());
                ui.close();
            }
        }
        chosen
    }

    /// The detector of D and the menu mark.
    pub(super) fn detector_id(&self) -> String {
        self.doc.as_ref().map_or_else(|| self.cfg.detector.clone(), |d| d.detector.clone())
    }

    pub(super) fn start_detect(&mut self, id: &str) {
        if self.detecting.is_some() || self.opening.is_some() {
            return;
        }
        let Some(doc) = &self.doc else { return };
        let Some(tools) = self.tools.clone() else {
            self.error(tr("Tools were not found"));
            self.message_download = true;
            return;
        };
        let detector = detect::by_id(id);
        let running = detect::start(detector, tools, doc.media.clone(), doc.index.clone(), self.cfg.video_decoding);
        self.cfg.detector = detector.id().to_owned();
        if let Some(doc) = &mut self.doc {
            doc.detector = detector.id().to_owned();
        }
        self.notes = None;
        self.detecting = Some(Detecting { name: detector.name(), running });
    }

    pub(super) fn poll_detect(&mut self) {
        let Some(job) = &self.detecting else { return };
        // The result changes the list: not under a drag.
        if self.timeline.dragging() {
            self.ctx.request_repaint_after(Duration::from_millis(200));
            return;
        }
        let result = match job.running.rx.try_recv() {
            Ok(result) => result,
            Err(crossbeam_channel::TryRecvError::Empty) => {
                self.ctx.request_repaint_after(Duration::from_millis(200));
                return;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err(tr("The detection stopped unexpectedly").to_owned()),
        };
        self.detecting = None;
        match result {
            Ok(found) => self.apply_found(found),
            Err(e) if e == detect::CANCELLED => self.info(tr("Detection cancelled")),
            Err(e) => self.error(trf!("Detection failed: {error}", error = e)),
        }
    }

    fn apply_found(&mut self, found: Found) {
        let Some(doc) = &self.doc else { return };
        let seconds: f64 = found.parts.iter().map(|&(a, b)| time::of(&doc.index, b) - time::of(&doc.index, a)).sum();
        let count = found.parts.len();
        // What a manual part leaves of a found range is dropped when shorter than this.
        let min_frames = (MIN_LEFTOVER / doc.index.frame_duration()).round() as u32;
        let total = doc.index.len();
        let summary = if count == 0 {
            tr("No commercials were found").to_owned()
        } else {
            trf!("Found {count} parts, {time} in total", count, time = time::format(seconds))
        };
        // An empty result leaves the parts of an earlier run alone.
        if count > 0 {
            self.edit(Kind::Detect, |c| c.replace_detected(found.parts, min_frames, total));
            self.selected_part = None;
        }
        self.info(summary.clone());
        self.notes = (!found.notes.is_empty()).then_some(Notes { summary, notes: found.notes });
    }

    /// The message bar while a detection runs; a `message` (and whether it is an error) takes the
    /// place of the progress text while it lasts.
    pub(super) fn detect_status(&mut self, ui: &mut egui::Ui, message: Option<(&str, bool)>) {
        let Some(job) = &self.detecting else { return };
        let fraction = job.running.progress.load(Ordering::Relaxed).min(1000) as f32 / 1000.0;
        let text = trf!("Detecting commercials ({name})\u{2026}", name = job.name);
        let cancel: &AtomicBool = &job.running.cancel;
        if ui.small_button(tr("Cancel")).clicked() {
            cancel.store(true, Ordering::Relaxed);
        }
        ui.add(egui::ProgressBar::new(fraction).desired_width(160.0).desired_height(14.0).show_percentage());
        match message {
            Some((message, is_error)) => {
                let color = if is_error { ui.visuals().error_fg_color } else { ui.visuals().text_color() };
                ui.add(egui::Label::new(RichText::new(message).color(color)).truncate()).on_hover_text(message);
            }
            None => {
                ui.add(egui::Label::new(text).truncate());
            }
        }
    }

    pub(super) fn notes_ui(&mut self, ctx: &egui::Context) {
        let Some(notes) = &self.notes else { return };
        let mut open = true;
        let mut close = false;
        super::windows::window_new(ctx, icons::prefixed(icons::INFO, tr("Detection result")), true)
            .collapsible(false)
            .title_frame(super::windows::title_frame(ctx))
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.set_max_width(420.0_f32.min(ctx.content_rect().width() - 40.0));
                ui.label(RichText::new(&notes.summary).strong());
                ui.add_space(4.0);
                egui::ScrollArea::vertical().max_height(ctx.content_rect().height() * 0.5).show(ui, |ui| {
                    for note in &notes.notes {
                        ui.add(egui::Label::new(note.as_str()).wrap());
                    }
                });
                ui.add_space(6.0);
                close = ui.button(tr("Close")).clicked();
            });
        if !open || close {
            self.notes = None;
        }
    }
}
