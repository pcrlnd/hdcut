//! The application: its state, the frame loop and opening files. The parts of the window are in the
//! modules below.

use crate::config::{Config, FontChoice, Theme};
use crate::edit::CutList;
use crate::history::History;
use crate::index::Index;
use crate::media::MediaInfo;
use crate::plan::ExportPlan;
use crate::ffmpeg::{self, Tools};
use crate::i18n::{self, Lang};
use crate::icons;
use crate::update;
use eframe::egui::{self, TextureHandle, TextureOptions, emath::GuiRounding};
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

mod changelog;
mod colors;
#[cfg(debug_assertions)]
mod debug;
mod detect_ui;
mod editing;
mod export_window;
mod input;
mod menus;
mod mpv_bridge;
mod opening;
mod parts;
mod player;
mod preview;
mod rows;
mod settings;
pub(crate) mod time;
mod timeline;
mod toolbar;
mod tools_window;
mod view;
mod welcome;
mod windows;

use changelog::{ChangelogState, UpdateState};
use tools_window::{MpvFinder, ToolsWindow};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Extensions of the videos hdcut cuts.
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "mkv", "ts", "m4v", "mov", "m2ts", "mts"];
/// Extension of a project file.
pub(crate) const PROJECT_EXTENSION: &str = "hdcut";
/// Height of the splitter between the preview and the timeline.
const SPLITTER: f32 = 7.0;

/// The opened video and what has been done to it.
pub struct Document {
    pub media: Arc<MediaInfo>,
    pub index: Arc<Index>,
    pub cuts: CutList,
    pub history: History<CutList>,
    /// Which frames are copied, re-encoded and removed; follows `cuts`.
    pub plan: ExportPlan,
    pub project_path: Option<PathBuf>,
    /// The parts as last saved (or opened).
    pub saved: CutList,
    /// The frame numbers of the I frames.
    pub keys: Vec<u32>,
    /// Id of the detector of D and the menu mark: the project's one, else the one used last.
    pub detector: String,
}

pub struct CutApp {
    doc: Option<Document>,
    /// The current frame: the one the preview shows and the position line marks.
    pos: u32,
    player: player::PlayerUi,
    /// The range between the start and the end mark.
    selection: Option<Range<u32>>,
    marks: editing::Marks,
    /// The part of the list the keys and nudge buttons work on.
    selected_part: Option<usize>,
    opening: Option<opening::Opening>,
    pending: Option<opening::Pending>,
    detecting: Option<detect_ui::Detecting>,
    notes: Option<detect_ui::Notes>,
    export: export_window::ExportUi,
    timeline: timeline::Timeline,
    parts_ui: parts::PartsUi,
    /// The close that was asked about may happen.
    allow_close: bool,
    /// The updated program, started when the window really closes.
    relaunch: Option<PathBuf>,
    /// The window title as last sent.
    title: String,
    #[cfg(debug_assertions)]
    debug: debug::DebugState,
    ctx: egui::Context,
    cfg: Config,
    saved_cfg: Config,
    last_save: Instant,
    tools: Option<Tools>,
    /// The text of the message bar, whether it is an error, and since when it shows.
    message: Option<(String, bool, Instant)>,
    /// The message bar offers to download the tools (the message is about a missing tool).
    message_download: bool,
    show_shortcuts: bool,
    show_about: bool,
    show_changelog: bool,
    changelog: ChangelogState,
    show_update: bool,
    update: UpdateState,
    /// Help > Check for update waits for the answer.
    update_requested: bool,
    /// The Tools setup window and its state (kept while hidden so a download goes on).
    show_tools: bool,
    tools_window: Option<ToolsWindow>,
    mpv_finder: MpvFinder,
    /// The size of the cache folder as the Tools menu shows it, and when it was measured.
    cache_size: Option<(Instant, u64)>,
    logo: Option<TextureHandle>,
    /// The flags of View > Language in the order of `Lang::ALL`, loaded when the submenu is first opened.
    flags: Option<Vec<TextureHandle>>,
    applied_theme: Option<Theme>,
    applied_scale: u32,
    applied_font: FontChoice,
    applied_language: Lang,
}

