//! The export window: where to write, the container and the quality of the re-encoded frames,
//! then the progress and the result.

use super::{CutApp, time};
use crate::config::ExportContainer;
use crate::export::{self, Report, Settings};
use crate::i18n::{tr, trf};
use crate::icons;
use crate::media::{Container, MediaInfo};
use eframe::egui::{self, RichText};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Default)]
pub struct ExportUi {
    open: bool,
    path: String,
    job: Option<export::Running>,
    /// The result of the last run and the file it was about.
    result: Option<(Result<Report, String>, PathBuf)>,
    /// The file the running job writes.
    output: PathBuf,
}

impl ExportUi {
    pub fn running(&self) -> bool {
        self.job.is_some()
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Forgets the window of the previous video; a running export stays.
    pub fn close(&mut self) {
        if !self.running() {
            self.open = false;
            self.path.clear();
            self.result = None;
        }
    }

    /// Cancels the running export and waits for its processes to end.
    pub fn stop_and_wait(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
            let _ = job.result.recv_timeout(Duration::from_secs(10));
        }
    }
}

/// The extension of the written file: the source's own one for "same as source".
fn extension(chosen: ExportContainer, media_path: &Path, source: Container) -> String {
    let own = media_path.extension().map(|e| e.to_string_lossy().into_owned());
    match own {
        Some(own) if chosen == ExportContainer::Source => own,
        _ => export::extension(export::resolve(chosen, source)).to_owned(),
    }
}

/// `<folder>/<name>_cut.<extension>`; the folder of the last export when it is still there.
fn default_output(media: &MediaInfo, chosen: ExportContainer, last_dir: &str) -> PathBuf {
    let dir = Some(Path::new(last_dir))
        .filter(|d| !last_dir.is_empty() && d.is_dir())
        .or_else(|| media.path.parent())
        .unwrap_or(Path::new(""));
    let stem = media.path.file_stem().map_or_else(|| "video".to_owned(), |s| s.to_string_lossy().into_owned());
    dir.join(format!("{stem}_cut.{}", extension(chosen, &media.path, media.container)))
}

/// The file `typed` names: a relative name is in the folder of the video.
fn output_path(typed: &str, video: &Path) -> PathBuf {
    let path = PathBuf::from(typed.trim());
    if path.is_relative() { video.parent().unwrap_or(Path::new("")).join(path) } else { path }
}

/// Shows the folder of `file` in the file manager.
fn open_folder(file: &Path) -> std::io::Result<()> {
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = std::process::Command::new(program).arg(dir).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn container_name(chosen: ExportContainer) -> &'static str {
    match chosen {
        ExportContainer::Source => tr("Same as the source"),
        ExportContainer::Mkv => "MKV",
        ExportContainer::Mp4 => "MP4",
        ExportContainer::Ts => "TS",
    }
}

impl CutApp {
    pub(super) fn open_export(&mut self) {
        let Some(doc) = &self.doc else { return };
        if !self.export.running() {
            self.export.path = default_output(&doc.media, self.cfg.export_container, &self.cfg.export_dir).to_string_lossy().into_owned();
            self.export.result = None;
        }
        self.export.open = true;
        self.stop_play();
    }

    fn start_export(&mut self) {
        let Some(doc) = &self.doc else { return };
        let Some(tools) = self.tools.clone() else {
            self.error(tr("Tools were not found"));
            self.message_download = true;
            return;
        };
        let output = output_path(&self.export.path, &doc.media.path);
        let parent = output.parent();
        self.cfg.export_dir = match parent {
            Some(p) if Some(p) != doc.media.path.parent() => p.to_string_lossy().into_owned(),
            _ => String::new(),
        };
        let settings = Settings {
            container: export::resolve(self.cfg.export_container, doc.media.container),
            quality: self.cfg.export_quality,
            output: output.clone(),
            audio: None,
            subtitles: None,
        };
        self.export.output = output;
        self.export.result = None;
        self.export.job = Some(export::start(tools, doc.media.clone(), doc.index.clone(), doc.plan.clone(), settings));
    }

