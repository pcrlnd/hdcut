//! Playing and stepping: the built-in player, the transport row and what the other parts of the
//! window call.
//!
//! The sound is the clock: the picture shown is the frame at the time that is heard. Without
//! sound a wall clock runs instead. Removed parts are jumped over by joining the kept stretches
//! in one sound stream, and a picture stream for the next stretch is started before the jump.

use super::CutApp;
use super::colors::Palette;
use super::menus::rich;
use super::mpv_bridge::MpvPlayer;
use super::rows::{self, Item};
use super::time;
use crate::audio::{self, Overview, Pcm};
use crate::config::{RemovedParts, VideoDecoding};
use crate::i18n::{tr, trf};
use crate::icons;
use crate::index::{FrameKind, Index};
use crate::media::AudioInfo;
use crate::plan::FrameFate;
use crate::playback::{self, Chunk, Control, Opening, Player};
use crate::video::{self, OUT_LINES, Picture, Repaint, Spec, Stills, Stream};
use eframe::egui::{self, RichText, TextureHandle, Ui};
use std::ops::Range;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The stream of the next kept stretch is started this long before the jump to it.
const PREPARE_AHEAD: f64 = 4.0;
/// Picture streams at once.
const MAX_STREAMS: usize = 3;
/// An edit closer ahead of the clock than this starts playing anew.
const REPLAN_MARGIN: f64 = 0.7;
/// The clock starts after this long even without the first picture or sound.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// A sound device that takes longer to open is not waited for: the playing starts without sound.
const OPEN_WAIT: Duration = Duration::from_secs(3);
/// A sound clock that has not moved for this long with sound queued is given up.
const STALLED: Duration = Duration::from_millis(1500);
/// Sound queued ahead of what is played (seconds).
const QUEUE_AHEAD: f64 = 1.0;
/// Seeks closer together than `SCRUB_GAP` restart the playing only after `SCRUB_WAIT`.
const SCRUB_GAP: Duration = Duration::from_millis(250);
const SCRUB_WAIT: Duration = Duration::from_millis(150);

// ------------------------------------------------------------------------------------------------ schedule

/// A kept stretch of the playing: the frames, and where it is in the stream of sound.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Segment {
    pub frames: Range<u32>,
    /// Timeline time of the first frame.
    pub t0: f64,
    pub len: f64,
    /// Seconds of the stream at which it starts.
    pub at: f64,
}

/// Timeline time where frame `n` starts; the end of the video for `n == len`.
fn time_of(index: &Index, n: u32) -> f64 {
    if n >= index.len() { index.end_time() } else { index.time(n) }
}

fn segment(index: &Index, frames: Range<u32>, at: f64) -> Segment {
    let t0 = time_of(index, frames.start);
    let len = (time_of(index, frames.end) - t0).max(0.0);
    Segment { frames, t0, len, at }
}

/// What is played from frame `from` on: everything, or with `skip` what is left between the
/// removed ranges (sorted and disjoint).
pub(super) fn segments(index: &Index, removed: &[Range<u32>], from: u32, skip: bool) -> Vec<Segment> {
    let total = index.len();
    let mut ranges = Vec::new();
    let mut cur = from.min(total);
    if skip {
        for r in removed {
            if r.end <= cur {
                continue;
            }
            if r.start > cur {
                ranges.push(cur..r.start.min(total));
            }
            cur = r.end.min(total);
        }
    }
    if cur < total {
        ranges.push(cur..total);
    }
    let mut at = 0.0;
    ranges
        .into_iter()
        .map(|r| {
            let s = segment(index, r, at);
            at += s.len;
            s
        })
        .collect()
}

/// What is skipped when playing around the cuts: every frame further than `seconds` from all cut
/// edges, the boundaries between kept and removed video, whichever side of them it is on. The
/// removed ranges are sorted, disjoint and never touching.
pub(super) fn away_from_cuts(index: &Index, removed: &[Range<u32>], seconds: f64) -> Vec<Range<u32>> {
    let total = index.len();
    // The boundary at time `t`.
    let at = |t: f64| if t >= index.end_time() - 1e-6 { total } else { index.frame_at(t.max(0.0)) };
    let mut out = Vec::new();
    let mut from = 0;
    // The ends of the recording are not cuts. The edges are in order, so their windows are too.
    for e in removed.iter().flat_map(|r| [r.start, r.end]).filter(|&e| e > 0 && e < total) {
        let t = time_of(index, e);
        let start = at(t - seconds);
        if start > from {
            out.push(from..start);
        }
        from = from.max(at(t + seconds));
    }
    if from < total {
        out.push(from..total);
    }
    out
}

/// Seconds of the whole stream.
pub(super) fn total(segs: &[Segment]) -> f64 {
    segs.last().map_or(0.0, |s| s.at + s.len)
}

/// The segment and the frame at `h` seconds of the stream (clamped to what there is); `segs`
/// must not be empty.
pub(super) fn locate(index: &Index, segs: &[Segment], h: f64) -> (usize, u32) {
    let i = segs.partition_point(|s| s.at + s.len <= h + 1e-6).min(segs.len().saturating_sub(1));
    let Some(s) = segs.get(i) else { return (0, 0) };
    let t = s.t0 + (h - s.at).max(0.0);
    let f = index.frame_at(t).clamp(s.frames.start, s.frames.end.saturating_sub(1).max(s.frames.start));
    (i, f)
}

/// What an edit means for a running playing.
#[derive(Debug, PartialEq)]
pub(super) enum Replan {
    Same,
    /// The new list; the sound queued from stream second `cut` on has to be replaced.
    Continue { segs: Vec<Segment>, cut: f64 },
    /// The change is at the clock: start anew at this frame.
    Restart(u32),
}

/// The list after the removed parts (or the mode) changed while `h` seconds have been heard.
pub(super) fn replan(index: &Index, segs: &[Segment], h: f64, removed: &[Range<u32>], skip: bool) -> Replan {
    if segs.is_empty() {
        return Replan::Same;
    }
    let (i, frame) = locate(index, segs, h);
    if skip && removed.iter().any(|r| r.contains(&frame)) {
        return Replan::Restart(frame);
    }
    let current = &segs[i];
    let len = index.len();
    let end = if skip { removed.iter().map(|r| r.start).find(|&s| s > frame).unwrap_or(len).min(len) } else { len };
    let mut new = segs[..i].to_vec();
    new.push(segment(index, current.frames.start..end, current.at));
    if end < len {
        let offset = total(&new);
        new.extend(segments(index, removed, end, skip).into_iter().map(|s| Segment { at: s.at + offset, ..s }));
    }
    let mut k = i;
    let cut = loop {
        match (segs.get(k), new.get(k)) {
            (None, None) => return Replan::Same,
            (Some(a), Some(b)) if a.frames == b.frames => k += 1,
            (Some(a), Some(b)) if a.frames.start == b.frames.start => break a.at + a.len.min(b.len),
            (Some(a), Some(_)) => break a.at,
            (Some(_), None) => break total(&new),
            (None, Some(_)) => break total(segs),
        }
    };
    if cut - h < REPLAN_MARGIN { Replan::Restart(frame) } else { Replan::Continue { segs: new, cut } }
}

fn sample(seconds: f64, rate: u32) -> u64 {
    (seconds * rate as f64).round() as u64
}

// ------------------------------------------------------------------------------------------------ the sound

