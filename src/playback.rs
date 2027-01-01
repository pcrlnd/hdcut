//! Audio output: one stream on the default device that plays chunks of stereo sound, with the position that
//! is heard, the master volume and the underruns.

#![allow(dead_code)] // used by later modules

use crate::i18n::{tr, trf};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam_channel::{Receiver, Sender};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// A piece of the sound for the audio callback: `frames` are the frames `start..` of the stream (the frames
/// since the last `play` or `begin_stream`, counted in `u64`, so hours do not overflow anything).
pub struct Chunk {
    pub start: u64,
    pub frames: Vec<[f32; 2]>,
}

impl Chunk {
    pub fn end(&self) -> u64 {
        self.start + self.frames.len() as u64
    }
}

/// What the player's owner tells the audio callback (through a bounded channel the callback only reads with
/// `try_recv`, so it never blocks and the channel never allocates).
enum Cmd {
    /// A new stream: forget everything queued.
    Reset { sid: u64 },
    Push { sid: u64, chunk: Arc<Chunk> },
    /// Drops what is queued from stream frame `from` on (the pushes after it replace it).
    Cut { sid: u64, from: u64 },
    /// No more chunks come: the stream ends when the queue is empty.
    Finish { sid: u64 },
}

const CMD_CAPACITY: usize = 256;
/// Chunks the queue takes at least.
const QUEUE_CAPACITY: usize = 64;

/// Chunks the queue takes at `rate`: two seconds of half-size chunks of 1024 frames, so that the
/// second queued ahead fits at any device rate.
fn queue_capacity(rate: u32) -> usize {
    (rate as usize * 2 / 1024).max(QUEUE_CAPACITY)
}

/// What the owner of the player sees: which stream is current, whether it can still get chunks and how much was
/// queued in all. Behind a mutex that only the owner and the threads feeding it take, never the audio callback.
#[derive(Clone, Copy, Default)]
struct State {
    sid: u64,
    open: bool,
    total: u64,
}

struct Shared {
    state: Mutex<State>,
    /// The id of the current stream, for the audio callback: a stream that was replaced or stopped goes silent
    /// even when its command did not fit in the queue.
    current: AtomicU64,
    /// Frames of the stream the audio callback has taken so far, and the stream it counted them for.
    played: AtomicU64,
    cb_gen: AtomicU64,
    /// Master volume as the bits of a linear `f32` gain; read by the audio callback, so changes act at once.
    volume: AtomicU32,
    /// What the last callback saw, for [`Player::heard_position`].
    timing: Mutex<Timing>,
    base: Instant,
    /// Callbacks that found the queue of an open stream empty after it had started (debug builds only).
    underruns: AtomicU64,
    /// Debug builds: the longest callback and the longest time between two callbacks, nanoseconds.
    #[cfg(debug_assertions)]
    max_cb_ns: AtomicU64,
    #[cfg(debug_assertions)]
    max_gap_ns: AtomicU64,
    /// Debug builds: upward steps of the output anchor of more than 2 ms (the device did not consume for a while),
    /// their number and sum (nanoseconds).
    #[cfg(debug_assertions)]
    dropouts: AtomicU64,
    #[cfg(debug_assertions)]
    dropout_ns: AtomicU64,
}

impl Shared {
    /// Frames played of stream `sid`.
    fn played_of(&self, sid: u64) -> u64 {
        if self.cb_gen.load(Ordering::Acquire) == sid { self.played.load(Ordering::Relaxed) } else { 0 }
    }

    /// The current stream and the frames played of it, while it is playing (or can still get data).
    fn active(&self) -> Option<(State, u64)> {
        let s = *self.state.lock().unwrap();
        if s.sid == 0 {
            return None;
        }
        let played = self.played_of(s.sid);
        (s.open || played < s.total).then_some((s, played))
    }

    /// Seconds of the stream being heard now (see `heard_seconds`).
    fn heard(&self, rate: u32) -> Option<f64> {
        let (s, _) = self.active()?;
        let t = *self.timing.lock().unwrap();
        if t.generation != s.sid {
            return Some(0.0);
        }
        let now = self.base.elapsed().as_nanos() as u64;
        Some(heard_seconds(t.start_pos, t.called_ns, t.latency_ns, now, rate, t.end_pos))
    }
}

/// What an audio callback saw: which stream, the stream frame its buffer started at and where the real sound in
/// it ended (frames of silence after an underrun do not count), when it was called and how long after the call
/// the first sample of its buffer is heard (the output latency), in nanoseconds since `Shared::base`.
#[derive(Clone, Copy, Default)]
struct Timing {
    generation: u64,
    start_pos: u64,
    end_pos: u64,
    called_ns: u64,
    latency_ns: u64,
}

/// Seconds heard at `now_ns`, given a callback at `called_ns` that started its buffer at stream frame
/// `start_pos` and whose first sample is heard `latency_ns` after it: the position the ears are at, interpolated
/// between callbacks and never past `cap` (the end of the sound the callback had, so a stream that ran dry stands
/// still).
fn heard_seconds(start_pos: u64, called_ns: u64, latency_ns: u64, now_ns: u64, rate: u32, cap: u64) -> f64 {
    let since = now_ns as f64 - called_ns as f64 - latency_ns as f64;
    let samples = start_pos as f64 + since * 1e-9 * rate as f64;
    samples.clamp(0.0, cap as f64) / rate as f64
}