    pub(super) fn poll_export(&mut self) {
        let Some(job) = &self.export.job else { return };
        let result = match job.result.try_recv() {
            Ok(result) => result,
            Err(crossbeam_channel::TryRecvError::Empty) => {
                self.ctx.request_repaint_after(Duration::from_millis(200));
                return;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err(tr("The export stopped unexpectedly").to_owned()),
        };
        let cancelled = job.cancel.load(Ordering::Relaxed);
        self.export.job = None;
        if cancelled && result.is_err() {
            self.info(tr("Export cancelled"));
            return;
        }
        match &result {
            Ok(_) => self.info(trf!("Exported {name}", name = self.export.output.display())),
            Err(e) => self.error(trf!("Export failed: {error}", error = e)),
        }
        self.export.result = Some((result, self.export.output.clone()));
        self.export.open = true;
    }

    pub(super) fn export_ui(&mut self, ctx: &egui::Context) {
        if !self.export.open {
            return;
        }
        if self.doc.is_none() && !self.export.running() {
            self.export.open = false;
            return;
        }
        let running = self.export.running();
        let mut open = true;
        let mut window = super::windows::window_new(ctx, icons::prefixed(icons::FILE_OUTPUT, tr("Export")), !running)
            .collapsible(false)
            .title_frame(super::windows::title_frame(ctx))
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO);
        if !running {
            window = window.open(&mut open);
        }
        window.show(ctx, |ui| {
            let screen = ctx.content_rect();
            ui.set_width((screen.width() - 40.0).min(520.0));
            egui::ScrollArea::vertical().max_height(screen.height() - 80.0).show(ui, |ui| {
                if running {
                    self.export_progress(ui);
                } else if self.export.result.is_some() {
                    self.export_result(ui);
                } else {
                    self.export_settings(ui);
                }
            });
        });
        if !open || (!running && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))) {
            self.export.open = false;
        }
    }

    fn export_settings(&mut self, ui: &mut egui::Ui) {
        let Some(doc) = &self.doc else { return };
        let supported = export::supported(&doc.media);
        let nothing = doc.plan.kept.is_empty();
        let kept: f64 = doc.plan.kept.iter().map(|r| time::of(&doc.index, r.end) - time::of(&doc.index, r.start)).sum();
        let (copied, reencoded) = (doc.plan.copied, doc.plan.reencoded);
        let media = doc.media.clone();

        if let Err(e) = &supported {
            let text = icons::prefixed(icons::TRIANGLE_ALERT, e);
            ui.add(egui::Label::new(RichText::new(text).color(ui.visuals().error_fg_color)).wrap());
            ui.add_space(6.0);
        }
        ui.label(tr("Output file"));
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button(tr("Browse\u{2026}")).clicked() {
                    self.browse_output();
                }
                ui.add(egui::TextEdit::singleline(&mut self.export.path).desired_width(ui.available_width()));
            });
        });
        if !self.export.path.trim().is_empty() && output_path(&self.export.path, &media.path).is_file() {
            let text = icons::prefixed(icons::TRIANGLE_ALERT, tr("This file exists and will be overwritten"));
            ui.label(RichText::new(text).color(ui.visuals().warn_fg_color));
        }
        ui.add_space(8.0);
        let before = self.cfg.export_container;
        ui.horizontal(|ui| {
            ui.label(tr("Container"));
            egui::ComboBox::from_id_salt("export_container").selected_text(container_name(before)).show_ui(ui, |ui| {
                for c in [ExportContainer::Source, ExportContainer::Mkv, ExportContainer::Mp4, ExportContainer::Ts] {
                    ui.selectable_value(&mut self.cfg.export_container, c, container_name(c));
                }
            });
        });
        if before != self.cfg.export_container && !self.export.path.trim().is_empty() {
            let ext = extension(self.cfg.export_container, &media.path, media.container);
            self.export.path = PathBuf::from(self.export.path.trim()).with_extension(ext).to_string_lossy().into_owned();
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(tr("Quality of the re-encoded frames"));
            ui.add(egui::Slider::new(&mut self.cfg.export_quality, 0.0..=40.0).step_by(1.0).fixed_decimals(0));
        });
        ui.add(egui::Label::new(RichText::new(tr("Lower is better and larger. Only the frames around the cuts are encoded again; 16 is hard to tell from the source.")).small().weak()).wrap());
        ui.separator();
        egui::Grid::new("export_summary").num_columns(2).spacing([14.0, 2.0]).show(ui, |ui| {
            for (name, value) in [
                (tr("Kept length"), time::format(kept)),
                (tr("Frames copied"), copied.to_string()),
                (tr("Frames re-encoded"), reencoded.to_string()),
            ] {
                ui.label(RichText::new(name).weak());
                ui.label(value);
                ui.end_row();
            }
        });
        if nothing {
            ui.label(RichText::new(tr("Everything is removed: there is nothing to export")).color(ui.visuals().error_fg_color));
        }
        ui.add_space(8.0);
        let ready = supported.is_ok() && !nothing && !self.export.path.trim().is_empty();
        ui.horizontal(|ui| {
            let label = super::menus::rich(icons::FILE_OUTPUT, icons::LIME, tr("Export"), ui);
            if ui.add_enabled(ready, egui::Button::new(label)).clicked() {
                self.start_export();
            }
            if ui.button(tr("Cancel")).clicked() {
                self.export.open = false;
            }
        });
    }

    fn browse_output(&mut self) {
        let Some(doc) = &self.doc else { return };
        let current = output_path(&self.export.path, &doc.media.path);
        let mut dialog = rfd::FileDialog::new().set_title(tr("Output file"));
        if let Some(ext) = current.extension().map(|e| e.to_string_lossy().into_owned()) {
            dialog = dialog.add_filter(ext.to_uppercase(), &[ext]);
        }
        if let Some(name) = current.file_name() {
            dialog = dialog.set_file_name(name.to_string_lossy());
        }
        if let Some(dir) = current.parent().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.save_file() {
            self.export.path = path.to_string_lossy().into_owned();
        }
    }

    fn export_progress(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.export.job else { return };
        let fraction = job.progress.load(Ordering::Relaxed).min(1000) as f32 / 1000.0;
        let stage = job.stage.lock().map(|s| s.clone()).unwrap_or_default();
        ui.add(egui::Label::new(self.export.output.display().to_string()).wrap());
        ui.add_space(6.0);
        ui.label(if stage.is_empty() { tr("Preparing") } else { &stage });
        ui.add(egui::ProgressBar::new(fraction).show_percentage());
        ui.add_space(8.0);
        let cancelling = job.cancel.load(Ordering::Relaxed);
        if ui.add_enabled(!cancelling, egui::Button::new(tr("Cancel"))).clicked() {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }

    fn export_result(&mut self, ui: &mut egui::Ui) {
        let Some((result, output)) = &self.export.result else { return };
        let (mut close, mut folder, mut back) = (false, false, false);
        match result {
            Ok(report) => {
                ui.label(RichText::new(icons::prefixed(super::toolbar::glyph::CHECK, tr("Export finished"))).strong());
                ui.add(egui::Label::new(output.display().to_string()).wrap());
                ui.add_space(4.0);
                ui.label(trf!(
                    "Length {time}: {copied} frames copied, {encoded} re-encoded",
                    time = time::format(report.duration),
                    copied = report.copied,
                    encoded = report.reencoded
                ));
                for warning in &report.warnings {
                    let text = icons::prefixed(icons::TRIANGLE_ALERT, warning);
                    ui.add(egui::Label::new(RichText::new(text).color(ui.visuals().warn_fg_color)).wrap());
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    folder = ui.button(tr("Open folder")).clicked();
                    close = ui.button(tr("Close")).clicked();
                });
            }
            Err(e) => {
                let text = icons::prefixed(icons::TRIANGLE_ALERT, &trf!("Export failed: {error}", error = e));
                ui.add(egui::Label::new(RichText::new(text).color(ui.visuals().error_fg_color)).wrap());
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    back = ui.button(tr("Back")).clicked();
                    close = ui.button(tr("Close")).clicked();
                });
            }
        }
        if folder && let Err(e) = open_folder(output) {
            self.error(trf!("Could not open the folder: {error}", error = e));
        }
        if back {
            self.export.result = None;
        }
        if close {
            self.export.open = false;
            self.export.result = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_name_of_a_video_opened_by_a_relative_path() {
        let video = crate::media::VideoInfo {
            stream_index: 0,
            stream_id: None,
            codec: "h264".into(),
            profile: String::new(),
            level: 40,
            width: 1920,
            height: 1080,
            sar: (1, 1),
            fps: (25, 1),
            time_base: (1, 90_000),
            interlaced: false,
            top_field_first: false,
            pix_fmt: "yuv420p".into(),
            high_bit_depth: false,
            matrix: String::new(),
            transfer: String::new(),
            primaries: String::new(),
            range: String::new(),
        };
        let media = MediaInfo {
            path: crate::app::opening::absolute(PathBuf::from("sub/video.ts")),
            size: 0,
            modified: 0,
            container: Container::Ts,
            container_start: 0.0,
            duration: 1.0,
            video,
            audio: Vec::new(),
            subtitles: Vec::new(),
            chapters: Vec::new(),
        };
        let name = default_output(&media, ExportContainer::Source, "");
        let expected = std::env::current_dir().unwrap().join("sub").join("video_cut.ts");
        assert_eq!(output_path(&name.to_string_lossy(), &media.path), expected);
    }

    #[test]
    fn extensions() {
        let p = Path::new("/a/rec.m2ts");
        assert_eq!(extension(ExportContainer::Source, p, Container::Ts), "m2ts");
        assert_eq!(extension(ExportContainer::Mkv, p, Container::Ts), "mkv");
        assert_eq!(extension(ExportContainer::Source, Path::new("/a/rec"), Container::Mp4), "mp4");
    }
}
