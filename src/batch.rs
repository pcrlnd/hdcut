//! Exporting from the command line without a window: `--input` and `--output`.

use crate::app::{self, time};
use crate::config::Config;
use crate::edit::{CutList, SelectionMode};
use crate::i18n::tr;
use crate::index::Index;
use crate::media::Container;
use crate::plan::{default_segments, joined, plan_of};
use crate::project::Project;
use crate::{console, detect, export, ffmpeg, index};
use crossbeam_channel::{Receiver, RecvTimeoutError};
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

/// What the command line asks for.
pub struct Job {
    /// A video or a project.
    pub input: PathBuf,
    pub output: PathBuf,
    /// The one of the output's extension.
    pub container: Container,
    /// Id of the detector to run, if one was named.
    pub detector: Option<&'static str>,
    /// Also the last segment when it runs to the end of the file.
    pub last_too: bool,
    /// Replace an existing output.
    pub force: bool,
}

/// The container a file of this name is written as.
pub fn container_of(path: &Path) -> Option<Container> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "mp4" | "m4v" | "mov" => Some(Container::Mp4),
        "mkv" => Some(Container::Mkv),
        "ts" | "m2ts" | "mts" => Some(Container::Ts),
        _ => None,
    }
}

/// The detector id of a name of `--detection`.
pub fn detector_of(name: &str) -> Option<&'static str> {
    match name.to_ascii_lowercase().as_str() {
        "generic" => Some("general"),
        "ozonetv" => Some("ozonetv"),
        _ => None,
    }
}

/// Why the export ended early.
enum Stop {
    Cancelled,
    Failed(String),
}

impl From<String> for Stop {
    fn from(error: String) -> Stop {
        Stop::Failed(error)
    }
}

/// Runs the job; returns the exit code.
pub fn run(job: Job) -> i32 {
    console::init_batch();
    let mut screen = Screen { tty: std::io::stdout().is_terminal(), cancelled: false };
    match export_job(&job, &mut screen) {
        Ok(()) => 0,
        Err(Stop::Cancelled) => {
            println!("Cancelled");
            130
        }
        Err(Stop::Failed(e)) => {
            eprintln!("error: {e}");
            1
        }
    }
}

/// The progress on the console, and Ctrl+C.
struct Screen {
    tty: bool,
    /// Ctrl+C was pressed.
    cancelled: bool,
}

impl Screen {
    /// `Err` once Ctrl+C was pressed: nothing further is started.
    fn check(&mut self) -> Result<(), Stop> {
        self.cancelled |= console::quit_requested();
        if self.cancelled { Err(Stop::Cancelled) } else { Ok(()) }
    }

    /// Waits for the result of a stage, showing its name and progress. On Ctrl+C the stage is
    /// cancelled and still waited for, so that its processes end and its temporary file is removed.
    fn wait<T>(
        &mut self,
        result: &Receiver<Result<T, String>>,
        cancel: &AtomicBool,
        progress: &AtomicU32,
        stage: impl Fn() -> String,
    ) -> Result<T, Stop> {
        let mut shown = String::new();
        let result = loop {
            if self.check().is_err() {
                cancel.store(true, Ordering::Relaxed);
            }
            let line = if self.tty {
                format!("{} {}%", stage(), progress.load(Ordering::Relaxed).min(1000) / 10)
            } else {
                stage()
            };
            if line != shown {
                if self.tty {
                    // Padded, so that nothing of a longer line stays.
                    print!("\r{line:<width$}", width = shown.chars().count());
                    let _ = std::io::stdout().flush();
                } else {
                    println!("{line}");
                }
                shown = line;
            }
            match result.recv_timeout(Duration::from_millis(200)) {
                Ok(result) => break result,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Err("stopped unexpectedly".to_owned()),
            }
        };
        if self.tty {
            println!();
        }
        self.cancelled |= console::quit_requested();
        // Ctrl+C also reaches the processes of some stages (unix), which then fail by themselves.
        result.map_err(|e| if self.cancelled { Stop::Cancelled } else { Stop::Failed(e) })
    }
}

fn is_project(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case(app::PROJECT_EXTENSION))
}

/// The video of the project at `file`.
fn video_of(project: &Project, file: &Path) -> Result<PathBuf, String> {
    project.find_video(file).ok_or_else(|| {
        let mut message = format!("the video of the project was not found: {}", project.video.absolute);
        if let Some(dir) = file.parent().filter(|_| !project.video.relative.is_empty()) {
            message.push_str(&format!(" (nor {})", dir.join(&project.video.relative).display()));
        }
        message
    })
}

/// `start - end (length)` of the frames `start..end`.
fn span(index: &Index, start: u32, end: u32) -> String {
    let (start, end) = (time::of(index, start), time::of(index, end));
    format!("{} - {} ({})", time::format(start), time::format(end), time::format(end - start))
}

