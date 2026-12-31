//! Decoded sound: stereo PCM from an exact timeline time on for playing, and the peaks of the
//! whole sound for the waveform. No egui code here.
//!
//! Times are timeline times, seconds from the container start, as the pictures have them. A
//! playing run is fed like the pictures' runs (`feed`), so no seek of a TS is involved; the pts
//! of its first sample says how much to cut off or to fill with silence.

use crate::feed::{Feed, FeedSpec};
use crate::ffmpeg;
use crate::index::{self, Index, WRAP};
use crate::media::{Container, MediaInfo};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, channel, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Frames of one delivered block.
pub const BLOCK: usize = 2048;
/// Blocks decoded ahead of the reader.
const BUFFERED: usize = 32;
/// The run starts this many seconds before the wanted time, so the sound before it is in it.
const LEAD: f64 = 2.0;
/// Longest wait for the time stamp of the first sample.
const PTS_WAIT: Duration = Duration::from_secs(10);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What a sound run needs to know.
#[derive(Clone)]
pub struct Source {
    pub ffmpeg: PathBuf,
    pub media: Arc<MediaInfo>,
    pub index: Arc<Index>,
    /// Which of `MediaInfo::audio`.
    pub stream: usize,
}

/// `frames` stereo frames from a timeline time on, delivered in blocks: always exactly that many,
/// silence where the file has no sound (or ffmpeg failed).
pub struct Pcm {
    rx: Receiver<Vec<[f32; 2]>>,
    pending: Option<Vec<[f32; 2]>>,
    cancel: Arc<AtomicBool>,
    child: Arc<Mutex<Option<Feed>>>,
}

impl Pcm {
    pub fn start(source: Source, from: f64, frames: u64, rate: u32) -> Pcm {
        let (tx, rx) = sync_channel(BUFFERED);
        let cancel = Arc::new(AtomicBool::new(false));
        let child = Arc::new(Mutex::new(None));
        let (c, k) = (cancel.clone(), child.clone());
        std::thread::spawn(move || {
            let mut out = Output { tx, left: frames, block: Vec::with_capacity(BLOCK) };
            decode(&source, from, rate, &c, &k, &mut out);
            drop(lock(&k).take());
            // What the run did not give is silence.
            while out.left > 0 && !c.load(Ordering::Acquire) {
                let n = out.left.min(BLOCK as u64) as usize;
                if !out.silence(n) {
                    break;
                }
            }
            out.flush();
        });
        Pcm { rx, pending: None, cancel, child }
    }

    /// The first block (or the end) is there.
    pub fn ready(&mut self) -> bool {
        if self.pending.is_none() {
            match self.rx.try_recv() {
                Ok(b) => self.pending = Some(b),
                Err(TryRecvError::Disconnected) => return true,
                Err(TryRecvError::Empty) => return false,
            }
        }
        true
    }

    /// The next block, waiting at most `timeout`: `Ok(None)` when all have been given.
    pub fn next(&mut self, timeout: Duration) -> Result<Option<Vec<[f32; 2]>>, RecvTimeoutError> {
        if let Some(b) = self.pending.take() {
            return Ok(Some(b));
        }
        match self.rx.recv_timeout(timeout) {
            Ok(b) => Ok(Some(b)),
            Err(RecvTimeoutError::Disconnected) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(f) = lock(&self.child).as_mut() {
            f.kill();
        }
    }
}

struct Output {
    tx: SyncSender<Vec<[f32; 2]>>,
    left: u64,
    block: Vec<[f32; 2]>,
}

impl Output {
    /// False: the reader is gone or all frames are there.
    fn push(&mut self, f: [f32; 2]) -> bool {
        if self.left == 0 {
            return false;
        }
        self.block.push(f);
        self.left -= 1;
        if self.block.len() == BLOCK || self.left == 0 {
            return self.flush() && self.left > 0;
        }
        true
    }

