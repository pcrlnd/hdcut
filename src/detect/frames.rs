//! Measuring pictures: ffmpeg decodes, and every picture arrives with its exact frame number, a
//! small gray copy and gray crops of chosen regions.

#![allow(dead_code)]

use crate::detect::{CANCELLED, Context};
use crate::feed::FeedSpec;
use crate::ffmpeg;
use crate::i18n::trf;
use crate::index::WRAP;
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::ops::Range;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::time::Duration;

/// Key frames decoded by one ffmpeg process.
const CHUNK_KEYS: usize = 64;
/// Parallel processes for the key frames.
const MAX_WORKERS: usize = 6;

/// The size of `Picture::small`.
pub const SMALL_WIDTH: usize = 240;
pub const SMALL_HEIGHT: usize = 135;

/// A region of a picture, in the pixels of a 1920x1080 frame whatever the size of the file is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// An 8 bit gray picture, rows without padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gray {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

impl Gray {
    pub fn mean(&self) -> f32 {
        self.data.iter().map(|&v| v as u64).sum::<u64>() as f32 / self.data.len().max(1) as f32
    }

    /// Mean absolute difference of two pictures of the same size.
    pub fn difference(&self, other: &Gray) -> f32 {
        let sum: u64 = self.data.iter().zip(&other.data).map(|(&a, &b)| a.abs_diff(b) as u64).sum();
        sum as f32 / self.data.len().max(1) as f32
    }
}

/// One decoded picture.
#[derive(Clone, Debug)]
pub struct Picture {
    pub frame: u32,
    /// The whole picture at `SMALL_WIDTH` x `SMALL_HEIGHT`.
    pub small: Gray,
    /// The regions asked for, in that order, each at the size of its `Rect`.
    pub crops: Vec<Gray>,
}

/// Which frames to measure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    /// The key (I) frames of the whole file; several ffmpeg processes in parallel.
    KeyFrames,
    /// Every frame of a range.
    Range(Range<u32>),
    /// Every frame of the file.
    All,
}

/// Hands every picture of `what` to `sink`, in ascending frame order, on the calling thread.
/// Frames the decoder does not deliver are missing. Stops with `Err` when the user cancels.
/// Progress is the caller's to report (from `Picture::frame`).
///
/// The pictures are decoded on the processor, as they are stored (interlaced frames stay woven).
pub fn scan(cx: &Context, what: What, regions: &[Rect], sink: &mut dyn FnMut(Picture)) -> Result<(), String> {
    scan_with(cx, what, regions, Decode::default(), sink)
}

/// How the frames of a range are decoded (the key frames are always decoded exactly).
#[derive(Clone, Copy, Debug, Default)]
pub struct Decode {
    /// Without the loop filter: faster, and the pictures differ a little.
    pub rough: bool,
    /// Decoder threads, 0 for ffmpeg's choice.
    pub threads: u32,
}

/// `scan` with a choice of how ranges are decoded.
pub fn scan_with(cx: &Context, what: What, regions: &[Rect], decode: Decode, sink: &mut dyn FnMut(Picture)) -> Result<(), String> {
    cx.check_cancel()?;
    let len = cx.index.len();
    let layout = Layout::new(cx, regions);
    match what {
        What::KeyFrames => keys(cx, &layout, sink),
        What::Range(r) => {
            let run = Run { first: r.start, end: r.end.min(len), keys_only: false, threads: decode.threads, rough: decode.rough };
            range(cx, &layout, run, sink)
        }
        What::All => {
            let run = Run { first: 0, end: len, keys_only: false, threads: decode.threads, rough: decode.rough };
            range(cx, &layout, run, sink)
        }
    }
}

/// Where everything is in the one stacked picture ffmpeg writes.
struct Layout {
    /// (width, height) of the regions as asked for.
    sizes: Vec<(usize, usize)>,
    /// The filters after `showinfo`.
    filters: String,
    width: usize,
    height: usize,
    /// The luma comes in limited range and is expanded to full range here.
    expand: Option<[u8; 256]>,
}

