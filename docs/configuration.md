# Configuration

Settings are stored in `config.toml` next to the binary; on macOS, when hdcut runs from `hdcut.app`, in `~/Library/Application Support/hdcut/config.toml` (a `config.toml` found next to the binary inside the app is copied there once). Missing keys use the defaults. A file that cannot be read is copied to `config.toml.bak`, the defaults are used and a message says so.

| Key | Description | Default |
| --- | --- | --- |
| `theme` | `system`, `dark` or `light` | `system` |
| `language` | language of the UI: `en`, `ca`, `cs`, `de`, `es`, `es-419`, `fr`, `hu`, `it`, `pl`, `pt-br`, `ro`, `sk`, `tr`, `vi`, `ru`, `uk`, `ja`, `ko`, `zh-hans` or `zh-hant` | `en` |
| `ui_scale` | UI scaling in percent: 80 to 150 in steps of 10 | `100` |
| `font` | `inter-jetbrains`, `ibm-plex`, `geist`, `fira` (bundled font pairs), `egui` (Ubuntu and Hack) or `system` (the system's UI and monospace fonts); a font without the characters of the chosen `language` is greyed out in the menu and Inter + JetBrains Mono is used meanwhile, the choice being kept | `inter-jetbrains` |
| `icons` | Menu and button icons: `colored`, `monochrome` or `none` | `colored` |
| `tools_mode` | How ffmpeg and ffprobe are found (Tools > Tools setup…): `auto` (the tools folder, next to the program, PATH, Homebrew), `manual` (`ffmpeg_path`) or `downloaded` (only the tools folder). A config without it gets `manual` if `ffmpeg_path` is set, else `auto` | `auto` |
| `ffmpeg_path` | Manual mode: the folder of ffmpeg and ffprobe, or ffmpeg's file (remembered in the other modes) | `""` |
| `last_dir` | Last folder used in the open dialog | `""` |
| `window_width` | Window width | `1400.0` |
| `window_height` | Window height | `820.0` |
| `play_volume_db` | Master volume of the playback in dB (-40 to 0; -40 is almost silent); not used by the export | `0.0` |
| `mpv_path` | mpv's file or folder; empty: found automatically (PATH, the registry on Windows, Homebrew and the usual folders) | `""` |
| `video_decoding` | Decoding of the built-in video window: `"gpu"` (the graphics card first, the processor when that fails) or `"cpu"` (the processor only) | `"gpu"` |
| `video_player` | The program that shows the video: `"builtin"` (the picture in the main window) or `"mpv"` (hdcut starts it itself, in its own window) | `"builtin"` |
| `removed_parts` | What playback does at the parts marked for removal: `"skip"` (jumps over them) or `"play"` (plays them with a "removed" label) | `"skip"` |
| `selection_mode` | What the marked parts are in the next opened video: `"remove"` (removed, the rest is kept) or `"keep"` (kept, the rest is removed) | `"remove"` |
| `cut_preview_seconds` | Seconds played before and after every cut edge when playing around the cuts, 1 to 10 | `3` |
| `detector` | Commercial detection chosen last: `"general"` or `"ozonetv"` | `"general"` |
| `export_container` | Container of the export: `"source"` (that of the opened file), `"mkv"`, `"mp4"` or `"ts"` | `"source"` |
| `export_quality` | Quality of the re-encoded frames, 0 to 40; lower is better | `16.0` |
| `export_dir` | Folder of the export; empty: the folder of the opened file | `""` |
| `export_last_segment` | Also export the last segment when it runs to the end of the recording (export window; the command line has `--export-last-segment`) | `false` |
| `show_parts_list` | Show the list of removed parts | `true` |
| `show_waveform` | Show the audio waveform on the timeline | `true` |
| `preview_fraction` | Fraction of the window height used by the preview picture | `0.62` |
