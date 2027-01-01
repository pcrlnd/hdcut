//! Commercial detection: the detector interface, the list of detectors and running one on a
//! thread. A detector proposes the parts to remove; the user fine-tunes them afterwards.
//!
//! `frames` measures pictures, `sound` the audio, `overlay` channel graphics. Adding a TV network
//! takes one file in `networks` and one line in `all` (docs/detectors.md).

#![allow(dead_code)]

pub mod frames;
pub mod general;
pub mod networks;
pub mod overlay;
pub mod sound;

use crate::config::VideoDecoding;
use crate::ffmpeg::Tools;
use crate::index::Index;
use crate::media::MediaInfo;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// What a cancelled detection fails with (the same text as for the index).
pub const CANCELLED: &str = crate::index::CANCELLED;

/// What a manual part leaves of a found range is dropped when shorter than this, in seconds.
pub const MIN_LEFTOVER: f64 = 10.0;

/// What a detector works on.
pub struct Context<'a> {
    pub tools: &'a Tools,
    pub media: &'a MediaInfo,
    pub index: &'a Index,
    pub decoding: VideoDecoding,
    /// 0..=1000.
    pub progress: &'a AtomicU32,
    pub cancel: &'a AtomicBool,
}

impl Context<'_> {
    /// `Err(CANCELLED)` once the user has cancelled.
    pub fn check_cancel(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) { Err(CANCELLED.to_owned()) } else { Ok(()) }
    }

    /// Moves the progress to `fraction` (0..=1) of the way from `from` to `to`; it never goes back.
    pub fn report(&self, from: u32, to: u32, fraction: f64) {
        let v = from as f64 + (to.saturating_sub(from)) as f64 * fraction.clamp(0.0, 1.0);
        self.progress.fetch_max(v as u32, Ordering::Relaxed);
    }
}

/// What a detector found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    /// Frames to remove, half open, sorted, not overlapping.
    pub parts: Vec<(u32, u32)>,
    /// Translated remarks for the user.
    pub notes: Vec<String>,
}

pub trait Detector: Sync {
    /// Stable, for the settings.
    fn id(&self) -> &'static str;
    /// Shown in the dropdown (translated).
    fn name(&self) -> &'static str;
    /// Shown as the tooltip (translated).
    fn description(&self) -> &'static str;
    /// Runs on a worker thread; may take minutes.
    fn detect(&self, cx: &Context) -> Result<Found, String>;
}

/// The detectors in the order of the dropdown: the general one first, then the TV networks.
pub fn all() -> &'static [&'static dyn Detector] {
    &[&general::General, &networks::ozone::OzoneTv]
}

/// The detector with this id; the general one for an unknown id.
pub fn by_id(id: &str) -> &'static dyn Detector {
    all().iter().copied().find(|d| d.id() == id).unwrap_or(all()[0])
}

/// A detection on its own thread. Dropping it cancels it.
pub struct Running {
    pub progress: Arc<AtomicU32>,
    pub cancel: Arc<AtomicBool>,
    /// The one result.
    pub rx: crossbeam_channel::Receiver<Result<Found, String>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub fn start(detector: &'static dyn Detector, tools: Tools, media: Arc<MediaInfo>, index: Arc<Index>, decoding: VideoDecoding) -> Running {
    let progress = Arc::new(AtomicU32::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = crossbeam_channel::bounded(1);
    let (p, c) = (progress.clone(), cancel.clone());
    std::thread::spawn(move || {
        let cx = Context { tools: &tools, media: &media, index: &index, decoding, progress: &p, cancel: &c };
        let result = detector.detect(&cx);
        p.store(1000, Ordering::Relaxed);
        let _ = tx.send(result);
    });
    Running { progress, cancel, rx }
}
