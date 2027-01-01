//! What the final ffmpeg needs for everything but the video: the expressions that drop the
//! removed packets and move the others, the chapters and which streams the target can hold.

use std::fmt::Write as _;
use crate::media::{Chapter, Container};

/// A stretch of the source that stays, in seconds from the container start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub from: f64,
    pub to: f64,
    /// Subtracted from a time stamp inside to get the output time.
    pub shift: f64,
    /// The file position of the jump of the recording's clock before the stretch, and the
    /// first time after it.
    pub after: Option<Jump>,
    /// The same for the jump behind it, with the last time before it.
    pub before: Option<Jump>,
}

/// Where the clock jumps the same time can stand for two places: the file position tells.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Jump {
    pub pos: i64,
    pub time: f64,
    /// Bytes after `pos` in which packets from before the jump may still come.
    pub tail: i64,
}

/// Seconds around a jump within which the tail's packets are told apart by their time.
const TAIL: f64 = 2.0;

/// An end that stands for "to the end of the file".
pub const OPEN: f64 = 1e9;
pub const WRAP_SECONDS: f64 = 8_589_934_592.0 / 90000.0;

/// `a+b+...` as a balanced tree, so that the expression parser's depth stays small.
pub fn sum(terms: &[String]) -> String {
    match terms {
        [] => "0".to_owned(),
        [one] => one.clone(),
        _ => {
            let (a, b) = terms.split_at(terms.len() / 2);
            format!("({}+{})", sum(a), sum(b))
        }
    }
}

/// The packet's place (`at` seconds) folded into one turn of the 33 bit clock.
fn fold(at: &str, wraps: bool) -> String {
    if wraps { format!("st(0,mod({at}+3600,{WRAP_SECONDS:.6})-3600)") } else { format!("st(0,{at})") }
}

/// Keeps the packet's byte position in `ld(2)` when a span asks for it. The second frame of a
/// PES packet has none (-1): it lies where the one before it does.
fn place(spans: &[Span], fold: String, pos: &str) -> String {
    if spans.iter().all(|s| s.after.is_none() && s.before.is_none()) {
        return fold;
    }
    format!("{fold}+0*st(2,if(gte({pos},0),{pos},ld(2)))")
}

fn inside(s: &Span) -> String {
    let pos = "ld(2)";
    let mut out = format!("gte(ld(0),{:.6})*lt(ld(0),{:.6})", s.from, s.to);
    if let Some(j) = s.after {
        let _ = write!(
            out,
            "*gte({pos},{})*max(gte({pos},{}),lt(ld(0),{:.6}))",
            j.pos,
            j.pos + j.tail,
            j.time + TAIL
        );
    }
    if let Some(j) = s.before {
        let _ = write!(out, "*max(lt({pos},{}),lt({pos},{})*gte(ld(0),{:.6}))", j.pos, j.pos + j.tail, j.time - TAIL);
    }
    out
}

/// The noise filter's `drop`: not zero for a packet whose middle lies in no span.
pub fn drop_expression(spans: &[Span], wraps: bool) -> String {
    let terms: Vec<String> = spans.iter().map(inside).collect();
    format!("{};not({})", place(spans, fold("(pts+duration/2)*tb", wraps), "pos"), sum(&terms))
}

fn shift_of(spans: &[Span], at: &str, wraps: bool) -> String {
    let terms: Vec<String> =
        spans.iter().filter(|s| s.shift != 0.0).map(|s| format!("{}*{:.6}", inside(s), s.shift)).collect();
    format!("{};{}", place(spans, fold(at, wraps), "POS"), sum(&terms))
}

/// The setts options of the audio and subtitle packets.
pub fn shift_filter(spans: &[Span], wraps: bool) -> String {
    let shift = shift_of(spans, "(PTS+DURATION/2)*TB", wraps);
    // `ld(1)` holds the shift in whole ticks, so that joined packets touch.
    let mut shift = shift.split_once(';').map_or_else(|| "st(1,0)".to_owned(), |(f, s)| format!("{f};st(1,round(({s})/TB))"));
    if wraps {
        // ffmpeg adds a turn of the clock to times far before the first one: the output time is folded too.
        let _ = write!(shift, ";st(1,ld(1)+round(floor((PTS*TB-ld(1)*TB+3600)/{WRAP_SECONDS:.6})*{WRAP_SECONDS:.6}/TB))");
    }
    format!("setts=pts='{shift};PTS-ld(1)':dts='{shift};DTS-ld(1)'")
}