impl CutApp {
    pub fn new(cc: &eframe::CreationContext<'_>, files: Vec<PathBuf>) -> Self {
        crate::console::set_context(&cc.egui_ctx);
        #[cfg(target_os = "macos")]
        crate::macos_open::set_context(&cc.egui_ctx);
        let (cfg, broken_config) = Config::load_checked();
        i18n::set(cfg.language);
        let font_problem = icons::install_fonts(&cc.egui_ctx, cfg.font, cfg.language);
        cc.egui_ctx.set_zoom_factor(cfg.ui_scale as f32 / 100.0);
        cc.egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        let tools = ffmpeg::locate(cfg.tools_mode, &cfg.ffmpeg_path);
        let logo = image::load_from_memory(include_bytes!("../../assets/icon-256.png")).ok().map(|img| {
            let img = img.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            cc.egui_ctx.load_texture("logo", egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), TextureOptions::LINEAR)
        });
        let (cfg_scale, cfg_font, cfg_language) = (cfg.ui_scale, cfg.font, cfg.language);
        let mut app = Self {
            doc: None,
            pos: 0,
            player: player::PlayerUi::default(),
            selection: None,
            marks: Default::default(),
            selected_part: None,
            opening: None,
            pending: None,
            detecting: None,
            notes: None,
            export: Default::default(),
            timeline: Default::default(),
            parts_ui: Default::default(),
            allow_close: false,
            relaunch: None,
            title: String::new(),
            #[cfg(debug_assertions)]
            debug: debug::DebugState::new(),
            ctx: cc.egui_ctx.clone(),
            saved_cfg: cfg.clone(),
            cfg,
            last_save: Instant::now(),
            tools,
            message: None,
            message_download: false,
            show_shortcuts: false,
            show_about: false,
            show_changelog: false,
            changelog: ChangelogState::Idle,
            show_update: false,
            update: UpdateState::Idle,
            update_requested: false,
            show_tools: false,
            tools_window: None,
            mpv_finder: MpvFinder::default(),
            cache_size: None,
            logo,
            flags: None,
            applied_theme: None,
            applied_scale: cfg_scale,
            applied_font: cfg_font,
            applied_language: cfg_language,
        };
        if let Some(problem) = font_problem {
            app.error(problem);
        }
        if let Some(broken) = broken_config {
            let error = broken.error;
            app.error(if broken.kept {
                crate::i18n::trf!("config.toml could not be read ({error}): the defaults are used and the file was copied to config.toml.bak", error)
            } else {
                crate::i18n::trf!("config.toml could not be read ({error}): the defaults are used", error)
            });
        }
        update::cleanup_leftovers();
        app.start_changelog_fetch();
        if app.tools.is_none() {
            crate::console::log("Tools were not found");
        }
        if let Some(path) = files.into_iter().next() {
            app.open_path(path);
        }
        #[cfg(debug_assertions)]
        app.debug_init();
        app
    }

    /// Opens the first of the files dropped on the window (or handed over by the OS).
    fn open_dropped(&mut self, dropped: Vec<PathBuf>) {
        if let Some(path) = dropped.into_iter().next() {
            self.open_path(path);
        }
    }

    /// Toolbar, preview with transport row and parts list, and the timeline below a splitter.
    fn editor(&mut self, ui: &mut egui::Ui) {
        let full = ui.available_rect_before_wrap();
        let height = full.height();
        // Both halves stay usable in a low window.
        let low = (height * 0.45).min(150.0);
        let high = (height - (height * 0.4).min(110.0)).max(low);
        // Whole physical pixels, so that nothing shakes against its neighbour while resizing.
        let ppp = ui.pixels_per_point();
        let top_h = (height * self.cfg.preview_fraction).clamp(low, high).round_to_pixels(ppp);
        let top = egui::Rect::from_min_size(full.min, egui::vec2(full.width(), top_h));
        let handle = egui::Rect::from_min_size(top.left_bottom(), egui::vec2(full.width(), SPLITTER));
        let bottom = egui::Rect::from_min_max(handle.left_bottom(), full.max);

        let response = ui.interact(handle, egui::Id::unique("splitter"), egui::Sense::click_and_drag());
        if response.hovered() || response.dragged() {
            ui.set_cursor_icon(egui::CursorIcon::ResizeVertical);
        }
        if let Some(p) = response.interact_pointer_pos().filter(|_| response.dragged()) {
            self.cfg.preview_fraction = ((p.y - full.top()) / height).clamp(0.2, 0.85);
        }
        if response.double_clicked() {
            self.cfg.preview_fraction = crate::config::DEFAULT_PREVIEW_FRACTION;
        }
        let stroke = if response.hovered() || response.dragged() {
            ui.visuals().widgets.hovered.fg_stroke
        } else {
            ui.visuals().widgets.noninteractive.bg_stroke
        };
        ui.painter().hline(full.x_range(), handle.center().y, stroke);

        ui.scope_builder(egui::UiBuilder::new().max_rect(top), |ui| {
            ui.set_clip_rect(top);
            if self.cfg.show_parts_list {
                let most = (full.width() * 0.45).max(190.0).round_to_pixels(ppp);
                let least = 190.0_f32.min(most);
                // The chosen width is kept apart from egui's, which forgets it when a narrow
                // window clamps the panel.
                let id = ui.scope_id().with("parts");
                let width = self.parts_ui.width.unwrap_or(300.0).clamp(least, most);
                let outer_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 0.0));
                ui.data_mut(|d| d.insert_persisted(id, egui::PanelState { outer_rect }));
                let shown = egui::Panel::right("parts").resizable(true).size_range(least..=most).show(ui, |ui| self.parts_ui(ui));
                if ui.ctx().read_response(id.with("__resize")).is_some_and(|r| r.dragged() || r.drag_stopped()) {
                    self.parts_ui.width = Some(shown.response.rect.width());
                }
            }
            egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| {
                self.transport_ui(ui);
                egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.preview_ui(ui));
            });
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(bottom), |ui| {
            ui.set_clip_rect(bottom);
            self.timeline_ui(ui);
        });
    }
}

