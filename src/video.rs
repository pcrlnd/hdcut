//! Pictures by exact frame number: ffmpeg runs that deliver raw frames, a stream of them for
//! playing, and stills from a cache. No egui code here.
//!
//! A run starts at the key frame before the wanted picture (`feed`), drops everything before it
//! with `select` and numbers every picture by its pts, which `showinfo` reports. A picture the
//! decoder leaves out is thereby missing, never shifting the ones after it.

#![allow(dead_code)]

use crate::config::VideoDecoding;
use crate::feed::{Feed, FeedSpec};
use crate::ffmpeg;
use crate::i18n::{tr, trf};
use crate::index::{Index, WRAP};
use crate::media::{MediaInfo, VideoInfo};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The usual height of the preview (never more than the source's).
pub const OUT_LINES: u32 = 720;
/// Software decoding of sources taller than this runs without the loop filter (faster, a little less exact).
pub const TALL: u32 = 1088;
/// A graphics card candidate that has delivered no picture by then is given up.
pub const HW_TIMEOUT: Duration = Duration::from_secs(8);
/// Software decoding gets longer to deliver the first picture.
pub const SW_TIMEOUT: Duration = Duration::from_secs(40);
/// Pictures buffered between the playing process and the window.
pub const STREAM_BUFFER: usize = 24;
/// Memory for the pictures kept by `Stills`.
pub const CACHE_BYTES: usize = 256 << 20;
/// A still this far ahead of the running stream is read up to, not started anew.
const READ_ON: u32 = 100;
/// Times a run is started from an earlier key frame when the first picture comes too late.
const EARLIER: u32 = 2;

/// One picture, rgb24.
#[derive(Debug)]
pub struct Picture {
    pub frame: u32,
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// Size of the pictures: `lines` lines (not more than the source), the width from the display
/// aspect ratio, both even.
pub fn out_size(info: &VideoInfo, lines: u32) -> (u32, u32) {
    let h = (lines.min(info.height) & !1).max(2);
    let dar = info.width as f64 * info.sar.0 as f64 / (info.height.max(1) as f64 * info.sar.1.max(1) as f64);
    let w = (((h as f64 * dar) / 2.0).round() as u32 * 2).max(2);
    (w, h)
}

// ------------------------------------------------------------------------------------------------ command lines

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Linux,
    Mac,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Linux
        }
    }
}

/// A way to decode: the options before the input, the filters before the choice of pictures
/// (which bring them to system memory where they must be deinterlaced) and those after it.
#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub name: &'static str,
    pub input: Vec<String>,
    /// Hardware scaling, after `select`.
    pub scale: String,
    /// Download to system memory before the deinterlacer (interlaced sources only).
    pub download: Option<String>,
}

pub fn is_hdr(info: &VideoInfo) -> bool {
    matches!(info.transfer.as_str(), "smpte2084" | "arib-std-b67")
}

/// The decoders to try for `info`, in order: with [`VideoDecoding::Gpu`] the graphics card ones of
/// the platform, then software. Interlaced pictures are deinterlaced at full size in system
/// memory, so the card only decodes them.
pub fn candidates(platform: Platform, info: &VideoInfo, out: (u32, u32), decoding: VideoDecoding) -> Vec<Candidate> {
    let (w, h) = out;
    let software = || Candidate {
        name: "software",
        input: if info.height > TALL { vec!["-skip_loop_filter".into(), "all".into()] } else { Vec::new() },
        scale: format!("scale={w}:{h}:flags=bilinear"),
        download: None,
    };
    if decoding == VideoDecoding::Cpu {
        return vec![software()];
    }
    let fmt = if info.high_bit_depth { "p010le" } else { "nv12" };
    let hw = |name: &'static str, accel: &str, surface: &str, scale: String| Candidate {
        name,
        input: ["-hwaccel", accel, "-hwaccel_output_format", surface].map(String::from).to_vec(),
        scale: if info.interlaced {
            format!("scale={w}:{h}:flags=bilinear")
        } else {
            format!("{scale},hwdownload,format={fmt}")
        },
        download: info.interlaced.then(|| format!("hwdownload,format={fmt}")),
    };
    let cuda = || hw("cuda", "cuda", "cuda", format!("scale_cuda=w={w}:h={h}:format={fmt}"));
    let d3d12 = || {
        let mut c = hw("d3d12va", "d3d12va", "d3d12", format!("scale_d3d12=w={w}:h={h}"));
        // scale_d3d12 scales the whole decoder surface, which is padded to a multiple of 16: for
        // other sizes the padding would be squeezed into the picture. hwdownload crops correctly,
        // so those sizes are scaled in software after it.
        if !info.interlaced && (info.width % 16 != 0 || info.height % 16 != 0) {
            c.scale = format!("hwdownload,format={fmt},scale={w}:{h}:flags=bilinear");
        }
        c
    };
    let vaapi = || {
        let format = if info.high_bit_depth { "p010" } else { "nv12" };
        hw("vaapi", "vaapi", "vaapi", format!("scale_vaapi=w={w}:h={h}:format={format}"))
    };
    let vt = || hw("videotoolbox", "videotoolbox", "videotoolbox_vld", format!("scale_vt=w={w}:h={h}"));
    let mut list = match platform {
        // Never qsv: after a seek it labels the pictures with wrong time stamps.
        Platform::Windows => vec![d3d12(), cuda()],
        Platform::Linux => vec![vaapi(), cuda()],
        Platform::Mac => vec![vt()],
    };
    list.push(software());
    list
}

/// What a candidate is called in the interface.
pub fn decoder_label(name: &str) -> &'static str {
    match name {
        "d3d12va" => "Direct3D 12",
        "cuda" => "CUDA",
        "vaapi" => "VA-API",
        "videotoolbox" => "VideoToolbox",
        _ => tr("processor"),
    }
}

/// ffmpeg's name of the matrix for the `scale` filter's `in_color_matrix`; `None` for RGB sources.
fn scale_matrix(info: &VideoInfo) -> Option<&'static str> {
    match info.matrix.as_str() {
        "gbr" | "rgb" => None,
        "bt709" => Some("bt709"),
        "smpte170m" | "bt470bg" => Some("bt601"),
        "smpte240m" => Some("smpte240m"),
        "fcc" => Some("fcc"),
        "bt2020nc" | "bt2020c" => Some("bt2020"),
        _ if info.width >= 1280 || info.height >= 720 => Some("bt709"),
        _ => Some("bt601"),
    }
}