/// Limited range luma (16..235) as full range.
fn expansion() -> [u8; 256] {
    std::array::from_fn(|v| (((v as i32 - 16) * 255 + 109).div_euclid(219)).clamp(0, 255) as u8)
}

impl Layout {
    fn new(cx: &Context, regions: &[Rect]) -> Layout {
        let video = &cx.media.video;
        stacked((video.width, video.height), &video.pix_fmt, &video.range, regions)
    }

    fn picture(&self, frame: u32, raw: &[u8]) -> Picture {
        let cut = |top: usize, width: usize, height: usize| {
            let mut data = Vec::with_capacity(width * height);
            for y in top..top + height {
                data.extend_from_slice(&raw[y * self.width..y * self.width + width]);
            }
            if let Some(table) = &self.expand {
                data.iter_mut().for_each(|v| *v = table[*v as usize]);
            }
            Gray { width, height, data }
        };
        let small = cut(0, SMALL_WIDTH, SMALL_HEIGHT);
        let mut top = SMALL_HEIGHT;
        let crops = self
            .sizes
            .iter()
            .map(|&(w, h)| {
                let g = cut(top, w, h);
                top += h;
                g
            })
            .collect();
        Picture { frame, small, crops }
    }
}

/// The filters and the sizes for a video of `size`.
fn stacked(size: (u32, u32), pix_fmt: &str, range: &str, regions: &[Rect]) -> Layout {
    let width = regions.iter().map(|r| r.width as usize).chain([SMALL_WIDTH]).max().unwrap_or(SMALL_WIDTH);
    let height = SMALL_HEIGHT + regions.iter().map(|r| r.height as usize).sum::<usize>();
    let sizes = regions.iter().map(|r| (r.width as usize, r.height as usize)).collect();
    let small = format!("scale={SMALL_WIDTH}:{SMALL_HEIGHT}:flags=area,format=gray,pad={width}:{SMALL_HEIGHT}:0:0");
    // Taking the luma plane as it is costs far less than converting the whole picture. The
    // conversion to full range that `format=gray` would do happens on the small pictures.
    let luma = pix_fmt.starts_with("yuv");
    let expand = (luma && !pix_fmt.starts_with("yuvj") && range != "pc").then(expansion);
    let mut filters = String::from(if luma { "extractplanes=y" } else { "format=gray" });
    if regions.is_empty() {
        filters = format!("{filters},{small}");
    } else {
        let n = regions.len() + 1;
        let inputs: String = (0..n).map(|i| format!("[i{i}]")).collect();
        let outputs: String = (0..n).map(|i| format!("[o{i}]")).collect();
        filters = format!("{filters},split={n}{inputs};[i0]{small}[o0]");
        for (i, r) in regions.iter().enumerate() {
            let w = scaled(r.width, size.0, 1920).max(2).min(size.0);
            let h = scaled(r.height, size.1, 1080).max(2).min(size.1);
            let x = scaled(r.x, size.0, 1920).min(size.0 - w);
            let y = scaled(r.y, size.1, 1080).min(size.1 - h);
            let scale = if (w, h) == (r.width, r.height) { String::new() } else { format!(",scale={}:{}:flags=bicubic", r.width, r.height) };
            filters += &format!(";[i{}]crop={w}:{h}:{x}:{y}{scale},format=gray,pad={width}:{}:0:0[o{}]", i + 1, r.height, i + 1);
        }
        filters += &format!(";{outputs}vstack=inputs={n}");
    }
    Layout { sizes, filters, width, height, expand }
}

fn scaled(v: u32, real: u32, nominal: u32) -> u32 {
    (v as u64 * real as u64 + nominal as u64 / 2) as u32 / nominal
}

