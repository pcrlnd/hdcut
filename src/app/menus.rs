//! The menu bar.

use super::changelog::ChangelogState;
use super::toolbar::glyph;
use super::{CutApp, PROJECT_EXTENSION, VIDEO_EXTENSIONS};
use crate::config::{FontChoice, IconStyle, RemovedParts, Theme, VideoDecoding, VideoPlayer};
use crate::edit::SelectionMode;
use crate::i18n::{self, Lang, tr, trf};
use crate::icons::{self, icon};
use crate::index;
use eframe::egui::{self, Color32, Pos2, RichText, Vec2, WidgetText, text::LayoutJob};
use std::path::Path;
use std::time::{Duration, Instant};

/// A button or menu label with a coloured icon. The text has the placeholder colour, so egui paints it with the widget's
/// own text colour (normal, hovered, disabled) like a plain-text button; only a forced text colour is kept.
pub(super) fn rich(glyph: &str, color: Color32, text: &str, ui: &egui::Ui) -> WidgetText {
    let font = egui::TextStyle::Button.resolve(ui.style());
    let text_color = ui.visuals().override_text_color.unwrap_or(Color32::PLACEHOLDER);
    let mut job = LayoutJob::default();
    if icons::icons_shown() {
        job.append(glyph, 0.0, egui::TextFormat::simple(font.clone(), icons::icon_color(color, text_color)));
        job.append(&format!("  {text}"), 0.0, egui::TextFormat::simple(font, text_color));
    } else {
        job.append(text, 0.0, egui::TextFormat::simple(font, text_color));
    }
    job.into()
}

/// Top-level menu title: glyph and text, or only the text when icons are hidden.
fn menu_title(glyph: &str, color: Color32, text: &str) -> egui::Atoms<'static> {
    if icons::icons_shown() {
        egui::Atoms::new((icon(glyph, color), text.to_owned()))
    } else {
        egui::Atoms::new(text.to_owned())
    }
}

/// The flag textures in the order of `Lang::ALL`; a flag that does not decode is left blank (a test catches it).
/// The pictures are scaled to half size here: egui's renderer makes no mipmaps, and linear filtering alone
/// gets jagged when drawing them at a quarter of their size.
fn load_flags(ctx: &egui::Context) -> Vec<egui::TextureHandle> {
    Lang::ALL
        .into_iter()
        .map(|lang| {
            let image = image::load_from_memory(lang.flag_png()).map_or_else(
                |_| egui::ColorImage::filled([32, 24], Color32::TRANSPARENT),
                |img| {
                    let img = img.resize_exact(32, 24, image::imageops::FilterType::Triangle).to_rgba8();
                    egui::ColorImage::from_rgba_unmultiplied([32, 24], img.as_raw())
                },
            );
            ctx.load_texture(format!("flag-{}", lang.code()), image, egui::TextureOptions::LINEAR)
        })
        .collect()
}

/// A flag in its own colours, with an outline so that white flags stay visible on a light background.
fn flag_atom(texture: egui::TextureId) -> egui::Atom<'static> {
    egui::Atom::paint(Vec2::new(16.0, 12.0), move |ui, args| {
        let uv = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        ui.painter().image(texture, args.rect, uv, Color32::WHITE);
        let outline = egui::Stroke::new(1.0, ui.visuals().weak_text_color());
        ui.painter().rect_stroke(args.rect, 0.0, outline, egui::StrokeKind::Outside);
    })
}

impl CutApp {
    /// Asks for a video or a project and opens it.
    pub(super) fn open_dialog(&mut self) {
        let mut all = VIDEO_EXTENSIONS.to_vec();
        all.push(PROJECT_EXTENSION);
        self.pick_and_open(tr("Open a video or a project"), tr("Video or project"), &all);
    }

    fn open_project_dialog(&mut self) {
        self.pick_and_open(tr("Open project"), tr("Project"), &[PROJECT_EXTENSION]);
    }