    fn silence(&mut self, n: usize) -> bool {
        (0..n).all(|_| self.push([0.0; 2]))
    }

    fn flush(&mut self) -> bool {
        if self.block.is_empty() {
            return true;
        }
        self.tx.send(std::mem::replace(&mut self.block, Vec::with_capacity(BLOCK))).is_ok()
    }
}

/// `n:0 pts:12345 pts_time:...` of ashowinfo: the pts of the first frame.
fn parse_first_pts(line: &str) -> Option<i64> {
    if !line.contains("ashowinfo") || !line.contains(" n:0 ") {
        return None;
    }
    line.split_once(" pts:")?.1.split_whitespace().next()?.parse().ok()
}

/// Seconds by which the first sample (at `first`) is after the wanted time `want`, with the
/// 33 bit wrap of the time stamps taken out.
fn lateness(first: f64, want: f64, wraps: Option<f64>) -> f64 {
    let d = first - want;
    match wraps {
        Some(p) => (d + p / 2.0).rem_euclid(p) - p / 2.0,
        None => d,
    }
}

/// The file's time stamp (seconds) of timeline time `t`.
fn stamp_of(index: &Index, t: f64) -> f64 {
    let f = index.frame_at(t);
    let tick = index.time_base.0 as f64 / index.time_base.1 as f64;
    index.raw_pts(f) as f64 * tick + (t - index.time(f))
}

fn decode(source: &Source, from: f64, rate: u32, cancel: &AtomicBool, child: &Mutex<Option<Feed>>, out: &mut Output) {
    let index = &source.index;
    let media = &source.media;
    let Some(info) = media.audio.get(source.stream) else { return };
    let start = index.decode_start(index.frame_at((from - LEAD).max(0.0)));
    let mut spec = FeedSpec::new(media, index, start, None);
    if start == 0 {
        // Everything before the first key frame too: the sound starts before the video.
        spec.begin = 0;
    }
    // In a TS fed from the middle the streams are those of the tables, in their order.
    let map = if media.container == Container::Ts {
        format!("0:a:{}", source.stream)
    } else {
        format!("0:{}", info.stream_index)
    };
    let mut args: Vec<OsString> =
        ["-hide_banner", "-nostdin", "-nostats", "-loglevel", "level+info"].map(OsString::from).to_vec();
    args.extend(spec.input_args());
    args.extend(["-map".into(), map.into()]);
    args.extend(["-vn", "-sn", "-dn", "-af"].map(OsString::from));
    args.push(format!("aresample={rate}:async=1,aformat=sample_fmts=flt:channel_layouts=stereo,ashowinfo").into());
    args.extend(["-c:a", "pcm_f32le", "-f", "f32le", "pipe:1"].map(OsString::from));
    let mut command = ffmpeg::command(&source.ffmpeg);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let Ok(mut running) = spec.spawn(command, media.video.stream_id) else { return };
    let (Some(mut stdout), Some(stderr)) = (running.child.stdout.take(), running.child.stderr.take()) else { return };
    let (pts_tx, pts_rx) = channel();
    // The log is read to its end, or ffmpeg would block on it.
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        let mut found = false;
        while matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            if !found && let Some(pts) = parse_first_pts(&String::from_utf8_lossy(&line)) {
                found = true;
                let _ = pts_tx.send(pts);
            }
            line.clear();
        }
    });
    *lock(child) = Some(running);
    if cancel.load(Ordering::Acquire) {
        return;
    }

    let mut bytes = vec![0u8; BLOCK * 8];
    let mut have = 0;
    // Frames still to cut off; `None` until the first time stamp is known.
    let mut skip: Option<u64> = None;
    loop {
        let n = match stdout.read(&mut bytes[have..]) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        have += n;
        let whole = have / 8 * 8;
        if whole == 0 {
            continue;
        }
        if skip.is_none() {
            // ashowinfo has logged the first frame before it was written.
            let Ok(pts) = pts_rx.recv_timeout(PTS_WAIT) else { return };
            let wraps = index.wraps().then(|| WRAP as f64 * index.time_base.0 as f64 / index.time_base.1 as f64);
            let late = lateness(pts as f64 / rate as f64, stamp_of(index, from), wraps);
            let samples = (late * rate as f64).round();
            if samples > 0.0 && !out.silence(samples.min(out.left as f64) as usize) {
                return;
            }
            skip = Some((-samples).max(0.0) as u64);
        }
        for f in bytes[..whole].chunks_exact(8) {
            if let Some(s) = skip.as_mut().filter(|s| **s > 0) {
                *s -= 1;
                continue;
            }
            let l = f32::from_le_bytes([f[0], f[1], f[2], f[3]]);
            let r = f32::from_le_bytes([f[4], f[5], f[6], f[7]]);
            if !out.push([l, r]) {
                return;
            }
        }
        bytes.copy_within(whole..have, 0);
        have -= whole;
    }
}

