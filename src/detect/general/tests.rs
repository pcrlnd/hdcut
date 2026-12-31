//! The whole pipeline on made up measurements and on real files.

use super::testing::scan;
use super::*;

#[test]
fn adverts_between_two_parts_of_a_programme() {
    let p = Params::default();
    // 10 min programme, 6 spots of 30 s, 10 min programme; black and silence between them.
    let spot = 750;
    let mut s = scan(2 * 15_000 + 6 * spot);
    let mut at = 15_000;
    for _ in 0..7 {
        s.black(at - 5..at + 5);
        s.volume[at as usize - 8..at as usize + 8].fill(Some(2));
        at += spot;
    }
    let end = 15_000 + 6 * spot;
    let len = s.stats.len() as u32;
    s.logo = Some(Intervals { raw: vec![0..15_000, end..len], trimmed: vec![125..14_875, end + 125..len - 125] });
    let a = analyse(&p, &s);
    assert_eq!(a.breaks.len(), 1, "{:?}", a.breaks);
    let b = &a.breaks[0];
    assert!(b.start.abs_diff(15_000) <= 5 && b.end.abs_diff(end) <= 5, "{b:?}");
}

#[test]
fn a_programme_alone_loses_nothing() {
    let mut s = scan(50_000);
    s.black(20_000..20_020);
    s.logo = Some(Intervals { raw: vec![0..30_000], trimmed: vec![125..29_875] });
    assert_eq!(analyse(&Params::default(), &s).breaks, Vec::<Range<u32>>::new());
}

#[test]
fn a_short_stretch_without_logo_is_not_proposed() {
    let mut s = scan(50_000);
    for edge in [20_000, 20_750] {
        s.black(edge - 5..edge + 5);
        s.volume[edge as usize - 50..edge as usize + 50].fill(Some(200));
    }
    s.logo = Some(Intervals { raw: vec![0..20_000, 20_750..50_000], trimmed: vec![125..19_875, 20_875..49_875] });
    assert_eq!(analyse(&Params::default(), &s).breaks, Vec::<Range<u32>>::new());
    let p = Params { min_logo_break: 0.0, ..Params::default() };
    assert_eq!(analyse(&p, &s).breaks.len(), 1);
}

#[test]
fn a_few_seconds_at_the_ends_of_the_file_join_the_break() {
    // The first break of a real recording began 2.48 s into the file.
    let mut b = vec![62..7941, 90_000..99_900];
    take_edges(&mut b, &[137..838], 100_000, 250);
    assert_eq!(b, [0..7941, 90_000..100_000]);
    // Not over frames with the logo, and not a longer stretch.
    let mut b = vec![62..7941, 90_000..99_000];
    take_edges(&mut b, &[0..50], 100_000, 250);
    assert_eq!(b, [62..7941, 90_000..99_000]);
}

#[test]
fn logo_frames_are_taken_out_of_the_breaks() {
    assert_eq!(without(&[0..1000, 2000..3000], &[100..200, 900..2500], 500), [200..900, 2500..3000]);
    assert_eq!(without(&[0..100], &[], 500), [0..100]);
}

/// The measurements on disk, so that the logic can be tried again in seconds.
mod cache {
    use super::super::logo::{Overlay, Reading};
    use super::super::measure::{Area, Stats};
    use super::super::{Graphics, Scan};
    use std::path::Path;