/// The filters after the scaling: to rgb24, with the tone mapping of HDR when `tonemap`.
pub fn color_filters(info: &VideoInfo, tonemap: bool) -> String {
    if tonemap && is_hdr(info) {
        let matrix = match info.matrix.as_str() {
            "bt709" => "709",
            "bt2020c" => "2020_cl",
            _ => "2020_ncl",
        };
        let primaries = if info.primaries == "bt709" { "709" } else { "2020" };
        let transfer = if info.transfer == "arib-std-b67" { "arib-std-b67" } else { "smpte2084" };
        format!(
            "zscale=tin={transfer}:min={matrix}:pin={primaries}:t=linear:npl=100,format=gbrpf32le,zscale=p=709,\
             tonemap=tonemap=hable:desat=0,zscale=t=709:m=709:r=tv,scale=in_color_matrix=bt709:flags=bilinear,format=rgb24"
        )
    } else {
        match scale_matrix(info) {
            Some(m) => format!("scale=in_color_matrix={m}:flags=bilinear,format=rgb24"),
            None => "format=rgb24".into(),
        }
    }
}

/// The `select` expression that drops the pictures before pts `from_pts` (seconds). Once one has
/// passed, all later ones do, so a jump of the recording's clock does not stop the run.
fn select_filter(from_pts: f64, half_frame: f64, wraps: Option<f64>) -> String {
    let start = from_pts - half_frame;
    let test = match wraps {
        Some(period) => format!("lt(mod(t-({start:.6}),{period:.6}),{:.6})", period / 2.0),
        None => format!("gte(t,{start:.6})"),
    };
    format!("select='if(isnan(prev_selected_n),{test},1)'")
}

/// The filter chain of a run.
fn filters(info: &VideoInfo, cand: &Candidate, select: &str, tonemap: bool) -> String {
    let mut vf: Vec<String> = Vec::new();
    vf.extend(cand.download.clone());
    if info.interlaced {
        let parity = if info.top_field_first { "tff" } else { "bff" };
        // One picture per frame, made of the first field: frame n stays frame n.
        vf.push(format!("bwdif=mode=send_frame:parity={parity}:deint=all"));
    }
    vf.push(select.to_owned());
    vf.push(cand.scale.clone());
    vf.push("showinfo=checksum=0".to_owned());
    vf.push(color_filters(info, tonemap));
    vf.join(",")
}

// ------------------------------------------------------------------------------------------------ running

/// What is known about the graphics card decoders of a codec in this session.
#[derive(Default)]
struct HwMemory {
    picked: Option<&'static str>,
    failed: Vec<&'static str>,
}

fn memory() -> &'static Mutex<HashMap<String, HwMemory>> {
    static M: OnceLock<Mutex<HashMap<String, HwMemory>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// A lock that a panic elsewhere does not break.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The candidate that delivered the latest used picture (for the interface).
fn used() -> &'static Mutex<Option<&'static str>> {
    static U: Mutex<Option<&'static str>> = Mutex::new(None);
    &U
}

/// Counts the changes of video, file or decoding setting: a run of an older epoch does not set [`used`].
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// The current epoch, for a new [`Spec`].
pub fn epoch() -> u64 {
    EPOCH.load(Ordering::Acquire)
}

/// The decoder in use now; `None` before the first picture (or after [`clear_in_use`]).
pub fn decoder_in_use() -> Option<&'static str> {
    (*lock(used())).map(decoder_label)
}

/// The video was closed or another file or decoding was chosen.
pub fn clear_in_use() {
    let mut u = lock(used());
    EPOCH.fetch_add(1, Ordering::AcqRel);
    *u = None;
}

fn set_in_use(epoch: u64, name: &'static str) {
    let mut u = lock(used());
    if EPOCH.load(Ordering::Acquire) == epoch {
        *u = Some(name);
    }
}

/// Forgets which decoders failed or were picked (the decoding setting changed).
pub fn forget_decoders() {
    lock(memory()).clear();
    clear_in_use();
}

/// The candidates to try now: the remembered one (then software), else those not given up yet.
fn usable(codec: &str, list: Vec<Candidate>) -> Vec<Candidate> {
    let mem = lock(memory());
    let Some(m) = mem.get(codec) else { return list };
    match m.picked {
        Some(name) => list.into_iter().filter(|c| c.name == name || c.name == "software").collect(),
        None => list.into_iter().filter(|c| !m.failed.contains(&c.name)).collect(),
    }
}

fn remember(codec: &str, name: &'static str, delivered: bool) {
    let mut mem = lock(memory());
    let m = mem.entry(codec.to_owned()).or_default();
    if delivered {
        m.picked = Some(name);
    } else if name != "software" && !m.failed.contains(&name) {
        m.failed.push(name);
        if m.picked == Some(name) {
            m.picked = None;
        }
    }
}

/// Whether this ffmpeg has the filters of the HDR conversion (asked once per ffmpeg).
pub fn tonemap_available(ffmpeg: &Path) -> bool {
    static KNOWN: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let known = KNOWN.get_or_init(Default::default);
    if let Some(v) = lock(known).get(ffmpeg) {
        return *v;
    }
    let out = ffmpeg::command(ffmpeg).args(["-hide_banner", "-filters"]).stdout(Stdio::piped()).stderr(Stdio::null()).output();
    let ok = out.is_ok_and(|o| {
        let text = String::from_utf8_lossy(&o.stdout);
        let has = |name: &str| text.lines().any(|l| l.split_whitespace().nth(1) == Some(name));
        has("zscale") && has("tonemap")
    });
    lock(known).insert(ffmpeg.to_path_buf(), ok);
    ok
}

/// What a run needs to know.
#[derive(Clone)]
pub struct Spec {
    pub ffmpeg: PathBuf,
    pub media: Arc<MediaInfo>,
    pub index: Arc<Index>,
    /// Size of the pictures, see [`out_size`].
    pub out: (u32, u32),
    pub platform: Platform,
    pub decoding: VideoDecoding,
    /// See [`epoch`].
    pub epoch: u64,
}

impl Spec {
    pub fn new(ffmpeg: PathBuf, media: Arc<MediaInfo>, index: Arc<Index>, decoding: VideoDecoding, lines: u32) -> Spec {
        let out = out_size(&media.video, lines);
        Spec { ffmpeg, media, index, out, platform: Platform::current(), decoding, epoch: epoch() }
    }
}

/// Stops a run from another thread.
#[derive(Default)]
pub struct Killer {
    cancel: AtomicBool,
    feed: Mutex<Option<Feed>>,
}