impl eframe::App for CutApp {
    // eframe calls this before every `ui`, and alone while the window is hidden or minimized: what a close
    // needs is here.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // First: an export that ended meanwhile does not count as running in the question.
        self.poll_export();
        if crate::console::quit_requested() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        self.guard_close(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        #[cfg(debug_assertions)]
        let _timer = debug::SlowFrame(Instant::now());
        icons::set_icon_style(self.cfg.icons);
        let ctx = ui.ctx().clone();
        self.apply_theme(&ctx);
        self.apply_view(&ctx);
        self.poll_changelog();
        self.poll_update(&ctx);
        self.poll_tools_window(&ctx);
        if self.show_tools || self.cfg.video_player == crate::config::VideoPlayer::Mpv {
            self.mpv_finder.poll(&self.cfg.mpv_path, &ctx);
        }
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        self.open_dropped(dropped);
        #[cfg(target_os = "macos")]
        self.open_dropped(crate::macos_open::take());
        self.poll_opening();
        self.poll_detect();
        self.handle_keys(&ctx);
        if self.doc.is_some() {
            self.player_poll();
        }

        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        let editing = self.doc.is_some() && self.opening.is_none();
        if editing {
            self.toolbar(ui);
        }
        egui::Panel::bottom("message").exact_size(26.0).show(ui, |ui| self.message_bar(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            if self.opening.is_some() {
                self.opening_ui(ui);
            } else if editing {
                self.editor(ui);
            } else {
                self.central(ui);
            }
        });
        self.windows(&ctx);
        self.export_ui(&ctx);
        self.notes_ui(&ctx);
        self.pending_ui(&ctx);
        self.update_title();
        self.save_config(&ctx, false);
        #[cfg(debug_assertions)]
        self.debug_screenshot(&ctx);
    }

    fn on_exit(&mut self) {
        // A safety net: an export left running would leave its temporary file behind.
        self.export.stop_and_wait();
        let ctx = self.ctx.clone();
        self.save_config(&ctx, true);
        if let Some(path) = self.relaunch.take() {
            update::relaunch(&path);
        }
    }
}
