//! What is in a file: the container and its streams, read with ffprobe.

#![allow(dead_code)]

use crate::ffmpeg::{self, Tools};
use crate::i18n::{tr, trf};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Container {
    Mp4,
    Mkv,
    Ts,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaInfo {
    pub path: PathBuf,
    pub size: u64,
    /// Modification time, seconds since 1970 (0 when unknown).
    pub modified: u64,
    pub container: Container,
    /// `format.start_time`: every time shown to the user counts from it.
    pub container_start: f64,
    pub duration: f64,
    pub video: VideoInfo,
    pub audio: Vec<AudioInfo>,
    pub subtitles: Vec<SubtitleInfo>,
    pub chapters: Vec<Chapter>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoInfo {
    pub stream_index: usize,
    /// The TS pid.
    pub stream_id: Option<u32>,
    pub codec: String,
    pub profile: String,
    pub level: i32,
    pub width: u32,
    pub height: u32,
    pub sar: (u32, u32),
    /// Frames (not fields) per second.
    pub fps: (u32, u32),
    pub time_base: (u32, u32),
    pub interlaced: bool,
    pub top_field_first: bool,
    pub pix_fmt: String,
    pub high_bit_depth: bool,
    pub matrix: String,
    pub transfer: String,
    pub primaries: String,
    pub range: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AudioInfo {
    pub stream_index: usize,
    pub codec: String,
    pub channels: u32,
    pub layout: String,
    pub sample_rate: u32,
    pub time_base: (u32, u32),
    pub language: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SubtitleInfo {
    pub stream_index: usize,
    pub codec: String,
    pub language: String,
    pub title: String,
}

/// A chapter; the times are as the container has them.
#[derive(Clone, Debug, PartialEq)]
pub struct Chapter {
    pub start: f64,
    pub end: f64,
    pub title: String,
}

/// Reads what is in `path`. Runs ffprobe, so call it on a thread.
pub fn probe(tools: &Tools, path: &Path) -> Result<MediaInfo, String> {
    let meta = std::fs::metadata(path).map_err(|e| trf!("Could not read the file: {error}", error = e))?;
    let out = ffmpeg::command(&tools.ffprobe)
        .args(["-v", "error", "-print_format", "json", "-show_format", "-show_streams", "-show_chapters"])
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| trf!("Could not run ffprobe: {error}", error = e))?;
    if !out.status.success() {
        let text = String::from_utf8_lossy(&out.stderr);
        let line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").to_owned();
        return Err(trf!("Could not read the file: {error}", error = line));
    }
    let json: Value = serde_json::from_slice(&out.stdout).map_err(|e| trf!("Could not read the file: {error}", error = e))?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    parse(&json, path, meta.len(), modified)
}

fn text(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) if s != "unknown" => s.clone(),
        _ => String::new(),
    }
}

fn number(v: &Value, key: &str) -> Option<f64> {
    match &v[key] {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    }
    .filter(|x: &f64| x.is_finite())
}

fn ratio(s: &str) -> Option<(u32, u32)> {
    let (a, b) = s.split_once(['/', ':'])?;
    let (a, b) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
    (a > 0 && b > 0).then_some((a, b))
}

const RATES: [(u32, u32); 11] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (48000, 1001),
    (48, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
    (120, 1),
];

/// The frame rate out of ffprobe's two. `r_frame_rate` is the field rate for many interlaced
/// streams, `avg_frame_rate` is inexact for recordings with gaps.
fn frame_rate(avg: Option<(u32, u32)>, r: Option<(u32, u32)>, interlaced: bool) -> (u32, u32) {
    let value = |(a, b): (u32, u32)| a as f64 / b as f64;
    let sane = |x: &(u32, u32)| (1.0..=240.0).contains(&value(*x));
    let avg = avg.filter(sane);
    let r = r.filter(sane);
    let chosen = match (avg, r) {
        (Some(a), Some(r)) => {
            let q = value(r) / value(a);
            if (1.9..2.1).contains(&q) {
                if interlaced || value(r) >= 47.0 { (r.0, r.1 * 2) } else { a }
            } else if (0.97..1.03).contains(&q) {
                r
            } else if interlaced && value(r) >= 47.0 {
                (r.0, r.1 * 2)
            } else {
                a
            }
        }
        (Some(a), None) => a,
        (None, Some(r)) if interlaced && value(r) >= 47.0 => (r.0, r.1 * 2),
        (None, Some(r)) => r,
        (None, None) => (25, 1),
    };
    let v = value(chosen);
    RATES
        .iter()
        .copied()
        .map(|c| (c, (value(c) - v).abs() / v))
        .filter(|(_, d)| *d < 0.0004)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(chosen, |(c, _)| c)
}

fn parse(json: &Value, path: &Path, size: u64, modified: u64) -> Result<MediaInfo, String> {
    let format = &json["format"];
    let name = text(format, "format_name");
    let container = if name.split(',').any(|n| n == "mp4" || n == "mov") {
        Container::Mp4
    } else if name.split(',').any(|n| n == "matroska") {
        Container::Mkv
    } else if name == "mpegts" {
        Container::Ts
    } else {
        return Err(tr("Only mp4, mkv and ts files can be opened").to_owned());
    };
    let empty = Vec::new();
    let streams = json["streams"].as_array().unwrap_or(&empty);
    let mut video = None;
    let mut audio = Vec::new();
    let mut subtitles = Vec::new();
    for s in streams {
        let Some(stream_index) = s["index"].as_u64().map(|i| i as usize) else { continue };
        let tags = &s["tags"];
        match text(s, "codec_type").as_str() {
            "video" if video.is_none() && s["disposition"]["attached_pic"].as_u64() != Some(1) => {
                let width = s["width"].as_u64().unwrap_or(0) as u32;
                let height = s["height"].as_u64().unwrap_or(0) as u32;
                if width == 0 || height == 0 {
                    continue;
                }
                let field_order = text(s, "field_order");
                let interlaced = matches!(field_order.as_str(), "tt" | "bb" | "tb" | "bt");
                let pix_fmt = text(s, "pix_fmt");
                let stream_id = s["id"].as_str().and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok());
                video = Some(VideoInfo {
                    stream_index,
                    stream_id: stream_id.filter(|_| container == Container::Ts),
                    codec: text(s, "codec_name"),
                    profile: text(s, "profile"),
                    level: s["level"].as_i64().unwrap_or(0) as i32,
                    width,
                    height,
                    sar: ratio(&text(s, "sample_aspect_ratio")).unwrap_or((1, 1)),
                    fps: frame_rate(ratio(&text(s, "avg_frame_rate")), ratio(&text(s, "r_frame_rate")), interlaced),
                    time_base: ratio(&text(s, "time_base")).unwrap_or((1, 90000)),
                    interlaced,
                    // tt: top coded and shown first; tb: top coded first, bottom shown first.
                    top_field_first: matches!(field_order.as_str(), "tt" | "bt"),
                    high_bit_depth: ["p9", "p10", "p12", "p14", "p16", "p010", "p012", "p016"].iter().any(|d| pix_fmt.contains(d)),
                    pix_fmt,
                    matrix: text(s, "color_space"),
                    transfer: text(s, "color_transfer"),
                    primaries: text(s, "color_primaries"),
                    range: text(s, "color_range"),
                });
            }
            "audio" => audio.push(AudioInfo {
                stream_index,
                codec: text(s, "codec_name"),
                channels: s["channels"].as_u64().unwrap_or(0) as u32,
                layout: text(s, "channel_layout"),
                sample_rate: number(s, "sample_rate").unwrap_or(0.0) as u32,
                time_base: ratio(&text(s, "time_base")).unwrap_or((1, 90000)),
                language: text(tags, "language"),
                title: text(tags, "title"),
            }),
            "subtitle" => subtitles.push(SubtitleInfo {
                stream_index,
                codec: text(s, "codec_name"),
                language: text(tags, "language"),
                title: text(tags, "title"),
            }),
            _ => {}
        }
    }
    let Some(video) = video else { return Err(tr("The file has no video").to_owned()) };
    let chapters = json["chapters"]
        .as_array()
        .unwrap_or(&empty)
        .iter()
        .filter_map(|c| {
            Some(Chapter { start: number(c, "start_time")?, end: number(c, "end_time")?, title: text(&c["tags"], "title") })
        })
        .collect();
    Ok(MediaInfo {
        path: path.to_owned(),
        size,
        modified,
        container,
        container_start: number(format, "start_time").unwrap_or(0.0),
        duration: number(format, "duration").unwrap_or(0.0),
        video,
        audio,
        subtitles,
        chapters,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frame_rates() {
        assert_eq!(frame_rate(Some((25, 1)), Some((50, 1)), true), (25, 1));
        assert_eq!(frame_rate(Some((25, 1)), Some((25, 1)), true), (25, 1));
        assert_eq!(frame_rate(Some((2997, 125)), Some((24000, 1001)), false), (24000, 1001));
        assert_eq!(frame_rate(Some((50, 1)), Some((50, 1)), false), (50, 1));
        assert_eq!(frame_rate(None, Some((60000, 1001)), true), (30000, 1001));
        assert_eq!(frame_rate(None, Some((90000, 1)), false), (25, 1));
    }

    #[test]
    fn parses_and_rejects() {
        let v = json!({"format": {"format_name": "mpegts", "start_time": "1.400000", "duration": "10.0"}, "streams": [
            {"index": 0, "codec_type": "audio", "codec_name": "mp2", "channels": 2, "sample_rate": "48000"},
            {"index": 1, "codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080, "id": "0x100",
             "field_order": "tt", "r_frame_rate": "25/1", "avg_frame_rate": "25/1", "time_base": "1/90000", "pix_fmt": "yuv420p"}]});
        let m = parse(&v, Path::new("a.ts"), 1, 2).unwrap();
        assert_eq!(m.container, Container::Ts);
        assert_eq!(m.video.stream_index, 1);
        assert_eq!(m.video.stream_id, Some(256));
        assert!(m.video.interlaced && m.video.top_field_first && !m.video.high_bit_depth);
        assert_eq!(m.video.sar, (1, 1));
        assert_eq!(m.audio.len(), 1);
        let avi = json!({"format": {"format_name": "avi"}, "streams": []});
        assert!(parse(&avi, Path::new("a.avi"), 1, 2).is_err());
        let sound = json!({"format": {"format_name": "matroska,webm"}, "streams": [{"index": 0, "codec_type": "audio"}]});
        assert!(parse(&sound, Path::new("a.mkv"), 1, 2).is_err());
    }
}
