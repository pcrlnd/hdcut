//! OzoneTV. The programme has the OZONE logo (top right) and the age rating badge (bottom right).
//! The adverts have a badge but no logo; the channel's own trailers, idents and rating cards have
//! the logo but no badge. So a break is everything that does not show both.
//!
//! First the key frames give the rough breaks, then the frames around each boundary are decoded
//! and the boundary snaps to the nearest hard cut: a break starts at the first cut after the badge
//! has faded out, and ends at the first picture that has both graphics.

use crate::detect::frames::{self, Gray, Picture, Rect, What};
use crate::detect::overlay::Template;
use crate::detect::{Context, Detector, Found};
use crate::i18n::{tr, trf};

/// Where the graphics are, on a 1920x1080 picture.
const LOGO: Rect = Rect { x: 1540, y: 80, width: 240, height: 80 };
const BADGE: Rect = Rect { x: 1637, y: 917, width: 96, height: 96 };
/// The logo, and the badge's ring without the number (see `tests::make_templates`).
const LOGO_TEMPLATE: &[u8] = include_bytes!("../../../assets/detect/ozone_logo.bin");
const RING_TEMPLATE: &[u8] = include_bytes!("../../../assets/detect/ozone_badge_ring.bin");

/// A graphic is there from this score on.
const PRESENT: f32 = 0.5;
/// The badge has faded out below this score.
const GONE: f32 = 0.15;
/// With the logo on fewer key frames than this (and than one in `LOGO_SHARE`), the file is not
/// from OzoneTV.
const MIN_LOGO_KEYS: usize = 3;
const LOGO_SHARE: usize = 50;
/// Below this share of badges among the key frames with the logo, the programme is unrated.
const RATED_SHARE: f32 = 0.2;
/// The badge is learned from at most this many pictures.
const LEARN: usize = 300;
/// A shorter stretch without the graphics is a picture that hides them, not a break.
const MIN_BREAK: f64 = 50.0;
/// Less programme than this between two breaks belongs to the break.
const MIN_PROGRAMME: f64 = 60.0;
/// A stretch at the start or end of the recording counts from this length, or from the shorter
/// one when the logo is missing in most of it.
const MIN_EDGE: f64 = 25.0;
const MIN_EDGE_NO_LOGO: f64 = 3.0;
/// How far from a rough boundary the exact one is looked for, on the side of the break.
const SEARCH: f64 = 25.0;
/// ... and on the side of the programme.
const AROUND: f64 = 2.0;
/// This many frames in a row with the graphics are programme.
const SOLID: usize = 12;
/// A hard cut: at least this difference, and this many times that of the neighbours.
const CUT_MIN: f32 = 25.0;
const CUT_RATIO: f32 = 2.5;
/// Seconds after the badge is gone in which the cut is expected.
const CUT_WAIT: f64 = 3.0;
/// Boundaries looked at side by side, each with its own ffmpeg process.
const AT_ONCE: usize = 3;

pub struct OzoneTv;

impl Detector for OzoneTv {
    fn id(&self) -> &'static str {
        "ozonetv"
    }

    fn name(&self) -> &'static str {
        "OzoneTV"
    }

    fn description(&self) -> &'static str {
        tr("Breaks are where the OZONE logo or the age rating badge is missing")
    }

    fn detect(&self, cx: &Context) -> Result<Found, String> {
        detect(cx)
    }
}

/// A boundary to find exactly.
#[derive(Clone, Copy, Debug)]
enum Edge {
    /// The start of a break; the time of the last programme key frame before it.
    Start(f64),
    /// The end of a break: the time of the first programme key frame after it, and of the
    /// programme key frame before the break.
    End(f64, f64),
}

/// What a key frame says.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    time: f64,
    logo: bool,
    badge: bool,
}

/// A rough break: the times of the last programme key frame before it and of the first one after
/// it. `None` where the break reaches the start or the end of the recording.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Rough {
    after: Option<f64>,
    until: Option<f64>,
}