/// The audio callback's side: the queue it plays from. Owns everything it touches, takes no lock that can wait
/// and frees nothing big (consumed chunks go back through `free_tx`).
pub(crate) struct Core {
    rx: Receiver<Cmd>,
    free_tx: Sender<Arc<Chunk>>,
    shared: Arc<Shared>,
    queue: VecDeque<Entry>,
    /// Chunks `queue` takes.
    capacity: usize,
    sid: u64,
    /// Next stream frame to play.
    pos: u64,
    finished: bool,
    #[cfg(debug_assertions)]
    rate: u32,
    #[cfg(debug_assertions)]
    anchor: Anchor,
}

/// Debug builds: follows `called + latency - start_pos / rate` (seconds), which is constant while the device
/// consumes what it is given at its rate; a step up is a time it did not.
#[cfg(debug_assertions)]
#[derive(Default)]
struct Anchor {
    sid: u64,
    last: Option<f64>,
}

#[cfg(debug_assertions)]
impl Anchor {
    /// Steps of the anchor above this are dropouts (seconds).
    const STEP: f64 = 0.002;

    /// A callback of stream `sid` that played real sound; `anchor` as above. The upward step, when it is one.
    fn note(&mut self, sid: u64, anchor: f64) -> Option<f64> {
        let last = if self.sid == sid { self.last } else { None };
        self.sid = sid;
        self.last = Some(anchor);
        last.map(|l| anchor - l).filter(|d| *d > Self::STEP)
    }

    /// A callback without sound (an underrun or nothing playing): the next one starts anew.
    fn reset(&mut self) {
        self.last = None;
    }
}

struct Entry {
    chunk: Arc<Chunk>,
    /// Where the chunk is played to (a `Cut` can end it early).
    end: u64,
}

impl Core {
    #[cfg(test)]
    pub(crate) fn pos(&self) -> u64 {
        self.pos
    }

    fn retire(&self, c: Arc<Chunk>) {
        // A full return channel drops it here (rare).
        let _ = self.free_tx.try_send(c);
    }

    /// Forgets the queue and goes on with stream `sid`, when it is newer than the one played.
    fn switch_to(&mut self, sid: u64) {
        if sid > self.sid {
            while let Some(e) = self.queue.pop_front() {
                self.retire(e.chunk);
            }
            self.sid = sid;
            self.pos = 0;
            self.finished = false;
        }
    }

    fn drain_commands(&mut self) {
        // The newest stream first: what is queued of an older one is not played, whatever commands got through.
        self.switch_to(self.shared.current.load(Ordering::Acquire));
        while let Ok(cmd) = self.rx.try_recv() {
            // A command of a newer stream than that (made meanwhile) starts it, also when its Reset was lost.
            match cmd {
                Cmd::Reset { sid } | Cmd::Push { sid, .. } | Cmd::Cut { sid, .. } | Cmd::Finish { sid } => self.switch_to(sid),
            }
            match cmd {
                Cmd::Reset { .. } => {}
                Cmd::Push { sid, chunk } if sid == self.sid => {
                    // Not before the end of what is queued; a queue full of chunks drops the new one.
                    if self.queue.len() < self.capacity {
                        self.queue.push_back(Entry { end: chunk.end(), chunk });
                    } else {
                        self.retire(chunk);
                    }
                }
                Cmd::Cut { sid, from } if sid == self.sid => {
                    while self.queue.back().is_some_and(|e| e.chunk.start >= from) {
                        if let Some(e) = self.queue.pop_back() {
                            self.retire(e.chunk);
                        }
                    }
                    if let Some(e) = self.queue.back_mut() {
                        e.end = e.end.min(from);
                    }
                    self.finished = false;
                }
                Cmd::Finish { sid } if sid == self.sid => self.finished = true,
                Cmd::Push { chunk, .. } => self.retire(chunk),
                Cmd::Cut { .. } | Cmd::Finish { .. } => {}
            }
        }
    }

