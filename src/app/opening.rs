//! Opening a video or a project (probe and index on a thread), saving projects, and asking about
//! unsaved changes before they would be lost.

use super::{CutApp, Document, PROJECT_EXTENSION, VERSION, VIDEO_EXTENSIONS};
use crate::history::History;
use crate::i18n::{tr, trf};
use crate::icons;
use crate::index::{self, Index};
use crate::media::MediaInfo;
use crate::project::Project;
use crossbeam_channel::{Receiver, TryRecvError};
use eframe::egui::{self, RichText};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

/// A video being read.
pub struct Opening {
    video: PathBuf,
    /// The project that asked for it, with its file.
    project: Option<(PathBuf, Project)>,
    progress: Arc<AtomicU32>,
    cancel: Arc<AtomicBool>,
    rx: Receiver<Result<(MediaInfo, Index), String>>,
}

/// A second open, or closing the window, drops the job, which stops it.
impl Drop for Opening {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// A question that waits for the user.
pub enum Pending {
    /// Unsaved changes, before opening another file.
    Open(PathBuf),
    /// Unsaved changes, before quitting.
    Quit,
    /// An export is running while the window is closed.
    QuitExport,
    /// The video of a project is not where it was.
    Locate(PathBuf, Project),
    /// Save as added the extension and that file exists; `then` is the question the save answered.
    Overwrite { path: PathBuf, then: Option<Box<Pending>> },
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// `path` from the root, so that folders taken from it mean the same later (not `canonicalize`: no
/// `\\?\` paths on Windows, links stay).
pub(super) fn absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

fn is_project(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(PROJECT_EXTENSION))
}

impl CutApp {
    /// Opens a video or a project, asking first when changes would be lost.
    pub(super) fn open_path(&mut self, path: PathBuf) {
        let path = absolute(path);
        if self.doc.as_ref().is_some_and(Document::dirty) {
            self.pending = Some(Pending::Open(path));
        } else {
            self.start_open(path);
        }
    }

    fn start_open(&mut self, path: PathBuf) {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            self.cfg.last_dir = dir.to_string_lossy().into_owned();
        }
        self.message = None;
        if !is_project(&path) {
            self.load_video(path, None);
            return;
        }
        match Project::load(&path) {
            Ok(project) => match project.find_video(&path) {
                Some(video) => self.load_video(video, Some((path, project))),
                None => self.pending = Some(Pending::Locate(path, project)),
            },
            Err(e) => self.error(e),
        }
    }