    fn put(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes());
    }

    pub fn save(file: &Path, scan: &Scan, g: &Graphics) {
        let mut out = Vec::new();
        for v in [scan.width, scan.height, (scan.fps * 1000.0) as u32, scan.stats.len() as u32] {
            put(&mut out, v);
        }
        for (i, s) in scan.stats.iter().enumerate() {
            put(&mut out, scan.times[i].to_bits() as u32);
            put(&mut out, (scan.times[i].to_bits() >> 32) as u32);
            put(&mut out, u32::from_le_bytes([s.brightness, s.similarity, s.dim as u8, 0]));
            put(&mut out, s.uniform);
            put(&mut out, s.bright_levels as u32);
            put(&mut out, s.ratio.unwrap_or(-1.0).to_bits());
            put(&mut out, scan.volume[i].unwrap_or(u32::MAX));
        }
        put(&mut out, scan.channels.len() as u32);
        scan.channels.iter().for_each(|c| {
            put(&mut out, c.0);
            put(&mut out, c.1);
        });
        put(&mut out, g.overlays.len() as u32);
        for o in &g.overlays {
            for v in [o.corner as u32, o.area.left, o.area.top, o.area.right, o.area.bottom, o.weights.len() as u32] {
                put(&mut out, v);
            }
            out.extend(o.weights.iter().map(|&w| w as u8));
        }
        put(&mut out, g.samples.len() as u32);
        for (frame, readings) in &g.samples {
            put(&mut out, *frame);
            for r in readings {
                put(&mut out, r.score.unwrap_or(-9.0).to_bits());
                put(&mut out, r.mean as u32);
            }
        }
        std::fs::write(file, out).expect("write the cache");
    }

    fn take<'a>(data: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (head, rest) = data.split_at_checked(n)?;
        *data = rest;
        Some(head)
    }

    fn get(data: &mut &[u8]) -> u32 {
        u32::from_le_bytes(take(data, 4).and_then(|b| b.try_into().ok()).expect("a whole cache file"))
    }

    pub fn load(file: &Path) -> Option<(Scan, Graphics)> {
        let bytes = std::fs::read(file).ok()?;
        let mut data = &bytes[..];
        let data = &mut data;
        let mut scan = Scan { width: get(data), height: get(data), fps: get(data) as f64 / 1000.0, ..Scan::default() };
        for _ in 0..get(data) {
            let (low, high) = (get(data) as u64, get(data) as u64);
            scan.times.push(f64::from_bits(high << 32 | low));
            let [brightness, similarity, dim, _] = get(data).to_le_bytes();
            let (uniform, bright_levels, ratio) = (get(data), get(data) as u16, f32::from_bits(get(data)));
            let ratio = (ratio > 0.0).then_some(ratio);
            scan.stats.push(Stats { brightness, similarity, dim: dim != 0, uniform, bright_levels, ratio });
            scan.volume.push(Some(get(data)).filter(|&v| v != u32::MAX));
        }
        scan.channels = (0..get(data)).map(|_| (get(data), get(data))).collect();
        let mut g = Graphics::default();
        let count = get(data);
        for _ in 0..count {
            let corner = get(data) as usize;
            let area = Area { left: get(data), top: get(data), right: get(data), bottom: get(data) };
            let weights = {
                let n = get(data) as usize;
                take(data, n)?
            }.iter().map(|&b| b as i8).collect();
            g.overlays.push(Overlay { corner, area, weights });
        }
        for _ in 0..get(data) {
            let frame = get(data);
            let readings = (0..count)
                .map(|_| {
                    let score = f32::from_bits(get(data));
                    Reading { score: (score > -2.0).then_some(score), mean: get(data) as u8 }
                })
                .collect();
            g.samples.push((frame, readings));
        }
        Some((scan, g))
    }
}

/// Processor seconds of this process and of the children it has waited for (Linux).
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let fields = stat.rsplit_once(')').map_or("", |s| s.1);
    // utime, stime, cutime, cstime are fields 14 to 17, the state after the name is field 3.
    fields.split_whitespace().skip(11).take(4).filter_map(|f| f.parse::<f64>().ok()).sum::<f64>() / 100.0
}