    /// Plays the next `n` frames: `put(i, frame)` is called for every one of them (silence when there is no
    /// sound). `called_ns` and `latency_ns` as in [`Timing`].
    pub(crate) fn process(&mut self, n: usize, called_ns: u64, latency_ns: u64, mut put: impl FnMut(usize, [f32; 2])) {
        self.drain_commands();
        let mut start_pos = self.pos;
        let mut written = 0;
        while written < n {
            let Some(e) = self.queue.front() else { break };
            if self.pos >= e.end {
                if let Some(e) = self.queue.pop_front() {
                    self.retire(e.chunk);
                }
                continue;
            }
            if self.pos < e.chunk.start {
                // Frames that were never sent: go on where the data is.
                self.pos = e.chunk.start;
                if written == 0 {
                    start_pos = self.pos;
                }
            }
            let off = (self.pos - e.chunk.start) as usize;
            let run = ((e.end - self.pos) as usize).min(n - written);
            for (j, f) in e.chunk.frames[off..off + run].iter().enumerate() {
                put(written + j, *f);
            }
            self.pos += run as u64;
            written += run;
        }
        for i in written..n {
            put(i, [0.0, 0.0]);
        }
        if written < n && !self.finished && start_pos > 0 && self.sid != 0 {
            let open = self.shared.state.lock().map(|s| s.open && s.sid == self.sid).unwrap_or(false);
            if open && cfg!(debug_assertions) {
                self.shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
        }
        #[cfg(debug_assertions)]
        if written == n && self.sid != 0 {
            let anchor = called_ns as f64 * 1e-9 + latency_ns as f64 * 1e-9 - start_pos as f64 / self.rate as f64;
            if let Some(step) = self.anchor.note(self.sid, anchor) {
                self.shared.dropouts.fetch_add(1, Ordering::Relaxed);
                self.shared.dropout_ns.fetch_add((step * 1e9) as u64, Ordering::Relaxed);
            }
        } else {
            self.anchor.reset();
        }
        self.shared.played.store(self.pos, Ordering::Relaxed);
        self.shared.cb_gen.store(self.sid, Ordering::Release);
        if let Ok(mut t) = self.shared.timing.try_lock() {
            *t = Timing { generation: self.sid, start_pos, end_pos: self.pos, called_ns, latency_ns };
        }
    }
}

/// The control side of the output (the audio device is behind it in [`Player`]; tests drive a [`Core`] directly).
pub struct Control {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    free_rx: Receiver<Arc<Chunk>>,
    rate: u32,
}

/// Makes the two sides of an output at `rate`.
pub(crate) fn engine(rate: u32) -> (Control, Core) {
    let shared = Arc::new(Shared {
        state: Mutex::new(State::default()),
        current: AtomicU64::new(0),
        played: AtomicU64::new(0),
        cb_gen: AtomicU64::new(0),
        volume: AtomicU32::new(1.0f32.to_bits()),
        timing: Mutex::new(Timing::default()),
        base: Instant::now(),
        underruns: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        max_cb_ns: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        max_gap_ns: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        dropouts: AtomicU64::new(0),
        #[cfg(debug_assertions)]
        dropout_ns: AtomicU64::new(0),
    });
    let (tx, rx) = crossbeam_channel::bounded(CMD_CAPACITY);
    let (free_tx, free_rx) = crossbeam_channel::bounded(CMD_CAPACITY);
    let core = Core { rx, free_tx, shared: shared.clone(), queue: VecDeque::with_capacity(queue_capacity(rate)), capacity: queue_capacity(rate), sid: 0, pos: 0, finished: false, #[cfg(debug_assertions)] rate, #[cfg(debug_assertions)] anchor: Anchor::default() };
    (Control { shared, tx, free_rx, rate }, core)
}

/// Where the sound goes while a stream is open: chunks of it, from any thread.
#[derive(Clone)]
pub struct Feed {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    free_rx: Receiver<Arc<Chunk>>,
    sid: u64,
    rate: u32,
}

impl Feed {
    /// Still the current stream (nothing else was played or stopped since).
    pub fn current(&self) -> bool {
        self.shared.state.lock().unwrap().sid == self.sid
    }

    /// Queues `chunk`, which must start where the queued sound ends. False when the stream is no longer current.
    pub fn push(&self, chunk: Arc<Chunk>) -> bool {
        {
            let mut s = self.shared.state.lock().unwrap();
            if s.sid != self.sid {
                return false;
            }
            s.total = chunk.end();
        }
        let _ = self.tx.try_send(Cmd::Push { sid: self.sid, chunk });
        self.reap();
        true
    }

    /// Drops the queued sound from stream frame `from` on (what is already played stays), so that the next push
    /// starts at `from`; reopens a finished stream.
    pub fn cut(&self, from: u64) -> bool {
        {
            let mut s = self.shared.state.lock().unwrap();
            if s.sid != self.sid {
                return false;
            }
            s.total = s.total.min(from);
            s.open = true;
        }
        // Without waiting: called by the window's thread.
        self.tx.try_send(Cmd::Cut { sid: self.sid, from }).is_ok()
    }

    /// No more chunks: the stream ends when what is queued has played.
    pub fn finish(&self) {
        {
            let mut s = self.shared.state.lock().unwrap();
            if s.sid != self.sid {
                return;
            }
            s.open = false;
        }
        let _ = self.tx.try_send(Cmd::Finish { sid: self.sid });
    }

    /// The end (stream frame) of what was queued.
    pub fn total(&self) -> u64 {
        self.shared.state.lock().unwrap().total
    }

    /// Frames the audio callback has taken so far.
    pub fn played(&self) -> u64 {
        self.shared.played_of(self.sid)
    }

    /// Frames being heard now (behind `played` by the output latency); 0 before the first callback.
    pub fn heard_frames(&self) -> f64 {
        if !self.current() {
            return 0.0;
        }
        self.shared.heard(self.rate).map_or(0.0, |s| s * self.rate as f64)
    }

    /// The stream is over (stopped, replaced, or finished and played out).
    pub fn done(&self) -> bool {
        let s = *self.shared.state.lock().unwrap();
        s.sid != self.sid || (!s.open && self.shared.played_of(self.sid) >= s.total)
    }

    /// Frees what the audio callback is done with.
    pub fn reap(&self) {
        while self.free_rx.try_recv().is_ok() {}
    }
}

impl Control {
    pub fn rate(&self) -> u32 {
        self.rate
    }

    /// Never waits: it is called by the window's thread. The channel is only full when the device
    /// has stopped taking sound: false then, and the command is lost.
    fn send(&self, cmd: Cmd) -> bool {
        self.tx.try_send(cmd).is_ok()
    }

    /// Frees what the audio callback is done with (the callback itself frees nothing big).
    pub fn reap(&self) {
        while self.free_rx.try_recv().is_ok() {}
    }

    fn new_stream(&self, open: bool, total: u64) -> u64 {
        self.reap();
        let mut s = self.shared.state.lock().unwrap();
        s.sid += 1;
        s.open = open;
        s.total = total;
        self.shared.current.store(s.sid, Ordering::Release);
        s.sid
    }

    /// Plays `frames` from the start, replacing what plays.
    pub fn play(&self, frames: Vec<[f32; 2]>) {
        let chunk = Arc::new(Chunk { start: 0, frames });
        let sid = self.new_stream(false, chunk.end());
        self.send(Cmd::Reset { sid });
        if !self.send(Cmd::Push { sid, chunk }) {
            // The sound is lost: nothing plays, instead of a stream that never ends.
            self.shared.state.lock().unwrap().total = 0;
        }
        self.send(Cmd::Finish { sid });
    }

    /// Starts an open stream (replacing what plays): the sound comes as chunks through the returned feed, until
    /// it calls `finish` or the stream is stopped.
    pub fn begin_stream(&self) -> Feed {
        let sid = self.new_stream(true, 0);
        self.send(Cmd::Reset { sid });
        Feed { shared: self.shared.clone(), tx: self.tx.clone(), free_rx: self.free_rx.clone(), sid, rate: self.rate }
    }

    /// Sets the master volume in dB (at most 0), effective at once, also while playing.
    pub fn set_volume_db(&self, db: f32) {
        let gain = if db.is_finite() { 10f32.powf(db.min(0.0) / 20.0) } else { 1.0 };
        self.shared.volume.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// Sets the master gain to 0 (mute), effective at once; `set_volume_db` undoes it.
    pub fn set_silent(&self) {
        self.shared.volume.store(0f32.to_bits(), Ordering::Relaxed);
    }

    pub fn stop(&self) {
        let sid = self.new_stream(false, 0);
        self.send(Cmd::Reset { sid });
    }

    /// Seconds played so far, while playing.
    pub fn position(&self) -> Option<f64> {
        self.reap();
        self.shared.active().map(|(_, played)| played as f64 / self.rate as f64)
    }

    /// Seconds of the current `play` that are being heard now: [`Self::position`] minus what is still queued
    /// in the output (the latency the audio callback reports), advanced by the clock since that callback.
    /// Until the first callback after `play` it is 0. It stands still while the stream waits for sound (an
    /// underrun). `None` when nothing plays.
    pub fn heard_position(&self) -> Option<f64> {
        self.shared.heard(self.rate)
    }

    /// How long after an audio callback the first sample of its buffer is heard, as the latest callback reported
    /// it (zero before the first).
    pub fn latency(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.shared.timing.lock().unwrap().latency_ns)
    }

    /// Seconds since the output was made (debug builds: to date messages).
    #[cfg(debug_assertions)]
    pub fn clock(&self) -> f64 {
        self.shared.base.elapsed().as_secs_f64()
    }

    /// Debug builds: (longest callback, longest gap between callbacks) in milliseconds, since the last call.
    #[cfg(debug_assertions)]
    pub fn callback_times(&self) -> (f64, f64) {
        let cb = self.shared.max_cb_ns.swap(0, Ordering::Relaxed);
        let gap = self.shared.max_gap_ns.swap(0, Ordering::Relaxed);
        (cb as f64 / 1e6, gap as f64 / 1e6)
    }

    /// Debug builds: (number, total milliseconds) of the device's dropouts (see `Anchor`), since the last call.
    #[cfg(debug_assertions)]
    pub fn device_dropouts(&self) -> (u64, f64) {
        let n = self.shared.dropouts.swap(0, Ordering::Relaxed);
        let ns = self.shared.dropout_ns.swap(0, Ordering::Relaxed);
        (n, ns as f64 / 1e6)
    }

    /// Callbacks that ran dry while an open stream played (counted in debug builds only).
    #[cfg(debug_assertions)]
    pub fn underruns(&self) -> u64 {
        self.shared.underruns.load(Ordering::Relaxed)
    }
}

/// The audio output: one stream on the default device, kept open once used. The stream lives on
/// the thread that made it (it need not be `Send`, and opening or closing a device can take
/// seconds); this is the control side, and dropping it ends that thread without waiting.
pub struct Player {
    control: Control,
    /// Its end tells the stream's thread to close the device.
    _keep: Sender<()>,
}

impl std::ops::Deref for Player {
    type Target = Control;
    fn deref(&self) -> &Control {
        &self.control
    }
}

/// An output being opened.
pub struct Opening {
    rx: Receiver<Result<Player, String>>,
    since: Instant,
}

impl Opening {
    /// Runs `open` on a thread of its own, which then keeps what it made (the stream) until the
    /// [`Player`] is dropped. `wake` is called when the result is there.
    pub fn start<S>(open: impl FnOnce() -> Result<(Control, S), String> + Send + 'static, wake: impl FnOnce() + Send + 'static) -> Self {
        let (tx, rx) = crossbeam_channel::bounded(1);
        let (keep, kept) = crossbeam_channel::bounded::<()>(0);
        let spawned = std::thread::Builder::new().name("audio output".into()).spawn(move || {
            let (result, stream) = match open() {
                Ok((control, stream)) => (Ok(Player { control, _keep: keep }), Some(stream)),
                Err(e) => (Err(e), None),
            };
            // Nobody waiting any more: the player is dropped here, and the stream with it.
            let _ = tx.send(result);
            // With both ends gone, a result nobody took is dropped too.
            drop(tx);
            wake();
            // Without a stream there is nothing to keep (and nobody to drop `keep`).
            if let Some(stream) = stream {
                let _ = kept.recv();
                drop(stream);
            }
        });
        // Without a thread the channel is closed, which `poll` reports.
        if let Err(e) = spawned {
            crate::console::log(trf!("audio output: {error}", error = e));
        }
        Self { rx, since: Instant::now() }
    }

    /// When the opening began.
    pub fn since(&self) -> Instant {
        self.since
    }

    /// The result, once it is there. Never waits.
    pub fn poll(&self) -> Option<Result<Player, String>> {
        match self.rx.try_recv() {
            Ok(result) => Some(result),
            Err(crossbeam_channel::TryRecvError::Empty) => None,
            Err(crossbeam_channel::TryRecvError::Disconnected) => Some(Err(tr("no audio output device").to_owned())),
        }
    }
}

/// The output buffer asked for (seconds): the device runs dry when the main thread keeps the audio callback waiting
/// for longer than the buffer holds (the default of shared mode WASAPI is about 20 ms).
const BUFFER_SECONDS: f64 = 0.08;

/// The buffer size (frames) to ask for, given what the device reports. A range with room is respected; a single
/// size or none is what cpal makes up for software stacks (shared mode WASAPI takes any size), so the wish is used.
fn buffer_frames(rate: u32, reported: &cpal::SupportedBufferSize) -> u32 {
    let wish = (BUFFER_SECONDS * rate as f64).round() as u32;
    match reported {
        cpal::SupportedBufferSize::Range { min, max } if min < max => wish.clamp(*min, *max),
        _ => wish,
    }
}

impl Player {
    /// Opens the default device in the background.
    pub fn open(wake: impl FnOnce() + Send + 'static) -> Opening {
        Opening::start(Self::open_default, wake)
    }

    fn open_default() -> Result<(Control, cpal::Stream), String> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or(tr("no audio output device"))?;
        let config = device.default_output_config().map_err(|e| trf!("audio output: {error}", error = e))?;
        // On Windows a larger buffer first; the default when that cannot be opened.
        let sizes: &[Option<u32>] = if cfg!(windows) { &[Some(buffer_frames(config.sample_rate(), config.buffer_size())), None] } else { &[None] };
        let mut last = String::new();
        for size in sizes {
            match Self::open_with(&device, &config, *size) {
                Ok(p) => return Ok(p),
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    fn open_with(device: &cpal::Device, config: &cpal::SupportedStreamConfig, size: Option<u32>) -> Result<(Control, cpal::Stream), String> {
        let rate = config.sample_rate();
        let (control, core) = engine(rate);
        let format = config.sample_format();
        let mut config: cpal::StreamConfig = config.clone().into();
        if let Some(frames) = size {
            config.buffer_size = cpal::BufferSize::Fixed(frames);
        }
        let stream = match format {
            cpal::SampleFormat::F32 => build::<f32>(device, config, core),
            cpal::SampleFormat::I16 => build::<i16>(device, config, core),
            cpal::SampleFormat::I32 => build::<i32>(device, config, core),
            cpal::SampleFormat::U16 => build::<u16>(device, config, core),
            cpal::SampleFormat::F64 => build::<f64>(device, config, core),
            f => return Err(trf!("unsupported audio output format {format}", format = f)),
        }?;
        stream.play().map_err(|e| trf!("audio output: {error}", error = e))?;
        Ok((control, stream))
    }
}

/// The audio callback's thread runs at the highest priority (Windows), so that a busy main thread does not keep
/// it waiting.
#[cfg(windows)]
fn raise_thread_priority() {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut core::ffi::c_void;
        fn SetThreadPriority(thread: *mut core::ffi::c_void, priority: i32) -> i32;
    }
    const THREAD_PRIORITY_TIME_CRITICAL: i32 = 15;
    // SAFETY: both are plain calls on the current thread's pseudo handle; a failure changes nothing.
    unsafe {
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
}

fn build<T>(device: &cpal::Device, config: cpal::StreamConfig, mut core: Core) -> Result<cpal::Stream, String>
where
    T: cpal::SizedSample + cpal::FromSample<f32>,
{
    let channels = config.channels as usize;
    let shared = core.shared.clone();
    let base = shared.base;
    #[cfg(debug_assertions)]
    let mut last_ns = 0u64;
    #[cfg(windows)]
    let mut raised = false;
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                #[cfg(windows)]
                if !raised {
                    raised = true;
                    raise_thread_priority();
                }
                let called_ns = shared.base.elapsed().as_nanos() as u64;
                let ts = info.timestamp();
                let latency_ns = ts.playback.duration_since(ts.callback).as_nanos() as u64;
                let vol = f32::from_bits(shared.volume.load(Ordering::Relaxed));
                let ch = channels.max(1);
                #[cfg(debug_assertions)]
                {
                    let gap = called_ns.saturating_sub(last_ns);
                    if last_ns != 0 {
                        shared.max_gap_ns.fetch_max(gap, Ordering::Relaxed);
                    }
                    last_ns = called_ns;
                }
                core.process(data.len() / ch, called_ns, latency_ns, |i, [l, r]| {
                    for (c, s) in data[i * ch..(i + 1) * ch].iter_mut().enumerate() {
                        let v = match (channels, c) {
                            (1, _) => 0.5 * (l + r),
                            (_, 0) => l,
                            (_, 1) => r,
                            _ => 0.0,
                        };
                        *s = T::from_sample(v * vol);
                    }
                });
                #[cfg(debug_assertions)]
                shared.max_cb_ns.fetch_max((shared.base.elapsed().as_nanos() as u64).saturating_sub(called_ns), Ordering::Relaxed);
            },
            move |e| eprintln!("audio output: {e} (at {:.3} s)", base.elapsed().as_secs_f64()),
            None,
        )
        .map_err(|e| trf!("audio output: {error}", error = e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_buffer_asked_for_is_80_ms_within_what_the_device_allows() {
        use cpal::SupportedBufferSize as B;
        assert_eq!(buffer_frames(48000, &B::Unknown), 3840);
        // Shared mode WASAPI reports its period as a range of one size: not a limit.
        assert_eq!(buffer_frames(48000, &B::Range { min: 480, max: 480 }), 3840);
        assert_eq!(buffer_frames(48000, &B::Range { min: 64, max: 2048 }), 2048);
        assert_eq!(buffer_frames(48000, &B::Range { min: 4096, max: 8192 }), 4096);
        assert_eq!(buffer_frames(44100, &B::Range { min: 64, max: 65536 }), 3528);
    }

    #[cfg(debug_assertions)]
    #[test]
    fn dropouts_are_upward_steps_of_the_anchor_above_2_ms() {
        let mut a = Anchor::default();
        assert_eq!(a.note(1, 10.0), None);
        // Constant, a little jitter, a step down: nothing.
        assert_eq!(a.note(1, 10.0005), None);
        assert_eq!(a.note(1, 10.0), None);
        assert_eq!(a.note(1, 9.990), None);
        // Up by 1.5 ms: nothing; by 15.5 ms: a dropout.
        assert_eq!(a.note(1, 9.9915), None);
        let step = a.note(1, 10.007).unwrap();
        assert!((step - 0.0155).abs() < 1e-9);
        // A new stream or a callback without sound starts anew.
        assert_eq!(a.note(2, 20.0), None);
        a.reset();
        assert_eq!(a.note(2, 21.0), None);
    }
    #[test]
    fn heard_position_is_behind_the_queued_one_by_the_latency() {
        // Callback at 1.000 s with 100 ms latency, buffer starts at sample 48000 (1 s of a 48 kHz stream).
        let (rate, len) = (48_000, 480_000);
        let at = |now_ms: u64| heard_seconds(48_000, 1_000_000_000, 100_000_000, now_ms * 1_000_000, rate, len);
        // At the callback itself the ears are 100 ms behind the start of the buffer.
        assert!((at(1000) - 0.9).abs() < 1e-9);
        // The first sample of the buffer is heard 100 ms later; then it advances with the clock.
        assert!((at(1100) - 1.0).abs() < 1e-9);
        assert!((at(1123) - 1.023).abs() < 1e-9);
        // Interpolated between callbacks, continuous with the next one (10 ms later: 480 samples more queued).
        let next = heard_seconds(48_000 + 480, 1_010_000_000, 100_000_000, 1_123_000_000, rate, len);
        assert!((next - at(1123)).abs() < 1e-9);
        // Never before the start or after the end.
        assert_eq!(heard_seconds(0, 1_000_000_000, 100_000_000, 1_000_000_000, rate, len), 0.0);
        assert_eq!(heard_seconds(len, 0, 0, 5_000_000_000, rate, len), 10.0);
        // No latency known: the queued position.
        assert!((heard_seconds(48_000, 1_000_000_000, 0, 1_000_000_000, rate, len) - 1.0).abs() < 1e-9);
    }

    fn ramp(from: u64, n: usize) -> Vec<[f32; 2]> {
        (0..n).map(|i| [(from + i as u64) as f32, -((from + i as u64) as f32)]).collect()
    }

    /// Runs the callback side for `n` frames and returns what it played (silence as `None`).
    fn pull(core: &mut Core, n: usize) -> Vec<Option<f32>> {
        let mut out = vec![None; n];
        let before = core.pos;
        let mut real = Vec::new();
        core.process(n, 0, 0, |i, f| real.push((i, f)));
        let played = if core.pos >= before { (core.pos - before) as usize } else { core.pos as usize };
        for (i, f) in real.into_iter().take(played) {
            out[i] = Some(f[0]);
        }
        out
    }

    #[test]
    fn a_played_vec_plays_to_its_end_and_then_nothing_plays() {
        let (ctl, mut core) = engine(1000);
        assert!(ctl.position().is_none());
        ctl.play(ramp(0, 100));
        assert!(ctl.position().is_some());
        let a = pull(&mut core, 60);
        assert_eq!(a[0], Some(0.0));
        assert_eq!(a[59], Some(59.0));
        assert!((ctl.position().unwrap() - 0.06).abs() < 1e-9);
        let b = pull(&mut core, 60);
        assert_eq!(b[39], Some(99.0));
        assert_eq!(b[40], None);
        assert!(ctl.position().is_none());
        assert!(ctl.heard_position().is_none());
    }

    #[test]
    fn chunks_play_gapless_and_a_dry_queue_stands_still() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        assert!(ctl.position().is_some(), "an open stream plays (waits for sound)");
        assert!(feed.push(Arc::new(Chunk { start: 0, frames: ramp(0, 40) })));
        assert!(feed.push(Arc::new(Chunk { start: 40, frames: ramp(40, 40) })));
        let a = pull(&mut core, 100);
        assert_eq!(a[39], Some(39.0));
        assert_eq!(a[40], Some(40.0));
        assert_eq!(a[79], Some(79.0));
        assert_eq!(a[80], None);
        // Dry: the position stands still, however long it takes, and the stream is still open.
        let p = ctl.position().unwrap();
        std::thread::sleep(Duration::from_millis(60));
        pull(&mut core, 50);
        assert_eq!(ctl.position().unwrap(), p);
        assert!((ctl.heard_position().unwrap() - 0.08).abs() < 1e-9, "{:?}", ctl.heard_position());
        // It goes on from the same frame when the next chunk comes.
        assert!(feed.push(Arc::new(Chunk { start: 80, frames: ramp(80, 20) })));
        let b = pull(&mut core, 30);
        assert_eq!(b[0], Some(80.0));
        assert_eq!(b[19], Some(99.0));
        assert_eq!(b[20], None);
        feed.finish();
        pull(&mut core, 10);
        assert!(ctl.position().is_none());
        #[cfg(debug_assertions)]
        assert!(ctl.underruns() >= 2);
    }

    #[test]
    fn a_cut_replaces_what_is_queued_after_it() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        for k in 0..4 {
            feed.push(Arc::new(Chunk { start: k * 50, frames: ramp(k * 50, 50) }));
        }
        let a = pull(&mut core, 30);
        assert_eq!(a[29], Some(29.0));
        // Replace from frame 80 (inside the second chunk): new frames count from 1000.
        assert!(feed.cut(80));
        assert_eq!(feed.total(), 80);
        feed.push(Arc::new(Chunk { start: 80, frames: ramp(1000, 40) }));
        let b = pull(&mut core, 80);
        assert_eq!(b[49], Some(79.0));
        assert_eq!(b[50], Some(1000.0));
        assert_eq!(b[79], Some(1029.0));
        // A cut that comes after the callback went past it: the new sound is played from where it is.
        // (It is at frame 110 now: the chunk from 100 is played from its eleventh frame.)
        feed.cut(100);
        feed.push(Arc::new(Chunk { start: 100, frames: ramp(2000, 30) }));
        let c = pull(&mut core, 10);
        assert_eq!(c[0], Some(2010.0));
        assert_eq!(c[9], Some(2019.0));
        let d = pull(&mut core, 20);
        assert_eq!(d[9], Some(2029.0));
        assert_eq!(d[10], None);
    }

    #[test]
    fn stopping_frees_everything_and_stale_chunks_are_ignored() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        let chunks: Vec<_> = (0..5).map(|k| Arc::new(Chunk { start: k * 50, frames: ramp(k * 50, 50) })).collect();
        for c in &chunks {
            feed.push(c.clone());
        }
        pull(&mut core, 70);
        ctl.stop();
        assert!(ctl.position().is_none());
        assert!(!feed.push(chunks[0].clone()), "a stopped stream takes nothing");
        let a = pull(&mut core, 20);
        assert!(a.iter().all(Option::is_none));
        ctl.reap();
        // Only the test's own references are left (the callback's queue is empty, its returns are reaped).
        for (k, c) in chunks.iter().enumerate() {
            assert_eq!(Arc::strong_count(c), 1, "chunk {k}");
        }
        // A new stream after the stop starts at 0 again.
        let feed2 = ctl.begin_stream();
        feed2.push(Arc::new(Chunk { start: 0, frames: ramp(7000, 10) }));
        assert_eq!(pull(&mut core, 5)[0], Some(7000.0));
    }

    #[test]
    fn a_stop_with_a_full_command_queue_silences_the_old_stream() {
        let (ctl, mut core) = engine(1000);
        let feed = ctl.begin_stream();
        feed.push(Arc::new(Chunk { start: 0, frames: ramp(0, 100) }));
        assert_eq!(pull(&mut core, 10)[9], Some(9.0));
        // The device stalls: the queue fills up, and the stop's command does not fit.
        while ctl.tx.try_send(Cmd::Finish { sid: 0 }).is_ok() {}
        let t = Instant::now();
        ctl.stop();
        assert!(t.elapsed() < Duration::from_millis(100), "the stop waited");
        assert!(ctl.position().is_none());
        assert!(pull(&mut core, 20).iter().all(Option::is_none), "the old stream still sounds");
        // The next play is heard.
        ctl.play(ramp(500, 10));
        assert_eq!(pull(&mut core, 5)[0], Some(500.0));
    }

    #[test]
    fn a_play_that_does_not_fit_in_the_queue_does_not_stay_playing() {
        let (ctl, mut core) = engine(1000);
        while ctl.tx.try_send(Cmd::Finish { sid: 0 }).is_ok() {}
        ctl.play(ramp(0, 100));
        pull(&mut core, 10);
        assert!(ctl.position().is_none());
    }

    #[test]
    fn a_failed_opening_leaves_no_thread_behind() {
        thread_local! {
            /// Dropped when its thread ends, which disconnects the channel.
            static ALIVE: std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::RefCell::new(None) };
        }
        let (alive, ended) = std::sync::mpsc::channel();
        let _opening = Opening::start::<()>(
            move || {
                ALIVE.with(|a| *a.borrow_mut() = Some(alive));
                Err("no device".to_owned())
            },
            || {},
        );
        assert_eq!(ended.recv_timeout(Duration::from_secs(5)), Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
    }

    #[test]
    fn a_second_of_sound_fits_the_queue_at_any_rate() {
        for rate in [44_100u32, 48_000, 192_000, 384_000] {
            let (ctl, mut core) = engine(rate);
            let feed = ctl.begin_stream();
            let count = rate as u64 / 2048 + 1;
            for k in 0..count {
                feed.push(Arc::new(Chunk { start: k * 2048, frames: ramp(k * 2048, 2048) }));
                // The callback takes the commands in, and hardly any sound.
                pull(&mut core, 1);
            }
            let got = pull(&mut core, (count * 2048) as usize);
            let played = got.iter().filter(|f| f.is_some()).count() as u64;
            assert_eq!(played, count * 2048 - count, "{rate}");
        }
    }

    #[test]
    #[ignore = "uses the sound device of this machine"]
    fn the_real_device_opens_in_the_background() {
        let asked = Instant::now();
        let opening = Player::open(|| {});
        println!("asked in {:?}", asked.elapsed());
        let result = loop {
            if let Some(r) = opening.poll() {
                break r;
            }
            assert!(asked.elapsed() < Duration::from_secs(30), "no answer");
            std::thread::sleep(Duration::from_millis(2));
        };
        match result {
            Ok(player) => {
                println!("open after {:?} at {} Hz", asked.elapsed(), player.rate());
                let dropped = Instant::now();
                drop(player);
                println!("dropped in {:?}", dropped.elapsed());
            }
            Err(e) => println!("no device after {:?}: {e}", asked.elapsed()),
        }
    }

    #[test]
    fn position_stays_exact_over_hours() {
        // 48 kHz: 3 h is 518 million frames, more than i32; 30 h is more than u32.
        let rate = 48_000u64;
        let (ctl, mut core) = engine(rate as u32);
        let feed = ctl.begin_stream();
        pull(&mut core, 1);
        for hours in [3u64, 30] {
            let start = hours * 3600 * rate;
            // (As if it had played that long: nothing is queued for so many frames.)
            core.pos = start;
            assert!(feed.push(Arc::new(Chunk { start, frames: ramp(0, 4800) })));
            pull(&mut core, 2400);
            let want = hours as f64 * 3600.0 + 0.05;
            assert!((ctl.position().unwrap() - want).abs() < 1e-6, "{hours} h: {:?}", ctl.position());
            let heard = ctl.heard_position().unwrap();
            assert!(heard <= want + 1e-6 && heard > hours as f64 * 3600.0 - 1.0, "{heard}");
            assert_eq!(feed.played(), start + 2400);
            // Over the whole way the seconds keep their millisecond (an f32 would lose it past a few minutes).
            let ms = (ctl.position().unwrap() * 1000.0).round() as u64;
            assert_eq!(ms, hours * 3600 * 1000 + 50);
        }
    }
}