// ------------------------------------------------------------------------------------------------ overview

/// Seconds of one peak.
pub const STEP: f64 = 0.02;
/// The sample rate the overview is decoded at.
const LOW_RATE: u32 = 8000;
/// Peaks summed up into one of the coarse level.
const COARSE: usize = 64;
const MAGIC: &[u8; 8] = b"HDCUTPK1";
const KEEP_FILES: usize = 100;

/// Lowest and highest sample of a piece, -127..=127.
type Pair = (i8, i8);

#[derive(Default)]
struct Peaks {
    fine: Vec<Pair>,
    /// One per `COARSE` fine ones that are all there.
    coarse: Vec<Pair>,
}

fn join(a: Pair, b: Pair) -> Pair {
    (a.0.min(b.0), a.1.max(b.1))
}

impl Peaks {
    fn push(&mut self, p: Pair) {
        self.fine.push(p);
        if self.fine.len() % COARSE == 0 {
            let all = self.fine[self.fine.len() - COARSE..].iter().copied().reduce(join).unwrap_or_default();
            self.coarse.push(all);
        }
    }

    /// The lowest and highest of the pieces `a..b`.
    fn range(&self, a: usize, b: usize) -> Option<Pair> {
        let mut i = a;
        let mut found: Option<Pair> = None;
        let b = b.min(self.fine.len());
        while i < b {
            let p = if i % COARSE == 0 && i + COARSE <= b {
                i += COARSE;
                self.coarse[i / COARSE - 1]
            } else {
                i += 1;
                self.fine[i - 1]
            };
            found = Some(found.map_or(p, |f| join(f, p)));
        }
        found
    }
}

/// Peaks of the whole sound, filled in progressively.
#[derive(Default)]
pub struct Overview {
    peaks: Mutex<Peaks>,
    cancel: AtomicBool,
}

impl Overview {
    /// The lowest and highest sample (-1..=1) between two timeline times; `None` while not read.
    pub fn peak(&self, from: f64, to: f64) -> Option<(f32, f32)> {
        if to <= 0.0 || !from.is_finite() || !to.is_finite() {
            return None;
        }
        let a = (from.max(0.0) / STEP + 1e-6) as usize;
        let b = ((to / STEP - 1e-6).ceil() as usize).max(a + 1);
        let (lo, hi) = lock(&self.peaks).range(a, b)?;
        Some((lo as f32 / 127.0, hi as f32 / 127.0))
    }

    /// The reading is given up (the file is closed).
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    fn push_all(&self, list: &[Pair]) {
        let mut p = lock(&self.peaks);
        for &v in list {
            p.push(v);
        }
    }
}

/// Reads the peaks of `source` on a thread (from the cache when there); `repaint` is called as
/// they come. `Overview::stop` ends it.
pub fn overview(source: Source, repaint: Arc<dyn Fn() + Send + Sync>) -> Arc<Overview> {
    let over = Arc::new(Overview::default());
    let o = over.clone();
    std::thread::spawn(move || {
        read_overview(&source, &o, &repaint);
        repaint();
    });
    over
}