/// One ffmpeg process: the frames `first..end`.
#[derive(Clone, Copy)]
struct Run {
    first: u32,
    end: u32,
    keys_only: bool,
    /// Decoder threads, 0 for ffmpeg's choice.
    threads: u32,
    /// Skip the loop filter.
    rough: bool,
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

/// Sends the pts (in the index's time base) of every picture; returns the last error.
fn read_log(err: impl Read, time_base: (u32, u32), pts: Sender<i64>) -> String {
    let mut filter: Option<(i64, i64)> = None;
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
            } else if let (Some(v), Some(f)) = (parse_pts(&text), filter) {
                let num = v as i128 * f.0 as i128 * time_base.1 as i128;
                let den = (f.1 as i128 * time_base.0 as i128).max(1);
                let _ = pts.send((num * 2 + den).div_euclid(den * 2) as i64);
            }
        } else if text.contains("[error]") || text.contains("[fatal]") || text.contains("[panic]") {
            error = text.trim().chars().take(160).collect();
        }
    }
}

/// Runs one ffmpeg from key frame `from`. `sink` returns false to stop. With `early`, gives up
/// and returns false when the first picture is later than `run.first`.
fn attempt(cx: &Context, layout: &Layout, run: Run, from: u32, early: bool, sink: &mut dyn FnMut(Picture) -> bool) -> Result<bool, String> {
    let index = cx.index;
    let info = &cx.media.video;
    let failed = |e: String| trf!("Could not run ffmpeg: {error}", error = e);
    let feed = FeedSpec::new(cx.media, index, from, (run.end < index.len()).then_some(run.end));
    let tick = index.time_base.0 as f64 / index.time_base.1 as f64;
    let start = index.raw_pts(run.first) as f64 * tick - index.frame_duration() / 2.0;
    let test = if index.wraps() {
        let period = WRAP as f64 * tick;
        format!("lt(mod(t-({start:.6}),{period:.6}),{:.6})", period / 2.0)
    } else {
        format!("gte(t,{start:.6})")
    };
    let mut args: Vec<OsString> = ["-hide_banner", "-nostdin", "-nostats", "-loglevel", "level+info"].map(OsString::from).to_vec();
    if run.threads > 0 {
        args.extend(["-threads".into(), run.threads.to_string().into()]);
    }
    if run.rough {
        args.extend(["-skip_loop_filter", "all"].map(OsString::from));
    }
    if run.keys_only {
        args.extend(["-skip_frame", "nokey"].map(OsString::from));
    }
    args.extend(feed.input_args());
    args.extend(["-map".into(), feed.map(info.stream_index, info.stream_id).into()]);
    args.extend(["-an", "-sn", "-dn", "-vf"].map(OsString::from));
    args.push(format!("select='if(isnan(prev_selected_n),{test},1)',showinfo=checksum=0,{}", layout.filters).into());
    args.extend(["-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "gray", "pipe:1"].map(OsString::from));
    let mut command = ffmpeg::command(&cx.tools.ffmpeg);
    command.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut running = feed.spawn(command, info.stream_id).map_err(|e| failed(e.to_string()))?;
    let (Some(mut stdout), Some(stderr)) = (running.child.stdout.take(), running.child.stderr.take()) else {
        return Err(failed("no pipe".to_owned()));
    };
    let (tx, rx) = channel();
    let time_base = index.time_base;
    let log = std::thread::spawn(move || read_log(stderr, time_base, tx));
    let mut raw = vec![0u8; layout.width * layout.height];
    let mut next = run.first;
    let mut seen = false;
    loop {
        if cx.cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.to_owned());
        }
        if stdout.read_exact(&mut raw).is_err() {
            break;
        }
        // showinfo has logged the picture before it was written.
        let Ok(pts) = rx.recv_timeout(Duration::from_secs(10)) else { break };
        let Some(frame) = index.frame_of_pts_near(pts, next) else { continue };
        if frame < next {
            continue;
        }
        if !seen && early && frame > run.first {
            return Ok(false);
        }
        seen = true;
        if frame >= run.end {
            return Ok(true);
        }
        next = frame + 1;
        if !sink(layout.picture(frame, &raw)) || next >= run.end {
            return Ok(true);
        }
    }
    drop(stdout);
    let status = running.child.wait();
    drop(running);
    let error = log.join().unwrap_or_default();
    if !seen && !status.is_ok_and(|s| s.success()) {
        return Err(failed(error));
    }
    Ok(true)
}