/// The breaks seen in the key frames; `end` is where the recording ends, `rated` whether the
/// programme has a badge.
fn rough_breaks(samples: &[Sample], end: f64, rated: bool) -> Vec<Rough> {
    let programme = |s: &Sample| s.logo && (s.badge || !rated);
    // Index ranges of samples.
    let mut breaks: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < samples.len() {
        if programme(&samples[i]) {
            i += 1;
            continue;
        }
        let j = samples[i..].iter().position(programme).map_or(samples.len(), |n| i + n);
        let from = if i == 0 { 0.0 } else { samples[i].time };
        let length = samples.get(j).map_or(end, |s| s.time) - from;
        let edge = i == 0 || j == samples.len();
        let no_logo = 2 * samples[i..j].iter().filter(|s| !s.logo).count() > j - i;
        if length >= MIN_BREAK || edge && (length >= MIN_EDGE || no_logo && length >= MIN_EDGE_NO_LOGO) {
            match breaks.last_mut() {
                // `last.1` is the programme sample that ended the break before.
                Some(last) if samples[i].time - samples[last.1].time < MIN_PROGRAMME => last.1 = j,
                _ => breaks.push((i, j)),
            }
        }
        i = j;
    }
    breaks
        .into_iter()
        .map(|(i, j)| Rough { after: (i > 0).then(|| samples[i - 1].time), until: samples.get(j).map(|s| s.time) })
        .collect()
}

/// What one frame of a window says.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Measure {
    frame: u32,
    logo: f32,
    badge: f32,
    /// Mean absolute difference from the picture before.
    change: f32,
}

impl Measure {
    fn programme(&self, rated: bool) -> bool {
        self.logo >= PRESENT && (!rated || self.badge >= PRESENT)
    }

    /// The graphic that fades out at the start of a break.
    fn fading(&self, rated: bool) -> f32 {
        if rated { self.badge } else { self.logo }
    }
}

fn hard_cut(m: &[Measure], i: usize) -> bool {
    let near = (i.saturating_sub(2)..(i + 3).min(m.len())).filter(|&k| k != i).map(|k| m[k].change).fold(0.0f32, f32::max);
    m[i].change >= CUT_MIN && m[i].change >= CUT_RATIO * near
}

/// The runs of at least `SOLID` programme pictures, as index ranges.
fn solid_runs(m: &[Measure], rated: bool) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut from = 0;
    for i in 0..=m.len() {
        if m.get(i).is_some_and(|x| x.programme(rated)) {
            continue;
        }
        if i - from >= SOLID {
            runs.push((from, i));
        }
        from = i + 1;
    }
    runs
}

/// The first frame of the break that follows the last programme of the window, and whether a
/// hard cut was found there. `wait` is in frames.
fn break_start(m: &[Measure], rated: bool, wait: usize) -> Option<(u32, bool)> {
    let after = solid_runs(m, rated).last()?.1;
    let gone = (after..m.len()).find(|&i| m[i].fading(rated) < GONE)?;
    match (gone..m.len().min(gone + wait)).find(|&i| hard_cut(m, i)) {
        Some(i) => Some((m[i].frame, true)),
        None => Some((m[gone].frame, false)),
    }
}

/// The first frame of the programme that follows the break, and whether a hard cut is there. It
/// is the cut at which the graphics appear; they may still be fading in (up to `fade` frames).
fn break_end(m: &[Measure], rated: bool, fade: usize) -> Option<(u32, bool)> {
    let first = solid_runs(m, rated).first()?.0;
    let cut = (first.saturating_sub(fade)..=first)
        .rev()
        .find(|&i| hard_cut(m, i))
        .filter(|&i| m[i..=first].iter().all(|x| x.logo >= PRESENT));
    Some(match cut {
        Some(i) => (m[i].frame, true),
        None => (m[first].frame, false),
    })
}

/// A key frame as measured; the badge is scored again once its number is known.
struct Key {
    frame: u32,
    logo: f32,
    badge: Gray,
}

fn score(t: &Template, g: &Gray) -> f32 {
    // A flat region cannot show the graphic.
    t.score(g).unwrap_or(0.0)
}

