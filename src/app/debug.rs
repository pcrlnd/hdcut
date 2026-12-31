//! Debug builds: `HDCUT_DEBUG_SCREENSHOT=<png>` saves a picture of the window and quits.
//! `HDCUT_DEBUG_FILE=<path>` opens a video or project; once it is read,
//! `HDCUT_DEBUG_PARTS="a-b,c-d"` removes parts (times), `HDCUT_DEBUG_POS=<time or #frame>` goes
//! there, `HDCUT_DEBUG_ZOOM=<seconds or #frames>` shows that much around it,
//! `HDCUT_DEBUG_MARKS=a-b` sets the marks and `HDCUT_DEBUG_OPEN` = `tools`, `about`, `shortcuts`,
//! `changelog`, `export`, `detect` or `rundetect` opens that (or runs the last detector).

use super::{CutApp, time};
use crate::edit::Origin;
use crate::history::Kind;
use eframe::egui;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(super) struct DebugState {
    started: Instant,
    shot_path: Option<PathBuf>,
    requested: bool,
    /// Frames drawn since the file was there and set up.
    ready: Option<Instant>,
}

impl DebugState {
    pub fn new() -> Self {
        Self { started: Instant::now(), shot_path: std::env::var_os("HDCUT_DEBUG_SCREENSHOT").map(PathBuf::from), requested: false, ready: None }
    }
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// Logs a UI frame that took more than 250 ms.
pub(super) struct SlowFrame(pub Instant);

impl Drop for SlowFrame {
    fn drop(&mut self) {
        let t = self.0.elapsed();
        if t > Duration::from_millis(250) {
            eprintln!("slow frame: {} ms", t.as_millis());
        }
    }
}

impl CutApp {
    pub(super) fn debug_init(&mut self) {
        if let Some(path) = std::env::var_os("HDCUT_DEBUG_FILE").or_else(|| std::env::var_os("HDCUT_DEBUG_FILES")) {
            self.open_path(PathBuf::from(path));
        }
        match var("HDCUT_DEBUG_OPEN").as_deref() {
            Some("tools") => {
                let ctx = self.ctx.clone();
                self.open_tools_window(&ctx);
            }
            Some("about") => self.show_about = true,
            Some("shortcuts") => self.show_shortcuts = true,
            Some("changelog") => self.show_changelog = true,
            _ => {}
        }
    }

    /// The boundary a time or `#frame` of the environment means.
    fn debug_boundary(&self, text: &str) -> Option<u32> {
        Some(time::boundary(&self.doc.as_ref()?.index, time::parse(text)?))
    }

    fn debug_range(&self, text: &str) -> Option<(u32, u32)> {
        let (a, b) = text.split_once('-')?;
        Some((self.debug_boundary(a)?, self.debug_boundary(b)?))
    }

    /// Sets up what the environment asks for, once the video is there.
    fn debug_setup(&mut self, ctx: &egui::Context) {
        if let Some(parts) = var("HDCUT_DEBUG_PARTS") {
            for part in parts.split(',') {
                if let Some((a, b)) = self.debug_range(part) {
                    self.edit(Kind::Remove, |c| {
                        c.add(a, b, Origin::Manual);
                    });
                }
            }
        }
        if let Some(pos) = var("HDCUT_DEBUG_POS").and_then(|p| self.debug_boundary(&p)) {
            self.seek(pos);
            self.selected_part = self.doc.as_ref().and_then(|d| d.cuts.part_at(pos));
        }
        if let Some((a, b)) = var("HDCUT_DEBUG_MARKS").and_then(|m| self.debug_range(&m)) {
            self.set_marks(a..b);
        }
        if let Some(zoom) = var("HDCUT_DEBUG_ZOOM")
            && let Some(doc) = &self.doc
        {
            let frames = match time::parse(&zoom) {
                Some(time::Target::Frame(n)) => n as f64,
                Some(time::Target::Seconds(s)) => s / doc.index.frame_duration(),
                None => return,
            };
            let len = doc.index.len();
            self.timeline.show_frames(frames, self.pos, len);
        }
        match var("HDCUT_DEBUG_OPEN").as_deref() {
            Some("export") => self.open_export(),
            Some("detect") => egui::Popup::open_id(ctx, super::toolbar::detect_popup_id()),
            Some("rundetect") => {
                let last = self.cfg.detector.clone();
                self.start_detect(&last);
            }
            _ => {}
        }
    }

    /// Saves a screenshot once everything is drawn, then quits.
    pub(super) fn debug_screenshot(&mut self, ctx: &egui::Context) {
        let has_file = std::env::var_os("HDCUT_DEBUG_FILE").is_some();
        // The timeline knows its width after its first frame.
        if has_file && self.debug.ready.is_none() && self.doc.is_some() && self.timeline.laid_out() {
            self.debug.ready = Some(Instant::now());
            self.debug_setup(ctx);
        }
        let Some(path) = self.debug.shot_path.clone() else { return };
        if self.debug.requested {
            return;
        }
        let elapsed = self.debug.started.elapsed();
        let tools_ready = !self.show_tools
            || elapsed > Duration::from_secs(20)
            || self.tools_window.as_ref().is_none_or(|w| w.check_finished());
        // The picture and the waveform take a moment after the file is open.
        let waiting = var("HDCUT_DEBUG_WAIT").and_then(|w| w.parse().ok()).unwrap_or(3.0);
        let file_ready = !has_file
            || self.debug.ready.is_some_and(|t| t.elapsed() > Duration::from_secs_f64(waiting))
            || elapsed > Duration::from_secs(600);
        if elapsed < Duration::from_millis(1500) || !tools_ready || !file_ready {
            ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        self.debug.requested = true;
        // Parts set for the picture are not worth a question.
        self.allow_close = true;
        let repaint = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
            let rgba = img.as_raw().to_vec();
            if let Some(out) = image::RgbaImage::from_raw(img.resolution()[0] as u32, img.resolution()[1] as u32, rgba)
                && let Err(e) = out.save(&path)
            {
                eprintln!("screenshot failed: {e}");
            }
            repaint.send_viewport_cmd(egui::ViewportCommand::Close);
            repaint.request_repaint();
        })));
        ctx.request_repaint();
    }
}
