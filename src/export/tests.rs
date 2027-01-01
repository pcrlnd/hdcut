//! The export against what a decoder makes of it. These tests need ffmpeg and are ignored:
//! `cargo test -- --ignored export::tests`.

use super::*;
use crate::config::ToolsMode;
use crate::edit::{CutList, Origin};
use crate::index::FrameKind;
use crate::plan::{self, FrameFate};
use std::ffi::OsString;
use std::io::Read;
use std::process::{Child, Command};

fn scratch() -> PathBuf {
    let dir = std::env::var_os("HDCUT_TEST_DIR").map_or_else(std::env::temp_dir, PathBuf::from).join("hdcut-export");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn tools() -> Tools {
    ffmpeg::locate(ToolsMode::Auto, "").expect("ffmpeg")
}

fn run(tools: &Tools, args: &str) {
    let ok = Command::new(&tools.ffmpeg)
        .args(["-hide_banner", "-v", "error", "-y"])
        .args(args.split_whitespace())
        .current_dir(scratch())
        .status()
        .unwrap()
        .success();
    assert!(ok, "{args}");
}

/// Raw output of an ffmpeg run.
struct Raw {
    child: Child,
    out: std::process::ChildStdout,
}

impl Raw {
    fn video(tools: &Tools, path: &Path, log: &Path) -> Raw {
        let log = std::fs::File::create(log).unwrap();
        let mut child = Command::new(&tools.ffmpeg)
            // As hdcut's own decoding: without -strict 1 the H.264 decoder drops pictures.
            .args(["-hide_banner", "-nostdin", "-v", "warning", "-strict", "1", "-i"])
            .arg(path)
            .args(["-map", "0:V:0", "-fps_mode", "passthrough", "-f", "rawvideo", "-pix_fmt", "yuv420p", "pipe:1"])
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        Raw { child, out }
    }

    fn frame(&mut self, buf: &mut [u8]) -> bool {
        self.out.read_exact(buf).is_ok()
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let sum: u64 = a.iter().zip(b).map(|(&x, &y)| (x.abs_diff(y) as u64).pow(2)).sum();
    if sum == 0 { 99.0 } else { 10.0 * (255.0f64.powi(2) * a.len() as f64 / sum as f64).log10() }
}

fn probe_lines(tools: &Tools, args: &[&str], path: &Path) -> Vec<String> {
    let out = Command::new(&tools.ffprobe).args(["-v", "error"]).args(args).args(["-of", "csv=p=0"]).arg(path).output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim_matches(',').to_owned()).filter(|l| !l.is_empty()).collect()
}

/// Mono samples at 48 kHz; sample 0 is at `from` seconds of the file's clock.
fn audio(tools: &Tools, path: &Path, from: f64) -> Vec<f32> {
    let filter = format!("aresample=48000:async=1:min_hard_comp=0.002:first_pts={}", (from * 48000.0).round() as i64);
    let out = Command::new(&tools.ffmpeg)
        .args(["-v", "error", "-nostdin", "-copyts", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-af", &filter, "-ac", "1", "-f", "f32le", "pipe:1"])
        .output()
        .unwrap();
    out.stdout.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}

/// The lag in samples at which `piece` fits `whole` around `at` best, and the correlation there.
fn lag(piece: &[f32], whole: &[f32], at: i64) -> (i64, f64) {
    let mut best = (0, -2.0);
    for d in -2400i64..=2400 {
        let start = at + d;
        if start < 0 || start as usize + piece.len() > whole.len() {
            continue;
        }
        let other = &whole[start as usize..start as usize + piece.len()];
        let (mut xy, mut xx, mut yy) = (0.0f64, 0.0f64, 0.0f64);
        for (&x, &y) in piece.iter().zip(other) {
            xy += x as f64 * y as f64;
            xx += (x as f64).powi(2);
            yy += (y as f64).powi(2);
        }
        let c = xy / (xx * yy).sqrt().max(1e-12);
        if c > best.1 {
            best = (d, c);
        }
    }
    best
}

/// A hash of every frame the decoder delivers, with ffmpeg's own settings or with `-strict 1`.
fn hashes(tools: &Tools, path: &Path, strict: bool) -> Vec<String> {
    let mut command = Command::new(&tools.ffmpeg);
    command.args(["-v", "error", "-nostdin"]);
    if strict {
        command.args(["-strict", "1"]);
    }
    let out = command
        .arg("-i")
        .arg(path)
        .args(["-map", "0:V:0", "-fps_mode", "passthrough", "-f", "framemd5", "-"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| Some(l.rsplit(',').next()?.trim().to_owned()))
        .collect()
}

/// The kept frames a player's decoding does not show: of the unbroken source and of the export.
fn default_losses(tools: &Tools, case: &Case, plan: &ExportPlan, output: &Path) -> (usize, usize) {
    let lost = |whole: &[String], shown: &[String]| {
        let shown: std::collections::HashSet<&String> = shown.iter().collect();
        whole.iter().filter(|h| !shown.contains(h)).count()
    };
    let source: Vec<String> = hashes(tools, &case.media.path, true)
        .into_iter()
        .enumerate()
        .filter(|(n, _)| plan.fate(*n as u32) != FrameFate::Removed)
        .map(|(_, h)| h)
        .collect();
    let of_source = lost(&source, &hashes(tools, &case.media.path, false));
    let of_export = lost(&hashes(tools, output, true), &hashes(tools, output, false));
    (of_source, of_export)
}

struct Case {
    media: Arc<MediaInfo>,
    index: Arc<Index>,
}

fn open(tools: &Tools, path: &Path) -> Case {
    let media = crate::media::probe(tools, path).unwrap();
    let index = index::build(tools, &media, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap();
    Case { media: Arc::new(media), index: Arc::new(index) }
}

fn export_to(tools: &Tools, case: &Case, cuts: &CutList, container: Container, output: &Path) -> (ExportPlan, Result<Report, String>) {
    let plan = plan::plan(&case.index, cuts);
    let settings = Settings { container, quality: 16.0, output: output.to_owned(), audio: None, subtitles: None };
    let running = start(tools.clone(), case.media.clone(), case.index.clone(), plan.clone(), settings);
    (plan, running.result.recv().unwrap())
}

/// Exports and checks every frame of the result against the source.
fn check(tools: &Tools, case: &Case, cuts: &CutList, container: Container, name: &str) {
    let began = std::time::Instant::now();
    let output = scratch().join(format!("{name}.{}", extension(container)));
    let (plan, report) = export_to(tools, case, cuts, container, &output);
    let report = report.unwrap_or_else(|e| panic!("{name}: {e}"));
    let export_secs = began.elapsed().as_secs_f64();
    let (media, index) = (&case.media, &case.index);
    let (w, h) = (media.video.width as usize, media.video.height as usize);
    let size = w * h * 3 / 2;
    let kept = (0..index.len()).filter(|&n| plan.fate(n) != FrameFate::Removed).count();

    let log = scratch().join(format!("{name}.decode.log"));
    let mut source = Raw::video(tools, &media.path, &scratch().join(format!("{name}.source.log")));
    let mut out = Raw::video(tools, &output, &log);
    let (mut a, mut b) = (vec![0; size], vec![0; size]);
    let (mut copied, mut encoded, mut bad, mut worst) = (0, 0, Vec::new(), 99.0f64);
    let mut missing = 0;
    for n in 0..index.len() {
        assert!(source.frame(&mut a), "{name}: the source ends at frame {n} of {}", index.len());
        match plan.fate(n) {
            FrameFate::Removed => continue,
            fate => {
                if !out.frame(&mut b) {
                    missing += 1;
                    continue;
                }
                if fate == FrameFate::Copied {
                    copied += 1;
                    if a != b {
                        bad.push((n, "copy differs", psnr(&a, &b)));
                    }
                } else {
                    encoded += 1;
                    let p = psnr(&a, &b);
                    worst = worst.min(p);
                    if p < 38.0 {
                        bad.push((n, "low PSNR", p));
                    }
                }
            }
        }
    }
    let mut extra = 0;
    while out.frame(&mut b) {
        extra += 1;
    }
    drop((source, out));
    let messages = std::fs::read_to_string(&log).unwrap_or_default();

    // Evenly spaced time stamps.
    let mut pts: Vec<f64> = probe_lines(tools, &["-select_streams", "v:0", "-show_entries", "packet=pts_time"], &output)
        .iter()
        .filter_map(|l| l.split(',').next()?.parse().ok())
        .collect();
    let dts: Vec<f64> = probe_lines(tools, &["-select_streams", "v:0", "-show_entries", "packet=dts_time"], &output)
        .iter()
        .filter_map(|l| l.split(',').next()?.parse().ok())
        .collect();
    // Matroska stores no decode times; what ffprobe shows for it is a guess.
    let backwards = if container == Container::Mkv { 0 } else { dts.windows(2).filter(|w| w[1] <= w[0]).count() };
    pts.sort_by(f64::total_cmp);
    let frame = index.frame_duration();
    // A second field has its own packet in a TS.
    pts.dedup_by(|b, a| *b - *a < frame * 0.75);
    // The steps of the source's own times, without what is removed.
    let expected: Vec<f64> = {
        let (spans, _, _) = spans(index, &plan, 0);
        plan.kept.iter().zip(&spans).flat_map(|(r, s)| r.clone().map(move |n| index.time(n) - s.shift)).collect()
    };
    let uneven = expected.windows(2).zip(pts.windows(2)).filter(|(e, w)| ((w[1] - w[0]) - (e[1] - e[0])).abs() > 0.0015).count()
        + expected.len().abs_diff(pts.len());

    // The audio at the start of every stretch and a little before its end.
    let mut lags = Vec::new();
    let track = media.audio.first().and_then(|a| index.audio_track(a.stream_index));
    // The usual duration of a packet of the first audio stream.
    let packet = track.map_or(0.0, |t| {
        let mut all: Vec<f64> = (0..t.packets.len()).map(|i| t.duration(i)).collect();
        all.sort_by(f64::total_cmp);
        all[all.len() / 2]
    });
    // Where the file's clock starts again, its audio cannot be addressed by time.
    let jumps = !index.clock_jumps().is_empty();
    if !media.audio.is_empty() && !jumps {
        let start_of = |p: &Path| -> f64 { probe_lines(tools, &["-show_entries", "format=start_time"], p)[0].parse().unwrap() };
        let source = audio(tools, &media.path, media.container_start);
        let out_start = start_of(&output);
        let made = audio(tools, &output, out_start);
        let (spans, _, _) = spans(index, &plan, 0);
        let first = index.time(plan.kept[0].start) - spans[0].shift;
        // What the muxer added to every time stamp.
        let offset = pts.first().copied().unwrap_or(0.0) - first - out_start;
        let chosen: Vec<usize> = if plan.kept.len() > 12 {
            (0..plan.kept.len()).step_by(plan.kept.len() / 12).chain([plan.kept.len() - 1]).collect()
        } else {
            (0..plan.kept.len()).collect()
        };
        for k in chosen {
            let range = &plan.kept[k];
            let (from, to) = (index.time(range.start), index.time(range.end - 1) + frame);
            let width = ((to - from) / 3.0).min(0.4);
            if width < 0.05 {
                continue;
            }
            for at in [from + 0.04, to - width - 0.04] {
                let in_output = ((at - spans[k].shift + offset) * 48000.0).round() as usize;
                let len = (width * 48000.0) as usize;
                let Some(piece) = made.get(in_output..in_output + len) else { continue };
                let (d, c) = lag(piece, &source, (at * 48000.0).round() as i64);
                if c < 0.9 || d.abs() > 200 {
                    println!("  window at {at:.2}s of stretch {k}: lag {d} corr {c:.3}");
                }
                lags.push((d, c));
            }
        }
    }
    // The packets are joined end to end, unless the source's sound itself has holes.
    let off = |a: f64, b: f64| (b - a - packet).abs() > 0.0015;
    if let Some(t) = track
        && !jumps
        && !(1..t.packets.len()).any(|i| off(t.time(i - 1), t.time(i)))
    {
        let times: Vec<f64> = probe_lines(tools, &["-select_streams", "a:0", "-show_entries", "packet=pts_time"], &output)
            .iter()
            .filter_map(|l| l.split(',').next()?.parse().ok())
            .collect();
        let steps: Vec<(f64, f64)> = times.windows(2).filter(|w| off(w[0], w[1])).map(|w| (w[0], w[1] - w[0])).collect();
        assert!(steps.is_empty(), "{name}: audio steps {:?}", &steps[..steps.len().min(8)]);
    }
    let (lost_source, lost_export) = default_losses(tools, case, &plan, &output);
    println!("RESULT {name}: default decoding loses {lost_source} kept frames of the source, {lost_export} of the export");
    let worst_lag = lags.iter().map(|l| l.0.abs()).max().unwrap_or(0);
    let least = lags.iter().map(|l| l.1).fold(1.0, f64::min);
    println!(
        "RESULT {name}: kept {kept} decoded {} (missing {missing}, extra {extra}) copied {copied} encoded {encoded} bad {} \
         worst PSNR {worst:.1} uneven {uneven} dts-backwards {backwards} audio lag {:.1} ms corr {least:.3} pieces {} export {export_secs:.1}s total {:.1}s",
        copied + encoded + extra,
        bad.len(),
        worst_lag as f64 / 48.0,
        plan.pieces.len(),
        began.elapsed().as_secs_f64(),
    );
    for w in &report.warnings {
        println!("  warning: {w}");
    }
    for line in messages.lines().take(8) {
        println!("  decoder: {line}");
    }
    for x in bad.iter().take(8) {
        println!("  frame {}: {} {:.1}", x.0, x.1, x.2);
    }
    assert_eq!((missing, extra, bad.len(), backwards), (0, 0, 0, 0), "{name}");
    assert_eq!(uneven, 0, "{name}: uneven time stamps");
    assert!(lost_export <= lost_source, "{name}: players lose more pictures than in the source");
    let most_lag = (packet * 48000.0 / 2.0) as i64 + 200;
    assert!(worst_lag <= most_lag, "{name}: audio lag {lags:?}");
}

/// Cuts that begin and end on I, P and B frames, inside one GOP, at key frames and at the ends.
fn cuts_for(index: &Index) -> CutList {
    let total = index.len();
    let find = |from: u32, kind: FrameKind| {
        (from..total).find(|&n| index.frames[n as usize].kind == kind).unwrap_or_else(|| {
            (from..total).find(|&n| !index.is_key(n)).unwrap_or(from)
        })
    };
    let mut cuts = CutList::default();
    let t = total / 12;
    cuts.add(0, find(7, FrameKind::B), Origin::Manual);
    cuts.add(find(2 * t, FrameKind::P), find(3 * t, FrameKind::B), Origin::Manual);
    cuts.add(find(4 * t, FrameKind::B), find(5 * t, FrameKind::P), Origin::Manual);
    cuts.add(find(6 * t, FrameKind::I), find(7 * t, FrameKind::I), Origin::Manual);
    let k = find(8 * t, FrameKind::I);
    cuts.add(k + 3, k + 5, Origin::Manual);
    cuts.add(k + 9, k + 10, Origin::Manual);
    cuts.add(find(10 * t, FrameKind::I), find(10 * t, FrameKind::I) + 13, Origin::Manual);
    cuts.add(total - 9, total, Origin::Manual);
    cuts
}

const SOUND: &str = "-f lavfi -i anoisesrc=r=48000:c=pink:a=0.4:seed=7:d=20";

fn synthetic(tools: &Tools, file: &str, video: &str, containers: &[Container]) {
    // The sound is the second input, so it goes in front of the first output option.
    let video = video.replacen(" -c:v ", &format!(" {SOUND} -map 0:v -map 1:a -c:v "), 1).replacen(" -vf ", " ", 1);
    let video = if video.contains("setfield") { video.replace(" setfield=tff ", " ").replace("-c:v ", "-vf setfield=tff -c:v ") } else { video };
    run(tools, &format!("{video} -shortest {file}"));
    let case = open(tools, &scratch().join(file));
    let cuts = cuts_for(&case.index);
    for &c in containers {
        check(tools, &case, &cuts, c, &format!("{}-to-{}", file.replace('.', "-"), extension(c)));
    }
}

const PICTURE: &str = "-f lavfi -i testsrc2=s=480x272:r=25:d=20";

#[test]
#[ignore]
fn h264_closed_gop_mp4() {
    let t = tools();
    let video = format!("{PICTURE} -c:v libx264 -pix_fmt yuv420p -g 50 -bf 3 -c:a aac");
    synthetic(&t, "closed.mp4", &video, &[Container::Mp4, Container::Mkv, Container::Ts]);
}

#[test]
#[ignore]
fn h264_open_gop_mkv() {
    let t = tools();
    let video = "-f lavfi -i testsrc2=s=480x272:r=24000/1001:d=20 -c:v libx264 -pix_fmt yuv420p -c:a ac3 \
                 -x264-params open-gop=1:keyint=48:min-keyint=48:scenecut=0:bframes=3:b-pyramid=normal:ref=4";
    synthetic(&t, "open.mkv", video, &[Container::Mkv, Container::Mp4, Container::Ts]);
}

#[test]
#[ignore]
fn h264_cavlc_ts() {
    let t = tools();
    let video = format!(
        "{PICTURE} -c:v libx264 -pix_fmt yuv420p -c:a mp2 \
         -x264-params cabac=0:open-gop=1:keyint=40:scenecut=0:bframes=2:b-pyramid=strict:weightp=2:ref=4:slices=3"
    );
    synthetic(&t, "cavlc.ts", &video, &[Container::Ts, Container::Mp4]);
}

#[test]
#[ignore]
fn h264_interlaced_ts() {
    let t = tools();
    let video = format!(
        "{PICTURE} -vf setfield=tff -c:v libx264 -pix_fmt yuv420p -flags +ildct+ilme -c:a mp2 \
         -x264-params tff=1:open-gop=1:keyint=30:scenecut=0:bframes=3:ref=4"
    );
    synthetic(&t, "mbaff.ts", &video, &[Container::Ts, Container::Mkv]);
}

#[test]
#[ignore]
fn hevc_open_gop() {
    let t = tools();
    let video = format!(
        "{PICTURE} -c:v libx265 -preset fast -pix_fmt yuv420p -c:a aac \
         -x265-params open-gop=1:keyint=48:min-keyint=48:scenecut=0:bframes=4:log-level=error"
    );
    synthetic(&t, "hevc.mkv", &video, &[Container::Mkv, Container::Mp4, Container::Ts]);
}

#[test]
#[ignore]
fn mpeg2_interlaced_ts() {
    let t = tools();
    let video = format!("{PICTURE} -vf setfield=tff -c:v mpeg2video -q:v 3 -g 12 -bf 2 -flags +ildct+ilme -c:a mp2");
    synthetic(&t, "mpeg2.ts", &video, &[Container::Ts, Container::Mkv]);
}

/// A hundred cuts: the filter expressions must still be accepted, and sound stay in place.
#[test]
#[ignore]
fn many_cuts() {
    let t = tools();
    run(&t, &format!("-f lavfi -i testsrc2=s=320x176:r=25:d=120 -f lavfi -i anoisesrc=r=48000:c=pink:a=0.4:seed=3:d=120 -c:v libx264 -g 25 -pix_fmt yuv420p -c:a mp2 many.ts"));
    let case = open(&t, &scratch().join("many.ts"));
    let mut cuts = CutList::default();
    for k in 0..130 {
        cuts.add(k * 23 + 11, k * 23 + 18, Origin::Manual);
    }
    check(&t, &case, &cuts, Container::Mp4, "many-cuts");
}

/// `HDCUT_SRC` (a file), `HDCUT_CUTS` (`from-to,…` in seconds from the container start,
/// default: cuts spread over the file) and `HDCUT_TO` (mp4, mkv or ts).
#[test]
#[ignore]
fn real_file() {
    let t = tools();
    let path = PathBuf::from(std::env::var("HDCUT_SRC").expect("HDCUT_SRC"));
    let case = open(&t, &path);
    let cuts = match std::env::var("HDCUT_CUTS") {
        Ok(list) => {
            let mut cuts = CutList::default();
            for part in list.split(',') {
                let (a, b) = part.split_once('-').unwrap();
                let at = |s: &str| {
                    let s: f64 = s.parse().unwrap();
                    // The first frame at or after the time.
                    (0..case.index.len()).find(|&n| case.index.time(n) >= s - 0.001).unwrap_or(case.index.len())
                };
                cuts.add(at(a), at(b), Origin::Manual);
            }
            cuts
        }
        Err(_) => cuts_for(&case.index),
    };
    let to = match std::env::var("HDCUT_TO").as_deref() {
        Ok("mp4") => Container::Mp4,
        Ok("mkv") => Container::Mkv,
        _ => Container::Ts,
    };
    let name = format!("real-{}-{}", path.file_stem().unwrap().to_string_lossy(), extension(to));
    let p = plan::plan(&case.index, &cuts);
    println!("plan: {} pieces, copied {} encoded {} removed {}", p.pieces.len(), p.copied, p.reencoded, p.removed);
    check(&t, &case, &cuts, to, &name);
}

/// (pts in seconds, picture) of the frames one decoder run delivers.
fn window(tools: &Tools, input: Vec<OsString>, frames: usize, strict: bool) -> Vec<(f64, Vec<u8>)> {
    let decode = |format: &[&str]| {
        let mut command = Command::new(&tools.ffmpeg);
        command.args(["-v", "quiet", "-nostdin"]);
        if strict && !input.iter().any(|a| a == "-strict") {
            command.args(["-strict", "1"]);
        }
        let mut args = input.clone();
        if !strict && let Some(at) = args.iter().position(|a| a == "-strict") {
            args.drain(at..at + 2);
        }
        command.args(&args).args(["-map", "0:V:0", "-fps_mode", "passthrough", "-frames:v"]).arg(frames.to_string());
        command.args(["-enc_time_base", "demux"]).args(format).arg("pipe:1");
        command
    };
    let run = |mut command: Command, feed: Option<&crate::feed::FeedSpec>, pid: Option<u32>| -> Vec<u8> {
        command.stdout(Stdio::piped()).stderr(Stdio::null());
        match feed {
            Some(spec) => {
                let mut running = spec.spawn(command, pid).unwrap();
                let mut out = Vec::new();
                running.child.stdout.take().unwrap().read_to_end(&mut out).unwrap();
                out
            }
            None => command.output().unwrap().stdout,
        }
    };
    let feed = FEED.with(|f| f.borrow().clone());
    let pid = feed.as_ref().and_then(|f| f.1);
    let spec = feed.as_ref().map(|f| &f.0);
    let list = String::from_utf8(run(decode(&["-f", "framemd5"]), spec, pid)).unwrap();
    let tb: f64 = list
        .lines()
        .find_map(|l| l.strip_prefix("#tb 0: "))
        .and_then(|v| v.split_once('/'))
        .map(|(a, b)| a.parse::<f64>().unwrap() / b.parse::<f64>().unwrap())
        .unwrap();
    let pts: Vec<f64> = list
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split(',').nth(2).unwrap().trim().parse::<f64>().unwrap() * tb)
        .collect();
    let raw = run(decode(&["-f", "rawvideo", "-pix_fmt", "yuv420p"]), spec, pid);
    let size = raw.len() / pts.len().max(1);
    pts.into_iter().zip(raw.chunks(size.max(1)).map(<[u8]>::to_vec)).collect()
}

thread_local! {
    /// The source input of `window`, when it is fed through stdin.
    static FEED: std::cell::RefCell<Option<(crate::feed::FeedSpec, Option<u32>)>> = const { std::cell::RefCell::new(None) };
}

/// A whole big file (`HDCUT_SRC`) with `HDCUT_CUTS` removed, written to `HDCUT_OUT`: the frame
/// count, and the pictures around every join of the output and of every end of a re-encoded run.
#[test]
#[ignore]
fn full_export() {
    let t = tools();
    let path = PathBuf::from(std::env::var("HDCUT_SRC").expect("HDCUT_SRC"));
    let output = PathBuf::from(std::env::var("HDCUT_OUT").expect("HDCUT_OUT"));
    let case = open(&t, &path);
    let (media, index) = (&case.media, &case.index);
    let mut cuts = CutList::default();
    for part in std::env::var("HDCUT_CUTS").expect("HDCUT_CUTS").split(',') {
        let (a, b) = part.split_once('-').unwrap();
        let at = |s: &str| {
            let s: f64 = s.parse().unwrap();
            (0..index.len()).find(|&n| index.time(n) >= s - 0.001).unwrap_or(index.len())
        };
        cuts.add(at(a), at(b), Origin::Manual);
    }
    // Of this process and of the ffmpegs it has waited for, in seconds (Linux ticks of 10 ms).
    let cpu = || {
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let after = stat.rsplit_once(')').map_or("", |s| s.1);
        after.split_whitespace().skip(11).take(4).filter_map(|v| v.parse::<f64>().ok()).sum::<f64>() / 100.0
    };
    let (began, cpu_before) = (std::time::Instant::now(), cpu());
    let container = match output.extension().and_then(|e| e.to_str()) {
        Some("mp4") => Container::Mp4,
        Some("mkv") => Container::Mkv,
        _ => Container::Ts,
    };
    let (plan, report) = export_to(&t, &case, &cuts, container, &output);
    let report = report.unwrap();
    println!("RESULT full: export used {:.1} s of CPU", cpu() - cpu_before);
    println!(
        "RESULT full: copied {} encoded {} removed {} duration {:.2} s, {} pieces, {:.1} s to export",
        report.copied, report.reencoded, report.removed, report.duration, plan.pieces.len(), began.elapsed().as_secs_f64()
    );
    for w in &report.warnings {
        println!("  warning: {w}");
    }
    let kept: Vec<u32> = (0..index.len()).filter(|&n| plan.fate(n) != FrameFate::Removed).collect();
    let (spans, _, _) = spans(index, &plan, 0);
    let shift = |n: u32| spans[plan.kept.partition_point(|r| r.end <= n)].shift;
    let start: f64 = probe_lines(&t, &["-show_entries", "format=start_time"], &output)[0].parse().unwrap();
    let first: f64 = probe_lines(&t, &["-select_streams", "v:0", "-show_entries", "stream=start_time"], &output)[0]
        .split(',')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    // Where the output's clock has the first kept frame. Leading B pictures aside, that is the stream's start.
    let offset = first - (index.time(kept[0]) - shift(kept[0]));
    // Every place where the plan changes from one piece to the next.
    let mut joins: Vec<usize> = Vec::new();
    let mut at = 0usize;
    for piece in &plan.pieces {
        at += piece.frames().len();
        if at < kept.len() {
            joins.push(at);
        }
    }
    let mut failed = 0;
    for &join in &joins {
        let (lo, hi) = (join.saturating_sub(40), (join + 40).min(kept.len()));
        // Source: from the key frame before, over both sides of the join.
        let mut source = Vec::new();
        let mut lost_source = 0;
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &n in &kept[lo..hi] {
            match runs.last_mut() {
                Some(r) if r.1 == n => r.1 = n + 1,
                _ => runs.push((n, n + 1)),
            }
        }
        for &(a, b) in &runs {
            let from = index.decode_start(index.decode_start(a).saturating_sub(1));
            let spec = crate::feed::FeedSpec::new(media, index, from, Some(b + 8));
            let input = spec.input_args();
            FEED.with(|f| *f.borrow_mut() = Some((spec, media.video.stream_id)));
            let count = (b - from) as usize + 8;
            let strict = window(&t, input.clone(), count, true);
            let loose = window(&t, input, count, false);
            let loose: std::collections::HashSet<&Vec<u8>> = loose.iter().map(|x| &x.1).collect();
            for (pts, picture) in strict {
                let raw = (pts * index.time_base.1 as f64 / index.time_base.0 as f64).round() as i64;
                if let Some(n) = index.frame_of_pts_near(raw, a).filter(|n| (a..b).contains(n)) {
                    lost_source += !loose.contains(&picture) as u32;
                    source.push((n, picture));
                }
            }
            FEED.with(|f| *f.borrow_mut() = None);
        }
        // Output: sought a little before the window.
        let from_time = index.time(kept[lo]) - shift(kept[lo]) + offset - start;
        let input: Vec<OsString> =
            vec!["-ss".into(), format!("{:.3}", (from_time - 4.0).max(0.0)).into(), "-copyts".into(), "-i".into(), output.clone().into()];
        let strict = window(&t, input.clone(), (hi - lo) + 130, true);
        let loose = window(&t, input, (hi - lo) + 130, false);
        let loose: std::collections::HashSet<&Vec<u8>> = loose.iter().map(|x| &x.1).collect();
        let (mut copied, mut encoded, mut bad, mut worst, mut lost_export) = (0, 0, 0, 99.0f64, 0);
        for k in lo..hi {
            let n = kept[k];
            let want = index.time(n) - shift(n) + offset;
            let got = strict.iter().find(|x| (x.0 - want).abs() < index.frame_duration() / 2.0);
            let original = source.iter().find(|x| x.0 == n);
            let (Some(got), Some(original)) = (got, original) else {
                bad += 1;
                println!("  frame {n}: missing ({})", if got.is_none() { "output" } else { "source" });
                continue;
            };
            lost_export += !loose.contains(&got.1) as u32;
            if plan.fate(n) == FrameFate::Copied {
                copied += 1;
                bad += (got.1 != original.1) as u32;
            } else {
                encoded += 1;
                let p = psnr(&got.1, &original.1);
                worst = worst.min(p);
                bad += (p < 38.0) as u32;
            }
        }
        println!(
            "RESULT join at output frame {join}: copied {copied} encoded {encoded} bad {bad} worst PSNR {worst:.1}; default decoding loses {lost_source} source, {lost_export} export"
        );
        failed += bad + lost_export.saturating_sub(lost_source);
    }
    assert_eq!(failed, 0);
}

/// Languages, titles, dispositions, subtitles, chapters and an attachment into each container.
#[test]
#[ignore]
fn streams_and_metadata() {
    let t = tools();
    let dir = scratch();
    let srt: String = (0..30).map(|i| format!("{}\n00:00:{:02},100 --> 00:00:{:02},900\nline {i}\n\n", i + 1, i, i)).collect();
    std::fs::write(dir.join("s.srt"), srt).unwrap();
    let chapters = ";FFMETADATA1\ntitle=A film\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=10000\ntitle=one\n\
                    [CHAPTER]\nTIMEBASE=1/1000\nSTART=10000\nEND=14000\ntitle=two\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=14000\nEND=30000\ntitle=three\n";
    std::fs::write(dir.join("c.txt"), chapters).unwrap();
    std::fs::write(dir.join("font.ttf"), [0u8; 64]).unwrap();
    run(
        &t,
        "-f lavfi -i testsrc2=s=320x176:r=25:d=30 -f lavfi -i sine=440:d=30:r=48000 -f lavfi -i sine=880:d=30:r=48000 -i s.srt -i c.txt \
         -map 0:v -map 1:a -map 2:a -map 3 -map_metadata 4 -map_chapters 4 -c:v libx264 -g 25 -pix_fmt yuv420p -c:a aac -c:s srt \
         -metadata:s:a:0 language=hun -metadata:s:a:1 language=eng -metadata:s:a:1 title=Commentary -disposition:a:0 default \
         -disposition:a:1 comment -metadata:s:s:0 language=ger -attach font.ttf -metadata:s:t mimetype=application/x-truetype-font meta.mkv",
    );
    let case = open(&t, &dir.join("meta.mkv"));
    let mut cuts = CutList::default();
    cuts.add(250, 362, Origin::Manual);
    cuts.add(500, 600, Origin::Manual);
    for c in [Container::Mkv, Container::Mp4, Container::Ts] {
        let output = dir.join(format!("meta-out.{}", extension(c)));
        let (_, report) = export_to(&t, &case, &cuts, c, &output);
        let report = report.unwrap();
        println!("RESULT meta to {}: warnings {:?}", extension(c), report.warnings);
        let entries = "stream=index,codec_name:stream_tags=language,title,filename:stream_disposition=default,comment:chapter=start_time,end_time:chapter_tags=title:format_tags=title";
        let lines = probe_lines(&t, &["-show_entries", entries], &output);
        for line in &lines {
            println!("  {line}");
        }
        let has = |word: &str| lines.iter().any(|l| l.contains(word));
        let expected: &[&str] = match c {
            Container::Mkv => &["hun", "eng", "Commentary", "ger", "font.ttf"],
            _ => &["hun", "eng"],
        };
        for word in expected {
            assert!(has(word), "{} lost {word}", extension(c));
        }
        let subtitles = probe_lines(&t, &["-select_streams", "s", "-show_entries", "packet=pts_time"], &output);
        println!("  subtitle packets {}: {:?}", subtitles.len(), &subtitles[..subtitles.len().min(14)]);
    }
}

/// Cancelling leaves no file behind, and the source is never written over.
#[test]
#[ignore]
fn cancel_and_refusals() {
    let t = tools();
    let dir = scratch();
    run(&t, "-f lavfi -i testsrc2=s=640x360:r=25:d=20 -c:v libx264 -g 25 -pix_fmt yuv420p stop.mp4");
    let case = open(&t, &dir.join("stop.mp4"));
    let mut cuts = CutList::default();
    cuts.add(13, 30, Origin::Manual);
    let same = export_to(&t, &case, &cuts, Container::Mp4, &case.media.path).1;
    assert!(same.is_err() && case.media.path.exists(), "{same:?}");
    let mut all = CutList::default();
    all.add(0, case.index.len(), Origin::Manual);
    assert!(export_to(&t, &case, &all, Container::Mp4, &dir.join("none.mp4")).1.is_err());
    // What is at the target and next to it survives a cancelled export.
    std::fs::write(dir.join("kept.mp4"), b"old").unwrap();
    std::fs::write(dir.join("kept.mp4.part"), b"mine").unwrap();
    let settings = Settings { container: Container::Mp4, quality: 16.0, output: dir.join("kept.mp4"), audio: None, subtitles: None };
    let running = start(t.clone(), case.media.clone(), case.index.clone(), plan::plan(&case.index, &cuts), settings);
    std::thread::sleep(Duration::from_millis(100));
    running.cancel.store(true, Ordering::Relaxed);
    assert!(running.result.recv().unwrap().is_err());
    assert_eq!(std::fs::read(dir.join("kept.mp4")).unwrap(), b"old");
    assert_eq!(std::fs::read(dir.join("kept.mp4.part")).unwrap(), b"mine");
    assert!(!dir.join("kept.mp4.hdcut-part").exists());
    // A temporary name that is taken is left alone.
    std::fs::write(dir.join("taken.mp4.hdcut-part"), b"theirs").unwrap();
    export_to(&t, &case, &cuts, Container::Mp4, &dir.join("taken.mp4")).1.unwrap();
    assert_eq!(std::fs::read(dir.join("taken.mp4.hdcut-part")).unwrap(), b"theirs");
    assert!(!dir.join("taken.mp4.1.hdcut-part").exists());
    // A finished file that cannot be renamed (here: a folder has the name) is kept and named.
    std::fs::create_dir_all(dir.join("folder.mp4").join("x")).unwrap();
    let _ = std::fs::remove_file(dir.join("folder.mp4.hdcut-part"));
    let error = export_to(&t, &case, &cuts, Container::Mp4, &dir.join("folder.mp4")).1.unwrap_err();
    println!("RESULT rename fails: {error}");
    assert!(error.contains("folder.mp4.hdcut-part") && dir.join("folder.mp4.hdcut-part").metadata().is_ok_and(|m| m.len() > 0));
    for wait in [0, 30, 150, 400] {
        let output = dir.join("cancelled.mp4");
        let settings = Settings { container: Container::Mp4, quality: 16.0, output: output.clone(), audio: None, subtitles: None };
        let running = start(t.clone(), case.media.clone(), case.index.clone(), plan::plan(&case.index, &cuts), settings);
        std::thread::sleep(Duration::from_millis(wait));
        running.cancel.store(true, Ordering::Relaxed);
        let result = running.result.recv_timeout(Duration::from_secs(20)).expect("cancel hangs");
        println!("RESULT cancel after {wait} ms: {result:?}, progress {}", running.progress.load(Ordering::Relaxed));
        if result.is_err() {
            assert!(!output.exists());
        }
        assert!(!dir.join("cancelled.mp4.hdcut-part").exists());
        let _ = std::fs::remove_file(&output);
    }
}

/// The beginning kept, with B pictures (a first decode time below zero), in every container;
/// a clock that wraps; times with gaps.
#[test]
#[ignore]
fn kept_beginning() {
    let t = tools();
    let dir = scratch();
    for (file, extra) in [
        ("begin.mp4", ""),
        ("begin.mkv", ""),
        ("begin.ts", ""),
        // 6 s before the 33 bit clock wraps.
        ("wrap.ts", "-output_ts_offset 95436"),
        // Trimmed without encoding: pictures before the start are in the file but not shown.
        ("trimmed.mp4", ""),
        // Twelve frames of the source are missing.
        ("gap.mkv", "-vf select=not(between(n\\,100\\,111)) -fps_mode vfr"),
    ] {
        if file == "trimmed.mp4" {
            run(&t, "-ss 2.5 -i begin.mp4 -c copy trimmed.mp4");
        } else {
        run(
            &t,
            &format!(
                "-f lavfi -i testsrc2=s=320x176:r=25:d=12 -f lavfi -i anoisesrc=r=48000:c=pink:a=0.4:seed=5:d=12 -map 0:v -map 1:a \
                 {extra} -c:v libx264 -g 30 -bf 3 -pix_fmt yuv420p -c:a mp2 -shortest {file}"
            ),
        );
        }
        let case = open(&t, &dir.join(file));
        let container = match file.rsplit('.').next() {
            Some("mp4") => Container::Mp4,
            Some("mkv") => Container::Mkv,
            _ => Container::Ts,
        };
        let stem = file.replace('.', "-");
        check(&t, &case, &CutList::default(), container, &format!("{stem}-whole"));
        let mut middle = CutList::default();
        middle.add(137, 191, Origin::Manual);
        check(&t, &case, &middle, container, &format!("{stem}-middle"));
        if file == "gap.mkv" {
            check(&t, &case, &middle, Container::Mp4, &format!("{stem}-mp4"));
        }
    }
}

/// A recording whose clock starts again in the middle, a little, ten minutes and two hours back.
#[test]
#[ignore]
fn clock_starts_again() {
    let t = tools();
    let dir = scratch();
    let make = |file: &str, seed: u32, offset: u32| {
        run(
            &t,
            &format!(
                "-f lavfi -i testsrc2=s=320x176:r=25:d=20 -f lavfi -i anoisesrc=r=48000:c=pink:a=0.4:seed={seed}:d=20 -map 0:v -map 1:a \
                 -c:v libx264 -g 30 -bf 3 -pix_fmt yuv420p -c:a mp2 -shortest -output_ts_offset {offset} {file}"
            ),
        );
    };
    make("jump-a.ts", 11, 36000);
    for (back, offset) in [(0, 36000), (600, 35400), (7200, 28800)] {
        make("jump-b.ts", 12, offset);
        let mut both = std::fs::read(dir.join("jump-a.ts")).unwrap();
        both.extend(std::fs::read(dir.join("jump-b.ts")).unwrap());
        std::fs::write(dir.join("jump.ts"), both).unwrap();
        let case = open(&t, &dir.join("jump.ts"));
        let mut cuts = CutList::default();
        cuts.add(100, 160, Origin::Manual);
        cuts.add(700, 760, Origin::Manual);
        let (whole_name, ts_name, mp4_name) = (format!("jump-whole-{back}"), format!("jump-ts-{back}"), format!("jump-mp4-{back}"));
        check(&t, &case, &CutList::default(), Container::Ts, &whole_name);
        check(&t, &case, &cuts, Container::Ts, &ts_name);
        check(&t, &case, &cuts, Container::Mp4, &mp4_name);
        let (ts_file, mp4_file) = (scratch().join(format!("{ts_name}.ts")), scratch().join(format!("{mp4_name}.mp4")));
        // Each kept second of sound is there once.
        let seconds: f64 =
            probe_lines(&t, &["-select_streams", "a:0", "-show_entries", "stream=duration"], &mp4_file)[0].parse().unwrap();
        let frames = case.index.len() - 120;
        println!("RESULT jump {back}: audio {seconds:.2} s for {:.2} s of video", frames as f64 / 25.0);
        assert!((seconds - frames as f64 / 25.0).abs() < 0.2);
        // Sound and picture end together.
        let last = |stream: &str, path: &Path| {
            probe_lines(&t, &["-select_streams", stream, "-show_entries", "packet=pts_time"], path)
                .iter()
                .filter_map(|l| l.split(',').next()?.parse::<f64>().ok())
                .fold(f64::MIN, f64::max)
        };
        for file in [&ts_file, &mp4_file] {
            let (sound, picture) = (last("a:0", file), last("v:0", file));
            assert!((sound - picture).abs() < 0.2, "{back}: the sound ends at {sound}, the picture at {picture}");
        }
        // The same number of audio packets in the TS as the kept time holds.
        let count = |path: &Path| probe_lines(&t, &["-select_streams", "a:0", "-show_entries", "packet=pts"], path).len() as f64;
        let (ts, whole) = (count(&ts_file), count(&scratch().join(format!("{whole_name}.ts"))));
        println!("RESULT jump {back}: {ts} audio packets of {whole} in the TS");
        assert!((ts / whole - 880.0 / 1000.0).abs() < 0.01);
    }
}

/// A picture near a cut that cannot be decoded, and quality 0.
#[test]
#[ignore]
fn damaged_picture_and_lossless() {
    let t = tools();
    let dir = scratch();
    run(&t, "-f lavfi -i testsrc2=s=320x176:r=25:d=8 -c:v libx264 -g 30 -bf 3 -b_strategy 0 -x264-params b-pyramid=none:scenecut=0 -pix_fmt yuv420p damaged.ts");
    let clean = open(&t, &dir.join("damaged.ts"));
    // A B picture inside the stretch that is encoded after the cut.
    let n = (70..90).find(|&n| clean.index.frames[n as usize].kind == FrameKind::B).unwrap();
    let packet = clean.index.packets[clean.index.frames[n as usize].packet as usize];
    let mut bytes = std::fs::read(dir.join("damaged.ts")).unwrap();
    // Its slice names a parameter set that is not there: the decoder gives no picture.
    let at = (packet.pos as usize..packet.pos as usize + 180)
        .find(|&i| bytes[i..i + 3] == [0, 0, 1] && matches!(bytes[i + 3] & 0x1f, 1 | 5))
        .unwrap();
    bytes[at + 4] = 0xc0;
    bytes[at + 5] = 0x20;
    std::fs::write(dir.join("damaged.ts"), bytes).unwrap();
    let case = open(&t, &dir.join("damaged.ts"));
    let mut cuts = CutList::default();
    cuts.add(10, 65, Origin::Manual);
    let output = dir.join("damaged-out.ts");
    let (plan, report) = export_to(&t, &case, &cuts, Container::Ts, &output);
    let report = report.unwrap();
    let decoded = hashes(&t, &output, true).len() as u32;
    println!("RESULT damaged: frame {n}, {decoded} of {} frames, warnings {:?}", case.index.len() - plan.removed, report.warnings);
    assert_eq!(decoded, case.index.len() - plan.removed);
    assert!(!report.warnings.is_empty());
    let settings =
        Settings { container: Container::Mp4, quality: 0.0, output: dir.join("lossless.mp4"), audio: None, subtitles: None };
    let running = start(t.clone(), clean.media.clone(), clean.index.clone(), plan::plan(&clean.index, &cuts), settings);
    let result = running.result.recv().unwrap();
    println!("RESULT quality 0: {:?}", result.as_ref().map(|r| r.reencoded));
    assert!(result.is_ok());
}

/// A file (`HDCUT_SRC`, a recording with field pairs) rewritten so that both fields of a pair
/// are one packet, as MKVToolNix and AVCHD files have them, then cut.
#[test]
#[ignore]
fn fields_in_one_packet() {
    let t = tools();
    let dir = scratch();
    let source = open(&t, &PathBuf::from(std::env::var("HDCUT_SRC").expect("HDCUT_SRC")));
    let cancel = AtomicBool::new(false);
    let src = video::Source { tools: &t, media: &source.media, index: &source.index, codec: video::Codec::H264, cancel: &cancel };
    let sets = video::source_sets(&src).ok().unwrap();
    let raw = dir.join("paff.mkv");
    let track = mkv::VideoTrack {
        codec_id: "V_MPEG4/ISO/AVC",
        private: sets.h264.avcc(&Default::default()).unwrap(),
        width: source.media.video.width,
        height: source.media.video.height,
        sar: source.media.video.sar,
        frame_ns: 40_000_000,
        field_order: 1,
        colour: [0; 4],
    };
    let mut writer = mkv::Writer::new(std::fs::File::create(&raw).unwrap(), &track).unwrap();
    let (index, mut pairs) = (&source.index, 0);
    let frames = 0..index.len();
    let packets = 0..index.packets.len() as u32;
    let mut sink = |p: Picture| -> Result<(), Fail> {
        pairs += (pictures(video::Codec::H264, &p.data) > 1) as u32;
        let time = ((index.time(p.frame) - index.time(0)) * 1e9).round() as u64;
        writer.block(time, 0, p.key, &framed(video::Codec::H264, p.data)).unwrap();
        Ok(())
    };
    // Copied as it is, which gives each frame's pictures together.
    assert!(video::copy(&src, &sets, &frames, &packets, 0, true, 1, 0, &mut sink).is_ok());
    writer.finish().unwrap();
    println!("RESULT paff source: {pairs} field pairs in one packet");
    let case = open(&t, &raw);
    assert!(pairs > 0 && case.index.frames.iter().all(|f| f.packets == 1));
    // A cut ending just before a key frame that is a pair, so that the copy starts at it.
    let pair_key = (30..case.index.len())
        .find(|&n| case.index.is_key(n) && source.index.frames[n as usize].packets == 2);
    let mut cuts = cuts_for(&case.index);
    if let Some(k) = pair_key {
        cuts.add(k - 7, k, Origin::Manual);
    }
    println!("RESULT paff: key frame that is a field pair: {pair_key:?}");
    check(&t, &case, &cuts, Container::Mkv, "paff-mkv");
    check(&t, &case, &cuts, Container::Ts, "paff-ts");
}
