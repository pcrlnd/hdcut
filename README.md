[![builds](https://img.shields.io/github/actions/workflow/status/pcrlnd/hdcut/build.yaml?logo=github&style=flat-square)](https://github.com/pcrlnd/hdcut/actions/workflows/build.yaml)
[![github_release](https://img.shields.io/github/v/release/pcrlnd/hdcut?logo=github&color=70920c&style=flat-square)](https://github.com/pcrlnd/hdcut/releases)
[![license](https://img.shields.io/github/license/pcrlnd/hdcut?color=blueviolet&style=flat-square)](https://github.com/pcrlnd/hdcut/blob/main/LICENSE)
[![name](https://img.shields.io/badge/platform-win%20%7C%20linux%20%7C%20osx-eeeeee?style=flat-square)](https://github.com/pcrlnd/hdcut)
<hr>

<p align="center"><img src="assets/icon-256.png" width="128" alt="hdcut icon"></p>

# hdcut

Cut parts out of mp4, mkv and ts recordings frame by frame: mark them on the timeline (by hand or with commercial detection), check the result in the preview, and export. Only the frames around the cuts are re-encoded, the rest is copied.

![img](assets/image.webp)

## Install

Windows (PowerShell):

```powershell
irm https://pcro.land/hdcut.ps1 | iex
```

Linux / macOS:

```sh
curl -fsSL https://pcro.land/hdcut | sh
```

Options, install locations and manual downloads: [docs/install.md](docs/install.md).

## What it does

- opens mp4, mkv and ts recordings and seeks to the exact frame
- marks parts for removal: they stay on the timeline and are only left out of the export
- or marks what to keep instead, and switches between the two without changing the result
- plays a few seconds around every cut, one after the other, to check them
- re-encodes only what a cut requires (from the preceding I frame up to the next one where a cut falls between P or B frames), copies everything else, and shows which frames will be re-encoded
- detects commercials with a general detector (modelled on [Comskip](https://github.com/erikkaashoek/Comskip)) or a TV network specific one (OzoneTV), and lets you fine-tune the result
- shows the picture in a built-in preview or in mpv, started and controlled by hdcut
- plays marked parts with a "removed" label or jumps over them
- exports to the source's container, mkv, mp4 or ts, all of it or only some segments (for example one file per episode); what runs to the end of the recording is left out unless asked for
- exports from the command line without a window, with commercial detection or a saved project
- saves the work as a `.hdcut` project file to continue later

[Manual](docs/manual.md) · [Install](docs/install.md) · [Configuration](docs/configuration.md) · [Changelog](changelog.md)

## Languages and fonts

The language is set in View > Language, the font in View > Font. A font that does not support the chosen language is greyed out.

| Languages | Inter + JetBrains Mono | IBM Plex | Geist | Fira | egui default | System default |
|---|---|---|---|---|---|---|
| English, Catalan, Czech, German, Spanish (Spain), Spanish (Latin America), French, Hungarian, Italian, Polish, Portuguese (Brazil), Romanian, Slovak, Turkish | ✅ | ✅ | ✅ | ✅ | ✅ | ✅ |
| Russian, Ukrainian | ✅ | ❌ | ❌ | ❌ | ✅ | ✅ |
| Vietnamese | ✅ | ❌ | ❌ | ❌ | ❌ | ✅ |
| Japanese, Korean, Chinese (Simplified), Chinese (Traditional) | ✅ * | ❌ | ❌ | ❌ | ❌ | ✅ * |

\* The Japanese, Korean and Chinese characters come from the bundled Noto Sans fonts.

## Credits

- Commercial detection methods inspired by [Comskip](https://github.com/erikkaashoek/Comskip) by Erik Kaashoek.
- Icons: [Lucide](https://lucide.dev)
- Flags: [flag-icons](https://github.com/lipis/flag-icons)
- Fonts: Fira Sans, Fira Code, IBM Plex, Inter, JetBrains Mono, Geist, Noto Sans CJK