fn cache_key(media: &MediaInfo, stream: usize) -> Vec<u8> {
    let canonical = std::fs::canonicalize(&media.path).unwrap_or_else(|_| media.path.clone());
    let mut key = canonical.to_string_lossy().into_owned().into_bytes();
    for v in [media.size, media.modified, stream as u64] {
        key.extend_from_slice(&v.to_le_bytes());
    }
    key
}

fn cache_file(dir: &Path, media: &MediaInfo, key: &[u8]) -> PathBuf {
    let hash = key.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    let stem: String = media.path.file_stem().map(|s| s.to_string_lossy().chars().take(40).collect()).unwrap_or_default();
    dir.join(format!("{stem}-{hash:016x}.peaks"))
}

fn encode(key: &[u8], fine: &[Pair]) -> Vec<u8> {
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&(key.len() as u32).to_le_bytes());
    out.extend_from_slice(key);
    out.extend_from_slice(&(fine.len() as u32).to_le_bytes());
    out.extend(fine.iter().flat_map(|p| [p.0 as u8, p.1 as u8]));
    out
}

fn decode_cache(bytes: &[u8], key: &[u8]) -> Option<Vec<Pair>> {
    let rest = bytes.strip_prefix(MAGIC.as_slice())?;
    let (len, rest) = rest.split_at_checked(4)?;
    let (k, rest) = rest.split_at_checked(u32::from_le_bytes(len.try_into().ok()?) as usize)?;
    if k != key {
        return None;
    }
    let (n, rest) = rest.split_at_checked(4)?;
    if rest.len() != u32::from_le_bytes(n.try_into().ok()?) as usize * 2 {
        return None;
    }
    Some(rest.chunks_exact(2).map(|p| (p[0] as i8, p[1] as i8)).collect())
}

