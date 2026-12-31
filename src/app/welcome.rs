//! The middle of the window with its welcome box, and the message bar.

use super::menus::rich;
use super::{CutApp, VERSION};
use crate::i18n::tr;
use crate::icons::{self, icon};
use eframe::egui::{self, Align, Align2, Layout, Pos2, RichText, Vec2};
use std::time::{Duration, Instant};

impl CutApp {
    pub(super) fn info(&mut self, text: impl Into<String>) {
        let text = text.into();
        crate::console::log(&text);
        self.message = Some((text, false, Instant::now()));
        self.message_download = false;
    }

    pub(super) fn error(&mut self, text: impl Into<String>) {
        let text = text.into();
        crate::console::log(format!("error: {text}"));
        self.message = Some((text, true, Instant::now()));
        self.message_download = false;
    }

    /// The middle of the window while no file is open.
    pub(super) fn central(&mut self, ui: &mut egui::Ui) {
        let center = ui.max_rect().center();
        let ctx = ui.ctx().clone();
        self.welcome(&ctx, center);
    }

    /// Start box shown while no file is open.
    fn welcome(&mut self, ctx: &egui::Context, center: Pos2) {
        egui::Area::new(egui::Id::unique("welcome_box"))
            .order(egui::Order::Middle)
            .pivot(Align2::CENTER_CENTER)
            .fixed_pos(center)
            .show(ctx, |ui| {
                let style = ctx.global_style();
                let frame = egui::Frame::popup(&style).corner_radius(10.0).inner_margin(20.0);
                frame.show(ui, |ui| {
                    ui.set_max_width(420.0);
                    ui.with_layout(Layout::top_down(Align::Center), |ui| {
                        if let Some(logo) = &self.logo {
                            ui.add(egui::Image::new((logo.id(), Vec2::splat(112.0))));
                        }
                        ui.add_space(10.0);
                        ui.label(RichText::new(format!("hdcut {VERSION}")).size(22.0).strong());
                        ui.label(RichText::new(tr("Cut parts out of recordings frame by frame")).weak());
                        ui.add_space(18.0);
                        let width = ui.available_width() / 2.0;
                        if ui.add_sized([width, 34.0], egui::Button::new(rich(icons::FOLDER_OPEN, icons::AMBER, tr("Open"), ui))).clicked() {
                            self.open_dialog();
                        }
                        ui.add_space(10.0);
                        ui.add(egui::Label::new(RichText::new(tr("or drop a video (mp4, mkv, ts) or a project onto the window")).weak()).wrap());
                        if self.tools.is_none() {
                            ui.add_space(16.0);
                            ui.label(RichText::new(icons::prefixed(icons::TRIANGLE_ALERT, tr("Tools were not found"))).color(icons::ORANGE));
                            ui.add_space(6.0);
                            if ui.button(rich(icons::FILE_INPUT, icons::LIME, tr("Tools setup"), ui)).clicked() {
                                self.open_tools_window(ctx);
                            }
                        }
                    });
                });
            });
    }

    pub(super) fn message_bar(&mut self, ui: &mut egui::Ui) {
        if let Some((_, is_error, at)) = &self.message
            && at.elapsed() > Duration::from_secs(if *is_error { 12 } else { 5 })
        {
            self.message = None;
        }
        if self.detecting.is_some() {
            let message = self.message.as_ref().map(|(text, is_error, _)| (text.clone(), *is_error));
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| self.detect_status(ui, message.as_ref().map(|(t, e)| (t.as_str(), *e))));
            return;
        }
        let mut open_tools = false;
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| match &self.message {
            Some((text, is_error, _)) => {
                let (glyph, color) = if *is_error { (icons::TRIANGLE_ALERT, icons::ORANGE) } else { (icons::INFO, icons::SKY) };
                if icons::icons_shown() {
                    ui.label(icon(glyph, color));
                }
                ui.add(egui::Label::new(text.as_str()).truncate()).on_hover_text(text.as_str());
                if self.message_download && ui.small_button(tr("Tools setup")).clicked() {
                    open_tools = true;
                }
            }
            None => {
                ui.label(RichText::new(tr("F1: keyboard shortcuts")).weak());
            }
        });
        if open_tools {
            let ctx = ui.ctx().clone();
            self.open_tools_window(&ctx);
        }
        if self.message.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
    }
}
