# Commercial detectors

"Detect commercials" offers one general detector and one detector per TV network. A network detector
uses what that channel does during its breaks, which is far more reliable than guessing. Detection
only proposes parts to remove: they are marked on the timeline and can be adjusted before the export.

| Detector | id | A break is |
| --- | --- | --- |
| General | `general` | found from black frames, silences, the logo and more (the Comskip method) |
| OzoneTV | `ozonetv` | where the OZONE logo or the age rating badge is missing |

## OzoneTV

| | OZONE logo (top right) | age rating badge (bottom right) |
| --- | --- | --- |
| Programme | yes | yes |
| Adverts | no | yes |
| Trailers, idents, rating cards | yes | no |

- The key frames give the rough breaks. A stretch without both graphics shorter than 50 s is a
  picture that hides them, not a break.
- Around each boundary every frame is decoded, and the boundary snaps to the nearest hard cut.
  Expect it within about a second of where you would put it.
- The number in the badge is learned from the file, so every rating works.
- A programme without a rating has no badge. Then only the missing logo counts, trailers that carry
  the logo stay in the programme, and a note asks you to check the result.
- Other picture sizes work: the regions are given for 1920x1080 and scaled to the file.
- A recording of two hours takes a few minutes, mostly for decoding.

## Adding a network

A detector is one file in `src/detect/networks/`, a `pub mod` line in `networks/mod.rs` and one line
in `all()` in `src/detect/mod.rs`. The order of `all()` is the order of the dropdown.

```rust
pub trait Detector: Sync {
    fn id(&self) -> &'static str;          // stable, saved in the settings
    fn name(&self) -> &'static str;        // shown in the dropdown
    fn description(&self) -> &'static str; // the tooltip, translated with tr()
    fn detect(&self, cx: &Context) -> Result<Found, String>;
}
```

`Found` holds `parts`, the frames to remove as `(start, end)` pairs (end not included, sorted, not
overlapping), and `notes`, translated remarks for the user. `detect` runs on its own thread. `cx`
has the file (`media`, `index`), ffmpeg (`tools`) and the `progress` (0 to 1000) and `cancel` flags.
`cx.report(from, to, fraction)` moves the progress, `cx.check_cancel()?` stops when the user cancels.

All positions are frame numbers of the index. `index.time(n)` and `index.frame_at(seconds)` convert.

### Signals

| Signal | How | Module |
| --- | --- | --- |
| Logo, rating badge, other fixed graphics | crop the region, compare with a template | `frames`, `overlay` |
| Black or one-colour frames | `Picture::small`, its mean and spread | `frames` |
| Hard cuts | `Gray::difference` of neighbouring `small` pictures | `frames` |
| Aspect ratio | black bars at the edges of `small` | `frames` |
| Audio channel count over time | `sound::analyse(cx, stream, from, to)?.channels` | `sound` |
| Silence | `sound::silences` of the volume per frame | `sound` |

`frames::scan` decodes `What::KeyFrames` (fast, about one picture or two per second, several ffmpeg
processes), `What::Range(a..b)` or `What::All`. Every picture comes with its exact frame number.
Decoding everything takes minutes, so look at the key frames first and then at short ranges.

A template is learned from pictures that show the graphic, `Template::learn`, and can be embedded in
the program with `to_bytes` and `include_bytes!` (put it in `assets/detect/`). `score` returns
`None` where the region is flat, for example white: the graphic may be there and invisible.

### Example

An imaginary network broadcasts its programme in 5.1 and its adverts in 2.0. This needs no pictures.
Save it as `src/detect/networks/example.rs`:

```rust
//! Example TV: the programme is 5.1, the adverts are 2.0.

use crate::detect::{Context, Detector, Found, sound};
use crate::i18n::tr;

/// A shorter stretch in stereo is no break.
const MIN_BREAK: f64 = 60.0;

pub struct ExampleTv;

impl Detector for ExampleTv {
    fn id(&self) -> &'static str {
        "exampletv"
    }

    fn name(&self) -> &'static str {
        "Example TV"
    }

    fn description(&self) -> &'static str {
        tr("Breaks are where the sound changes from 5.1 to stereo")
    }

    fn detect(&self, cx: &Context) -> Result<Found, String> {
        // The first audio stream, the whole progress bar.
        let sound = sound::analyse(cx, 0, 0, 1000)?;
        cx.check_cancel()?;
        Ok(Found { parts: stereo_parts(&sound.channels, cx.index.len(), MIN_BREAK / cx.index.frame_duration()), notes: Vec::new() })
    }
}

/// `changes` are (first frame, channel count), ascending.
fn stereo_parts(changes: &[(u32, u32)], len: u32, min_frames: f64) -> Vec<(u32, u32)> {
    changes
        .iter()
        .enumerate()
        .filter(|(_, c)| c.1 == 2)
        .map(|(i, c)| (c.0, changes.get(i + 1).map_or(len, |next| next.0)))
        .filter(|(start, end)| f64::from(end - start) >= min_frames)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_stereo_is_no_break() {
        let changes = [(0, 6), (100, 2), (110, 6), (500, 2)];
        assert_eq!(stereo_parts(&changes, 900, 50.0), [(500, 900)]);
    }
}
```

Then register it:

```rust
// src/detect/networks/mod.rs
pub mod example;

// src/detect/mod.rs
pub fn all() -> &'static [&'static dyn Detector] {
    &[&general::General, &networks::ozone::OzoneTv, &networks::example::ExampleTv]
}
```

Audio changes rarely fall on the exact cut of the picture. To snap a boundary to the picture, scan a
second or two around it and take the frame with the largest difference to the one before it.

## Testing

- Keep the decisions in functions that take plain values (scores, channel counts) and test them with
  made-up tracks: dropouts, fades, a recording that starts or ends inside a break.
- Test against real recordings in `#[ignore]`d tests that read the path from an environment variable
  and compare the found times with times you noted by hand.

```sh
HDCUT_TEST_TS1=/path/to/S07E01.ts HDCUT_TEST_TS2=/path/to/S07E02.ts \
    cargo test --release -- --ignored --test-threads=1 --nocapture ozone::tests::first_recording ozone::tests::second_recording
```

The OzoneTV templates were made from the first of these recordings with
`cargo test --release make_templates -- --ignored` and `HDCUT_TEST_TS1` set.