/// The thread that gives the sound of the segments to the output.
struct Producer {
    alive: Arc<Mutex<bool>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The run of the stream samples `from..to` of segment `seg`.
fn pcm_of(source: &audio::Source, seg: &Segment, from: u64, to: u64, rate: u32) -> Pcm {
    let t = seg.t0 + (from as f64 / rate as f64 - seg.at).max(0.0);
    Pcm::start(source.clone(), t, to - from, rate)
}

/// Pushes under the lock, so nothing is pushed after `stop`. False: stopped.
fn push(alive: &Mutex<bool>, feed: &playback::Feed, pos: &mut u64, frames: Vec<[f32; 2]>, rate: u32) -> bool {
    loop {
        {
            let a = lock(alive);
            if !*a {
                return false;
            }
            if feed.total() <= feed.played() + sample(QUEUE_AHEAD, rate) {
                let n = frames.len() as u64;
                let ok = feed.push(Arc::new(Chunk { start: *pos, frames }));
                *pos += n;
                return ok;
            }
        }
        if !feed.current() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

impl Producer {
    /// Feeds from stream sample `from` on; `first` is the run that starts there, if already begun.
    fn start(feed: playback::Feed, source: audio::Source, segs: Vec<Segment>, from: u64, mut first: Option<Pcm>, rate: u32) -> Producer {
        let alive = Arc::new(Mutex::new(true));
        let a = alive.clone();
        std::thread::spawn(move || {
            let spans: Vec<(Segment, u64, u64)> = segs
                .iter()
                .filter_map(|s| {
                    let (b, e) = (sample(s.at, rate).max(from), sample(s.at + s.len, rate));
                    (e > b).then(|| (s.clone(), b, e))
                })
                .collect();
            let mut pos = from;
            let mut ahead: Option<Pcm> = None;
            for (k, (seg, begin, end)) in spans.iter().enumerate() {
                let mut pcm = first.take().or_else(|| ahead.take()).unwrap_or_else(|| pcm_of(&source, seg, *begin, *end, rate));
                // The next one is started now, so it is there at the jump.
                ahead = spans.get(k + 1).map(|(s, b, e)| pcm_of(&source, s, *b, *e, rate));
                pos = pos.max(*begin);
                loop {
                    if !*lock(&a) {
                        return;
                    }
                    match pcm.next(Duration::from_millis(20)) {
                        Ok(Some(block)) => {
                            if !push(&a, &feed, &mut pos, block, rate) {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(_) => {}
                    }
                }
            }
            // Silence after the end, so the clock runs past it; the stream is not finished.
            for _ in 0..(rate as usize).div_ceil(audio::BLOCK) {
                if !push(&a, &feed, &mut pos, vec![[0.0; 2]; audio::BLOCK], rate) {
                    return;
                }
            }
        });
        Producer { alive }
    }

    fn stop(&self) {
        *lock(&self.alive) = false;
    }
}

impl Drop for Producer {
    fn drop(&mut self) {
        self.stop();
    }
}

// ------------------------------------------------------------------------------------------------ the engine

enum ClockState {
    /// Waiting for the first picture and sound.
    Starting { pcm: Option<Pcm> },
    Wall { from: f64, since: Instant },
    Sound { feed: playback::Feed, producer: Producer, rate: u32, heard: f64, moved: Instant },
}

/// What a poll found.
#[derive(Debug, Default)]
pub(super) struct Poll {
    pub finished: bool,
    /// The sound output does not run: a wall clock goes on.
    pub sound_lost: bool,
}

/// One run of the built-in player.
pub(super) struct Engine {
    spec: Spec,
    sound: Option<audio::Source>,
    pub segs: Vec<Segment>,
    removed: Vec<Range<u32>>,
    skip: bool,
    /// Picture streams by the first frame of their segment.
    streams: Vec<(u32, Stream)>,
    clock: ClockState,
    /// The frame at the clock.
    pub frame: u32,
    pub picture: Option<Arc<Picture>>,
    repaint: Repaint,
    created: Instant,
}

impl Engine {
    /// `sound`: the source and the output's rate, `None` for a wall clock. `None` when nothing is
    /// left to play from `from`.
    pub fn new(spec: Spec, sound: Option<(audio::Source, u32)>, removed: Vec<Range<u32>>, skip: bool, from: u32, repaint: Repaint) -> Option<Engine> {
        let segs = segments(&spec.index, &removed, from, skip);
        let first = segs.first()?;
        let frame = first.frames.start;
        let stream = Stream::start(spec.clone(), frame, None, repaint.clone());
        let pcm = sound.as_ref().map(|(s, rate)| pcm_of(s, first, 0, sample(first.len, *rate), *rate));
        Some(Engine {
            sound: sound.map(|s| s.0),
            streams: vec![(frame, stream)],
            clock: ClockState::Starting { pcm },
            frame,
            picture: None,
            removed,
            skip,
            segs,
            repaint,
            created: Instant::now(),
            spec,
        })
    }

    /// Seconds of the stream at the clock.
    pub fn heard(&self) -> f64 {
        match &self.clock {
            ClockState::Starting { .. } => 0.0,
            ClockState::Wall { from, since } => from + since.elapsed().as_secs_f64(),
            ClockState::Sound { heard, .. } => *heard,
        }
    }

    pub fn started(&self) -> bool {
        !matches!(self.clock, ClockState::Starting { .. })
    }

    pub fn stream_error(&self) -> Option<&str> {
        self.streams.iter().find_map(|(_, s)| s.error.as_deref())
    }

    fn try_start(&mut self, out: Option<&Control>) {
        let ClockState::Starting { pcm } = &mut self.clock else { return };
        let picture = self.streams.first_mut().is_none_or(|(_, s)| s.ready());
        let sound = pcm.as_mut().is_none_or(Pcm::ready);
        if !(picture && sound) && self.created.elapsed() < START_TIMEOUT {
            return;
        }
        let pcm = pcm.take();
        self.clock = match (out, pcm, &self.sound) {
            (Some(out), Some(pcm), Some(source)) => {
                let feed = out.begin_stream();
                let rate = out.rate();
                let producer = Producer::start(feed.clone(), source.clone(), self.segs.clone(), 0, Some(pcm), rate);
                ClockState::Sound { feed, producer, rate, heard: 0.0, moved: Instant::now() }
            }
            _ => ClockState::Wall { from: 0.0, since: Instant::now() },
        };
    }

    /// Takes in an edit or a change of the mode. `Some(frame)`: the playing has to start anew
    /// there.
    pub fn edit(&mut self, removed: Vec<Range<u32>>, skip: bool) -> Option<u32> {
        if removed == self.removed && skip == self.skip {
            return None;
        }
        self.removed = removed;
        self.skip = skip;
        if !self.started() {
            return Some(self.frame);
        }
        match replan(&self.spec.index, &self.segs, self.heard(), &self.removed, skip) {
            Replan::Same => None,
            Replan::Restart(f) => Some(f),
            Replan::Continue { segs, cut } => {
                if let (ClockState::Sound { feed, producer, rate, .. }, Some(source)) = (&mut self.clock, &self.sound) {
                    producer.stop();
                    // Only about a second is queued: where the change is beyond it, the new list
                    // goes on from the end of the queue, which both lists share.
                    let at = sample(cut, *rate).min(feed.total());
                    if !feed.cut(at) {
                        return Some(self.frame);
                    }
                    *producer = Producer::start(feed.clone(), source.clone(), segs.clone(), at, None, *rate);
                }
                self.segs = segs;
                None
            }
        }
    }

    /// Advances to what is heard now and picks the picture.
    pub fn poll(&mut self, out: Option<&Control>) -> Poll {
        let mut result = Poll::default();
        self.try_start(out);
        if !self.started() {
            self.picture = self.streams.first_mut().and_then(|(_, s)| s.poll(self.frame)).or(self.picture.take());
            return result;
        }
        if let ClockState::Sound { feed, rate, heard, moved, .. } = &mut self.clock {
            let now = feed.heard_frames() / *rate as f64;
            if now > *heard {
                *heard = now;
                *moved = Instant::now();
            } else if moved.elapsed() > STALLED && feed.total() > sample(*heard + 0.3, *rate) {
                result.sound_lost = true;
                let from = *heard;
                self.clock = ClockState::Wall { from, since: Instant::now() };
            }
        }
        let h = self.heard();
        let end = total(&self.segs);
        let (i, frame) = locate(&self.spec.index, &self.segs, h);
        self.frame = frame;
        result.finished = h >= end - 1e-4;
        self.pictures(i, h);
        result
    }

    /// Keeps the streams of the current and the coming segments, and takes the picture.
    fn pictures(&mut self, i: usize, h: f64) {
        let wanted: Vec<u32> = self.segs[i..]
            .iter()
            .enumerate()
            .take_while(|(k, s)| *k == 0 || s.at - h < PREPARE_AHEAD)
            .take(MAX_STREAMS)
            .map(|(_, s)| s.frames.start)
            .collect();
        self.streams.retain(|(k, _)| wanted.contains(k));
        for (k, &start) in wanted.iter().enumerate() {
            if !self.streams.iter().any(|(s, _)| *s == start) {
                let first = if k == 0 { self.frame } else { start };
                self.streams.push((start, Stream::start(self.spec.clone(), first, None, self.repaint.clone())));
            }
        }
        let Some(&key) = wanted.first() else { return };
        let end = self.segs[i].frames.end;
        let frame = self.frame;
        let Some((_, stream)) = self.streams.iter_mut().find(|(s, _)| *s == key) else { return };
        if let Some(p) = stream.poll(frame) {
            self.picture = Some(p);
        }
        // A decoder that has fallen behind is started again further on.
        if stream.needs_restart(frame) && stream.error.is_none() {
            let fps = 1.0 / self.spec.index.frame_duration();
            let lead = video::restart_lead(stream.startup.unwrap_or_default(), fps);
            let first = (frame + lead).min(end.saturating_sub(1));
            let lead = first.saturating_sub(frame);
            *stream = Stream::start(self.spec.clone(), first, None, self.repaint.clone());
            stream.lead = lead;
        }
    }
}

// ------------------------------------------------------------------------------------------------ the output

/// What a play that wants sound can do now.
#[derive(Debug, PartialEq)]
enum SoundReady {
    /// The device is open, at this rate.
    Rate(u32),
    /// It is being opened: not before this moment does the play go on without it.
    Wait(Instant),
    /// It has been too long.
    Silent,
}

/// The sound output: opened in the background at the first play and again after it was lost.
#[derive(Default)]
struct SoundOut {
    player: Option<Player>,
    opening: Option<Opening>,
}

impl SoundOut {
    /// Asks for the output; `open` begins to open one when there is none and none is coming.
    fn request(&mut self, open: impl FnOnce() -> Opening, now: Instant) -> SoundReady {
        if let Some(p) = &self.player {
            return SoundReady::Rate(p.rate());
        }
        let until = self.opening.get_or_insert_with(open).since() + OPEN_WAIT;
        if now < until { SoundReady::Wait(until) } else { SoundReady::Silent }
    }

    /// Takes in the output when it has arrived. `Some` once per opening: whether it worked.
    fn poll(&mut self) -> Option<Result<(), String>> {
        let result = self.opening.as_ref()?.poll()?;
        self.opening = None;
        Some(result.map(|p| self.player = Some(p)))
    }
}

// ------------------------------------------------------------------------------------------------ the state

/// The player's part of the application's state.
#[derive(Default)]
pub struct PlayerUi {
    pub(super) engine: Option<Engine>,
    out: SoundOut,
    /// The missing sound device has been said.
    no_sound_told: bool,
    /// Which audio stream is played.
    pub(super) stream: usize,
    muted: bool,
    stills: Option<Stills>,
    decoding: Option<VideoDecoding>,
    /// The picture on the preview and its texture.
    pub(super) shown: Option<Arc<Picture>>,
    pub(super) texture: Option<(Arc<Picture>, TextureHandle)>,
    overview: Option<(usize, Arc<Overview>)>,
    opened: Option<Instant>,
    /// Playing is to go on from `pos` at this moment (after a seek, or when the sound device has
    /// not opened by then).
    restart_at: Option<Instant>,
    last_seek: Option<Instant>,
    /// Only the surroundings of the cuts are played, until the playing stops or the user goes
    /// elsewhere.
    pub(super) around_cuts: bool,
    /// The position the player knows of; another `pos` was set from outside.
    pub(super) pos_seen: u32,
    pub(super) mpv: MpvPlayer,
}

impl PlayerUi {
    pub(super) fn muted(&self) -> bool {
        self.muted
    }

    /// The picture of the paused position, asked for when it is not there yet.
    pub(super) fn still(&mut self, frame: u32) -> Option<Arc<Picture>> {
        self.stills.as_mut()?.get(frame)
    }

    pub(super) fn still_error(&self) -> Option<String> {
        self.stills.as_ref()?.error()
    }

    fn stop_engine(&mut self) {
        if let Some(e) = self.engine.take() {
            if e.picture.is_some() {
                self.shown = e.picture.clone();
            }
            drop(e);
            if let Some(out) = &self.out.player {
                out.stop();
            }
        }
    }

    /// Ends the playing, also one that has not started yet.
    fn halt(&mut self) {
        self.restart_at = None;
        self.stop_engine();
    }
}

impl CutApp {
    fn repaint_call(&self) -> Repaint {
        let ctx = self.ctx.clone();
        Arc::new(move || ctx.request_repaint())
    }

    fn video_spec(&self) -> Option<Spec> {
        let doc = self.doc.as_ref()?;
        let tools = self.tools.as_ref()?;
        Some(Spec::new(tools.ffmpeg.clone(), doc.media.clone(), doc.index.clone(), self.cfg.video_decoding, OUT_LINES))
    }

    fn sound_source(&self) -> Option<audio::Source> {
        let doc = self.doc.as_ref()?;
        let tools = self.tools.as_ref()?;
        let stream = self.player.stream.min(doc.media.audio.len().checked_sub(1)?);
        Some(audio::Source { ffmpeg: tools.ffmpeg.clone(), media: doc.media.clone(), index: doc.index.clone(), stream })
    }

    fn apply_volume(&self) {
        if let Some(out) = &self.player.out.player {
            if self.player.muted {
                out.set_silent();
            } else {
                out.set_volume_db(self.cfg.play_volume_db);
            }
        }
    }

    /// Takes in a sound device that has finished opening. A play that waits for it goes on at
    /// once; nothing else starts by itself.
    fn poll_output(&mut self) {
        match self.player.out.poll() {
            Some(Ok(())) => {
                self.player.no_sound_told = false;
                self.apply_volume();
                if self.player.restart_at.is_some() {
                    self.player.restart_at = Some(Instant::now());
                }
            }
            Some(Err(e)) => {
                crate::console::log(e);
                self.no_sound();
                if self.player.restart_at.is_some() {
                    self.launch(false);
                }
            }
            None => {}
        }
    }

    fn no_sound(&mut self) {
        if !std::mem::replace(&mut self.player.no_sound_told, true) {
            self.info(tr("No sound device, playing without sound"));
        }
    }

    /// Starts the built-in player at `pos` (from the beginning when nothing is left there).
    fn start_engine(&mut self) {
        self.launch(true);
    }

    /// The ranges playback jumps over, and whether it jumps.
    pub(super) fn skipped(&self) -> (Vec<Range<u32>>, bool) {
        let Some(doc) = &self.doc else { return (Vec::new(), false) };
        let removed = doc.cuts.removed(doc.index.len());
        if self.player.around_cuts {
            (away_from_cuts(&doc.index, &removed, f64::from(self.cfg.cut_preview_seconds)), true)
        } else {
            (removed, self.cfg.removed_parts == RemovedParts::Skip)
        }
    }

    /// `with_sound`: false when the device has just failed to open.
    fn launch(&mut self, with_sound: bool) {
        self.player.restart_at = None;
        self.player.stop_engine();
        let Some(spec) = self.video_spec() else { return };
        let (removed, skip) = self.skipped();
        let source = self.sound_source().filter(|_| with_sound);
        let mut rate = None;
        if source.is_some() {
            let ctx = self.ctx.clone();
            match self.player.out.request(|| Player::open(move || ctx.request_repaint()), Instant::now()) {
                SoundReady::Rate(r) => rate = Some(r),
                SoundReady::Wait(until) => {
                    // Shown as playing; `player_poll` comes back here.
                    self.player.restart_at = Some(until);
                    self.ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
                    return;
                }
                SoundReady::Silent => self.no_sound(),
            }
        }
        let repaint = self.repaint_call();
        let engine = Engine::new(spec, source.zip(rate), removed, skip, self.pos, repaint);
        if let Some(e) = &engine {
            self.pos = e.frame;
            self.player.pos_seen = e.frame;
        }
        self.player.engine = engine;
        self.ctx.request_repaint();
    }

    pub(super) fn player_poll(&mut self) {
        if self.doc.is_none() {
            return;
        }
        if !self.is_playing() {
            self.player.around_cuts = false;
        }
        if self.player.decoding != Some(self.cfg.video_decoding) {
            if self.player.decoding.is_some() {
                video::forget_decoders();
            }
            self.player.decoding = Some(self.cfg.video_decoding);
            self.player.stills = None;
            if self.player.engine.is_some() {
                self.start_engine();
            }
        }
        if self.player.stills.is_none()
            && let Some(spec) = self.video_spec()
        {
            let repaint = self.repaint_call();
            self.player.stills = Some(Stills::new(spec, repaint));
        }
        self.poll_overview();
        self.poll_output();
        self.apply_volume();
        if self.mpv_poll() {
            if !self.is_playing() {
                self.player.around_cuts = false;
            }
            self.player.halt();
            return;
        }
        if self.pos != self.player.pos_seen {
            // Set from outside.
            self.seek(self.pos);
        }
        if let Some(at) = self.player.restart_at {
            let now = Instant::now();
            if now >= at {
                self.start_engine();
            } else {
                self.ctx.request_repaint_after(at - now);
            }
        }
        let (removed, skip) = self.skipped();
        let Some(engine) = self.player.engine.as_mut() else { return };
        if let Some(frame) = engine.edit(removed, skip) {
            self.pos = frame;
            self.player.pos_seen = frame;
            self.start_engine();
        }
        let Some(engine) = self.player.engine.as_mut() else { return };
        let out: Option<&Control> = self.player.out.player.as_ref().map(|o| &**o);
        let poll = engine.poll(out);
        self.pos = engine.frame;
        self.player.pos_seen = engine.frame;
        if poll.sound_lost {
            // The next play opens the default device again.
            if let Some(out) = self.player.out.player.take() {
                out.stop();
            }
            self.no_sound();
        }
        if poll.finished {
            self.player.around_cuts = false;
            self.player.stop_engine();
        }
        self.ctx.request_repaint_after(Duration::from_millis(8));
    }

    fn poll_overview(&mut self) {
        // Only read when the timeline shows it.
        if !self.cfg.show_waveform {
            return;
        }
        let Some(source) = self.sound_source() else {
            self.player.overview = None;
            return;
        };
        if self.player.overview.as_ref().is_some_and(|(s, _)| *s == source.stream) {
            return;
        }
        // The first picture comes first.
        let waited = self.player.opened.is_none_or(|t| t.elapsed() > Duration::from_secs(3));
        if self.player.shown.is_none() && !waited {
            self.ctx.request_repaint_after(Duration::from_millis(250));
            return;
        }
        if let Some((_, o)) = self.player.overview.take() {
            o.stop();
        }
        let stream = source.stream;
        let repaint = self.repaint_call();
        self.player.overview = Some((stream, audio::overview(source, repaint)));
    }

    fn player_reset(&mut self) {
        self.player.halt();
        self.player.around_cuts = false;
        self.player.stills = None;
        self.player.shown = None;
        self.player.texture = None;
        self.player.decoding = None;
        self.player.stream = 0;
        if let Some((_, o)) = self.player.overview.take() {
            o.stop();
        }
        video::clear_in_use();
    }

    pub(super) fn player_opened(&mut self) {
        self.player_reset();
        self.player.opened = Some(Instant::now());
        self.player.pos_seen = self.pos;
    }

    pub(super) fn player_closed(&mut self) {
        self.player_reset();
        self.mpv_close();
    }

    pub(super) fn is_playing(&self) -> bool {
        self.player.engine.is_some() || self.player.restart_at.is_some() || self.player.mpv.playing()
    }

    pub(super) fn toggle_play(&mut self) {
        if self.is_playing() {
            self.stop_play();
            return;
        }
        let (skipped, skip) = self.skipped();
        let Some(doc) = self.doc.as_ref() else { return };
        // At the end, or with only skipped ranges left, from the beginning.
        let len = doc.index.len();
        if self.pos + 1 >= len || segments(&doc.index, &skipped, self.pos, skip).is_empty() {
            self.pos = 0;
        }
        if self.mpv_active() {
            self.mpv_play();
        } else {
            self.player.pos_seen = self.pos;
            self.start_engine();
        }
    }

    /// A document with something removed and something kept.
    pub(super) fn has_cuts(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| !d.plan.kept.is_empty() && !d.cuts.removed(d.index.len()).is_empty())
    }

    /// Plays only what is around the cuts, from the start or from the position. Asked again while
    /// it does, the start variant stops.
    pub(super) fn play_around_cuts(&mut self, from_here: bool) {
        let was = self.player.around_cuts;
        self.stop_play();
        if was && !from_here {
            return;
        }
        if !self.has_cuts() {
            self.info(tr("There are no cuts to play"));
            return;
        }
        self.player.around_cuts = true;
        if !from_here {
            self.pos = 0;
        }
        self.toggle_play();
    }

    /// The button that plays around the cuts: with Shift from the current position, and with the
    /// choice of the seconds on a right click.
    pub(super) fn around_cuts_button(&mut self, ui: &mut Ui, button: egui::Button) {
        let hint = trf!(
            "Plays {seconds} s before and after every cut (C)\nShift+click: from the current position\nRight click: how many seconds",
            seconds = self.cfg.cut_preview_seconds
        );
        let enabled = self.has_cuts() || self.player.around_cuts;
        let response = ui.add_enabled(enabled, button.selected(self.player.around_cuts)).on_hover_text(hint);
        if response.clicked() {
            let from_here = ui.input(|i| i.modifiers.shift);
            self.play_around_cuts(from_here);
        }
        // A click on the slider must not close it.
        egui::Popup::context_menu(&response)
            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
            .show(|ui| self.cut_seconds_menu(ui));
    }

    /// The choice of the seconds played before and after every cut edge, in a menu.
    pub(super) fn cut_seconds_menu(&mut self, ui: &mut Ui) {
        // The value is in the label, so nothing moves while dragging.
        let text = trf!("Around the cuts: {seconds} s", seconds = self.cfg.cut_preview_seconds);
        let label = rich(icons::TIMER, icons::GREEN, &text, ui);
        let left = ui.spacing().button_padding.x;
        ui.horizontal(|ui| {
            ui.add_space(left);
            ui.add(egui::Label::new(label).extend());
        });
        ui.horizontal(|ui| {
            ui.add_space(left);
            ui.spacing_mut().slider_width = 160.0;
            ui.add(egui::Slider::new(&mut self.cfg.cut_preview_seconds, 1..=10).show_value(false));
        });
    }

    pub(super) fn stop_play(&mut self) {
        self.player.around_cuts = false;
        self.player.halt();
        self.mpv_pause();
    }

    /// Goes to `frame`; playing goes on from there.
    pub(super) fn seek(&mut self, frame: u32) {
        self.player.around_cuts = false;
        let len = self.doc.as_ref().map_or(0, |d| d.index.len());
        self.pos = frame.min(len.saturating_sub(1));
        if self.mpv_active() {
            // The bridge sees the new position.
            return;
        }
        self.player.pos_seen = self.pos;
        if self.player.engine.is_some() || self.player.restart_at.is_some() {
            self.player.stop_engine();
            let now = Instant::now();
            let scrubbing = self.player.last_seek.is_some_and(|t| now - t < SCRUB_GAP);
            self.player.last_seek = Some(now);
            self.player.restart_at = Some(if scrubbing { now + SCRUB_WAIT } else { now });
            self.ctx.request_repaint();
        }
    }

    /// Pauses and moves by `frames`.
    pub(super) fn step(&mut self, frames: i64) {
        self.stop_play();
        self.seek((self.pos as i64 + frames).clamp(0, u32::MAX as i64) as u32);
    }

    /// Switches the sound off and on again; the volume setting stays.
    pub(super) fn toggle_mute(&mut self) {
        self.player.muted = !self.player.muted;
        self.apply_volume();
    }

    /// The peaks of the played audio stream, for the timeline.
    pub(super) fn waveform(&self) -> Option<&Overview> {
        self.player.overview.as_ref().map(|(_, o)| &**o)
    }

    // -------------------------------------------------------------------------------------------- the row

    /// The row below the picture.
    pub(super) fn transport_ui(&mut self, ui: &mut Ui) {
        let Some(doc) = self.doc.as_ref() else { return };
        let index = doc.index.clone();
        let media = doc.media.clone();
        let len = index.len();
        let last = len.saturating_sub(1);
        let pos = self.pos.min(last);
        let fate = doc.plan.fate(pos);
        let prev_edge = doc.cuts.prev_edge(pos);
        let next_edge = doc.cuts.next_edge(pos);
        let playing = self.is_playing();
        // While mpv shows the video it decodes, not we.
        let decoder = if self.mpv_active() { None } else { video::decoder_in_use() };
        let audio = !media.audio.is_empty();
        let streams = media.audio.len() > 1;
        let groups = [
            (true, false),
            (true, true),
            (streams, true),
            (audio, !streams),
            (decoder.is_some(), false),
        ];
        let items: Vec<Item> = (0..).zip(groups).filter(|(_, g)| g.0).map(|(key, g)| Item { key, sep: g.1, joined: false }).collect();
        // Room between the picture, the buttons and the timeline.
        let frame = egui::Frame::NONE.inner_margin(egui::Margin { top: 6, bottom: 4, ..egui::Margin::ZERO });
        let font = egui::TextStyle::Button.resolve(ui.style());
        let text_h = ui.fonts_mut(|f| f.row_height(&font));
        let row_h = ui.spacing().interact_size.y.max(text_h + 2.0 * ui.spacing().button_padding.y);
        let style = rows::Style { frame, separator_line: false, row_h, spacing: ui.spacing().item_spacing.x };
        rows::panel(ui, egui::Panel::bottom("transport"), "transport", style, &items, |ui, key, avail| match key {
            0 => {
                let button = |ui: &mut Ui, glyph: &str, hint: &str, enabled: bool| {
                    ui.add_enabled(enabled, egui::Button::new(glyph).min_size(egui::vec2(28.0, 0.0))).on_hover_text(hint).clicked()
                };
                if button(ui, icons::SKIP_BACK, tr("Previous cut edge"), prev_edge.is_some()) {
                    self.jump_edge(false);
                }
                let prev_key = index.prev_key(pos);
                if button(ui, icons::CHEVRONS_LEFT, tr("Previous I frame"), prev_key.is_some()) {
                    self.jump_key(false);
                }
                if button(ui, icons::CHEVRON_LEFT, tr("Previous frame"), pos > 0) {
                    self.step(-1);
                }
                let (glyph, hint) = if playing { (icons::PAUSE, tr("Pause")) } else { (icons::PLAY, tr("Play")) };
                if button(ui, glyph, hint, true) {
                    self.toggle_play();
                }
                if button(ui, icons::CHEVRON_RIGHT, tr("Next frame"), pos + 1 < len) {
                    self.step(1);
                }
                let next_key = index.next_key(pos);
                if button(ui, icons::CHEVRONS_RIGHT, tr("Next I frame"), next_key.is_some()) {
                    self.jump_key(true);
                }
                if button(ui, icons::SKIP_FORWARD, tr("Next cut edge"), next_edge.is_some()) {
                    self.jump_edge(true);
                }
                let glyphs = format!("{}{}", icons::PLAY, icons::SCISSORS);
                let around = egui::Button::new(glyphs).min_size(egui::vec2(28.0, 0.0));
                self.around_cuts_button(ui, around);
            }
            1 => {
                // Padded to the widest they get, so nothing moves during playback.
                let widest = time::format(index.time(last)).len();
                ui.label(RichText::new(format!("{:>widest$}", time::format(index.time(pos)))).monospace());
                let digits = last.to_string().len();
                ui.label(RichText::new(format!("{pos:>digits$} / {last}")).monospace().weak());
                frame_tag(ui, index.frames.get(pos as usize).map(|f| f.kind), fate);
            }
            2 => self.stream_choice(ui, &media.audio, avail),
            3 => self.volume_controls(ui),
            _ => {
                if let Some(name) = decoder {
                    ui.label(RichText::new(trf!("Decoder: {name}", name)).small().weak());
                }
            }
        });
    }

    fn stream_choice(&mut self, ui: &mut Ui, streams: &[AudioInfo], most: f32) {
        let name = |i: usize, a: &AudioInfo| {
            let mut parts = Vec::new();
            for s in [&a.language, &a.codec, &a.layout, &a.title] {
                if !s.is_empty() {
                    parts.push(s.clone());
                }
            }
            if a.layout.is_empty() {
                parts.push(trf!("{n} channels", n = a.channels));
            }
            format!("{}: {}", i + 1, parts.join(", "))
        };
        let mut chosen = self.player.stream.min(streams.len() - 1);
        // The text is cut off when the chooser would be wider than the row.
        ui.set_max_width(most);
        egui::ComboBox::from_id_salt("audio_stream")
            .truncate()
            .selected_text(name(chosen, &streams[chosen]))
            .show_ui(ui, |ui| {
                for (i, a) in streams.iter().enumerate() {
                    ui.selectable_value(&mut chosen, i, name(i, a));
                }
            })
            .response
            .on_hover_text(tr("Audio stream"));
        if chosen != self.player.stream {
            self.player.stream = chosen;
            if self.player.engine.is_some() {
                self.start_engine();
            }
        }
    }

    fn volume_controls(&mut self, ui: &mut Ui) {
        let (glyph, hint) = if self.player.muted { (icons::VOLUME_X, tr("Unmute")) } else { (icons::VOLUME_2, tr("Mute")) };
        if ui.button(glyph).on_hover_text(hint).clicked() {
            self.toggle_mute();
        }
        if volume_slider(ui, &mut self.cfg.play_volume_db).on_hover_text(tr("Volume")).changed() {
            self.player.muted = false;
        }
    }
}

/// Gives the value of a slider added after this the room of `widest`, so its width stays.
fn keep_value_width(ui: &mut Ui, widest: &str) {
    let font = ui.style().drag_value_text_style.resolve(ui.style());
    let widest = ui.painter().layout_no_wrap(widest.to_owned(), font, egui::Color32::PLACEHOLDER).size().x;
    ui.spacing_mut().interact_size.x = ui.spacing().interact_size.x.max((widest + 2.0 * ui.spacing().button_padding.x).ceil());
}

/// The volume slider, its value always as wide as the widest one.
fn volume_slider(ui: &mut Ui, db: &mut f32) -> egui::Response {
    keep_value_width(ui, "-40 dB");
    ui.spacing_mut().slider_width = 90.0;
    ui.add(egui::Slider::new(db, -40.0..=0.0).suffix(" dB").fixed_decimals(0))
}

/// The slider of the seconds played around the cuts, its value always as wide as the widest one.
pub(super) fn cut_seconds_slider(ui: &mut Ui, seconds: &mut u32) -> egui::Response {
    keep_value_width(ui, "10 s");
    ui.spacing_mut().slider_width = 70.0;
    ui.add(egui::Slider::new(seconds, 1..=10).suffix(" s"))
}

/// The type of the frame and what the export does with it, as wide for every frame.
fn frame_tag(ui: &mut Ui, kind: Option<FrameKind>, fate: FrameFate) -> egui::Response {
    let colors = Palette::new(ui.visuals());
    let kind = match kind {
        Some(FrameKind::I) => "I",
        Some(FrameKind::P) => "P",
        Some(FrameKind::B) => "B",
        None => "-",
    };
    let words = [tr("copied"), tr("re-encoded"), tr("removed")];
    let (text, color) = match fate {
        FrameFate::Copied => (words[0], colors.weak),
        FrameFate::Reencoded => (words[1], colors.encoded),
        FrameFate::Removed => (words[2], colors.removed),
    };
    // The frame type, strong, and after a gap what the export does with the frame.
    let font = egui::TextStyle::Small.resolve(ui.style());
    let galley = |ui: &Ui, text: &str, color| ui.painter().layout_no_wrap(text.to_owned(), font.clone(), color);
    let widest = |ui: &Ui, texts: &[&str]| texts.iter().map(|t| galley(ui, t, color).size().x).fold(0.0, f32::max);
    let letter_w = widest(ui, &["I", "P", "B", "-"]).ceil();
    let word_w = widest(ui, &words).ceil();
    let letter = galley(ui, kind, ui.visuals().strong_text_color());
    let word = galley(ui, text, color);
    // 5 and 1 of room inside the 1 wide frame.
    let size = egui::vec2(letter_w + 7.0 + word_w + 12.0, letter.size().y.max(word.size().y) + 4.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_stroke(rect, 4.0, egui::Stroke::new(1.0, color), egui::StrokeKind::Inside);
    painter.galley(rect.min + egui::vec2(6.0, 2.0), letter, color);
    painter.galley(rect.min + egui::vec2(6.0 + letter_w + 7.0, 2.0), word, color);
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::RawPacket;
    use crate::media;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// `n` frames at 25 fps, the first at 0.88 s.
    fn index(n: i64) -> Index {
        let list: Vec<RawPacket> = (0..n)
            .map(|i| {
                let pts = 79_200 + i * 3600;
                RawPacket { pts: Some(pts), dts: Some(pts), duration: Some(3600), size: 1, pos: -1, key: i % 25 == 0, discard: false }
            })
            .collect();
        Index::from_raw(&list, (1, 90_000), (25, 1), 0.0, false)
    }

    fn frames(segs: &[Segment]) -> Vec<Range<u32>> {
        segs.iter().map(|s| s.frames.clone()).collect()
    }

    #[test]
    fn the_frame_tag_and_volume_keep_their_width() {
        let ctx = egui::Context::default();
        let (mut tags, mut volumes, mut seconds) = (Vec::new(), Vec::new(), Vec::new());
        let mut out = ctx.run_ui(Default::default(), |ui| {
            tags.clear();
            volumes.clear();
            seconds.clear();
            for kind in [Some(FrameKind::I), Some(FrameKind::P), Some(FrameKind::B), None] {
                for fate in [FrameFate::Copied, FrameFate::Reencoded, FrameFate::Removed] {
                    tags.push(frame_tag(ui, kind, fate).rect.width());
                }
            }
            for mut db in [-40.0, -12.0, -1.0, 0.0] {
                volumes.push(ui.horizontal(|ui| volume_slider(ui, &mut db)).inner.rect.width());
            }
            for mut s in [1, 3, 10] {
                seconds.push(ui.horizontal(|ui| cut_seconds_slider(ui, &mut s)).inner.rect.width());
            }
        });
        out.textures_delta.clear();
        assert_eq!((tags.len(), volumes.len(), seconds.len()), (12, 4, 3));
        assert!(tags.iter().all(|w| *w == tags[0]), "{tags:?}");
        assert!(volumes.iter().all(|w| (w - volumes[0]).abs() < 0.5), "{volumes:?}");
        assert!(seconds.iter().all(|w| (w - seconds[0]).abs() < 0.5), "{seconds:?}");
    }

    #[test]
    fn the_kept_stretches_follow_each_other_in_the_stream() {
        let i = index(100);
        let removed = [10..20, 30..40];
        let s = segments(&i, &removed, 0, true);
        assert_eq!(frames(&s), [0..10, 20..30, 40..100]);
        assert!((s[1].at - 0.4).abs() < 1e-9 && (s[2].at - 0.8).abs() < 1e-9);
        assert!((total(&s) - 80.0 * 0.04).abs() < 1e-9);
        // Starting inside a removed part: from its end.
        assert_eq!(frames(&segments(&i, &removed, 15, true)), [20..30, 40..100]);
        // Playing the removed parts too.
        assert_eq!(frames(&segments(&i, &removed, 15, false)), [15..100]);
        // Parts at the start and the end.
        assert_eq!(frames(&segments(&i, &[0..10, 90..100], 0, true)), [10..90]);
        assert!(segments(&i, &[0..10, 90..100], 95, true).is_empty());
        assert!(segments(&i, &[], 100, false).is_empty());
    }

    #[test]
    fn the_frame_at_every_heard_time() {
        let i = index(100);
        let s = segments(&i, &[10..20, 30..40], 0, true);
        // Every kept frame in order, each for its 40 ms, and none of the removed ones.
        let mut got = Vec::new();
        for ms in 0..3200 {
            let (_, f) = locate(&i, &s, ms as f64 / 1000.0 + 0.0007);
            if got.last() != Some(&f) {
                got.push(f);
            }
        }
        let want: Vec<u32> = (0..10).chain(20..30).chain(40..100).collect();
        assert_eq!(got, want);
        // The edges of a jump, and beyond both ends.
        assert_eq!(locate(&i, &s, 0.399), (0, 9));
        assert_eq!(locate(&i, &s, 0.4), (1, 20));
        assert_eq!(locate(&i, &s, -1.0), (0, 0));
        assert_eq!(locate(&i, &s, 99.0), (2, 99));
    }

    #[test]
    fn only_the_surroundings_of_the_cuts_are_played() {
        let i = index(500);
        let played = |removed: &[Range<u32>]| frames(&segments(&i, &away_from_cuts(&i, removed, 1.0), 0, true));
        assert_eq!(away_from_cuts(&i, &[100..200, 300..400], 1.0), [0..75, 125..175, 225..275, 325..375, 425..500]);
        assert_eq!(played(&[100..200, 300..400]), [75..125, 175..225, 275..325, 375..425]);
        // Cuts at the very start and end: the ends of the recording are not cuts.
        assert_eq!(played(&[0..100, 400..500]), [75..125, 375..425]);
        // Two cuts so close that the whole stretch between them plays.
        assert_eq!(played(&[100..200, 230..330]), [75..125, 175..255, 305..355]);
        // A short removed part plays whole.
        assert_eq!(played(&[100..120]), [75..145]);
        // No cuts: everything is skipped.
        assert_eq!(away_from_cuts(&i, &[], 1.0), [0..500]);
        assert!(played(&[]).is_empty());
    }

    #[test]
    fn edits_while_playing() {
        let i = index(500);
        let play = |removed: &[Range<u32>], skip| segments(&i, removed, 0, skip);
        let s = play(&[], true);
        // Removing something far ahead: the queued sound is replaced from there on.
        let Replan::Continue { segs, cut } = replan(&i, &s, 1.0, &[100..200], true) else { panic!() };
        assert_eq!(frames(&segs), [0..100, 200..500]);
        assert!((cut - 4.0).abs() < 1e-9);
        // The same again changes nothing.
        assert_eq!(replan(&i, &segs, 1.0, &[100..200], true), Replan::Same);
        // Removing what is being played, or about to be: anew.
        assert_eq!(replan(&i, &s, 1.0, &[20..200], true), Replan::Restart(25));
        assert_eq!(replan(&i, &s, 1.0, &[30..200], true), Replan::Restart(25));
        // Switching off the part ahead.
        let Replan::Continue { segs: back, cut } = replan(&i, &segs, 1.0, &[], true) else { panic!() };
        assert_eq!(frames(&back), [0..500]);
        assert!((cut - 4.0).abs() < 1e-9);
        // To "play" and back.
        let Replan::Continue { segs: all, cut } = replan(&i, &segs, 1.0, &[100..200], false) else { panic!() };
        assert_eq!(frames(&all), [0..500]);
        assert!((cut - 4.0).abs() < 1e-9);
        assert_eq!(replan(&i, &all, 5.0, &[100..200], true), Replan::Restart(125));
        // After a jump: the current stretch keeps its place, a part behind the clock does nothing.
        let two = play(&[100..200], true);
        assert_eq!(replan(&i, &two, 6.0, &[10..20, 100..200], true), Replan::Same);
        let Replan::Continue { segs, cut } = replan(&i, &two, 6.0, &[100..200, 300..400], true) else { panic!() };
        assert_eq!(frames(&segs), [0..100, 200..300, 400..500]);
        assert!((cut - 8.0).abs() < 1e-9);
    }

    // -------------------------------------------------------------------------------------------- real files

    fn tool(name: &str) -> PathBuf {
        std::env::var_os("HDCUT_TEST_FFMPEG").map(PathBuf::from).unwrap_or_default().join(name)
    }

    const RATE: u32 = 48_000;

    /// 300 frames that carry their number as 16 black or white bars, starting 0.88 s after the
    /// sound, which beeps every second with another pitch each time.
    fn clip(name: &str, audio: &[&str]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hdcut-player-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let video = "color=c=black:s=640x360:r=25,format=yuv420p,\
                     geq=lum='if(gt(mod(floor(N/pow(2,floor(X/40))),2),0.5),235,16)':cb=128:cr=128";
        let sound = "aevalsrc=if(lt(mod(t\\,1)\\,0.02)\\,0.8*sin(2*PI*t*(500+100*floor(t)))\\,0):s=48000";
        let status = crate::ffmpeg::command(&tool("ffmpeg"))
            .args(["-v", "error", "-y", "-itsoffset", "0.88", "-f", "lavfi", "-i", video, "-f", "lavfi", "-i", sound])
            .args(["-map", "0:v", "-map", "1:a", "-frames:v", "300", "-t", "13", "-c:v", "libx264", "-g", "25", "-bf", "3"])
            .args(audio)
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "cannot make {name}");
        path
    }

    fn open(path: &Path) -> (Spec, audio::Source) {
        let tools = crate::ffmpeg::Tools { ffmpeg: tool("ffmpeg"), ffprobe: tool("ffprobe") };
        let media = Arc::new(media::probe(&tools, path).unwrap());
        let index = Arc::new(crate::index::build(&tools, &media, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap());
        let spec = Spec::new(tools.ffmpeg.clone(), media.clone(), index.clone(), VideoDecoding::Cpu, OUT_LINES);
        (spec, audio::Source { ffmpeg: tools.ffmpeg, media, index, stream: 0 })
    }

    fn code(p: &Picture) -> u32 {
        (0..16).map(|b| u32::from(p.rgb[(180 * p.width as usize + b * 40 + 20) * 3] > 128) << b).sum()
    }

    /// The whole sound as the timeline has it (left channel), decoded from the start.
    fn reference(path: &Path) -> Vec<f32> {
        let out = crate::ffmpeg::command(&tool("ffmpeg"))
            .args(["-v", "error", "-i"])
            .arg(path)
            .args(["-map", "0:a", "-af", "aresample=48000:async=1:first_pts=0,aformat=sample_fmts=flt:channel_layouts=stereo"])
            .args(["-c:a", "pcm_f32le", "-f", "f32le", "pipe:1"])
            .stdout(std::process::Stdio::piped())
            .output()
            .unwrap()
            .stdout;
        out.chunks_exact(8).map(|f| f32::from_le_bytes([f[0], f[1], f[2], f[3]])).collect()
    }

    /// The sample shift (within 100 ms) that fits `got` best to `want[at..]`, and the mean
    /// difference there.
    fn shift(got: &[f32], want: &[f32], at: usize) -> (i64, f32) {
        let diff = |d: i64| {
            let sum: f32 = got.iter().enumerate().map(|(i, v)| (v - want.get((at as i64 + d) as usize + i).copied().unwrap_or(0.0)).abs()).sum();
            sum / got.len() as f32
        };
        let mut best = (0, diff(0));
        for d in -4800i64..=4800 {
            if at as i64 + d < 0 {
                continue;
            }
            let v = diff(d);
            if v < best.1 {
                best = (d, v);
            }
        }
        best
    }

    struct Run {
        /// What the device got.
        sound: Vec<f32>,
        /// (seconds since the clock started, frame at the clock, number in the picture shown).
        shown: Vec<(f64, u32, u32)>,
        start: Duration,
        /// Longest time between two new pictures.
        longest: f64,
    }

    /// Plays with a pretend device that takes the sound at its rate; `edits` change the removed
    /// parts at these seconds of the playing.
    fn play(spec: &Spec, source: &audio::Source, removed: Vec<Range<u32>>, skip: bool, from: u32, mut edits: Vec<(f64, Vec<Range<u32>>)>) -> Run {
        let (control, mut core) = playback::engine(RATE);
        let stop = Arc::new(AtomicBool::new(false));
        let zero = (control.clock(), Instant::now());
        let device = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut sound = Vec::new();
                let begin = Instant::now();
                let mut block = 0u32;
                while !stop.load(Ordering::Acquire) {
                    let called = ((zero.0 + zero.1.elapsed().as_secs_f64()) * 1e9) as u64;
                    let mut got = vec![0.0f32; 480];
                    core.process(480, called, 0, |i, f| got[i] = f[0]);
                    // Only what was taken from the stream (silence before it is not part of it).
                    let pos = core.pos() as usize;
                    if pos > sound.len() {
                        let n = (pos - sound.len()).min(480);
                        sound.extend_from_slice(&got[..n]);
                    }
                    block += 1;
                    std::thread::sleep((Duration::from_millis(10) * block).saturating_sub(begin.elapsed()));
                }
                sound
            })
        };
        let started = Instant::now();
        let mut engine = Engine::new(spec.clone(), Some((source.clone(), RATE)), removed, skip, from, Arc::new(|| {})).unwrap();
        let mut shown = Vec::new();
        let mut start = Duration::ZERO;
        let mut clock = None;
        let (mut last_new, mut longest) = (Instant::now(), 0.0f64);
        loop {
            if edits.first().is_some_and(|e| engine.heard() >= e.0) {
                let (_, removed) = edits.remove(0);
                assert_eq!(engine.edit(removed, skip), None, "an edit ahead goes on without a restart");
            }
            let poll = engine.poll(Some(&control));
            assert!(!poll.sound_lost);
            if engine.started() {
                if clock.is_none() {
                    start = started.elapsed();
                    clock = Some(Instant::now());
                    last_new = Instant::now();
                }
                if let Some(p) = &engine.picture {
                    let number = code(p);
                    assert_eq!(number, p.frame, "the picture of a frame is that frame");
                    if shown.last().is_none_or(|l: &(f64, u32, u32)| l.2 != number) {
                        let t = clock.map_or(0.0, |c| c.elapsed().as_secs_f64());
                        if !shown.is_empty() {
                            longest = longest.max(last_new.elapsed().as_secs_f64());
                        }
                        last_new = Instant::now();
                        shown.push((t, engine.frame, number));
                    }
                }
            }
            if poll.finished {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(40), "does not end");
            std::thread::sleep(Duration::from_millis(4));
        }
        control.stop();
        stop.store(true, Ordering::Release);
        Run { sound: device.join().unwrap(), shown, start, longest }
    }

    /// Checks the run against the kept stretches: the sound sample by sample, the pictures by
    /// their numbers and times.
    fn check(run: &Run, spec: &Spec, want: &[f32], removed: &[Range<u32>], skip: bool, from: u32, name: &str) {
        let segs = segments(&spec.index, removed, from, skip);
        let mut worst_shift = 0;
        for s in &segs {
            let (a, b) = (sample(s.at, RATE) as usize, sample(s.at + s.len, RATE) as usize);
            assert!(run.sound.len() >= b, "{name}: the sound ends early: {} < {b}", run.sound.len());
            let (d, diff) = shift(&run.sound[a..b], want, sample(s.t0, RATE) as usize);
            assert!(diff < 0.01, "{name}: stretch {:?} differs by {diff} at shift {d}", s.frames);
            if d.abs() > i64::abs(worst_shift) {
                worst_shift = d;
            }
        }
        let kept: Vec<u32> = segs.iter().flat_map(|s| s.frames.clone()).collect();
        let numbers: Vec<u32> = run.shown.iter().map(|s| s.2).collect();
        assert!(numbers.iter().all(|n| kept.contains(n)), "{name}: a removed picture was shown: {numbers:?}");
        assert!(numbers.windows(2).all(|w| w[0] < w[1]), "{name}: order: {numbers:?}");
        // Seconds by which a picture came after the sound of its frame.
        let late: Vec<f64> = run
            .shown
            .iter()
            .skip(1)
            .map(|&(t, _, n)| {
                let s = segs.iter().find(|s| s.frames.contains(&n)).unwrap();
                t - (s.at + spec.index.time(n) - s.t0)
            })
            .collect();
        let mean = late.iter().sum::<f64>() / late.len() as f64;
        let worst = late.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        println!(
            "{name}: start {:?}, {} of {} pictures, sound shift {worst_shift} samples, picture late mean {:.1} ms worst {:.1} ms, longest picture gap {:.0} ms",
            run.start,
            numbers.len(),
            kept.len(),
            mean * 1000.0,
            worst * 1000.0,
            run.longest * 1000.0
        );
        assert!(numbers.len() * 100 >= kept.len() * 95, "{name}: too many pictures left out");
        assert!(worst_shift.abs() <= 48, "{name}: sound off by {worst_shift} samples");
        assert!(mean.abs() < 0.02, "{name}: picture and sound apart by {mean}");
    }

    /// Stands for the device's stream: says on which thread it was closed, slowly.
    struct FakeStream {
        closed: std::sync::mpsc::Sender<std::thread::ThreadId>,
        _core: playback::Core,
    }

    impl Drop for FakeStream {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(300));
            let _ = self.closed.send(std::thread::current().id());
        }
    }