fn clock(seconds: f64) -> String {
    let cs = (seconds.max(0.0) * 100.0).round() as u64;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
}

fn detect(cx: &Context) -> Result<Found, String> {
    let index = cx.index;
    let templates = Template::from_bytes(LOGO_TEMPLATE).zip(Template::from_bytes(RING_TEMPLATE));
    let Some((logo, ring)) = templates else {
        return Err("the OzoneTV templates are damaged".to_owned());
    };
    let len = index.len();
    let mut keys: Vec<Key> = Vec::new();
    frames::scan(cx, What::KeyFrames, &[LOGO, BADGE], &mut |mut p: Picture| {
        cx.report(0, 700, p.frame as f64 / len.max(1) as f64);
        if let (Some(badge), Some(crop)) = (p.crops.pop(), p.crops.pop()) {
            keys.push(Key { frame: p.frame, logo: score(&logo, &crop), badge });
        }
    })?;

    let with_logo: Vec<&Key> = keys.iter().filter(|k| k.logo >= PRESENT).collect();
    if with_logo.len() < MIN_LOGO_KEYS.max(keys.len() / LOGO_SHARE) {
        return Ok(Found { parts: Vec::new(), notes: vec![tr("The OZONE logo was not found in this recording").to_owned()] });
    }
    // The ring alone finds the badge whatever its number is; the number is then learned.
    let ringed: Vec<&Gray> = with_logo.iter().filter(|k| score(&ring, &k.badge) >= PRESENT).map(|k| &k.badge).collect();
    let rated = ringed.len() as f32 >= RATED_SHARE * with_logo.len() as f32;
    let step = ringed.len().div_ceil(LEARN).max(1);
    let badge = rated.then(|| Template::learn(&ringed.iter().step_by(step).copied().collect::<Vec<_>>())).flatten().unwrap_or_else(|| ring.clone());

    let samples: Vec<Sample> = keys
        .iter()
        .map(|k| Sample { time: index.time(k.frame), logo: k.logo >= PRESENT, badge: score(&badge, &k.badge) >= PRESENT })
        .collect();
    drop(keys);
    let rough = rough_breaks(&samples, index.end_time(), rated);

    let mut found = Found::default();
    if !rated {
        found.notes.push(tr("No age rating badge was found, so only the stretches without the OZONE logo are marked: please check the result").to_owned());
    }
    let per_second = 1.0 / index.frame_duration();
    // Every frame from `from` to `to` seconds.
    let window = |from: f64, to: f64| -> Result<Vec<Measure>, String> {
        let range = index.frame_at(from.max(0.0))..index.frame_at(to).saturating_add(1).min(len);
        let mut out = Vec::new();
        let mut before: Option<Gray> = None;
        frames::scan(cx, What::Range(range), &[LOGO, BADGE], &mut |p| {
            let (Some(l), Some(b)) = (p.crops.first(), p.crops.get(1)) else { return };
            let change = before.as_ref().map_or(0.0, |s| p.small.difference(s));
            out.push(Measure { frame: p.frame, logo: score(&logo, l), badge: score(&badge, b), change });
            before = Some(p.small);
        })?;
        Ok(out)
    };
    // The exact frame of the boundary near the rough time `t`, and whether a cut was found there.
    let refine = |edge: Edge| -> Result<(u32, bool), String> {
        let found = match edge {
            Edge::Start(t) => break_start(&window(t - AROUND, t + SEARCH)?, rated, (CUT_WAIT * per_second) as usize).map(|f| (f, t)),
            // The graphics can be hard to see on the first bright pictures of the programme, so
            // the search starts well inside the break.
            Edge::End(t, after) => break_end(&window((t - SEARCH).max(after + AROUND), t + AROUND)?, rated, per_second as usize).map(|f| (f, t)),
        };
        let (Edge::Start(t) | Edge::End(t, _)) = edge;
        Ok(found.map_or((index.frame_at(t), false), |f| f.0))
    };
    let edges: Vec<Edge> = rough
        .iter()
        .flat_map(|r| [r.after.map(Edge::Start), r.until.map(|t| Edge::End(t, r.after.unwrap_or(0.0)))])
        .flatten()
        .collect();
    let mut exact = Vec::with_capacity(edges.len());
    for group in edges.chunks(AT_ONCE) {
        let done: Vec<Result<(u32, bool), String>> = std::thread::scope(|scope| {
            let threads: Vec<_> = group.iter().map(|&edge| scope.spawn(move || refine(edge))).collect();
            threads.into_iter().map(|t| t.join().unwrap_or_else(|_| Err("the detection stopped unexpectedly".to_owned()))).collect()
        });
        for result in done {
            exact.push(result?);
        }
        cx.report(700, 1000, exact.len() as f64 / edges.len() as f64);
    }
    let mut exact = exact.into_iter();
    let mut take = || {
        let (frame, sure) = exact.next().unwrap_or((0, true));
        if !sure {
            found.notes.push(trf!("No clear picture cut at {time}: please check this boundary", time = clock(index.time(frame))));
        }
        frame
    };
    let mut parts = Vec::new();
    for r in &rough {
        let start = r.after.map_or(0, |_| take());
        let end = r.until.map_or(len, |_| take());
        if start < end {
            parts.push((start, end));
        }
    }
    found.parts = parts;
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Samples every second from a script of (seconds, logo, badge).
    fn track(script: &[(u32, (bool, bool))]) -> (Vec<Sample>, f64) {
        let mut out = Vec::new();
        for &(seconds, (logo, badge)) in script {
            for _ in 0..seconds {
                out.push(Sample { time: out.len() as f64, logo, badge });
            }
        }
        let end = out.len() as f64;
        (out, end)
    }

    const PROGRAMME: (bool, bool) = (true, true);
    const ADVERT: (bool, bool) = (false, true);
    const PROMO: (bool, bool) = (true, false);

    fn rough(script: &[(u32, (bool, bool))], rated: bool) -> Vec<(Option<f64>, Option<f64>)> {
        let (s, end) = track(script);
        rough_breaks(&s, end, rated).iter().map(|r| (r.after, r.until)).collect()
    }

    #[test]
    fn dropouts_are_not_breaks() {
        let script = [(600, PROGRAMME), (30, PROMO), (5, PROGRAMME), (30, ADVERT), (600, PROGRAMME)];
        assert_eq!(rough(&script, true), []);
    }

    #[test]
    fn a_break_in_the_middle_with_a_blip() {
        let script = [(600, PROGRAMME), (60, PROMO), (300, ADVERT), (10, PROGRAMME), (100, PROMO), (600, PROGRAMME)];
        assert_eq!(rough(&script, true), [(Some(599.0), Some(1070.0))]);
    }

    #[test]
    fn breaks_at_the_start_and_the_end() {
        let script = [(8, ADVERT), (600, PROGRAMME), (400, ADVERT)];
        assert_eq!(rough(&script, true), [(None, Some(8.0)), (Some(607.0), None)]);
        // A hidden badge at the edge of the recording is no break.
        assert_eq!(rough(&[(8, PROMO), (600, PROGRAMME)], true), []);
        assert_eq!(rough(&[(40, PROMO), (600, PROGRAMME)], true), [(None, Some(40.0))]);
        assert_eq!(rough(&[(600, ADVERT)], true), [(None, None)]);
    }

    #[test]
    fn without_a_badge_only_the_logo_counts() {
        let script = [(600, PROMO), (300, ADVERT), (600, PROMO)];
        assert_eq!(rough(&script, false), [(Some(599.0), Some(900.0))]);
    }

    /// (frames, logo, badge, change of the first of them)
    fn frames_of(script: &[(u32, f32, f32, f32)]) -> Vec<Measure> {
        let mut out = Vec::new();
        for &(n, logo, badge, change) in script {
            for i in 0..n {
                out.push(Measure { frame: out.len() as u32, logo, badge, change: if i == 0 { change } else { 2.0 } });
            }
        }
        out
    }

    #[test]
    fn starts_at_the_cut_after_the_fade() {
        // A cut inside the programme, the fade, a cut.
        let m = frames_of(&[(20, 1.0, 1.0, 0.0), (20, 1.0, 1.0, 90.0), (3, 1.0, 0.4, 3.0), (3, 1.0, 0.05, 3.0), (30, -0.7, 0.0, 200.0)]);
        assert_eq!(break_start(&m, true, 75), Some((46, true)));
        // No cut: where the badge is gone.
        let m = frames_of(&[(20, 1.0, 1.0, 0.0), (30, 1.0, 0.0, 2.0)]);
        assert_eq!(break_start(&m, true, 75), Some((20, false)));
    }

    #[test]
    fn ends_at_the_cut_where_the_graphics_appear() {
        // A rating card with the logo, then the badge fades in after the cut.
        let m = frames_of(&[(40, 1.0, 0.0, 90.0), (3, 1.0, 0.3, 200.0), (40, 1.0, 0.9, 10.0)]);
        assert_eq!(break_end(&m, true, 25), Some((40, true)));
        // Hard to see again shortly after: the first solid stretch still counts.
        let m = frames_of(&[(40, -0.7, 0.8, 0.0), (35, 1.0, 0.8, 220.0), (100, 0.1, 0.8, 70.0), (40, 1.0, 0.9, 80.0)]);
        assert_eq!(break_end(&m, true, 25), Some((40, true)));
        // A few frames with both are not the programme.
        let m = frames_of(&[(10, 1.0, 0.0, 0.0), (5, 1.0, 0.9, 50.0), (10, 1.0, 0.0, 50.0), (40, 1.0, 0.9, 100.0)]);
        assert_eq!(break_end(&m, true, 25), Some((25, true)));
    }

    #[test]
    fn a_cut_stands_out_from_its_neighbours() {
        let m = frames_of(&[(5, 1.0, 1.0, 0.0), (1, 1.0, 1.0, 40.0), (1, 1.0, 1.0, 35.0), (5, 1.0, 1.0, 200.0)]);
        assert!(!hard_cut(&m, 5) && !hard_cut(&m, 6) && hard_cut(&m, 7));
    }

    #[test]
    fn times_for_notes() {
        assert_eq!(clock(3947.6), "1:05:47.60");
    }

    // --- with the real recordings ---

    use crate::config::VideoDecoding;
    use crate::ffmpeg::{self, Tools};
    use crate::index::Index;
    use crate::media::MediaInfo;
    use std::sync::atomic::{AtomicBool, AtomicU32};

    /// How far a boundary may be from the expected time.
    const TOLERANCE: f64 = 1.5;

    fn open(var: &str) -> Option<(Tools, MediaInfo, Index)> {
        let path = std::env::var_os(var)?;
        let tools = ffmpeg::locate(crate::config::ToolsMode::Auto, "").expect("ffmpeg");
        let media = crate::media::probe(&tools, path.as_ref()).expect("probe");
        let index = crate::index::load_or_build(&tools, &media, &AtomicU32::new(0), &AtomicBool::new(false)).expect("index");
        Some((tools, media, index))
    }

    fn check(var: &str, expected: &[(f64, f64)]) {
        let Some((tools, media, index)) = open(var) else {
            eprintln!("{var} not set");
            return;
        };
        let (progress, cancel) = (AtomicU32::new(0), AtomicBool::new(false));
        let cx = Context { tools: &tools, media: &media, index: &index, decoding: VideoDecoding::Cpu, progress: &progress, cancel: &cancel };
        let began = std::time::Instant::now();
        let found = OzoneTv.detect(&cx).expect("detection");
        eprintln!("{var}: {:.1} s; notes {:?}", began.elapsed().as_secs_f64(), found.notes);
        let time = |n: u32| if n >= index.len() { index.end_time() } else { index.time(n) };
        for (i, &(a, b)) in found.parts.iter().enumerate() {
            let want = expected.get(i).copied().unwrap_or((f64::NAN, f64::NAN));
            let start = if a == 0 { 0.0 } else { time(a) };
            eprintln!("  frames {a}..{b}  {start:.3} - {:.3}  error {:+.3} {:+.3}", time(b), start - want.0, time(b) - want.1);
        }
        assert_eq!(found.parts.len(), expected.len());
        for (&(a, b), &(from, to)) in found.parts.iter().zip(expected) {
            let start = if a == 0 { 0.0 } else { time(a) };
            assert!((start - from).abs() <= TOLERANCE && (time(b) - to).abs() <= TOLERANCE, "{start} - {} is not {from} - {to}", time(b));
        }
    }

    /// Any file in HDCUT_TEST_FILE: prints what is found.
    #[test]
    #[ignore = "needs a file in HDCUT_TEST_FILE"]
    fn any_recording() {
        let Some((tools, media, index)) = open("HDCUT_TEST_FILE") else { return };
        let (progress, cancel) = (AtomicU32::new(0), AtomicBool::new(false));
        let cx = Context { tools: &tools, media: &media, index: &index, decoding: VideoDecoding::Cpu, progress: &progress, cancel: &cancel };
        let found = OzoneTv.detect(&cx).expect("detection");
        for &(a, b) in &found.parts {
            eprintln!("  frames {a}..{b}  {:.3} - {:.3} of {}", index.time(a), if b >= index.len() { index.end_time() } else { index.time(b) }, index.len());
        }
        eprintln!("notes {:?}", found.notes);
    }

    #[test]
    #[ignore = "needs the recording in HDCUT_TEST_TS1"]
    fn first_recording() {
        check("HDCUT_TEST_TS1", &[(0.0, 315.20), (1496.12, 2097.12), (3287.16, 3917.16)]);
    }

    #[test]
    #[ignore = "needs the recording in HDCUT_TEST_TS2"]
    fn second_recording() {
        check("HDCUT_TEST_TS2", &[(0.0, 317.64), (1582.80, 2194.80), (3353.60, 3947.60)]);
    }

    /// Writes assets/detect/ozone_logo.bin and ozone_badge_ring.bin from the first recording: the
    /// median gradients of every twelfth key frame of its programme.
    #[test]
    #[ignore = "writes the templates, needs HDCUT_TEST_TS1"]
    fn make_templates() {
        let Some((tools, media, index)) = open("HDCUT_TEST_TS1") else { return };
        let (progress, cancel) = (AtomicU32::new(0), AtomicBool::new(false));
        let cx = Context { tools: &tools, media: &media, index: &index, decoding: VideoDecoding::Cpu, progress: &progress, cancel: &cancel };
        let breaks = [(0.0, 315.2), (1496.12, 2097.12), (3287.16, 3917.16)];
        let (mut logos, mut badges) = (Vec::new(), Vec::new());
        let mut n = 0;
        frames::scan(&cx, What::KeyFrames, &[LOGO, BADGE], &mut |mut p| {
            let t = index.time(p.frame);
            if breaks.iter().any(|&(a, b)| t >= a - 0.01 && t < b - 0.01) {
                return;
            }
            n += 1;
            if n % 12 == 0
                && let (Some(badge), Some(logo)) = (p.crops.pop(), p.crops.pop())
            {
                badges.push(badge);
                logos.push(logo);
            }
        })
        .unwrap();
        let logo = Template::learn(&logos.iter().collect::<Vec<_>>()).unwrap();
        // The ring is around (51, 50) of the crop, the number inside 23 pixels of it.
        let ring = Template::learn(&badges.iter().collect::<Vec<_>>())
            .unwrap()
            .restrict(|x, y| (25.0..=42.0).contains(&(x as f32 - 51.0).hypot(y as f32 - 50.0)))
            .unwrap();
        eprintln!("{} pictures, logo {} points, ring {} points", logos.len(), logo.points(), ring.points());
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/detect");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("ozone_logo.bin"), logo.to_bytes()).unwrap();
        std::fs::write(dir.join("ozone_badge_ring.bin"), ring.to_bytes()).unwrap();
    }
}