impl Killer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    /// The process is killed and nothing new is started.
    pub fn kill(&self) {
        self.cancel.store(true, Ordering::Release);
        self.kill_child();
    }

    fn kill_child(&self) {
        if let Some(f) = lock(&self.feed).as_mut() {
            f.kill();
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum RunResult {
    /// The run ended; this many pictures were delivered.
    Done(usize),
    Cancelled,
    Failed(String),
}

/// `config in time_base: 1/90000, ...` of showinfo.
fn parse_time_base(line: &str) -> Option<(i64, i64)> {
    let rest = line.split_once("config in time_base:")?.1.trim_start();
    let (a, b) = rest.split(',').next()?.trim().split_once('/')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

/// `n:   3 pts:  12345 pts_time:...` of showinfo.
fn parse_pts(line: &str) -> Option<i64> {
    let rest = line.split_once(" pts:")?.1.trim_start();
    line.contains(" n:").then_some(())?;
    rest.split_whitespace().next()?.parse().ok()
}

/// `pts` in the filter's time base as a time stamp of the index.
fn to_index_ticks(pts: i64, filter: (i64, i64), index: (u32, u32)) -> i64 {
    let num = pts as i128 * filter.0 as i128 * index.1 as i128;
    let den = (filter.1 as i128 * index.0 as i128).max(1);
    ((num * 2 + den).div_euclid(den * 2)) as i64
}

/// Reads ffmpeg's log: the pts of every picture go to `pts`, the last error is returned.
fn read_log(err: impl Read, index_time_base: (u32, u32), pts: Sender<i64>) -> String {
    let mut filter = None;
    let mut error = String::new();
    let mut reader = BufReader::new(err);
    let mut line = Vec::new();
    loop {
        line.clear();
        if !matches!(reader.read_until(b'\n', &mut line), Ok(n) if n > 0) {
            return error;
        }
        let text = String::from_utf8_lossy(&line);
        if text.starts_with("[Parsed_showinfo") {
            if let Some(tb) = parse_time_base(&text) {
                filter = Some(tb);
            } else if let (Some(v), Some(tb)) = (parse_pts(&text), filter) {
                // The receiver is gone when the run is stopped.
                let _ = pts.send(to_index_ticks(v, tb, index_time_base));
            }
        } else if text.contains("[error]") || text.contains("[fatal]") || text.contains("[panic]") {
            error = text.trim().chars().take(160).collect();
        }
    }
}

enum Attempt {
    /// `died`: ffmpeg failed before the end; the first frame it still owes.
    Done { delivered: usize, error: String, timed_out: bool, died: Option<u32> },
    /// The first picture was later than the wanted one.
    Late,
}

/// One ffmpeg process from key frame `from`. `early` asks for another try when the first picture
/// is not `first`.
#[allow(clippy::too_many_arguments)]
fn attempt(
    spec: &Spec,
    first: u32,
    end: u32,
    from: u32,
    cand: &Candidate,
    early: bool,
    killer: &Arc<Killer>,
    sink: &mut dyn FnMut(Picture) -> bool,
) -> Result<Attempt, String> {
    let info = &spec.media.video;
    let index = &spec.index;
    let feed = FeedSpec::new(&spec.media, index, from, (end < index.len()).then_some(end));
    let tick = index.time_base.0 as f64 / index.time_base.1 as f64;
    let select = select_filter(
        index.raw_pts(first) as f64 * tick,
        index.frame_duration() / 2.0,
        index.wraps().then_some(WRAP as f64 * tick),
    );
    let tonemap = is_hdr(info) && tonemap_available(&spec.ffmpeg);
    let mut args: Vec<OsString> =
        ["-hide_banner", "-nostdin", "-nostats", "-loglevel", "level+info"].map(OsString::from).to_vec();
    args.extend(cand.input.iter().map(OsString::from));
    args.extend(feed.input_args());
    args.extend(["-map".into(), feed.map(info.stream_index, info.stream_id).into()]);
    args.extend(["-an", "-sn", "-dn", "-vf"].map(OsString::from));
    args.push(filters(info, cand, &select, tonemap).into());
    args.extend(["-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"].map(OsString::from));

    let mut command = ffmpeg::command(&spec.ffmpeg);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut running = feed.spawn(command, info.stream_id).map_err(|e| trf!("Could not run ffmpeg: {error}", error = e))?;
    let (Some(mut stdout), Some(stderr)) = (running.child.stdout.take(), running.child.stderr.take()) else {
        return Err(trf!("Could not run ffmpeg: {error}", error = "no pipe"));
    };
    let (pts_tx, pts_rx) = channel();
    let time_base = index.time_base;
    let log = std::thread::spawn(move || read_log(stderr, time_base, pts_tx));
    *lock(&killer.feed) = Some(running);
    if killer.cancelled() {
        killer.kill_child();
    }
    // The watchdog gives up a candidate that delivers nothing in time.
    let got_first = Arc::new(AtomicBool::new(false));
    let timed_out = Arc::new(AtomicBool::new(false));
    let (stop_tx, stop_rx) = channel::<()>();
    let limit = if cand.name == "software" { SW_TIMEOUT } else { HW_TIMEOUT };
    let watchdog = {
        let (got_first, timed_out, killer) = (got_first.clone(), timed_out.clone(), killer.clone());
        std::thread::spawn(move || {
            // Ends early when the run does (the sender is dropped).
            if stop_rx.recv_timeout(limit) == Err(RecvTimeoutError::Timeout) && !got_first.load(Ordering::Acquire) {
                timed_out.store(true, Ordering::Release);
                killer.kill_child();
            }
        })
    };

    let size = spec.out.0 as usize * spec.out.1 as usize * 3;
    let mut delivered = 0usize;
    let mut late = false;
    let mut next = first;
    let mut eof = false;
    loop {
        let mut rgb = vec![0u8; size];
        if stdout.read_exact(&mut rgb).is_err() {
            eof = true;
            break;
        }
        got_first.store(true, Ordering::Release);
        // showinfo has logged the picture before it was written.
        let Ok(pts) = pts_rx.recv_timeout(Duration::from_secs(10)) else { break };
        let Some(frame) = index.frame_of_pts_near(pts, next) else { continue };
        if frame < first {
            continue;
        }
        if delivered == 0 && early && frame > first {
            late = true;
            break;
        }
        if frame >= end {
            break;
        }
        if delivered == 0 && !killer.cancelled() {
            set_in_use(spec.epoch, cand.name);
        }
        delivered += 1;
        next = frame + 1;
        if !sink(Picture { frame, width: spec.out.0, height: spec.out.1, rgb }) || next >= end {
            break;
        }
    }
    drop(stop_tx);
    let _ = watchdog.join();
    let mut running = lock(&killer.feed).take();
    // The pictures ended on their own: the exit status tells whether that was the end.
    let failed = eof && running.as_mut().and_then(|r| r.child.wait().ok()).is_some_and(|status| !status.success());
    drop(running);
    drop(stdout);
    let error = log.join().unwrap_or_default();
    Ok(if late { Attempt::Late } else { Attempt::Done { delivered, error, timed_out: timed_out.load(Ordering::Acquire), died: (failed && next < end).then_some(next) } })
}

/// Gives the pictures of the frames `first..first + count` (`None`: until the end) to `sink`,
/// which returns false to stop. A frame the decoder cannot give is left out. The decoders are
/// tried in order; the first that delivers in time is used and remembered.
pub fn run(spec: &Spec, first: u32, count: Option<u32>, killer: &Arc<Killer>, sink: &mut dyn FnMut(Picture) -> bool) -> RunResult {
    let len = spec.index.len();
    if first >= len {
        return RunResult::Done(0);
    }
    let end = count.map_or(len, |c| first.saturating_add(c).min(len));
    let info = &spec.media.video;
    let key = format!("{}-{}", info.codec, info.pix_fmt);
    let list = usable(&key, candidates(spec.platform, info, spec.out, spec.decoding));
    let mut last_error = String::from(tr("ffmpeg delivered no picture"));
    // What is still to give: a decoder that dies on the way is followed from there.
    let mut first = first;
    let mut total = 0;
    for cand in list {
        let mut from = spec.index.decode_start(first);
        let mut tries = 0;
        let mut deaths = 0;
        loop {
            if killer.cancelled() {
                return RunResult::Cancelled;
            }
            let early = tries < EARLIER && from > 0;
            let result = attempt(spec, first, end, from, &cand, early, killer, sink);
            if killer.cancelled() {
                return RunResult::Cancelled;
            }
            match result {
                Err(e) => return RunResult::Failed(e),
                Ok(Attempt::Late) => {
                    tries += 1;
                    from = spec.index.prev_key(from).unwrap_or(0);
                }
                Ok(Attempt::Done { delivered, error, timed_out, died }) => {
                    total += delivered;
                    if delivered > 0 {
                        remember(&key, cand.name, true);
                    }
                    // Started again once; after the second time the next decoder goes on.
                    if total > 0
                        && let Some(next) = died
                    {
                        first = next;
                        from = spec.index.decode_start(first);
                        tries = 0;
                        deaths += 1;
                        if deaths == 1 {
                            continue;
                        }
                        last_error = if error.is_empty() { trf!("Could not run ffmpeg: {error}", error = "ffmpeg") } else { error };
                        if cand.name == "software" {
                            return RunResult::Failed(last_error);
                        }
                        remember(&key, cand.name, false);
                        break;
                    }
                    if total > 0 {
                        return RunResult::Done(total);
                    }
                    if error.is_empty() && !timed_out {
                        // The file has nothing there: not the decoder's fault.
                        return RunResult::Done(0);
                    }
                    remember(&key, cand.name, false);
                    last_error = if !error.is_empty() {
                        error
                    } else {
                        let decoder = if cand.name == "software" { tr("software") } else { cand.name };
                        trf!("{decoder} gave no picture in {seconds} s", decoder, seconds = HW_TIMEOUT.as_secs())
                    };
                    break;
                }
            }
        }
    }
    RunResult::Failed(last_error)
}

/// One picture, decoded now. Blocks: call it on a thread.
pub fn still(spec: &Spec, frame: u32, killer: &Arc<Killer>) -> Result<Picture, String> {
    let mut got = None;
    let result = run(spec, frame, None, killer, &mut |p| {
        got = Some(p);
        false
    });
    match (got, result) {
        (Some(p), _) => Ok(p),
        (None, RunResult::Failed(e)) => Err(e),
        (None, _) => Err(tr("ffmpeg delivered no picture").to_owned()),
    }
}

// ------------------------------------------------------------------------------------------------ stream

pub type Repaint = Arc<dyn Fn() + Send + Sync>;

enum StreamMsg {
    Picture(Arc<Picture>),
    Error(String),
}

/// One process playing from a frame on, buffered with back pressure.
pub struct Stream {
    rx: Receiver<StreamMsg>,
    killer: Arc<Killer>,
    pub first: u32,
    /// Frames `first` was put ahead of the wanted picture, to arrive on time.
    pub lead: u32,
    pub started: Instant,
    pending: Option<Arc<Picture>>,
    current: Option<Arc<Picture>>,
    last_received: Option<u32>,
    pub ended: bool,
    pub error: Option<String>,
    fps: f64,
    /// How long the first picture took to arrive.
    pub startup: Option<Duration>,
}

impl Stream {
    /// Starts delivering the pictures from frame `first`, `count` of them (`None`: to the end).
    pub fn start(spec: Spec, first: u32, count: Option<u32>, repaint: Repaint) -> Self {
        let (tx, rx): (SyncSender<StreamMsg>, Receiver<StreamMsg>) = sync_channel(STREAM_BUFFER);
        let killer = Arc::new(Killer::new());
        let fps = 1.0 / spec.index.frame_duration();
        {
            let killer = killer.clone();
            std::thread::spawn(move || {
                let mut started = false;
                let result = run(&spec, first, count, &killer, &mut |p| {
                    if tx.send(StreamMsg::Picture(Arc::new(p))).is_err() {
                        return false;
                    }
                    if !std::mem::replace(&mut started, true) {
                        repaint();
                    }
                    true
                });
                if let RunResult::Failed(msg) = result {
                    let _ = tx.send(StreamMsg::Error(msg));
                }
                // Also the end has to be seen.
                drop(tx);
                repaint();
            });
        }
        Self {
            rx,
            killer,
            first,
            lead: 0,
            started: Instant::now(),
            pending: None,
            current: None,
            last_received: None,
            ended: false,
            error: None,
            fps,
            startup: None,
        }
    }

    fn take(&mut self, msg: StreamMsg) {
        match msg {
            StreamMsg::Picture(p) => {
                self.startup.get_or_insert_with(|| self.started.elapsed());
                self.last_received = Some(p.frame);
                self.pending = Some(p);
            }
            StreamMsg::Error(e) => self.error = Some(e),
        }
    }

    /// Takes in what has arrived: the shown picture is the latest one not after `want`.
    pub fn poll(&mut self, want: u32) -> Option<Arc<Picture>> {
        loop {
            if let Some(p) = self.pending.take() {
                if p.frame > want {
                    self.pending = Some(p);
                    break;
                }
                self.current = Some(p);
            }
            match self.rx.try_recv() {
                Ok(m) => self.take(m),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.ended = true;
                    break;
                }
            }
        }
        self.current.clone()
    }

    /// The next picture, waiting at most `timeout`; `None` when none came.
    pub fn next(&mut self, timeout: Duration) -> Option<Arc<Picture>> {
        if let Some(p) = self.pending.take() {
            self.current = Some(p.clone());
            return Some(p);
        }
        match self.rx.recv_timeout(timeout) {
            Ok(m) => self.take(m),
            Err(RecvTimeoutError::Disconnected) => self.ended = true,
            Err(RecvTimeoutError::Timeout) => {}
        }
        let p = self.pending.take()?;
        self.current = Some(p.clone());
        Some(p)
    }

    /// The first picture (or the end or an error) has arrived.
    pub fn ready(&mut self) -> bool {
        if self.current.is_none() && self.pending.is_none() && !self.ended {
            match self.rx.try_recv() {
                Ok(m) => self.take(m),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.ended = true,
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        self.current.is_some() || self.pending.is_some() || self.ended || self.error.is_some()
    }

    /// Whether playing at `want` is better served by a new stream. One that has delivered nothing
    /// yet is waited for: a new one would take as long.
    pub fn needs_restart(&self, want: u32) -> bool {
        self.started.elapsed() > Duration::from_millis(500)
            && (self.last_received.is_some() || self.ended)
            && stream_needs_restart(self.first.saturating_sub(self.lead), self.current.as_ref().map(|p| p.frame), self.last_received, self.ended, want, self.fps)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.killer.kill();
    }
}

/// A playing stream is restarted when the wanted picture is behind the shown one or far ahead of
/// what was decoded.
pub fn stream_needs_restart(first: u32, shown: Option<u32>, last_received: Option<u32>, ended: bool, want: u32, fps: f64) -> bool {
    if want.saturating_add(1) < first {
        return true;
    }
    if shown.is_some_and(|s| want.saturating_add(3) < s) {
        return true;
    }
    !ended && last_received.is_some_and(|l| want as f64 > l as f64 + fps)
}

/// Frames to skip ahead when a stream is restarted: what the time to the first picture of the
/// last one would take, a little more, so the first picture arrives about on time.
pub fn restart_lead(startup: Duration, fps: f64) -> u32 {
    (startup.as_secs_f64() * 1.1 * fps).round() as u32
}

// ------------------------------------------------------------------------------------------------ cache

/// Pictures by frame number, the least recently used thrown out beyond the byte limit.
pub struct FrameCache {
    map: HashMap<u32, (Arc<Picture>, u64)>,
    order: BTreeMap<u64, u32>,
    bytes: usize,
    limit: usize,
    clock: u64,
}

impl FrameCache {
    pub fn new(limit: usize) -> Self {
        Self { map: HashMap::new(), order: BTreeMap::new(), bytes: 0, limit, clock: 0 }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn contains(&self, frame: u32) -> bool {
        self.map.contains_key(&frame)
    }

    pub fn get(&mut self, frame: u32) -> Option<Arc<Picture>> {
        let (picture, stamp) = self.map.get_mut(&frame)?;
        self.order.remove(stamp);
        self.clock += 1;
        *stamp = self.clock;
        self.order.insert(self.clock, frame);
        Some(picture.clone())
    }

    /// Keeps `picture` as the one of frame `frame` (its own number differs when that frame cannot
    /// be decoded).
    pub fn insert(&mut self, frame: u32, picture: Arc<Picture>) {
        if let Some((old, stamp)) = self.map.remove(&frame) {
            self.order.remove(&stamp);
            self.bytes -= old.rgb.len();
        }
        self.clock += 1;
        self.bytes += picture.rgb.len();
        self.map.insert(frame, (picture, self.clock));
        self.order.insert(self.clock, frame);
        // The newest one stays, whatever its size.
        while self.bytes > self.limit && self.map.len() > 1 {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            if let Some((p, _)) = self.map.remove(&oldest) {
                self.bytes -= p.rgb.len();
            }
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
        self.bytes = 0;
    }
}

// ------------------------------------------------------------------------------------------------ stills

struct Shared {
    cache: Mutex<FrameCache>,
    error: Mutex<Option<String>>,
}

/// Single pictures for scrubbing and stepping: cached, decoded by a thread of its own. Stepping
/// forward reads on in one stream; stepping back decodes the group of pictures up to the wanted
/// one once and keeps it.
pub struct Stills {
    shared: Arc<Shared>,
    tx: Sender<u32>,
    asked: Option<u32>,
}

impl Stills {
    pub fn new(spec: Spec, repaint: Repaint) -> Self {
        let shared = Arc::new(Shared { cache: Mutex::new(FrameCache::new(CACHE_BYTES)), error: Mutex::new(None) });
        let (tx, rx) = channel();
        let worker = shared.clone();
        std::thread::spawn(move || stills_worker(spec, rx, &worker, &repaint));
        Self { shared, tx, asked: None }
    }

    /// The picture of frame `n` if it is there; else it is asked for and `repaint` is called when
    /// it arrives. Only the latest wanted frame is worked on. A frame that cannot be decoded
    /// gets the picture before it (`Picture::frame` then differs from `n`).
    pub fn get(&mut self, n: u32) -> Option<Arc<Picture>> {
        let found = lock(&self.shared.cache).get(n);
        if found.is_none() && self.asked != Some(n) {
            self.asked = Some(n);
            let _ = self.tx.send(n);
        } else if found.is_some() {
            self.asked = None;
        }
        found
    }

    /// Why the last wanted picture did not come.
    pub fn error(&self) -> Option<String> {
        lock(&self.shared.error).clone()
    }
}

/// The stream the stills worker reads from.
struct Running {
    stream: Stream,
    /// The lowest frame it can still give.
    next: u32,
    last: Option<Arc<Picture>>,
}

/// Ends when the `Stills` is dropped.
fn stills_worker(spec: Spec, rx: Receiver<u32>, shared: &Shared, repaint: &Repaint) {
    let mut running: Option<Running> = None;
    let mut previous: Option<u32> = None;
    let mut queued: Option<u32> = None;
    loop {
        let mut want = match queued.take() {
            Some(n) => n,
            None => match rx.recv() {
                Ok(n) => n,
                Err(_) => return,
            },
        };
        while let Ok(n) = rx.try_recv() {
            want = n;
        }
        if want >= spec.index.len() {
            continue;
        }
        let back = previous.is_some_and(|p| want < p);
        previous = Some(want);
        *lock(&shared.error) = None;
        if lock(&shared.cache).contains(want) {
            repaint();
            continue;
        }
        let reuse = running.as_ref().is_some_and(|r| want >= r.next && want - r.next <= READ_ON);
        if !reuse {
            let first = if back { spec.index.decode_start(want) } else { want };
            let stream = Stream::start(spec.clone(), first, None, Arc::new(|| {}));
            running = Some(Running { stream, next: first, last: None });
        }
        let Some(run) = running.as_mut() else { continue };
        loop {
            // A request that this stream cannot serve soon comes first.
            if let Ok(mut n) = rx.try_recv() {
                while let Ok(later) = rx.try_recv() {
                    n = later;
                }
                if n != want && (n < run.next || n - run.next > READ_ON) {
                    queued = Some(n);
                    break;
                }
                want = n;
                previous = Some(n);
                if lock(&shared.cache).contains(want) {
                    repaint();
                    break;
                }
            }
            match run.stream.next(Duration::from_millis(20)) {
                Some(p) => {
                    let frame = p.frame;
                    let mut cache = lock(&shared.cache);
                    // Frames left out show the picture before them.
                    let shown = run.last.clone().unwrap_or_else(|| p.clone());
                    for missing in run.next..frame {
                        if missing == want {
                            cache.insert(missing, shown.clone());
                        }
                    }
                    cache.insert(frame, p.clone());
                    drop(cache);
                    run.next = frame + 1;
                    run.last = Some(p);
                    if frame >= want {
                        repaint();
                        break;
                    }
                }
                None => {
                    if run.stream.ended || run.stream.error.is_some() {
                        match (&run.stream.error, &run.last) {
                            (Some(e), _) => *lock(&shared.error) = Some(e.clone()),
                            // The last frames of the file cannot be decoded.
                            (None, Some(p)) => lock(&shared.cache).insert(want, p.clone()),
                            (None, None) => *lock(&shared.error) = Some(tr("ffmpeg delivered no picture").to_owned()),
                        }
                        running = None;
                        repaint();
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffmpeg::Tools;
    use crate::{index, media};
    use std::sync::atomic::AtomicU32;

    fn info() -> VideoInfo {
        VideoInfo {
            stream_index: 0,
            stream_id: None,
            codec: "h264".into(),
            profile: String::new(),
            level: 40,
            width: 1920,
            height: 1080,
            sar: (1, 1),
            fps: (25, 1),
            time_base: (1, 90000),
            interlaced: false,
            top_field_first: true,
            pix_fmt: "yuv420p".into(),
            high_bit_depth: false,
            matrix: String::new(),
            transfer: String::new(),
            primaries: String::new(),
            range: String::new(),
        }
    }

    #[test]
    fn size_with_aspect_ratio() {
        let mut i = info();
        assert_eq!(out_size(&i, OUT_LINES), (1280, 720));
        i.width = 720;
        i.height = 576;
        i.sar = (16, 11);
        assert_eq!(out_size(&i, 480), (872, 480));
        i.width = 320;
        i.height = 240;
        i.sar = (1, 1);
        assert_eq!(out_size(&i, 720), (320, 240));
    }

    #[test]
    fn filter_chain_order() {
        let mut i = info();
        i.interlaced = true;
        let c = &candidates(Platform::Linux, &i, (1280, 720), VideoDecoding::Gpu)[0];
        let vf = filters(&i, c, &select_filter(10.0, 0.02, None), false);
        let at = |s: &str| vf.find(s).unwrap_or_else(|| panic!("{s} not in {vf}"));
        assert!(at("hwdownload") < at("bwdif") && at("bwdif") < at("select=") && at("select=") < at("scale=1280"));
        assert!(at("scale=1280") < at("showinfo") && at("showinfo") < at("rgb24"));
        assert!(!vf.contains("scale_vaapi"));
        assert!(select_filter(1.0, 0.02, Some(95443.0)).contains("mod(t-(0.980000),95443.000000)"));
    }

    #[test]
    fn reads_showinfo() {
        let config = "[Parsed_showinfo_2 @ 0x1] [info] config in time_base: 1/180000, frame_rate: 25/1";
        assert_eq!(parse_time_base(config), Some((1, 180000)));
        let line = "[Parsed_showinfo_2 @ 0x1] [info] n:   3 pts: -7200 pts_time:-0.04 duration: 3600";
        assert_eq!(parse_pts(line), Some(-7200));
        assert_eq!(parse_pts(config), None);
        assert_eq!(to_index_ticks(7200, (1, 180000), (1, 90000)), 3600);
        assert_eq!(to_index_ticks(-7200, (1, 180000), (1, 90000)), -3600);
        assert_eq!(to_index_ticks(1001, (1, 24000), (1, 1000)), 42);
    }

    fn picture(frame: u32) -> Arc<Picture> {
        Arc::new(Picture { frame, width: 1, height: 1, rgb: vec![0; 100] })
    }

    #[test]
    fn cache_throws_out_the_least_recently_used() {
        let mut c = FrameCache::new(300);
        for n in 0..3 {
            c.insert(n, picture(n));
        }
        assert!(c.get(0).is_some());
        c.insert(3, picture(3));
        assert!(c.contains(0) && !c.contains(1) && c.contains(2) && c.contains(3));
        c.insert(3, picture(2));
        assert_eq!(c.get(3).unwrap().frame, 2);
        assert_eq!(c.len(), 3);
        // A picture larger than the limit is still kept.
        let mut c = FrameCache::new(10);
        c.insert(1, picture(1));
        assert!(c.contains(1));
    }

    /// An ffmpeg that fails after five pictures, the first `deaths` times it is run.
    #[cfg(unix)]
    fn dying_ffmpeg(dir: &Path, bytes: usize, deaths: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join(format!("dying{deaths}.sh"));
        let count = dir.join(format!("dying{deaths}.count"));
        let _ = std::fs::remove_file(&count);
        let ffmpeg = tools().ffmpeg;
        let text = format!(
            "#!/bin/sh\ncase \"$*\" in *rawvideo*) ;; *) exec {ffmpeg} \"$@\" ;; esac\n\
             echo . >> {count}\nif [ $(wc -l < {count}) -le {deaths} ]; then {ffmpeg} \"$@\" | head -c {bytes}; exit 1; fi\nexec {ffmpeg} \"$@\"\n",
            ffmpeg = ffmpeg.display(),
            count = count.display(),
            bytes = bytes * 5,
        );
        std::fs::write(&script, text).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "needs ffmpeg"]
    fn a_decoder_that_dies_on_the_way_is_followed() {
        let dir = std::env::temp_dir().join(format!("hdcut-dying-decoder-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("v.mkv");
        let tools = tools();
        let made = crate::ffmpeg::command(&tools.ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x240:r=25:d=2", "-c:v", "mpeg2video", "-g", "10"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(made.success());
        let media = Arc::new(crate::media::probe(&tools, &path).unwrap());
        let index = Arc::new(crate::index::build(&tools, &media, &std::sync::atomic::AtomicU32::new(0), &AtomicBool::new(false)).unwrap());
        let len = index.len();
        let spec = Spec::new(tools.ffmpeg.clone(), media, index, VideoDecoding::Cpu, 240);
        let size = spec.out.0 as usize * spec.out.1 as usize * 3;
        for (deaths, whole) in [(1, true), (2, false)] {
            let spec = Spec { ffmpeg: dying_ffmpeg(&dir, size, deaths), ..spec.clone() };
            let mut got = Vec::new();
            let result = run(&spec, 0, None, &Arc::new(Killer::new()), &mut |p| {
                got.push(p.frame);
                true
            });
            let want: Vec<u32> = (0..if whole { len } else { 10 }).collect();
            assert_eq!(got, want, "{deaths}");
            assert_eq!(matches!(result, RunResult::Failed(_)), !whole, "{deaths}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn restarts() {
        // A stream put ahead is not thrown away for being ahead by that much.
        assert!(stream_needs_restart(130, None, Some(130), false, 100, 25.0));
        assert!(!stream_needs_restart(130 - 30, None, Some(130), false, 100, 25.0));
        assert!(!stream_needs_restart(100, Some(100), Some(110), false, 101, 25.0));
        assert!(stream_needs_restart(100, Some(100), Some(110), false, 90, 25.0));
        assert!(stream_needs_restart(100, Some(100), Some(110), false, 200, 25.0));
        assert!(!stream_needs_restart(100, Some(100), Some(110), true, 200, 25.0));
    }

    // -------------------------------------------------------------------------------------------- real files

    fn tools() -> Tools {
        let dir = std::env::var_os("HDCUT_TEST_FFMPEG").map(PathBuf::from).unwrap_or_default();
        Tools { ffmpeg: dir.join("ffmpeg"), ffprobe: dir.join("ffprobe") }
    }

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hdcut-video-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Makes a 640x360 file whose pictures carry their number as 16 black or white bars.
    fn make(name: &str, rate: &str, frames: u32, filter_after: &str, output: &[&str]) -> PathBuf {
        let path = scratch().join(name);
        let source = format!(
            "color=c=black:s=640x360:r={rate},format=yuv420p,\
             geq=lum='if(gt(mod(floor(N/pow(2,floor(X/40))),2),0.5),235,16)':cb=128:cr=128{filter_after}"
        );
        let status = ffmpeg::command(&tools().ffmpeg)
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", &source, "-f", "lavfi", "-i", "sine=r=48000", "-map", "0:v", "-map", "1:a"])
            .args(["-frames:v", &frames.to_string(), "-shortest", "-c:a", "aac"])
            .args(output)
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "cannot make {name}");
        path
    }

    fn code(p: &Picture) -> u32 {
        (0..16).map(|b| u32::from(p.rgb[(180 * p.width as usize + b * 40 + 20) * 3] > 128) << b).sum()
    }

    fn open(path: &Path, decoding: VideoDecoding) -> Spec {
        let tools = tools();
        let media = Arc::new(media::probe(&tools, path).unwrap());
        let index = index::build(&tools, &media, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap();
        Spec::new(tools.ffmpeg, media, Arc::new(index), decoding, OUT_LINES)
    }

    /// About 20 random frames, the ends and the frames around key frames.
    fn samples(index: &Index) -> Vec<u32> {
        let len = index.len();
        let mut seed = 12345u64;
        let mut list = vec![0, 1, len - 1, len - 2];
        for _ in 0..20 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            list.push((seed >> 33) as u32 % len);
        }
        for key in (0..len).filter(|&n| index.is_key(n)).skip(1).step_by(2).take(3) {
            list.extend([key - 1, key, key + 1, key.saturating_sub(3)]);
        }
        list
    }

    /// Frame n must show `step * n + offset`.
    fn check(spec: &Spec, step: u32, offset: u32) {
        let started = Instant::now();
        let killer = Arc::new(Killer::new());
        let keys = (0..spec.index.len()).filter(|&n| spec.index.is_key(n)).count();
        for n in samples(&spec.index) {
            let p = still(spec, n, &killer).unwrap_or_else(|e| panic!("frame {n}: {e}"));
            assert_eq!((p.frame, code(&p)), (n, step * n + offset), "frame {n}");
        }
        // A run of frames, across a key frame.
        let first = spec.index.len() / 3;
        let mut got = Vec::new();
        let result = run(spec, first, Some(60), &killer, &mut |p| {
            got.push((p.frame, code(&p)));
            true
        });
        assert_eq!(result, RunResult::Done(60));
        assert_eq!(got, (first..first + 60).map(|n| (n, step * n + offset)).collect::<Vec<_>>());
        println!("{} frames, {keys} keys, decoder {:?}, checked in {:?}", spec.index.len(), decoder_in_use(), started.elapsed());
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn exact_h264_mp4() {
        let p = make("a.mp4", "25", 300, "", &["-c:v", "libx264", "-g", "25", "-bf", "3"]);
        let spec = open(&p, VideoDecoding::Cpu);
        assert_eq!(spec.index.len(), 300);
        check(&spec, 1, 0);
        // Stepping back and forth through the cache.
        let mut stills = Stills::new(spec, Arc::new(|| {}));
        for n in (150..=200).rev().chain(150..210).chain([5, 4, 3, 299, 298]) {
            let started = Instant::now();
            let p = loop {
                if let Some(p) = stills.get(n) {
                    break p;
                }
                assert!(started.elapsed() < Duration::from_secs(20), "frame {n}: {:?}", stills.error());
                std::thread::sleep(Duration::from_millis(2));
            };
            assert_eq!((p.frame, code(&p)), (n, n));
        }
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn exact_h264_open_gop_mkv() {
        let p = make("b.mkv", "24000/1001", 300, "", &[
            "-c:v", "libx264", "-bf", "3", "-x264-params", "open-gop=1:keyint=24:scenecut=0",
        ]);
        let spec = open(&p, VideoDecoding::Cpu);
        assert_eq!(spec.index.len(), 300);
        check(&spec, 1, 0);
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn exact_hevc_ts() {
        let p = make("c.ts", "25", 250, "", &["-c:v", "libx265", "-x265-params", "keyint=25:scenecut=0:log-level=error"]);
        let spec = open(&p, VideoDecoding::Cpu);
        assert_eq!(spec.index.len(), 250);
        check(&spec, 1, 0);
        // The same as m2ts (192 byte packets).
        let p = make("c.m2ts", "25", 250, "", &[
            "-c:v", "libx265", "-x265-params", "keyint=25:scenecut=0:log-level=error", "-mpegts_m2ts_mode", "1",
        ]);
        check(&open(&p, VideoDecoding::Cpu), 1, 0);
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn exact_interlaced_h264_ts() {
        // 50 pictures a second woven into 25 frames: frame n holds pictures 2n (top) and 2n+1.
        let p = make("d.ts", "50", 250, ",tinterlace=interleave_top,fieldorder=tff", &[
            "-c:v", "libx264", "-g", "25", "-bf", "2", "-flags", "+ildct+ilme", "-x264opts", "tff=1",
        ]);
        let spec = open(&p, VideoDecoding::Cpu);
        assert!(spec.media.video.interlaced && spec.media.video.top_field_first);
        assert_eq!(spec.media.video.fps, (25, 1));
        check(&spec, 2, 0);
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn exact_mpeg2_ts_and_a_recording_that_starts_inside_a_gop() {
        let p = make("e.ts", "25", 300, "", &["-c:v", "mpeg2video", "-g", "15", "-bf", "2", "-q:v", "3"]);
        let spec = open(&p, VideoDecoding::Cpu);
        assert_eq!(spec.index.len(), 300);
        check(&spec, 1, 0);
        // Cut off the first third, as a recording that starts anywhere.
        let bytes = std::fs::read(&p).unwrap();
        let cut = bytes.len() / 3 / 188 * 188;
        let q = scratch().join("e-cut.ts");
        std::fs::write(&q, &bytes[cut..]).unwrap();
        let spec = open(&q, VideoDecoding::Cpu);
        let offset = code(&still(&spec, 0, &Arc::new(Killer::new())).unwrap());
        assert!(offset > 50 && offset < 150, "{offset}");
        check(&spec, 1, offset);
    }

    /// An mp4 trimmed without encoding, a long picture, and a variable rate without B pictures.
    #[test]
    #[ignore = "needs ffmpeg"]
    fn exact_trimmed_gap_and_variable_rate() {
        let full = make("t.mp4", "25", 250, "", &["-c:v", "libx264", "-g", "50", "-bf", "2"]);
        let trimmed = scratch().join("t-cut.mp4");
        let status = ffmpeg::command(&tools().ffmpeg)
            .args(["-v", "error", "-y", "-ss", "3", "-i"])
            .arg(&full)
            .args(["-c", "copy"])
            .arg(&trimmed)
            .status()
            .unwrap();
        assert!(status.success());
        let spec = open(&trimmed, VideoDecoding::Cpu);
        assert!(!spec.index.is_key(0), "the trim kept no unshown key frame");
        assert_eq!(spec.index.len(), 175);
        check(&spec, 1, 75);

        let gap = make("gap.mkv", "25", 100, ",setpts='(N*0.04+gte(N,50)*12)/TB'", &[
            "-c:v", "libx264", "-g", "25", "-fps_mode", "vfr",
        ]);
        let spec = open(&gap, VideoDecoding::Cpu);
        assert!((spec.index.time(50) - spec.index.time(49) - 12.04).abs() < 0.002);
        check(&spec, 1, 0);

        let vfr = make("vfr.mp4", "60", 120, ",setpts='(floor(N/4)*8/60+if(lt(mod(N,4),3),mod(N,4),7)/60)/TB'", &[
            "-c:v", "libx264", "-g", "30", "-bf", "0", "-fps_mode", "vfr", "-enc_time_base", "1/60000",
        ]);
        let spec = open(&vfr, VideoDecoding::Cpu);
        assert_eq!(spec.index.len(), 120);
        check(&spec, 1, 0);
    }

    #[test]
    #[ignore = "needs ffmpeg"]
    fn exact_with_the_graphics_card() {
        let p = make("g.mp4", "25", 200, "", &["-c:v", "libx264", "-g", "25", "-bf", "3"]);
        check(&open(&p, VideoDecoding::Gpu), 1, 0);
    }

    /// The mean absolute difference of two pictures.
    fn differs(a: &Picture, b: &Picture) -> f64 {
        a.rgb.iter().zip(&b.rgb).map(|(&x, &y)| x.abs_diff(y) as u64).sum::<u64>() as f64 / a.rgb.len() as f64
    }

    fn wait(stills: &mut Stills, n: u32) -> (Arc<Picture>, Duration) {
        let started = Instant::now();
        loop {
            if let Some(p) = stills.get(n) {
                return (p, started.elapsed());
            }
            assert!(started.elapsed() < Duration::from_secs(60), "frame {n}: {:?}", stills.error());
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    #[ignore = "needs ffmpeg and the e1 recording"]
    fn recording_scene_cuts_and_timing() {
        let path = std::env::var("HDCUT_TEST_E1")
            .unwrap_or_else(|_| "/tmp/claude-1000/s/044856403111/scratchpad/an/e1.ts".into());
        let tools = tools();
        let started = Instant::now();
        let media = Arc::new(media::probe(&tools, Path::new(&path)).unwrap());
        println!("probe {:?}: {:?}", started.elapsed(), media.video);
        let progress = AtomicU32::new(0);
        let started = Instant::now();
        let index = index::load_or_build(&tools, &media, &progress, &AtomicBool::new(false)).unwrap();
        println!("index (built or cached) {:?}: {} packets, {} frames", started.elapsed(), index.packets.len(), index.len());
        let pairs = index.frames.iter().filter(|f| f.packets == 2).count();
        let keys = (0..index.len()).filter(|&n| index.is_key(n)).count();
        println!("{pairs} field pairs, {keys} keys, first {:.4} s, end {:.3} s", index.time(0), index.end_time());
        let started = Instant::now();
        let again = index::load_or_build(&tools, &media, &progress, &AtomicBool::new(false)).unwrap();
        println!("from the cache {:?}", started.elapsed());
        assert!(again == index);
        for decoding in [VideoDecoding::Cpu] {
            forget_decoders();
            let spec = Spec::new(tools.ffmpeg.clone(), media.clone(), Arc::new(index.clone()), decoding, OUT_LINES);
            let killer = Arc::new(Killer::new());
            for t in [315.20, 1496.12, 2097.12, 3287.16, 3917.16] {
                let n = spec.index.frame_at(t);
                let mut got = Vec::new();
                let started = Instant::now();
                let result = run(&spec, n - 2, Some(4), &killer, &mut |p| {
                    got.push(p);
                    true
                });
                assert_eq!(result, RunResult::Done(4), "at {t}");
                assert_eq!(got.iter().map(|p| p.frame).collect::<Vec<_>>(), [n - 2, n - 1, n, n + 1]);
                let d: Vec<f64> = got.windows(2).map(|w| differs(&w[0], &w[1])).collect();
                println!("{t}: frame {n} at {:.4}, differences {d:.1?}, {:?}", spec.index.time(n), started.elapsed());
                assert!(d[1] > 15.0 && d[1] > 3.0 * d[0].max(d[2]), "no cut at {t}: {d:?}");
                // A still made alone is the same picture.
                let p = still(&spec, n, &killer).unwrap();
                assert!(differs(&p, &got[2]) < 1.0, "still differs: {}", differs(&p, &got[2]));
            }
            let mut stills = Stills::new(spec.clone(), Arc::new(|| {}));
            let (mut random, mut back, mut forward) = (Vec::new(), Vec::new(), Vec::new());
            for k in 0..6u32 {
                let n = (k * 17_389 + 4_001) % spec.index.len();
                random.push(wait(&mut stills, n).1);
                for i in 1..=20 {
                    let (p, d) = wait(&mut stills, n - i);
                    assert_eq!(p.frame, n - i);
                    back.push(d);
                }
                for i in 0..20 {
                    let (p, d) = wait(&mut stills, n + 1 + i);
                    assert_eq!(p.frame, n + 1 + i);
                    forward.push(d);
                }
            }
            for (name, mut v) in [("random", random), ("step back", back), ("step forward", forward)] {
                v.sort();
                let mean = v.iter().sum::<Duration>() / v.len() as u32;
                println!("{:?} {name}: median {:?}, mean {mean:?}, max {:?}", decoder_in_use(), v[v.len() / 2], v[v.len() - 1]);
            }
        }
    }
}