    #[test]
    fn a_slow_sound_device_holds_nothing_up() {
        let (closed_tx, closed) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let open = move || {
            Opening::start(
                move || {
                    let _ = gate.recv();
                    let (control, core) = playback::engine(48_000);
                    Ok((control, FakeStream { closed: closed_tx, _core: core }))
                },
                || {},
            )
        };
        let mut ui = PlayerUi::default();
        let asked = Instant::now();
        let SoundReady::Wait(until) = ui.out.request(open, asked) else { panic!("not waiting") };
        assert!(asked.elapsed() < Duration::from_millis(100), "the call waited");
        assert!(until >= asked + OPEN_WAIT && until < asked + OPEN_WAIT + Duration::from_millis(100));
        ui.restart_at = Some(until);
        // Asking again opens nothing new, and after the wait the play goes on without sound.
        let again = || -> Opening { panic!("opened twice") };
        assert_eq!(ui.out.request(again, asked), SoundReady::Wait(until));
        assert_eq!(ui.out.request(again, until), SoundReady::Silent);
        // Pause while it opens.
        ui.halt();
        assert!(ui.restart_at.is_none() && ui.engine.is_none());
        assert!(ui.out.poll().is_none());
        // It arrives late: it is kept for the next play, and nothing plays.
        go.send(()).unwrap();
        let started = Instant::now();
        while ui.out.poll().is_none() {
            assert!(started.elapsed() < Duration::from_secs(5), "never ready");
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(ui.restart_at.is_none() && ui.engine.is_none());
        assert!(ui.out.player.as_ref().is_some_and(|p| p.position().is_none()), "sound started by itself");
        assert_eq!(ui.out.request(again, until), SoundReady::Rate(48_000));
        // Closing the device is not waited for either, and happens on its own thread.
        let dropped = Instant::now();
        drop(ui);
        assert!(dropped.elapsed() < Duration::from_millis(100), "the drop waited");
        let on = closed.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(on, std::thread::current().id());
    }

    #[test]
    fn a_device_that_cannot_be_opened_is_reported_and_tried_again() {
        let mut out = SoundOut::default();
        let fail = || Opening::start(|| Err::<(Control, ()), _>("no".to_owned()), || {});
        let now = Instant::now();
        assert!(matches!(out.request(fail, now), SoundReady::Wait(_)));
        let result = loop {
            if let Some(r) = out.poll() {
                break r;
            }
            std::thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(result, Err("no".to_owned()));
        // The next play opens anew.
        assert!(out.opening.is_none());
        assert!(matches!(out.request(fail, Instant::now()), SoundReady::Wait(_)));
    }

    #[test]
    #[ignore = "needs ffmpeg, takes a minute"]
    fn sound_and_picture_stay_together_and_removed_parts_are_jumped_over() {
        for (name, audio) in [("a.ts", &["-c:a", "mp2"][..]), ("a.mkv", &["-c:a", "pcm_s16le"][..]), ("a.mp4", &["-c:a", "aac"][..])] {
            let path = clip(name, audio);
            let (spec, source) = open(&path);
            assert!((spec.index.time(0) - 0.88).abs() < 0.03, "{name}: {}", spec.index.time(0));
            let want = reference(&path);
            let run = play(&spec, &source, Vec::new(), true, 180, Vec::new());
            check(&run, &spec, &want, &[], true, 180, name);
            let removed = vec![40..100, 130..200, 215..216, 240..300];
            let run = play(&spec, &source, removed.clone(), true, 0, Vec::new());
            check(&run, &spec, &want, &removed, true, 0, &format!("{name} skipping"));
            // Cuts made and taken back while it plays.
            let edits = vec![(0.5, vec![75..150]), (1.5, vec![75..150, 200..250]), (2.0, vec![200..250])];
            let run = play(&spec, &source, Vec::new(), true, 0, edits);
            check(&run, &spec, &want, &[200..250], true, 0, &format!("{name} edited"));
            overview_has_the_beeps(source);
        }
    }

    /// The beeps are at the whole seconds of the overview too.
    fn overview_has_the_beeps(source: audio::Source) {
        let over = audio::overview(source, Arc::new(|| {}));
        let started = Instant::now();
        while over.peak(12.0, 12.02).is_none() {
            assert!(started.elapsed() < Duration::from_secs(30), "no overview");
            std::thread::sleep(Duration::from_millis(20));
        }
        let level = |t: f64| over.peak(t + 0.001, t + 0.019).map_or(0.0, |(lo, hi)| hi - lo);
        for k in 1..12 {
            assert!(level(k as f64) > 0.5 && level(k as f64 - 0.1) < 0.1, "second {k}: {} {}", level(k as f64), level(k as f64 - 0.1));
        }
    }

    /// The sound from the middle of the recording named by HDCUT_TEST_TS1 is where a decode from
    /// its start has it.
    #[test]
    #[ignore = "needs ffmpeg and a long recording"]
    fn sound_from_the_middle_of_a_recording_is_in_place() {
        let Some(path) = std::env::var_os("HDCUT_TEST_TS1").map(PathBuf::from) else { return };
        let tools = crate::ffmpeg::Tools { ffmpeg: tool("ffmpeg"), ffprobe: tool("ffprobe") };
        let media = Arc::new(media::probe(&tools, &path).unwrap());
        let index = Arc::new(crate::index::load_or_build(&tools, &media, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap());
        let at = 600.0;
        for stream in 0..media.audio.len() {
            let out = crate::ffmpeg::command(&tools.ffmpeg)
                .args(["-v", "error", "-t", "606", "-i"])
                .arg(&path)
                .args(["-map", &format!("0:{}", media.audio[stream].stream_index)])
                .args(["-af", "aresample=48000:async=1:first_pts=0,aformat=sample_fmts=flt:channel_layouts=stereo,atrim=start=599"])
                .args(["-c:a", "pcm_f32le", "-f", "f32le", "pipe:1"])
                .stdout(std::process::Stdio::piped())
                .output()
                .unwrap()
                .stdout;
            let want: Vec<f32> = out.chunks_exact(8).map(|f| f32::from_le_bytes([f[0], f[1], f[2], f[3]])).collect();
            let source = audio::Source { ffmpeg: tools.ffmpeg.clone(), media: media.clone(), index: index.clone(), stream };
            let started = Instant::now();
            let mut pcm = Pcm::start(source, at, 48_000, RATE);
            let mut got = Vec::new();
            let mut first = None;
            while got.len() < 48_000 {
                match pcm.next(Duration::from_secs(20)) {
                    Ok(Some(b)) => got.extend(b.iter().map(|f| f[0])),
                    Ok(None) => break,
                    Err(e) => panic!("{e}"),
                }
                first.get_or_insert_with(|| started.elapsed());
            }
            assert_eq!(got.len(), 48_000);
            let (d, diff) = shift(&got, &want, 48_000);
            println!("stream {stream}: first sound after {first:?}, shift {d} samples, difference {diff}");
            assert!(d.abs() <= 48 && diff < 0.01, "stream {stream}: shift {d}, difference {diff}");
        }
    }

    /// Stepping back on the recording named by HDCUT_TEST_TS1.
    #[test]
    #[ignore = "needs ffmpeg and a long recording"]
    fn stepping_back_is_exact_and_quick() {
        let Some(path) = std::env::var_os("HDCUT_TEST_TS1").map(PathBuf::from) else { return };
        let tools = crate::ffmpeg::Tools { ffmpeg: tool("ffmpeg"), ffprobe: tool("ffprobe") };
        let media = Arc::new(media::probe(&tools, &path).unwrap());
        let index = Arc::new(crate::index::load_or_build(&tools, &media, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap());
        let spec = Spec::new(tools.ffmpeg, media, index.clone(), VideoDecoding::Gpu, OUT_LINES);
        let mut stills = Stills::new(spec.clone(), Arc::new(|| {}));
        let wait = |stills: &mut Stills, n: u32| {
            let t = Instant::now();
            loop {
                if let Some(p) = stills.get(n) {
                    return (p, t.elapsed());
                }
                assert!(t.elapsed() < Duration::from_secs(30), "frame {n}: {:?}", stills.error());
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let at = index.len() / 3;
        let (_, first) = wait(&mut stills, at);
        let mut times = Vec::new();
        for n in (at - 50..at).rev() {
            let (p, t) = wait(&mut stills, n);
            assert_eq!(p.frame, n);
            times.push(t);
            if n % 17 == 0 {
                let fresh = video::still(&spec, n, &Arc::new(video::Killer::new())).unwrap();
                assert_eq!(fresh.frame, n);
                let diff: u64 = fresh.rgb.iter().zip(&p.rgb).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
                assert!(diff / (fresh.rgb.len() as u64) < 2, "frame {n}");
            }
        }
        times.sort();
        println!(
            "decoder {:?}: first still {first:?}; 50 steps back: median {:?}, 90 % {:?}, worst {:?}, total {:?}",
            video::decoder_in_use(),
            times[25],
            times[45],
            times[49],
            times.iter().sum::<Duration>()
        );
    }
}
