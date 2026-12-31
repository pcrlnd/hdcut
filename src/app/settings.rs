//! Applying the settings (theme, scale, font, language), saving the config and the tool folder.

use super::CutApp;
use crate::config::{Config, Theme, ToolsMode};
use crate::ffmpeg;
use crate::i18n::{self, tr, trf};
use crate::icons;
use eframe::egui;
use std::path::PathBuf;
use std::time::{Duration, Instant};

impl CutApp {
    /// Applies a changed UI scale, font choice (also after "Reset to defaults") or language.
    pub(super) fn apply_view(&mut self, ctx: &egui::Context) {
        if self.applied_scale != self.cfg.ui_scale {
            ctx.set_zoom_factor(self.cfg.ui_scale as f32 / 100.0);
            self.applied_scale = self.cfg.ui_scale;
        }
        let language_changed = self.applied_language != self.cfg.language;
        if language_changed {
            self.applied_language = self.cfg.language;
            i18n::set(self.cfg.language);
            ctx.request_repaint();
        }
        // The installed fonts depend on both.
        if language_changed || self.applied_font != self.cfg.font {
            self.applied_font = self.cfg.font;
            if let Some(problem) = icons::install_fonts(ctx, self.cfg.font, self.cfg.language) {
                self.error(problem);
            }
        }
    }

    pub(super) fn apply_theme(&mut self, ctx: &egui::Context) {
        if self.applied_theme != Some(self.cfg.theme) {
            ctx.set_theme(match self.cfg.theme {
                Theme::System => egui::ThemePreference::System,
                Theme::Dark => egui::ThemePreference::Dark,
                Theme::Light => egui::ThemePreference::Light,
            });
            self.applied_theme = Some(self.cfg.theme);
        }
    }

    /// Every setting back to its default; the folders, the paths of ffmpeg and mpv, the window size
    /// and the language stay.
    pub(super) fn reset_to_defaults(&mut self) {
        let old = std::mem::take(&mut self.cfg);
        self.cfg = Config {
            ffmpeg_path: old.ffmpeg_path,
            mpv_path: old.mpv_path,
            last_dir: old.last_dir,
            export_dir: old.export_dir,
            window_width: old.window_width,
            window_height: old.window_height,
            language: old.language,
            ..Config::default()
        };
        self.tools = ffmpeg::locate(self.cfg.tools_mode, &self.cfg.ffmpeg_path);
        self.info(tr("Settings reset to defaults"));
    }

    /// Uses the ffmpeg in `dir` (manual mode) if it and ffprobe really are there; otherwise changes nothing.
    pub(super) fn choose_ffmpeg_dir(&mut self, ctx: &egui::Context, dir: PathBuf) {
        let found = ffmpeg::locate(ToolsMode::Manual, &dir.to_string_lossy()).filter(|t| t.ffmpeg.parent() == Some(dir.as_path()));
        match found {
            Some(tools) => {
                self.cfg.ffmpeg_path = dir.to_string_lossy().into_owned();
                self.cfg.tools_mode = ToolsMode::Manual;
                self.tools = Some(tools);
                self.save_config(ctx, true);
                self.info(trf!("Using ffmpeg from {folder}", folder = dir.display()));
            }
            None => self.error(trf!("No working ffmpeg and ffprobe in {folder}", folder = dir.display())),
        }
    }

    /// Writes config.toml when a setting changed, at most once a second unless `force`d.
    pub(super) fn save_config(&mut self, ctx: &egui::Context, force: bool) {
        // Not `inner_rect`: it is None on Wayland, which never reports window positions.
        let size = ctx.input(|i| if i.viewport().minimized == Some(true) { None } else { i.raw.screen_rect });
        if let Some(rect) = size {
            // Points shrink with the zoom factor; store the size at 100% so it is the same physical size after a restart.
            let zoom = ctx.zoom_factor();
            self.cfg.window_width = (rect.width() * zoom).round();
            self.cfg.window_height = (rect.height() * zoom).round();
        }
        if self.cfg != self.saved_cfg && (force || self.last_save.elapsed() > Duration::from_secs(1)) {
            if let Err(e) = self.cfg.save() {
                if force {
                    eprintln!("cannot save config: {e}");
                } else {
                    self.error(trf!("Cannot save config.toml: {error}", error = e));
                }
            }
            self.saved_cfg = self.cfg.clone();
            self.last_save = Instant::now();
        }
    }
}
