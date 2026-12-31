//! The ffmpeg options that encode pieces like the source: closed, without B pictures, so that
//! decode order is display order.

use crate::media::VideoInfo;

fn x264_profile(profile: &str) -> Option<&'static str> {
    Some(match profile {
        "Constrained Baseline" | "Baseline" => "baseline",
        "Main" => "main",
        "High" => "high",
        "High 10" => "high10",
        "High 4:2:2" => "high422",
        "High 4:4:4 Predictive" => "high444",
        _ => return None,
    })
}

/// The video filter after `select`, when one is needed.
pub fn filter(video: &VideoInfo) -> Option<String> {
    video.interlaced.then(|| format!("setfield={}", if video.top_field_first { "tff" } else { "bff" }))
}

/// The encoder and its options. `quality` is CRF-like (lower is better); `id` is the parameter
/// set id the source does not use (H.264).
pub fn args(video: &VideoInfo, quality: f32, id: u32) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut push = |k: &str, v: String| {
        a.push(k.to_owned());
        a.push(v);
    };
    match video.codec.as_str() {
        "h264" => {
            push("-c:v", "libx264".into());
            push("-preset", "medium".into());
            // CRF 0 is lossless, which x264 refuses in the Main and High profiles.
            push("-crf", format!("{:.1}", quality.max(1.0)));
            if let Some(p) = x264_profile(&video.profile) {
                push("-profile:v", p.into());
            }
            let mut params = format!("bframes=0:ref=3:sps-id={id}:scenecut=0:keyint=infinite:open-gop=0");
            if video.interlaced {
                push("-flags", "+ildct+ilme".into());
                params.push_str(if video.top_field_first { ":tff=1" } else { ":bff=1" });
            }
            push("-x264-params", params);
        }
        "hevc" => {
            push("-c:v", "libx265".into());
            push("-preset", "fast".into());
            push("-crf", format!("{quality:.1}"));
            push("-x265-params", "bframes=0:scenecut=0:keyint=-1:open-gop=0:repeat-headers=1:ref=3:log-level=error".into());
        }
        _ => {
            push("-c:v", "mpeg2video".into());
            // The quantiser scale that looks like the CRF of the other encoders.
            push("-qscale:v", format!("{}", (((quality - 6.0) / 5.0).round() as i32).clamp(1, 31)));
            push("-qmin", "1".into());
            push("-bf", "0".into());
            push("-g", "600".into());
            push("-intra_vlc", "1".into());
            if video.interlaced {
                push("-flags", "+ildct+ilme".into());
            }
        }
    }
    if !video.pix_fmt.is_empty() {
        push("-pix_fmt", video.pix_fmt.clone());
    }
    for (key, value) in [
        ("-colorspace", &video.matrix),
        ("-color_trc", &video.transfer),
        ("-color_primaries", &video.primaries),
        ("-color_range", &video.range),
    ] {
        if !value.is_empty() && value != "unspecified" {
            push(key, value.clone());
        }
    }
    a
}