/// Probes, indexes and measures a file (or takes the measurements from `cache`); prints what
/// was found, returns the breaks in seconds.
fn run(path: &std::path::Path, cache_file: Option<std::path::PathBuf>) -> Vec<(f64, f64)> {
    use crate::config::{ToolsMode, VideoDecoding};
    use std::sync::atomic::{AtomicBool, AtomicU32};
    use std::time::Instant;
    let p = Params::default();
    let mut notes = Vec::new();
    let cached = cache_file.as_deref().and_then(cache::load);
    let (mut scan, graphics) = cached.unwrap_or_else(|| {
        let tools = crate::ffmpeg::locate(ToolsMode::Auto, "").expect("ffmpeg");
        let media = crate::media::probe(&tools, path).expect("probe");
        let (progress, cancel) = (AtomicU32::new(0), AtomicBool::new(false));
        let index = crate::index::load_or_build(&tools, &media, &progress, &cancel).expect("index");
        progress.store(0, Ordering::Relaxed);
        let cx = Context { tools: &tools, media: &media, index: &index, decoding: VideoDecoding::Cpu, progress: &progress, cancel: &cancel };
        let started = Instant::now();
        let used = cpu_seconds();
        let (scan, graphics) = measure_passes(&p, &cx, &mut notes).expect("measure");
        let took = started.elapsed().as_secs_f64();
        println!("measured in {took:.1} s: {:.1}x real time, {:.0} CPU s", media.duration / took, cpu_seconds() - used);
        if let Some(file) = &cache_file {
            cache::save(file, &scan, &graphics);
        }
        (scan, graphics)
    });
    scan.logo = logo_intervals(&p, &scan, &graphics, &mut notes);
    println!("{notes:?}");
    let end = scan.times.last().map_or(0.0, |t| t + 1.0 / scan.fps);
    let t = |f: u32| scan.times.get(f as usize).copied().unwrap_or(end);
    for (i, o) in graphics.overlays.iter().enumerate() {
        let seen: Vec<Option<bool>> = graphics.samples.iter().map(|s| s.1[i].seen(&p)).collect();
        let track = logo::bridge(&p, &seen);
        let count = |v: Option<bool>| seen.iter().filter(|&&s| s == v).count();
        println!(
            "overlay {i}: {} {:?} points {} present {} absent {} unknown {}",
            logo::CORNERS[o.corner],
            o.area,
            o.weights.iter().filter(|&&w| w != 0).count(),
            count(Some(true)),
            count(Some(false)),
            count(None)
        );
        let mut from = None;
        let mut list = String::new();
        for (k, &on) in track.iter().chain([&false]).enumerate() {
            match (on, from) {
                (true, None) => from = Some(k),
                (false, Some(a)) => {
                    list += &format!(" {:.0}-{:.0}", t(graphics.samples[a].0), t(graphics.samples[k - 1].0));
                    from = None;
                }
                _ => {}
            }
        }
        println!("  there:{list}");
    }
    if let Some(l) = &scan.logo {
        println!("logo coverage {:.2}", l.coverage(scan.stats.len() as u32));
    }
    let a = analyse(&p, &scan);
    for b in &a.blocks {
        println!(
            "  block {:8.2} - {:8.2} score {:8.4} logo {:.2} cause {:3} head {} tail {}",
            t(b.start), t(b.end), b.score, b.logo, b.cause, b.head, b.tail
        );
    }
    if a.too_long {
        println!("a break was too long");
    }
    a.breaks.iter().map(|r| (t(r.start), t(r.end))).collect()
}

/// Seconds two sets of ranges share.
fn shared(a: &[(f64, f64)], b: &[(f64, f64)]) -> f64 {
    a.iter().flat_map(|x| b.iter().map(move |y| (x.1.min(y.1) - x.0.max(y.0)).max(0.0))).sum()
}

fn report(found: &[(f64, f64)], truth: &[(f64, f64)]) -> f64 {
    let total = |v: &[(f64, f64)]| v.iter().map(|r| r.1 - r.0).sum::<f64>();
    for (a, b) in found {
        println!("break {a:8.2} - {b:8.2}");
    }
    let hit = shared(found, truth);
    println!("advert found {hit:.1} of {:.1} s, programme removed {:.1} s", total(truth), total(found) - hit);
    total(found) - hit
}

