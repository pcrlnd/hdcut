//! The video picture of the built-in player, with the label of the removed parts, or the note
//! that mpv shows the video.

use super::CutApp;
use crate::config::VideoPlayer;
use crate::i18n::tr;
use crate::icons;
use eframe::egui::{self, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, StrokeKind, TextureOptions, Ui, UiBuilder, pos2, vec2};
use std::sync::Arc;

const REMOVED: Color32 = Color32::from_rgb(229, 72, 77);

/// The largest rectangle of the picture's shape in the middle of `area`.
fn fitted(area: Rect, width: u32, height: u32) -> Rect {
    let size = vec2(width.max(1) as f32, height.max(1) as f32);
    let scale = (area.width() / size.x).min(area.height() / size.y).max(0.0);
    Rect::from_center_size(area.center(), size * scale)
}

/// A red frame and a badge in the top left corner of `rect`.
fn removed_label(ui: &Ui, rect: Rect) {
    let painter = ui.painter();
    painter.rect_stroke(rect, 0.0, Stroke::new(2.0, REMOVED), StrokeKind::Inside);
    let text = icons::prefixed(icons::SCISSORS, tr("Removed"));
    let galley = painter.layout_no_wrap(text, FontId::proportional(16.0), Color32::WHITE);
    let badge = Rect::from_min_size(rect.min + vec2(10.0, 10.0), galley.size() + vec2(16.0, 8.0));
    painter.rect_filled(badge, 5.0, REMOVED);
    painter.galley(badge.min + vec2(8.0, 4.0), galley, Color32::WHITE);
}

impl CutApp {
    pub(super) fn preview_ui(&mut self, ui: &mut Ui) {
        let (area, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
        ui.painter().rect_filled(area, 4.0, Color32::BLACK);
        if self.doc.is_none() {
            return;
        }
        if self.mpv_active() {
            self.mpv_note(ui, area);
            return;
        }
        let (picture, frame) = match &self.player.engine {
            // While playing the label belongs to the picture that is shown.
            Some(e) => {
                let p = e.picture.clone().or_else(|| self.player.shown.clone());
                let frame = e.picture.as_ref().map_or(e.frame, |p| p.frame);
                (p, frame)
            }
            None => {
                let pos = self.pos;
                // While the wanted picture is decoded the last one stays.
                if let Some(p) = self.player.still(pos) {
                    self.player.shown = Some(p);
                }
                (self.player.shown.clone(), pos)
            }
        };
        let error = match &self.player.engine {
            Some(e) => e.stream_error().map(str::to_owned),
            None => self.player.still_error(),
        };
        if let Some(p) = picture {
            let same = self.player.texture.as_ref().is_some_and(|(t, _)| Arc::ptr_eq(t, &p));
            if !same {
                let image = egui::ColorImage::from_rgb([p.width as usize, p.height as usize], &p.rgb);
                match &mut self.player.texture {
                    Some((shown, texture)) => {
                        texture.set(image, TextureOptions::LINEAR);
                        *shown = p.clone();
                    }
                    None => {
                        let texture = ui.ctx().load_texture("preview", image, TextureOptions::LINEAR);
                        self.player.texture = Some((p.clone(), texture));
                    }
                }
            }
            let rect = fitted(area, p.width, p.height);
            if let Some((_, texture)) = &self.player.texture {
                let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                ui.painter().image(texture.id(), rect, uv, Color32::WHITE);
            }
            if self.doc.as_ref().is_some_and(|d| d.cuts.is_removed(frame)) {
                removed_label(ui, rect);
            }
        } else if error.is_none() {
            ui.put(Rect::from_center_size(area.center(), vec2(32.0, 32.0)), egui::Spinner::new());
        }
        if let Some(e) = error {
            ui.painter().text(area.center_bottom() - vec2(0.0, 8.0), Align2::CENTER_BOTTOM, e, FontId::proportional(13.0), REMOVED);
        }
        if self.cfg.video_player == VideoPlayer::Mpv && self.mpv_closed() {
            let at = Rect::from_min_size(pos2(area.max.x - 160.0, area.min.y + 8.0), vec2(152.0, 26.0));
            let text = icons::prefixed(icons::MONITOR_PLAY, tr("Show in mpv"));
            if ui.put(at, egui::Button::new(text)).clicked() {
                self.mpv_show_again();
            }
        }
    }

    /// The preview while the video is in mpv.
    fn mpv_note(&mut self, ui: &mut Ui, area: Rect) {
        let inner = Rect::from_center_size(area.center(), vec2(area.width().min(420.0), 80.0));
        let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Center)));
        let note = icons::prefixed(icons::MONITOR_PLAY, tr("The video is shown in mpv"));
        child.label(RichText::new(note).color(Color32::from_gray(220)));
        child.add_space(8.0);
        if child.button(tr("Use the built-in player")).clicked() {
            self.stop_play();
            self.cfg.video_player = VideoPlayer::Builtin;
        }
    }
}