/// The setts options of the video: the same moves, the decode time out of the duration the
/// block came with (less `bias` seconds), and the frame's own duration.
pub fn video_filter(spans: &[Span], bias: f64, frame: f64) -> String {
    let shift = shift_of(spans, "PTS*TB", false);
    let shift = shift.split_once(';').map_or_else(|| "st(1,0)".to_owned(), |(f, s)| format!("{f};st(1,({s})/TB)"));
    format!(
        "setts=pts='{shift};PTS-ld(1)':dts='{shift};PTS-ld(1)-(DURATION-{bias:.9}/TB)':duration='{frame:.12}/TB'"
    )
}

fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if matches!(c, '=' | ';' | '#' | '\\' | '\n') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The chapters that are left as an ffmetadata file, `None` when there are none. `start` is the
/// container start, `end` the length of the source.
pub fn chapters(chapters: &[Chapter], spans: &[Span], start: f64, end: f64) -> Option<String> {
    let mut out = String::from(";FFMETADATA1\n");
    let mut any = false;
    for c in chapters {
        let (a, b) = (c.start - start, (c.end - start).min(end));
        // What is left of the chapter: from its first to its last kept moment.
        let kept: Vec<(f64, f64)> = spans
            .iter()
            .filter(|s| s.from < b && s.to > a)
            .filter_map(|s| {
                let from = a.max(s.from);
                let to = b.min(s.to);
                (to - from > 0.001).then(|| (from - s.shift, to - s.shift))
            })
            .collect();
        let (Some(first), Some(last)) = (kept.first(), kept.last()) else { continue };
        any = true;
        out.push_str(&format!(
            "[CHAPTER]\nTIMEBASE=1/1000\nSTART={}\nEND={}\ntitle={}\n",
            (first.0.max(0.0) * 1000.0).round() as i64,
            (last.1.max(0.0) * 1000.0).round() as i64,
            escape(&c.title)
        ));
    }
    any.then_some(out)
}

/// What is done with an audio or subtitle stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    Copy,
    /// Text subtitles written in another form, without loss.
    Text,
    Leave,
}

pub fn fit(target: Container, subtitle: bool, codec: &str) -> Fit {
    let holds: &[&str] = match (target, subtitle) {
        (Container::Mp4, false) => &["aac", "mp3", "mp2", "ac3", "eac3", "opus", "flac", "alac", "dts"],
        (Container::Mp4, true) => &["mov_text", "dvd_subtitle"],
        (Container::Ts, false) => &["aac", "aac_latm", "mp3", "mp2", "mp1", "ac3", "eac3", "dts", "opus", "truehd"],
        (Container::Ts, true) => &["dvb_subtitle", "dvb_teletext"],
        (Container::Mkv, _) => {
            return if codec == "mov_text" { Fit::Text } else { Fit::Copy };
        }
    };
    if holds.contains(&codec) { Fit::Copy } else { Fit::Leave }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_are_balanced() {
        let terms: Vec<String> = (0..200).map(|i| i.to_string()).collect();
        let s = sum(&terms);
        let mut depth = 0;
        let mut most = 0;
        for c in s.chars() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            most = most.max(depth);
        }
        assert!(most <= 8, "{most}");
        assert_eq!(sum(&[]), "0");
    }

    #[test]
    fn chapters_move_and_vanish() {
        let spans = [Span { from: 0.0, to: 10.0, shift: 0.0, after: None, before: None }, Span { from: 20.0, to: OPEN, shift: 10.0, after: None, before: None }];
        let c = |start, end, title: &str| Chapter { start, end, title: title.into() };
        let text = chapters(&[c(1.0, 12.0, "a=b"), c(12.0, 18.0, "gone"), c(15.0, 30.0, "late")], &spans, 1.0, 100.0).unwrap();
        assert!(text.contains("START=0\nEND=10000\ntitle=a\\=b"), "{text}");
        assert!(!text.contains("gone"));
        assert!(text.contains("START=10000\nEND=19000\ntitle=late"), "{text}");
        assert!(chapters(&[c(12.0, 18.0, "x")], &spans, 0.0, 100.0).is_none());
    }

    #[test]
    fn what_a_container_holds() {
        assert_eq!(fit(Container::Mp4, true, "dvb_teletext"), Fit::Leave);
        assert_eq!(fit(Container::Mp4, false, "pcm_s16le"), Fit::Leave);
        assert_eq!(fit(Container::Mkv, false, "pcm_s16le"), Fit::Copy);
        assert_eq!(fit(Container::Mkv, true, "mov_text"), Fit::Text);
        assert_eq!(fit(Container::Ts, true, "dvb_teletext"), Fit::Copy);
    }
}