fn store(dir: &Path, file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let part = file.with_extension(format!("part{}", std::process::id()));
    std::fs::File::create(&part)?.write_all(bytes)?;
    std::fs::rename(&part, file)?;
    let mut files: Vec<_> = std::fs::read_dir(dir)?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "peaks"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    files.sort_by_key(|f| std::cmp::Reverse(f.0));
    for (_, path) in files.into_iter().skip(KEEP_FILES) {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}

/// A command whose process gives way to the others (the pictures come first).
fn background_command(program: &Path) -> std::process::Command {
    #[allow(unused_mut)]
    let mut cmd = ffmpeg::command(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x0000_4000;
        cmd.creation_flags(CREATE_NO_WINDOW | BELOW_NORMAL_PRIORITY_CLASS);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe extern "C" {
            fn nice(increment: i32) -> i32;
        }
        // SAFETY: only nice() runs between fork and exec; it is async-signal-safe.
        unsafe {
            cmd.pre_exec(|| {
                nice(10);
                Ok(())
            });
        }
    }
    cmd
}

fn read_overview(source: &Source, over: &Overview, repaint: &Arc<dyn Fn() + Send + Sync>) {
    let media = &source.media;
    let Some(info) = media.audio.get(source.stream) else { return };
    let dir = index::cache_dir();
    let key = cache_key(media, source.stream);
    let file = cache_file(&dir, media, &key);
    if let Some(fine) = std::fs::read(&file).ok().and_then(|b| decode_cache(&b, &key)) {
        over.push_all(&fine);
        return;
    }
    let mut command = background_command(&source.ffmpeg);
    command.args(["-hide_banner", "-nostdin", "-nostats", "-loglevel", "error", "-threads", "1", "-i"]);
    command.arg(&media.path);
    // Without -copyts ffmpeg counts from the container start, as the timeline does.
    command.args(["-map", &format!("0:{}", info.stream_index), "-vn", "-sn", "-dn", "-af"]);
    command.arg(format!("aresample={LOW_RATE}:async=1:first_pts=0,aformat=sample_fmts=s16:channel_layouts=mono"));
    command.args(["-f", "s16le", "pipe:1"]).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else { return };
    let Some(mut stdout) = child.stdout.take() else { return };
    let per = (LOW_RATE as f64 * STEP).round() as usize;
    let mut bytes = vec![0u8; 1 << 16];
    let mut have = 0;
    let (mut lo, mut hi, mut count) = (i16::MAX, i16::MIN, 0);
    let mut batch = Vec::new();
    let mut shown = Instant::now();
    let narrow = |v: i16| (v / 256).clamp(-127, 127) as i8;
    let complete = loop {
        if over.cancel.load(Ordering::Acquire) {
            break false;
        }
        let n = match stdout.read(&mut bytes[have..]) {
            Ok(0) => break true,
            Ok(n) => n,
            Err(_) => break false,
        };
        have += n;
        let whole = have / 2 * 2;
        for s in bytes[..whole].chunks_exact(2) {
            let v = i16::from_le_bytes([s[0], s[1]]);
            lo = lo.min(v);
            hi = hi.max(v);
            count += 1;
            if count == per {
                batch.push((narrow(lo), narrow(hi)));
                (lo, hi, count) = (i16::MAX, i16::MIN, 0);
            }
        }
        bytes.copy_within(whole..have, 0);
        have -= whole;
        over.push_all(&batch);
        batch.clear();
        if shown.elapsed() > Duration::from_millis(250) {
            shown = Instant::now();
            repaint();
        }
    };
    if !complete {
        let _ = child.kill();
    }
    let ok = child.wait().is_ok_and(|s| s.success());
    if count > 0 {
        over.push_all(&[(narrow(lo), narrow(hi))]);
    }
    if complete && ok {
        let fine = lock(&over.peaks).fine.clone();
        // A cache that cannot be written only costs time on the next opening.
        let _ = store(&dir, &file, &encode(&key, &fine));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ashowinfo_and_takes_the_wrap_out() {
        let line = "[Parsed_ashowinfo_2 @ 0x1] [info] n:0 pts:67200 pts_time:1.4 fmt:flt channels:2";
        assert_eq!(parse_first_pts(line), Some(67200));
        assert_eq!(parse_first_pts(&line.replace("n:0 ", "n:10 ")), None);
        assert_eq!(lateness(10.5, 10.0, None), 0.5);
        let period = 95443.7176888889;
        assert!((lateness(0.2, period - 0.1, Some(period)) - 0.3).abs() < 1e-6);
        assert!((lateness(-0.1, period + 0.2, Some(period)) + 0.3).abs() < 1e-6);
    }

    #[test]
    fn peaks_of_ranges_with_and_without_the_coarse_level() {
        let mut p = Peaks::default();
        for i in 0..1000usize {
            p.push((-((i % 100) as i8), (i % 50) as i8));
        }
        for (a, b) in [(0, 1), (0, 1000), (63, 65), (100, 700), (990, 2000)] {
            let want = p.fine[a..b.min(1000)].iter().copied().reduce(join);
            assert_eq!(p.range(a, b), want, "{a}..{b}");
        }
        assert_eq!(p.range(1000, 1001), None);
        let o = Overview::default();
        o.push_all(&[(-127, 127), (0, 0)]);
        assert_eq!(o.peak(0.0, 0.02), Some((-1.0, 1.0)));
        assert_eq!(o.peak(0.02, 0.04), Some((0.0, 0.0)));
        assert_eq!(o.peak(1.0, 2.0), None);
    }

    #[test]
    fn the_cache_is_read_back_only_for_its_key() {
        let fine = vec![(-1, 2), (-127, 127)];
        let bytes = encode(b"key", &fine);
        assert_eq!(decode_cache(&bytes, b"key"), Some(fine));
        assert_eq!(decode_cache(&bytes, b"other"), None);
        assert_eq!(decode_cache(&bytes[..bytes.len() - 1], b"key"), None);
    }
}