fn range(cx: &Context, layout: &Layout, run: Run, sink: &mut dyn FnMut(Picture)) -> Result<(), String> {
    if run.first >= run.end {
        return Ok(());
    }
    let mut take = |p| {
        sink(p);
        true
    };
    let from = cx.index.decode_start(run.first);
    // A decoder may need one key frame more than the index says.
    if !attempt(cx, layout, run, from, from > 0, &mut take)? {
        attempt(cx, layout, run, cx.index.prev_key(from).unwrap_or(0), false, &mut take)?;
    }
    Ok(())
}

fn keys(cx: &Context, layout: &Layout, sink: &mut dyn FnMut(Picture)) -> Result<(), String> {
    let index = cx.index;
    let keys: Vec<u32> = (0..index.len()).filter(|&n| index.is_key(n)).collect();
    let chunks: Vec<Run> = keys
        .chunks(CHUNK_KEYS)
        .enumerate()
        .map(|(i, c)| Run { first: c[0], end: keys.get((i + 1) * CHUNK_KEYS).copied().unwrap_or(index.len()), keys_only: true, threads: 1, rough: false })
        .collect();
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    let workers = cores.saturating_sub(1).clamp(1, MAX_WORKERS).min(chunks.len().max(1));
    type Message = Result<Picture, String>;
    // One queue per chunk, long enough that a worker never waits.
    let (senders, receivers): (Vec<SyncSender<Message>>, Vec<Receiver<Message>>) = chunks.iter().map(|_| sync_channel(CHUNK_KEYS * 2)).unzip();
    let senders: Vec<std::sync::Mutex<Option<SyncSender<Message>>>> = senders.into_iter().map(|s| std::sync::Mutex::new(Some(s))).collect();
    let next = AtomicUsize::new(0);
    let consumed = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&run) = chunks.get(i) else { break };
                    // Not too far ahead of the consumer, so the queues stay small.
                    while i > consumed.load(Ordering::Relaxed) + 2 * workers && !stop.load(Ordering::Relaxed) && cx.check_cancel().is_ok() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let Some(tx) = senders[i].lock().ok().and_then(|mut s| s.take()) else { break };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let result = attempt(cx, layout, run, run.first, false, &mut |p| tx.try_send(Ok(p)).is_ok());
                    if let Err(e) = result {
                        let _ = tx.try_send(Err(e));
                    }
                }
            });
        }
        let result = (|| {
            for (i, rx) in receivers.iter().enumerate() {
                for message in rx.iter() {
                    cx.check_cancel()?;
                    sink(message?);
                }
                consumed.store(i + 1, Ordering::Relaxed);
            }
            cx.check_cancel()
        })();
        stop.store(true, Ordering::Relaxed);
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_scale_with_the_video() {
        let r = [Rect { x: 1540, y: 80, width: 240, height: 80 }, Rect { x: 1637, y: 917, width: 96, height: 96 }];
        let full = stacked((1920, 1080), "yuv420p", "tv", &r);
        assert_eq!((full.width, full.height), (240, 135 + 80 + 96));
        assert!(full.filters.contains("crop=240:80:1540:80,format=gray,pad=240:80:0:0"), "{}", full.filters);
        let sd = stacked((720, 576), "yuv420p", "tv", &r);
        assert!(sd.filters.contains("crop=90:43:578:43,scale=240:80:flags=bicubic,format=gray"), "{}", sd.filters);
        assert!(stacked((1920, 1080), "yuv420p", "tv", &[]).filters.starts_with("extractplanes=y,scale=240:135"));
        assert!(stacked((1920, 1080), "gray", "pc", &[]).filters.starts_with("format=gray,scale=240:135"));
        assert!(stacked((1920, 1080), "yuvj420p", "", &[]).expand.is_none());
        let t = expansion();
        assert_eq!((t[0], t[16], t[126], t[235], t[255]), (0, 0, 128, 255, 255));
    }
}