    fn pick_and_open(&mut self, title: &str, filter: &str, extensions: &[&str]) {
        let mut dialog = rfd::FileDialog::new().set_title(title).add_filter(filter, extensions).add_filter(tr("All files"), &["*"]);
        if !self.cfg.last_dir.is_empty() && Path::new(&self.cfg.last_dir).is_dir() {
            dialog = dialog.set_directory(&self.cfg.last_dir);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_path(path);
        }
    }

    pub(super) fn menu_bar(&mut self, ui: &mut egui::Ui) {
        egui::MenuBar::new()
            .config(egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside))
            .ui(ui, |ui| {
                ui.menu_button(menu_title(icons::FOLDER_OPEN, icons::AMBER, tr("File")), |ui| self.file_menu(ui));
                ui.menu_button(menu_title(icons::ROTATE_CCW, icons::ORANGE, tr("Edit")), |ui| self.edit_menu(ui));
                ui.menu_button(menu_title(icons::SLIDERS, icons::VIOLET, tr("View")), |ui| self.view_menu(ui));
                ui.menu_button(menu_title(icons::PLAY, icons::GREEN, tr("Playback")), |ui| self.playback_menu(ui));
                ui.menu_button(menu_title(icons::HARD_DRIVE, icons::TEAL, tr("Tools")), |ui| self.tools_menu(ui));
                ui.menu_button(menu_title(icons::CIRCLE_HELP, icons::BLUE, tr("Help")), |ui| self.help_menu(ui));
                if let Some(v) = self.update_version() {
                    let label = RichText::new(trf!("New update available! ({version}) click here to update", version = v)).color(icons::AMBER);
                    if ui.button(label).clicked() {
                        self.show_update = true;
                        ui.close();
                    }
                }
            });
    }

    fn file_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button(rich(icons::FOLDER_OPEN, icons::AMBER, tr("Open...    Ctrl+O"), ui)).clicked() {
            ui.close();
            self.open_dialog();
        }
        if ui.button(rich(icons::FILE_INPUT, icons::AMBER, tr("Open project..."), ui)).clicked() {
            ui.close();
            self.open_project_dialog();
        }
        let open = self.doc.is_some();
        if ui.add_enabled(open, egui::Button::new(rich(glyph::SAVE, icons::AMBER, tr("Save project    Ctrl+S"), ui))).clicked() {
            ui.close();
            self.save_project();
        }
        if ui.add_enabled(open, egui::Button::new(rich(glyph::SAVE, icons::AMBER, tr("Save project as...    Ctrl+Shift+S"), ui))).clicked() {
            ui.close();
            self.save_project_as();
        }
        ui.separator();
        if ui.add_enabled(open, egui::Button::new(rich(icons::FILE_OUTPUT, icons::LIME, tr("Export...    Ctrl+E"), ui))).clicked() {
            ui.close();
            self.open_export();
        }
        ui.separator();
        if ui.button(rich(icons::LOG_OUT, icons::SLATE, tr("Quit"), ui)).clicked() {
            ui.close();
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// A menu entry that closes the menu; true when chosen.
    fn entry(ui: &mut egui::Ui, enabled: bool, glyph: &str, color: Color32, text: &str) -> bool {
        let clicked = ui.add_enabled(enabled, egui::Button::new(rich(glyph, color, text, ui))).clicked();
        if clicked {
            ui.close();
        }
        clicked
    }

    fn edit_menu(&mut self, ui: &mut egui::Ui) {
        let open = self.doc.is_some() && self.opening.is_none();
        let (undo, redo) = self.doc.as_ref().map_or((None, None), |d| (d.history.undo_kind(), d.history.redo_kind()));
        let undo_text = undo.map_or_else(|| tr("Undo    Ctrl+Z").to_owned(), |k| trf!("Undo: {what}    Ctrl+Z", what = k.label()));
        if Self::entry(ui, open && undo.is_some(), glyph::UNDO, icons::ORANGE, &undo_text) {
            self.undo();
        }
        let redo_text = redo.map_or_else(|| tr("Redo    Ctrl+Y").to_owned(), |k| trf!("Redo: {what}    Ctrl+Y", what = k.label()));
        if Self::entry(ui, open && redo.is_some(), glyph::REDO, icons::ORANGE, &redo_text) {
            self.redo();
        }
        ui.separator();
        if Self::entry(ui, open, glyph::MARK_START, icons::SKY, tr("Set start    I")) {
            self.set_mark_start(self.pos);
        }
        if Self::entry(ui, open, glyph::MARK_END, icons::SKY, tr("Set end    O")) {
            self.set_mark_end(self.pos);
        }
        if Self::entry(ui, open && self.selection.is_some(), icons::SCISSORS, icons::ROSE, tr("Remove part    Delete")) {
            self.remove_marked();
        }
        let (restore_icon, restore_text) = if self.keeps() { (glyph::CHECK, tr("Keep part    R")) } else { (icons::ERASER, tr("Restore    R")) };
        if Self::entry(ui, open && self.can_restore(), restore_icon, icons::TEAL, restore_text) {
            self.restore();
        }
        let parts = self.doc.as_ref().is_some_and(|d| !d.cuts.is_empty());
        if Self::entry(ui, open && parts, icons::TRASH, icons::RED, tr("Clear all parts")) {
            self.clear_parts();
        }
        ui.separator();
        let mut mode = self.selection_mode();
        ui.add_enabled_ui(self.opening.is_none(), |ui| {
            ui.radio_value(&mut mode, SelectionMode::Remove, tr("Mark what to remove"));
            ui.radio_value(&mut mode, SelectionMode::Keep, tr("Mark what to keep"));
        });
        if mode != self.selection_mode() {
            self.set_selection_mode(mode);
        }
        ui.separator();
        let detect = open && self.detecting.is_none();
        ui.add_enabled_ui(detect, |ui| {
            ui.menu_button(rich(glyph::SCAN_SEARCH, icons::YELLOW, tr("Detect commercials"), ui), |ui| {
                if let Some(id) = self.detector_menu(ui) {
                    self.start_detect(id);
                }
            });
        });
    }

    fn playback_menu(&mut self, ui: &mut egui::Ui) {
        let open = self.doc.is_some() && self.opening.is_none();
        let play = if self.is_playing() { glyph::PAUSE } else { icons::PLAY };
        if Self::entry(ui, open, play, icons::GREEN, tr("Play / Pause    Space")) {
            self.toggle_play();
        }
        let around = open && self.has_cuts();
        if Self::entry(ui, around, icons::SCISSORS, icons::GREEN, tr("Play around the cuts    C")) {
            self.play_around_cuts(false);
        }
        if Self::entry(ui, around, icons::SCISSORS, icons::GREEN, tr("Play around the cuts from here    Shift+C")) {
            self.play_around_cuts(true);
        }
        self.cut_seconds_menu(ui);
        ui.separator();
        if Self::entry(ui, open, icons::MINUS, icons::SKY, tr("Previous frame    Left")) {
            self.step(-1);
        }
        if Self::entry(ui, open, icons::PLUS, icons::SKY, tr("Next frame    Right")) {
            self.step(1);
        }
        if Self::entry(ui, open, icons::TIMER, icons::SKY, tr("Back one second    Shift+Left")) {
            self.step_seconds(-1.0);
        }
        if Self::entry(ui, open, icons::TIMER, icons::SKY, tr("Forward one second    Shift+Right")) {
            self.step_seconds(1.0);
        }
        ui.separator();
        if Self::entry(ui, open, glyph::MARK_END, icons::VIOLET, tr("Previous I frame    Up")) {
            self.jump_key(false);
        }
        if Self::entry(ui, open, glyph::MARK_START, icons::VIOLET, tr("Next I frame    Down")) {
            self.jump_key(true);
        }
        if Self::entry(ui, open, glyph::MARK_END, icons::ROSE, tr("Previous cut edge    PgUp")) {
            self.jump_edge(false);
        }
        if Self::entry(ui, open, glyph::MARK_START, icons::ROSE, tr("Next cut edge    PgDn")) {
            self.jump_edge(true);
        }
        ui.separator();
        ui.radio_value(&mut self.cfg.removed_parts, RemovedParts::Skip, tr("Skip removed"));
        ui.radio_value(&mut self.cfg.removed_parts, RemovedParts::Play, tr("Play removed"));
        ui.separator();
        let muted = self.player.muted();
        if Self::entry(ui, true, if muted { icons::VOLUME_X } else { icons::VOLUME_2 }, icons::TEAL, tr("Mute    M")) {
            self.toggle_mute();
        }
    }

    fn view_menu(&mut self, ui: &mut egui::Ui) {
        let open = self.doc.is_some();
        if Self::entry(ui, open, icons::ZOOM_IN, icons::SKY, tr("Zoom in    +")) {
            self.zoom_timeline(1.5);
        }
        if Self::entry(ui, open, icons::ZOOM_OUT, icons::SKY, tr("Zoom out    -")) {
            self.zoom_timeline(1.0 / 1.5);
        }
        if Self::entry(ui, open, icons::MOVE_HORIZONTAL, icons::SKY, tr("Fit the whole recording    F")) {
            self.timeline.fit();
        }
        ui.separator();
        ui.menu_button(rich(icons::PALETTE, icons::PINK, tr("Theme"), ui), |ui| {
            ui.radio_value(&mut self.cfg.theme, Theme::System, rich(icons::MONITOR, icons::SKY, tr("System"), ui));
            ui.radio_value(&mut self.cfg.theme, Theme::Dark, rich(icons::MOON, icons::INDIGO, tr("Dark"), ui));
            ui.radio_value(&mut self.cfg.theme, Theme::Light, rich(icons::SUN, icons::AMBER, tr("Light"), ui));
        });
                // The English word stays in the label, so a wrongly chosen language can be changed back.
                let language = match self.cfg.language {
                    Lang::En => i18n::tr("Language").to_owned(),
                    _ => format!("{} (Language)", i18n::tr("Language")),
                };
                ui.menu_button(rich(icons::LANGUAGES, icons::BLUE, &language, ui), |ui| {
                    let flags = self.flags.get_or_insert_with(|| load_flags(ui.ctx()));
                    // The rows scroll when the window is too low for all of them.
                    let height = (ui.ctx().content_rect().height() - 80.0).max(100.0);
                    egui::ScrollArea::vertical().max_height(height).min_scrolled_height(height).show(ui, |ui| {
                        for (lang, flag) in Lang::ALL.into_iter().zip(flags) {
                            ui.radio_value(&mut self.cfg.language, lang, (flag_atom(flag.id()), lang.name()));
                        }
                    });
                });
                ui.menu_button(rich(icons::ZOOM_IN, icons::SKY, tr("Scaling"), ui), |ui| {
                    for pct in (80..=150).step_by(10) {
                        ui.radio_value(&mut self.cfg.ui_scale, pct, format!("{pct}%"));
                    }
                });
                ui.menu_button(rich(icons::TYPE, icons::TEAL, tr("Font"), ui), |ui| {
                    let language = self.cfg.language;
                    let used = self.cfg.font.effective(language);
                    for font in FontChoice::ALL {
                        let radio = egui::RadioButton::new(used == font, font.label());
                        let response = ui
                            .add_enabled(font.supports(language), radio)
                            .on_disabled_hover_text(tr("This font has no characters for the chosen language"));
                        if response.clicked() {
                            self.cfg.font = font;
                        }
                    }
                });
                ui.menu_button(rich(icons::PAINTBRUSH, icons::PINK, tr("Icons"), ui), |ui| {
                    ui.radio_value(&mut self.cfg.icons, IconStyle::Colored, tr("Icons with colors"));
                    ui.radio_value(&mut self.cfg.icons, IconStyle::Monochrome, tr("Monochrome icons"));
                    ui.radio_value(&mut self.cfg.icons, IconStyle::None, tr("No icons"));
                });
        ui.separator();
        ui.menu_button(rich(icons::MONITOR, icons::SKY, tr("Video player"), ui), |ui| {
            ui.radio_value(&mut self.cfg.video_player, VideoPlayer::Builtin, tr("Built-in"));
            ui.radio_value(&mut self.cfg.video_player, VideoPlayer::Mpv, "mpv");
        });
        // mpv decodes by itself.
        ui.add_enabled_ui(!self.mpv_active(), |ui| {
            ui.menu_button(rich(icons::ZAP, icons::YELLOW, tr("Video decoding"), ui), |ui| {
                ui.radio_value(&mut self.cfg.video_decoding, VideoDecoding::Gpu, tr("Graphics card"));
                ui.radio_value(&mut self.cfg.video_decoding, VideoDecoding::Cpu, tr("Processor"));
            });
        }).response.on_disabled_hover_text(tr("Only for the built-in preview"));
        ui.checkbox(&mut self.cfg.show_parts_list, rich(icons::SCISSORS, icons::ROSE, tr("Parts list"), ui));
        ui.checkbox(&mut self.cfg.show_waveform, rich(icons::AUDIO_WAVEFORM, icons::VIOLET, tr("Waveform"), ui));
        ui.separator();
        if ui.button(rich(icons::ROTATE_CCW, icons::ORANGE, tr("Reset to defaults"), ui)).clicked() {
            self.reset_to_defaults();
            ui.close();
        }
    }

    fn tools_menu(&mut self, ui: &mut egui::Ui) {
        if ui
            .button(rich(icons::FILE_INPUT, icons::LIME, tr("Tools setup\u{2026}"), ui))
            .on_hover_text(tr("Find, choose or download ffmpeg and ffprobe"))
            .clicked()
        {
            let ctx = ui.ctx().clone();
            self.open_tools_window(&ctx);
            ui.close();
        }
        let in_use = self.tools.as_ref().map_or(tr("ffmpeg: not found").to_owned(), |t| t.ffmpeg.display().to_string());
        ui.label(RichText::new(in_use).small().weak());
        ui.separator();
        let size = self.measured_cache_size();
        let label = trf!("Clear cache folder ({size})", size = index::bytes_label(size));
        if Self::entry(ui, size > 0, icons::TRASH, icons::ROSE, &label) {
            self.clear_cache();
        }
        ui.label(RichText::new(index::cache_dir().display().to_string()).small().weak());
    }

    /// The size of the cache folder, measured at most every 2 seconds.
    fn measured_cache_size(&mut self) -> u64 {
        match self.cache_size {
            Some((at, size)) if at.elapsed() < Duration::from_secs(2) => size,
            _ => {
                let size = index::cache_size();
                self.cache_size = Some((Instant::now(), size));
                size
            }
        }
    }

    fn clear_cache(&mut self) {
        let (removed, freed) = index::clear_cache();
        // Measured again when the menu is next shown.
        self.cache_size = None;
        let size = format!("{:.1}", freed as f64 / 1e6);
        self.info(trf!("Removed {count} cached files ({size} MB)", count = removed, size = size));
    }

    fn help_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button(rich(icons::KEYBOARD, icons::VIOLET, tr("Keyboard shortcuts    F1"), ui)).clicked() {
            self.show_shortcuts = true;
            ui.close();
        }
        if ui.button(rich(icons::SCROLL_TEXT, icons::AMBER, tr("Changelog"), ui)).clicked() {
            self.show_changelog = true;
            if matches!(self.changelog, ChangelogState::Idle | ChangelogState::Failed(_) | ChangelogState::Loaded { text: Err(_), .. }) {
                self.start_changelog_fetch();
            }
            ui.close();
        }
        if ui.button(rich(icons::REPEAT, icons::LIME, tr("Check for update"), ui)).clicked() {
            self.check_for_update();
            ui.close();
        }
        if ui.button(rich(icons::INFO, icons::SKY, tr("About hdcut"), ui)).clicked() {
            self.show_about = true;
            ui.close();
        }
    }
}