    fn load_video(&mut self, video: PathBuf, project: Option<(PathBuf, Project)>) {
        let Some(tools) = self.tools.clone() else {
            self.error(tr("Tools were not found"));
            self.message_download = true;
            return;
        };
        self.stop_play();
        if let Some(job) = self.detecting.take() {
            job.cancel();
            self.info(tr("The detection was cancelled: another file is being opened"));
        }
        let progress = Arc::new(AtomicU32::new(0));
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (p, c, path, ctx) = (progress.clone(), cancel.clone(), video.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(index::read_video(&tools, &path, &p, &c));
            ctx.request_repaint();
        });
        // Replacing a running job cancels it.
        self.opening = Some(Opening { video, project, progress, cancel, rx });
    }

    pub(super) fn poll_opening(&mut self) {
        let Some(job) = &self.opening else { return };
        // While a question is open the result waits in its channel: a new video would replace the project
        // the question is about.
        if self.pending.is_some() {
            self.ctx.request_repaint_after(Duration::from_millis(100));
            return;
        }
        let result = match job.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                self.ctx.request_repaint_after(Duration::from_millis(100));
                return;
            }
            Err(TryRecvError::Disconnected) => Err(tr("Reading the file failed").to_owned()),
        };
        let Some(mut job) = self.opening.take() else { return };
        let project = job.project.take();
        match result {
            Ok((media, index)) => self.show_document(media, index, project),
            Err(e) if e == index::CANCELLED => {}
            Err(e) => {
                let missing_tool = e.contains("ffprobe");
                self.error(format!("{}: {e}", file_name(&job.video)));
                self.message_download = missing_tool;
            }
        }
    }

    fn show_document(&mut self, media: MediaInfo, index: Index, project: Option<(PathBuf, Project)>) {
        if self.doc.is_some() {
            self.player_closed();
        }
        self.export.close();
        self.notes = None;
        self.clear_marks();
        self.selected_part = None;
        self.parts_ui = Default::default();
        self.timeline = Default::default();
        let index = Arc::new(index);
        let keys: Vec<u32> = (0..index.len()).filter(|&n| index.is_key(n)).collect();
        let mut cuts = crate::edit::CutList::new(self.cfg.selection_mode);
        let (mut position, mut project_path, mut warning) = (0, None, None);
        let mut detector = self.cfg.detector.clone();
        if let Some((file, project)) = project {
            let (loaded, same) = project.cuts(media.size, &index);
            if !same {
                warning = Some(tr("The video differs from the one the project was made with: check the parts").to_owned());
            }
            cuts = loaded;
            position = project.position.min(index.len() - 1);
            if !project.detector.is_empty() {
                detector = project.detector.clone();
            }
            project_path = Some(file);
        }
        let plan = crate::plan::plan(&index, &cuts);
        let message = trf!("Opened {name}", name = file_name(&media.path));
        self.doc = Some(Document {
            media: Arc::new(media),
            index,
            keys,
            saved: cuts.clone(),
            cuts,
            history: History::default(),
            plan,
            project_path,
            detector,
        });
        self.pos = position;
        self.player_opened();
        self.seek(position);
        match warning {
            Some(text) => self.error(text),
            None => self.info(message),
        }
    }

    /// The panel shown while a video is being read.
    pub(super) fn opening_ui(&mut self, ui: &mut egui::Ui) {
        let Some(job) = &self.opening else { return };
        let fraction = job.progress.load(Ordering::Relaxed).min(1000) as f32 / 1000.0;
        let name = file_name(&job.video);
        let mut cancel = false;
        ui.centered_and_justified(|ui| {
            egui::Frame::popup(ui.style()).corner_radius(10.0).inner_margin(20.0).show(ui, |ui| {
                ui.set_width(360.0_f32.min(ui.available_width()));
                ui.vertical_centered(|ui| {
                    ui.add(egui::Label::new(RichText::new(name).strong()).truncate());
                    ui.add_space(8.0);
                    ui.label(tr("Reading the file\u{2026}"));
                    ui.add(egui::ProgressBar::new(fraction).show_percentage());
                    ui.add_space(8.0);
                    cancel = ui.button(tr("Cancel")).clicked();
                });
            });
        });
        if cancel {
            self.opening = None;
            self.info(tr("Opening cancelled"));
        }
    }

    /// Saves the project, asking for a file the first time. False when nothing was saved.
    pub(super) fn save_project(&mut self) -> bool {
        match self.doc.as_ref().and_then(|d| d.project_path.clone()) {
            Some(path) => self.write_project(path),
            None => self.save_project_as(),
        }
    }

    pub(super) fn save_project_as(&mut self) -> bool {
        let Some(doc) = &self.doc else { return false };
        let current = doc.project_path.clone().unwrap_or_else(|| doc.media.path.with_extension(PROJECT_EXTENSION));
        let mut dialog = rfd::FileDialog::new()
            .set_title(tr("Save project"))
            .add_filter(tr("Project"), &[PROJECT_EXTENSION])
            .set_file_name(file_name(&current));
        if let Some(dir) = current.parent().filter(|d| d.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut path) = dialog.save_file() else { return false };
        if !is_project(&path) {
            path.as_mut_os_string().push(format!(".{PROJECT_EXTENSION}"));
            // The dialog only asked about the name without the extension.
            if path.exists() {
                self.pending = Some(Pending::Overwrite { path, then: None });
                return false;
            }
        }
        self.write_project(path)
    }

    fn write_project(&mut self, path: PathBuf) -> bool {
        let Some(doc) = &mut self.doc else { return false };
        let project = Project::new(&path, &doc.media.path, doc.media.size, &doc.index, &doc.cuts, self.pos, &doc.detector);
        match project.save(&path) {
            Ok(()) => {
                doc.saved = doc.cuts.clone();
                let message = trf!("Saved {name}", name = file_name(&path));
                doc.project_path = Some(path);
                self.info(message);
                true
            }
            Err(e) => {
                self.error(e);
                false
            }
        }
    }

    /// The window title follows the file and whether there are unsaved changes.
    pub(super) fn update_title(&mut self) {
        let title = match &self.doc {
            Some(doc) => {
                let shown = doc.project_path.as_deref().unwrap_or(&doc.media.path);
                let star = if doc.dirty() { " *" } else { "" };
                format!("hdcut {VERSION} - {}{star}", file_name(shown))
            }
            None => format!("hdcut {VERSION}"),
        };
        if title != self.title {
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    /// Stops the window from closing while something would be lost.
    pub(super) fn guard_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) || self.allow_close {
            return;
        }
        let question = if self.export.running() {
            Pending::QuitExport
        } else if self.doc.as_ref().is_some_and(Document::dirty) {
            Pending::Quit
        } else {
            return;
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        // The question must be seen: a minimized window comes back.
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
        self.pending = Some(question);
    }

    /// The user chose to stay: an installed update does not restart the program at a later quit.
    fn stay(&mut self) {
        crate::console::rearm();
        if self.relaunch.take().is_some() {
            self.info(tr("The update is installed: it starts the next time"));
        }
    }

    fn quit_now(&mut self, ctx: &egui::Context) {
        self.allow_close = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// The modal of the pending question.
    pub(super) fn pending_ui(&mut self, ctx: &egui::Context) {
        #[derive(PartialEq)]
        enum Answer {
            Save,
            Discard,
            Locate,
            Replace,
            Stop,
            Cancel,
        }
        let Some(pending) = &self.pending else { return };
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("pending")).show(ctx, |ui| {
            ui.set_max_width(420.0);
            match pending {
                Pending::Open(_) | Pending::Quit => {
                    ui.label(RichText::new(tr("Save the changes to the removed parts?")).strong());
                    ui.label(tr("The project has unsaved changes."));
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tr("Save")).clicked() {
                            answer = Some(Answer::Save);
                        }
                        if ui.button(tr("Don't save")).clicked() {
                            answer = Some(Answer::Discard);
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            answer = Some(Answer::Cancel);
                        }
                    });
                }
                Pending::Overwrite { path, .. } => {
                    ui.label(RichText::new(tr("Replace the existing file?")).strong());
                    ui.add(egui::Label::new(RichText::new(path.display().to_string()).weak()).wrap());
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tr("Replace")).clicked() {
                            answer = Some(Answer::Replace);
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            answer = Some(Answer::Cancel);
                        }
                    });
                }
                Pending::QuitExport => {
                    ui.label(RichText::new(tr("An export is running.")).strong());
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tr("Stop the export and quit")).clicked() {
                            answer = Some(Answer::Stop);
                        }
                        if ui.button(tr("Keep exporting")).clicked() {
                            answer = Some(Answer::Cancel);
                        }
                    });
                }
                Pending::Locate(_, project) => {
                    ui.label(RichText::new(icons::prefixed(icons::TRIANGLE_ALERT, tr("The video of this project was not found"))).strong());
                    ui.add(egui::Label::new(RichText::new(&project.video.absolute).weak()).wrap());
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.button(tr("Locate the video\u{2026}")).clicked() {
                            answer = Some(Answer::Locate);
                        }
                        if ui.button(tr("Cancel")).clicked() {
                            answer = Some(Answer::Cancel);
                        }
                    });
                }
            }
        });
        if answer.is_none() && modal.should_close() {
            answer = Some(Answer::Cancel);
        }
        let Some(answer) = answer else { return };
        if answer == Answer::Cancel {
            self.pending = None;
            self.stay();
            return;
        }
        if answer == Answer::Locate {
            let mut dialog = rfd::FileDialog::new()
                .set_title(tr("Locate the video\u{2026}"))
                .add_filter(tr("Video"), VIDEO_EXTENSIONS)
                .add_filter(tr("All files"), &["*"]);
            if let Some(dir) = Path::new(&self.cfg.last_dir).is_dir().then_some(&self.cfg.last_dir) {
                dialog = dialog.set_directory(dir);
            }
            if let Some(video) = dialog.pick_file()
                && let Some(Pending::Locate(file, project)) = self.pending.take()
            {
                self.load_video(absolute(video), Some((file, project)));
            }
            return;
        }
        let mut next = self.pending.take();
        match answer {
            Answer::Save if !self.save_project() => {
                // A question about replacing a file goes on with this one afterwards; a save that
                // is cancelled or fails keeps the changes and drops it.
                match &mut self.pending {
                    Some(Pending::Overwrite { then, .. }) => *then = next.map(Box::new),
                    _ => self.stay(),
                }
                return;
            }
            Answer::Replace => {
                let Some(Pending::Overwrite { path, then }) = next else { return };
                if !self.write_project(path) {
                    self.stay();
                    return;
                }
                next = then.map(|b| *b);
            }
            _ => {}
        }
        match next {
            Some(Pending::Open(path)) => self.start_open(path),
            Some(Pending::Quit) => self.quit_now(ctx),
            Some(Pending::QuitExport) => {
                self.export.stop_and_wait();
                if self.doc.as_ref().is_some_and(Document::dirty) {
                    self.pending = Some(Pending::Quit);
                } else {
                    self.quit_now(ctx);
                }
            }
            _ => {}
        }
    }
}