fn export_job(job: &Job, screen: &mut Screen) -> Result<(), Stop> {
    let full = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
    let (input, output) = (full(&job.input), full(&job.output));
    let is_input = || Stop::Failed(format!("the output is the input file: {}", output.display()));
    if !input.is_file() {
        return Err(format!("no such file: {}", job.input.display()).into());
    }
    if !output.parent().is_some_and(Path::is_dir) {
        return Err(format!("the folder of the output does not exist: {}", output.display()).into());
    }
    if export::same_file(&input, &output) {
        return Err(is_input());
    }
    if output.is_dir() {
        return Err(format!("the output is a folder: {}", output.display()).into());
    }
    if output.exists() && !job.force {
        return Err(format!("the output exists, --force replaces it: {}", output.display()).into());
    }

    let cfg = Config::load();
    let tools = ffmpeg::locate(cfg.tools_mode, &cfg.ffmpeg_path);
    screen.check()?;
    let Some(tools) = tools else {
        return Err("ffmpeg and ffprobe were not found; `hdcut --get-tools` downloads them".to_owned().into());
    };
    let (video, project) = if is_project(&input) {
        let project = Project::load(&input)?;
        let video = video_of(&project, &input)?;
        if export::same_file(&video, &output) {
            return Err(is_input());
        }
        (video, Some(project))
    } else {
        (input.clone(), None)
    };

    let progress = Arc::new(AtomicU32::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = crossbeam_channel::bounded(1);
    let (t, p, c) = (tools.clone(), progress.clone(), cancel.clone());
    std::thread::spawn(move || {
        let _ = tx.send(index::read_video(&t, &video, &p, &c));
    });
    let (media, index) = screen.wait(&rx, &cancel, &progress, || "Reading the file".to_owned())?;
    export::supported(&media)?;
    let (media, index) = (Arc::new(media), Arc::new(index));
    let total = index.len();

    // A project without --detection is exported as saved.
    let (mut cuts, detector) = match &project {
        Some(project) => {
            let (cuts, same) = project.cuts(media.size, &index);
            if !same {
                eprintln!("warning: {}", tr("The video differs from the one the project was made with: check the parts"));
            }
            (cuts, job.detector)
        }
        None => (CutList::new(SelectionMode::Remove), Some(job.detector.unwrap_or("general"))),
    };
    if let Some(id) = detector {
        screen.check()?;
        let detector = detect::by_id(id);
        let running = detect::start(detector, tools.clone(), media.clone(), index.clone(), cfg.video_decoding);
        let name = || format!("Detecting commercials ({})", detector.name());
        let found = screen.wait(&running.rx, &running.cancel, &running.progress, name)?;
        println!("Found parts: {}", found.parts.len());
        for &(start, end) in &found.parts {
            println!("  {}", span(&index, start, end));
        }
        for note in &found.notes {
            println!("note: {note}");
        }
        // As in the window: an empty result leaves the detected parts of a project alone.
        if !found.parts.is_empty() {
            let min_frames = (detect::MIN_LEFTOVER / index.frame_duration()).round() as u32;
            cuts.replace_detected(found.parts, min_frames, total);
        }
    }

    if cuts.removed(total).is_empty() {
        let why = if detector.is_some() { "no commercials were found" } else { "the project removes nothing" };
        return Err(format!("{why}, nothing was exported").into());
    }
    let segments = cuts.segments(total);
    if segments.is_empty() {
        return Err("everything is removed: there is nothing to export".to_owned().into());
    }
    let chosen = default_segments(&segments, total, job.last_too);
    println!("Segments:");
    for (k, r) in segments.iter().enumerate() {
        let n = k + 1;
        let what = if chosen.contains(&n) {
            "exported"
        } else {
            "left out: it runs to the end of the recording, --export-last-segment exports it"
        };
        println!("  {n}. {}  {what}", span(&index, r.start, r.end));
    }
    let ranges = joined(&chosen.iter().map(|&n| segments[n - 1].clone()).collect::<Vec<_>>());
    let plan = plan_of(&index, ranges);

    screen.check()?;
    let settings = export::Settings {
        container: job.container,
        quality: cfg.export_quality,
        output: output.clone(),
        audio: None,
        subtitles: None,
    };
    let running = export::start(tools, media, index, plan, settings);
    let stage = || {
        let stage = running.stage.lock().map(|s| s.clone()).unwrap_or_default();
        if stage.is_empty() { "Preparing".to_owned() } else { stage }
    };
    let report = screen.wait(&running.result, &running.cancel, &running.progress, stage)?;
    println!("Exported {}", output.display());
    println!("Length {}: {} frames copied, {} re-encoded", time::format(report.duration), report.copied, report.reencoded);
    for warning in &report.warnings {
        eprintln!("warning: {warning}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containers_of_extensions() {
        for (name, container) in [
            ("a.mp4", Some(Container::Mp4)),
            ("a.M4V", Some(Container::Mp4)),
            ("a.mov", Some(Container::Mp4)),
            ("a.mkv", Some(Container::Mkv)),
            ("a.ts", Some(Container::Ts)),
            ("a.M2TS", Some(Container::Ts)),
            ("a.mts", Some(Container::Ts)),
            ("a.avi", None),
            ("a", None),
            (".mkv", None),
        ] {
            assert_eq!(container_of(Path::new(name)), container, "{name}");
        }
    }

    #[test]
    fn detection_names() {
        assert_eq!(detector_of("generic"), Some("general"));
        assert_eq!(detector_of("OzoneTV"), Some("ozonetv"));
        assert_eq!(detector_of("general"), None);
        assert_eq!(detector_of(""), None);
        for name in ["generic", "ozonetv"] {
            let id = detector_of(name).unwrap();
            assert_eq!(detect::by_id(id).id(), id);
        }
    }
}