/// `HDCUT_TEST_TS=file HDCUT_TEST_TRUTH=0-315.2,1496.12-2097.12 cargo test real_file -- --ignored --nocapture`,
/// with `HDCUT_TEST_CACHE=file` to keep the measurements.
#[test]
#[ignore = "needs a recording"]
fn real_file() {
    let Some(path) = std::env::var_os("HDCUT_TEST_TS") else { return };
    let truth: Vec<(f64, f64)> = std::env::var("HDCUT_TEST_TRUTH")
        .unwrap_or_default()
        .split(',')
        .filter_map(|r| r.split_once('-'))
        .filter_map(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
        .collect();
    let found = run(std::path::Path::new(&path), std::env::var_os("HDCUT_TEST_CACHE").map(Into::into));
    report(&found, &truth);
}

/// 150 s of programme with a logo, six 30 s spots without it, 150 s of programme; black and
/// silence around every spot. `cargo test synthetic -- --ignored --nocapture`
#[test]
#[ignore = "needs ffmpeg"]
fn synthetic_recording() {
    let tools = crate::ffmpeg::locate(crate::config::ToolsMode::Auto, "").expect("ffmpeg");
    let dir = std::env::temp_dir().join(format!("hdcut-general-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let file = dir.join("synthetic.mkv");
    // The separators, 0.4 s around every 30 s from 150 s to 330 s.
    let gap = "between(t,149.8,330.3)*lt(mod(t-149.8,30),0.4)";
    let mut video = String::from("testsrc2=s=640x360:r=25:d=480,scroll=h=0.011:v=0.017");
    // A black plate keeps the bars visible on every background.
    video += ",drawbox=x=532:y=22:w=70:h=50:color=black:t=fill:enable='not(between(t,150,330))'";
    for i in 0..5 {
        video += &format!(",drawbox=x={}:y=30:w=6:h=34:color=white:t=fill:enable='not(between(t,150,330))'", 540 + i * 12);
    }
    video += &format!(",drawbox=x=0:y=0:w=iw:h=ih:color=black:t=fill:enable='{gap}',format=yuv420p");
    let audio = format!("anoisesrc=r=48000:d=480:a=0.2,volume=0:enable='{gap}'");
    let status = crate::ffmpeg::command(&tools.ffmpeg)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", &video, "-f", "lavfi", "-i", &audio])
        .args(["-c:v", "libx264", "-preset", "ultrafast", "-g", "25", "-c:a", "ac3"])
        .arg(&file)
        .status()
        .expect("run ffmpeg");
    assert!(status.success());
    let found = run(&file, None);
    std::fs::remove_dir_all(&dir).ok();
    let lost = report(&found, &[(150.0, 330.0)]);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(lost < 2.0 && shared(&found, &[(150.0, 330.0)]) > 177.0, "{found:?}");
}

/// The key frame pass alone: which graphics are learnt. Takes `HDCUT_TEST_TS`.
#[test]
#[ignore = "needs a recording"]
fn learn_only() {
    use crate::config::{ToolsMode, VideoDecoding};
    use std::sync::atomic::{AtomicBool, AtomicU32};
    let Some(path) = std::env::var_os("HDCUT_TEST_TS") else { return };
    let tools = crate::ffmpeg::locate(ToolsMode::Auto, "").expect("ffmpeg");
    let media = crate::media::probe(&tools, std::path::Path::new(&path)).expect("probe");
    let (progress, cancel) = (AtomicU32::new(0), AtomicBool::new(false));
    let index = crate::index::load_or_build(&tools, &media, &progress, &cancel).expect("index");
    let cx = Context { tools: &tools, media: &media, index: &index, decoding: VideoDecoding::Cpu, progress: &progress, cancel: &cancel };
    let started = std::time::Instant::now();
    let found = key_pass(&Params::default(), &cx).expect("learn").graphics.overlays;
    println!("learnt in {:.1} s", started.elapsed().as_secs_f64());
    for o in found {
        println!("{} {:?} points {}", logo::CORNERS[o.corner], o.area, o.weights.iter().filter(|&&w| w != 0).count());
    }
}

#[test]
fn windows_are_the_quiet_stretches_and_the_logo_changes() {
    assert_eq!(merge(vec![50..60, 0..10, 12..20], 2), [0..20, 50..60]);
    let p = Params { window_volume: 500, window_slip: 40, window_min_frames: 1, ..Params::default() };
    let mut s = scan(10_000);
    s.volume[1000..1010].fill(Some(100));
    s.volume[5000..5001].fill(Some(500));
    assert_eq!(quiet_windows(&p, &s, 500), [960..1050, 4960..5041]);
    // Too much is quiet: the quietest first.
    s.volume[2000..6000].fill(Some(400));
    let p = Params { max_window_share: 0.05, ..p };
    assert_eq!(quiet_windows(&p, &s, 500)[0], 960..1050);
    s.logo = Some(Intervals { raw: vec![0..3000, 4000..10_000], trimmed: Vec::new() });
    assert_eq!(logo_windows(&p, &s, 50), [2913..3087, 3913..4087]);
}

#[test]
fn unmeasured_frames_are_no_candidates() {
    let p = Params::default();
    let key = Stats { brightness: 16, uniform: 0, bright_levels: 0, dim: false, similarity: 40, ratio: Some(1.78) };
    let v = fill(&p, 100, &[(10, key), (60, key)]);
    assert!(v[10].is_black(&p, 1920, 1080) && v[10].similarity == 100);
    assert!(!v[11].is_black(&p, 1920, 1080) && !v[11].is_uniform(&p) && !v[5].is_black(&p, 1920, 1080));
    assert_eq!((v[11].ratio, v[61].ratio), (Some(1.78), None));
}

/// Cuts of the full decode in `HDCUT_TEST_BASE` that the measurements in `HDCUT_TEST_CACHE`
/// do not have within a second.
#[test]
#[ignore = "needs two caches"]
fn lost_cuts() {
    let (Some(base), Some(new)) = (std::env::var_os("HDCUT_TEST_BASE"), std::env::var_os("HDCUT_TEST_CACHE")) else { return };
    let p = Params::default();
    let cuts_of = |file: std::ffi::OsString| {
        let (scan, _) = cache::load(std::path::Path::new(&file)).expect("a cache");
        let thresholds = cuts::volume_thresholds(&p, &scan.volume);
        let mut list = cuts::scanned(&p, &scan);
        cuts::silence_candidates(&p, &scan, thresholds.0, thresholds.1, &mut list);
        let list = cuts::prepare(&p, &scan, list, &mut [], thresholds.0);
        let groups = cuts::group(&p, &scan, &list);
        (scan, list, groups)
    };
    let (scan, base_list, base_groups) = cuts_of(base);
    let (_, list, groups) = cuts_of(new);
    let near = |a: u32, b: u32| groups.iter().any(|g| g.0 <= b + 25 && g.1 + 25 >= a);
    let lost: Vec<_> = base_groups.iter().filter(|g| !near(g.0, g.1)).collect();
    println!("candidate frames: full {} windows {}; cuts: full {} windows {}; lost {}", base_list.len(), list.len(), base_groups.len(), groups.len(), lost.len());
    for g in lost {
        let volume = (g.0..=g.1).filter_map(|f| scan.volume[f as usize]).min();
        println!("  lost {:8.2} - {:8.2} cause {:3} volume {volume:?}", scan.times[g.0 as usize], scan.times[g.1 as usize], g.2);
    }
}

/// What the windows would change: the full measurements in `HDCUT_TEST_BASE`, with every frame
/// outside the windows forgotten, for some window settings.
#[test]
#[ignore = "needs a cache"]
fn simulate_windows() {
    let Some(base) = std::env::var_os("HDCUT_TEST_BASE") else { return };
    let (mut full, graphics) = cache::load(std::path::Path::new(&base)).expect("a cache");
    let base = Params::default();
    full.logo = logo_intervals(&base, &full, &graphics, &mut Vec::new());
    let reference = analyse(&base, &full);
    for (volume, slip, run, share) in [(500, 40, 1, 0.25), (100, 40, 1, 0.25), (100, 25, 3, 0.25), (100, 25, 3, 0.05), (100, 12, 3, 0.05), (50, 25, 3, 0.05), (0, 0, 1, 0.25)] {
        let p = Params { window_volume: volume, window_slip: slip, window_min_frames: run, max_window_share: share, ..base.clone() };
        // Key frames every 2 s stand in for the key pass.
        let keys: Vec<(u32, Stats)> = (0..full.stats.len()).step_by(48).map(|f| (f as u32, full.stats[f])).collect();
        let mut scan = full.clone();
        scan.stats = fill(&p, full.stats.len() as u32, &keys);
        let mut windows = quiet_windows(&p, &scan, reference.thresholds.0);
        windows.extend(logo_windows(&p, &scan, 48));
        let windows = merge(windows, 75);
        let mut frames = 0;
        for w in &windows {
            frames += w.len();
            for f in w.clone() {
                scan.stats[f as usize] = full.stats[f as usize];
            }
        }
        let a = analyse(&p, &scan);
        let seconds = |v: &[Range<u32>]| v.iter().map(|r| (r.start as f64 / 25.0, r.end as f64 / 25.0)).collect::<Vec<_>>();
        println!(
            "volume {volume} slip {slip} run {run} share {share}: {} windows, {:.1} %",
            windows.len(),
            100.0 * frames as f64 / full.stats.len() as f64
        );
        for (x, y) in seconds(&a.breaks) {
            println!("  {x:8.2} - {y:8.2}");
        }
    }
}
