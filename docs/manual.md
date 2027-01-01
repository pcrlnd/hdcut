# hdcut manual

## What it is for

hdcut cuts parts, mostly commercials, out of mp4, mkv and ts recordings. You mark the parts on the timeline, by hand or with commercial detection, check the result and export it.

Cuts can be made at any frame. Only the frames between a cut and the nearest I frame are encoded again, everything else is copied as it is (see [Export](#export)).

A removed part is not taken out of the timeline. It stays there, marked, and you can move its edges or restore it at any time. Only the export leaves it out, and the opened file is never changed. Instead of what to remove you can also mark [what to keep](#what-to-keep-instead-of-what-to-remove).

hdcut needs ffmpeg and ffprobe to open and export files (see [Requirements](install.md#requirements)).

## Opening files and the index

Open a video or a project with File > Open... (Ctrl+O), the Open button, by dropping it on the window or by giving it on the [command line](#command-line). One file is open at a time; of several dropped files only the first is opened. The open dialog offers `mp4`, `mkv`, `ts`, `m4v`, `mov`, `m2ts` and `mts`.

The first opening reads the whole file to build an index of its frames and audio packets, so that hdcut can go to any exact frame. A progress bar shows this, and Cancel stops it. The index is cached in the folder `hdcut` in the system temp folder, so opening the same file again is quick. The file is read again when its path, size or modification time has changed. The waveform is cached there too. The oldest files are removed by themselves: the newest 200 indexes and 100 waveforms stay. Tools > Clear cache folder shows the size of these files and empties the folder of them; the next opening then reads the file again.

If there are unsaved changes, hdcut asks before it opens another file or quits. An asterisk in the window title shows that there are unsaved changes.

## Times and frames

Times are shown as H:MM:SS.ss. Frame numbers start at 0.

Times count from the start of the file, as mpv shows them, not from the first frame of the video. When the video starts later than the audio, the first frame is not at 0:00:00.00: it can be, for example, at 0:00:00.96.

## The timeline

The timeline is at the bottom of the window. From top to bottom it has:

- the overview bar: the whole recording with the removed parts, the re-encoded frames, the current position and a box around the range shown below. Click or drag in it to move that range.
- the time ruler
- the video lane
- the audio waveform of the chosen audio stream (View > Waveform; it is left out when the timeline is very low). On a high timeline the video lane stops growing and the waveform gets the rest

The same colours and labels are used everywhere:

| Look | Meaning |
| --- | --- |
| Blue-grey | the frame is copied |
| Amber, "Re-encoded" | the frame is kept and encoded again |
| Red, hatched, "Removed" | the frame is left out of the export: it is in a part to remove, or outside the parts to keep |
| Green edges, "Kept" | a part to keep |
| Dashed outline, "Kept" | a part that is in the list but switched off |
| Search icon (or a star without icons) before the label | the part was found by commercial detection and has not been moved |

The re-encoded frames follow every change of the parts, so you see what the export will do before you run it.

Zoomed in far enough, every frame is a cell of its own, and closer still the cell shows its type: I, P or B. The cells of I, P and B frames have a slightly different tint, so you can tell them apart before the letters fit. Zoomed out, small ticks mark the I frames as long as there is room between them.

Zoomed in further, the waveform shows the audio packets of the chosen stream as cells, in the frames' colours for copied and removed. Audio can only be cut between packets, so its cuts can lie a little beside those of the video.

Zoom with the mouse wheel (around the pointer), a pinch, or + and - (around the current position). F shows the whole recording. Shift+wheel or a drag with the middle button moves the timeline sideways. Hover over a frame to see its time, number, type and whether it is copied, re-encoded or removed.

Drag the line above the timeline to change how the height is shared with the picture; double click it to reset.

## Removing parts

### Marking

1. Go to the first frame to remove and press I (Set start).
2. Go to the last frame to remove and press O (Set end). That frame is included.
3. Press Delete or X (Remove part).

You can also mark a range by dragging on the time ruler with Shift held, or right click the video lane and choose "Set start here", "Set end here" and "Remove the marked range". Esc clears the marks.

Parts that overlap or touch are merged into one.

### What to keep instead of what to remove

The parts can also be what is kept: the button "Selection: Remove" / "Selection: Keep" in the toolbar, or Edit > Mark what to remove / Mark what to keep, chooses it. Switching turns the parts around, so the result stays the same: the stretches that were kept become the parts, and the other way round. Parts that were switched off are forgotten; Ctrl+Z brings them back. A project remembers the choice.

While you mark what to keep:

- Everything outside the parts is removed. An empty list keeps the whole recording.
- Delete or X still removes the marked range: it takes it out of what is kept (on an empty list everything else becomes the part to keep). Without marks it deletes the selected part.
- R keeps the marked range: it becomes a part ("Keep part" in the toolbar). Without marks it switches a switched off part at the position, or the selected one, back on.
- Detected commercials are still what is removed: the detection adds the programme parts between them.
- The parts that are switched on are numbered in the list and on the timeline; the [export](#export) can be limited to some of these numbers.

### The parts list

The list at the right (View > Parts list) shows every part with its start, end, length and origin (Detected or Manual). The end is the time of the first frame after the part. Below the list are the kept and removed lengths and the numbers of frames that will be copied and re-encoded.

Click a part to select it and go to its start. The checkbox switches a part off: it stays in the list but does not count, so it is not removed (or, while you mark what to keep, not kept). The bin button deletes it from the list.

### Fine-tuning

- Drag an edge of a part on the timeline. The picture follows the edge. With Alt held, the edge jumps from I frame to I frame.
- Select a part and use the Start and End buttons (-1, +1) below the list to move an edge by one frame.
- Double click a start or end time in the list and type a new one: `H:MM:SS.ss`, `M:SS.ss`, seconds or `#frame`. A comma works as the decimal mark. Enter applies it, Esc cancels.
- Right click a part on the timeline to snap its start or end to the nearest I frame, or to go to its start or end.

An edge cannot pass the neighbouring part.

A part that starts and ends at I frames needs little or no encoding. Any other position is just as exact, but more frames are encoded again.

### Restoring

R (Restore) takes the marked range out of all parts. Without marks it deletes the part at the current position, else the selected part, from the list. Delete or X without marks deletes the selected part. While you mark what to keep, R keeps the marked range instead (see [above](#what-to-keep-instead-of-what-to-remove)).

To leave a part in the list without it counting, switch it off with its checkbox in the list, or right click it and untick "Remove this part at export" ("Keep this part at export" while you mark what to keep). "Restore" in the same menu ("Delete from the list" while you mark what to keep) takes the part out of the list. Edit > Clear all parts empties the list.

### Undo and redo

Ctrl+Z undoes and Ctrl+Y or Ctrl+Shift+Z redoes the changes of the parts, including a detection run. A drag of an edge is one step.

## Detecting commercials

"Detect commercials" in the toolbar or the Edit menu offers these detectors:

- **General**, for any channel: black frames, silences, the channel logo and more (the Comskip method). It reads every frame and the first audio stream. Its boundaries can be off by a second or two.
- **OzoneTV**: breaks are where the OZONE logo or the age rating badge is missing. Its boundaries are usually within about a second.

D runs the detector used last (a project remembers its own). A new run keeps the parts you added, moved, switched off or partly restored; a detected part that you delete or restore as a whole may come back. Opening another file cancels a running detection. A run can take several minutes; the status bar shows its progress and has a Cancel button.

**The result is a proposal: check every boundary** before you export (PgUp and PgDn jump from edge to edge). The detector may leave remarks, such as a boundary it is not sure of, in a "Detection result" window.

The found parts replace those of an earlier detection. Parts you made or moved yourself are kept. If nothing is found, the list is not changed.

See [Commercial detectors](detectors.md) for how they work and how to add one.

## Playback

Space or the play button plays from the current position. At the end, or when only removed parts are left, it starts from the beginning. The row below the picture also has buttons for the previous and next frame, I frame and cut edge, and shows the time, the frame number, the frame type and whether the frame is copied, re-encoded or removed.

Clicking on the timeline while playing goes on from the new position. Stepping and jumping with the keys pauses.

Choose what happens at the removed parts with the button "Removed: Skip" / "Removed: Play" in the toolbar (it shows the current choice; a click switches), the Playback menu or S:

- **Skip removed** (the default): playback jumps over them, so you hear and see the result of the cuts.
- **Play removed**: they are played, with a "Removed" label on the picture.

The label is also shown on a removed frame while paused.

### Playing around the cuts

To check the cuts, play only a few seconds before and after every cut edge (where kept and removed video meet), one edge after the other. So you see the beginning and the end of every removed part, labelled "Removed", with the kept video next to it. Everything else is jumped over, whatever the Removed: Skip / Play choice is. A short removed part plays whole.

The "Play around the cuts" button in the toolbar starts from the beginning; the slider next to it sets 1 to 10 seconds (3 by default). The button with the play and scissors icons below the picture does the same (right click it for the same slider), and so do the Playback menu and C. Shift+C (or Shift+click) starts from the current position. The start and the end of the recording are not cuts. Any seek or stop ends it; C or the button stops it too.

### Audio

With several audio streams, a list in the row below the picture chooses the one that is played and drawn as waveform. It shows each stream's number, language, codec, channel layout and title. The built-in player plays it in stereo, so a multichannel track is mixed down. This only concerns playback: the export keeps all audio streams and their channels.

The volume slider (-40 to 0 dB) and M (mute) change only what you hear, not the export.

## Video preview

The picture is shown by the built-in player or by mpv (View > Video player).

The built-in player draws the picture in the main window, at most 720 lines high. It decodes on the graphics card, falling back to the processor; View > Video decoding > Processor uses the processor only. The entry is grey while mpv shows the video, but the General detector still uses the setting.

### mpv

mpv is optional and never downloaded. hdcut starts it in its own window, where it plays the picture and the sound. Position, seeking, stepping, pausing and playing are kept in step in both directions. Removed parts are jumped over, or labelled "Removed" in mpv's picture.

mpv is found automatically; Tools > Tools setup… can set its location. If it is not found, or you close its window, the built-in player is used. "Show in mpv" on the picture brings mpv back.

## Export

File > Export... (Ctrl+E) or the Export button opens the export window:

- **Output file**: `<name>_cut.<extension>` next to the opened file, or in the folder of the last export if that was elsewhere (with segments other than the default ones, `<name>_cut_<segments>.<extension>`). An existing file is overwritten, after the warning shown in the window; the opened file itself is refused.
- **Segments to export** (shown when there are at least two): a field and a check box for every segment, to export only some of them. Blank means the default ones, which the empty field shows: all of them, except a last one that runs to the end of the recording (see below). Otherwise for example `1-3`, `1, 4-6` or `4-`. While you mark what to keep, the numbers are those of the parts in the list and on the timeline (switched-off parts have none); otherwise the segments are the kept stretches between the removed parts, numbered from the start. The proposed file name gets the numbers, `<name>_cut_1-3.<extension>`, unless you have changed it yourself. "Back" after the export goes on with the next ones, for example one file per episode.
- **Also export the last segment, which runs to the end of the recording** (shown when there is such a segment): a last segment that ends where the file ends is usually what came after the program, so it is not exported unless this is checked. It can be changed while the segments field is blank; typed numbers say themselves what is exported. A single segment is always exported. The timeline and the totals of the parts list still show the last segment as kept.
- **Container**: Same as the source (the default), MKV, MP4 or TS.
- **Quality of the re-encoded frames**: 0 to 40, default 16. Lower is better and larger.

The window also shows the kept length and the numbers of copied and re-encoded frames. During the export it shows the progress and a Cancel button, and at the end the result with any warnings and an Open folder button.

### What is copied and what is encoded again

In each kept stretch, the video is copied from an I frame on, up to an I frame further on. The frames before the first such point and after the last one are encoded again (at the end of the recording the copy runs to the last frame). So a cut at an I frame encodes nothing or only a few B frames, and any other cut encodes the frames up to the nearest I frame. A kept stretch with nothing that can be copied is encoded entirely.

If a copied piece cannot be joined as it is, it is encoded as well and the result says so.

### Video codecs

H.264, HEVC and MPEG-2 video can be cut; other codecs are refused. The re-encoded frames are made with libx264, libx265 or ffmpeg's MPEG-2 encoder, so your ffmpeg needs the one for the source. They have no B frames. Re-encoded HEVC frames of an interlaced source are not coded as interlaced, and the result warns about it.

### Audio, subtitles and the rest

- All audio and subtitle streams are copied, never encoded again. Audio is cut between its own packets, which are joined without gaps or overlaps. The first packet after each cut is chosen with the difference left from the cuts before, so the sound is never more than half a packet off (12 ms for MP2, 16 ms for AC-3) and this does not add up. Holes in the recording's own sound stay.
- What the target container cannot hold is left out, with a warning. MKV takes practically everything (MP4 text subtitles are converted to SRT). MP4 takes the common audio codecs and only MP4 text and DVD subtitles. TS takes the common broadcast audio codecs and DVB subtitles and teletext.
- Chapters are moved with the cuts; chapters that are removed entirely are dropped.
- Attachments are kept in MKV only. Data streams are left out.
- A TS written from a TS keeps the stream PIDs and the service name.

The file is written as `<name>.hdcut-part` and renamed when it is complete, after a check of its number of video frames.

## The project file

File > Save project (Ctrl+S) saves the removed parts, the current position and the detector used in a `.hdcut` file, so you can continue later. It does not contain the video. Save project as... is Ctrl+Shift+S. If the video is not found when a project is opened, hdcut asks where it is. See [The hdcut project file](project_file.md).

## Settings

The View menu has the theme, language, scaling, font, icons, video player and decoding, the parts list and the waveform, and Reset to defaults. See [Configuration](configuration.md).

## Keyboard shortcuts

F1 shows this list in the program.

| Key | Action |
| --- | --- |
| Space | Play / pause |
| C / Shift+C | Play around the cuts / from the current position |
| Left / Right | One frame back / forward |
| Shift+Left / Right | One second back / forward |
| Ctrl+Left / Right | Ten seconds back / forward |
| Up / Down | Previous / next I frame |
| PgUp / PgDn | Previous / next cut edge |
| Home / End | Start / end of the recording |
| I / O | Set the start / end of a part at the current frame |
| Delete / X | Remove the marked range, or delete the selected part from the list |
| R | Restore or keep the marked range, else the part at the position or the selected part |
| Esc | Close an open window (detection result, about, shortcuts, changelog, tools); else clear the marks and the selection (closes the export window when no export is running). Editing keys do nothing while such a window is open |
| Ctrl+Z | Undo |
| Ctrl+Y / Ctrl+Shift+Z | Redo |
| + or = / - | Zoom the timeline |
| F | Fit the whole recording |
| M | Mute |
| S | Skip or play the removed parts |
| D | Detect commercials with the last detector |
| Ctrl+O | Open a video or a project |
| Ctrl+S / Ctrl+Shift+S | Save the project / save as |
| Ctrl+E | Export |
| F1 | Show the shortcut list |

On macOS, use Cmd instead of Ctrl.

## Mouse

| Action | Effect |
| --- | --- |
| Click or drag on the video lane, waveform or ruler | Go to that frame; a part under the pointer is selected |
| Drag an edge of a part | Move the edge (with Alt: to I frames) |
| Shift+drag on the ruler | Mark a range |
| Right click on the timeline | Menu for the frame or the part there |
| Wheel or pinch on the timeline | Zoom |
| Shift+wheel, horizontal scroll or middle drag | Move the timeline sideways |
| Click or drag in the overview bar | Move the shown range |
| Click a part in the list | Select it and go to its start |
| Double click a time in the list | Type a new time |
| Drag the line above the timeline | Resize the picture and the timeline (double click: reset) |

## Command line

```
hdcut [FILE | PROJECT]
hdcut -i FILE -o FILE [-d NAME] [--export-last-segment] [--force]
```

The first form opens a video or a `.hdcut` project file. Ctrl+C in the console closes the window (asking first about unsaved changes); a second Ctrl+C ends the program at once.

### Exporting without a window

```
hdcut --input recording.ts --output cut.mkv --detection generic
```

reads the video, detects the commercials, exports the rest and exits, showing its progress in the console.

| Option | Meaning |
| --- | --- |
| `-i FILE`, `--input FILE` | The video or `.hdcut` project to export |
| `-o FILE`, `--output FILE` | The file to write. Its extension chooses the container: `mp4`, `m4v` or `mov` (MP4), `mkv` (MKV), `ts`, `m2ts` or `mts` (TS) |
| `-d NAME`, `--detection NAME` | The [detector](#detecting-commercials): `generic` or `ozonetv` |
| `--export-last-segment` | Also export the last segment when it runs to the end of the recording |
| `--force` | Replace the output file if it exists |

`--input` and `--output` only work together. The values can also be written as `--input=recording.ts`.

- A video without `--detection` is searched with the general detector.
- A project is exported with its parts as they were saved. With `--detection` the found parts replace the detected ones of the project, as in the window.
- The result of a detection is not checked by anybody: look at the file you get, or make a project in the window first.
- The segments are listed with whether each is exported. As in the export window, a last segment that runs to the end of the recording is left out unless it is the only one.
- An existing output file is refused without `--force`; the input file and the video of a project are always refused.
- When nothing would be removed (no commercials were found, or the project removes nothing), nothing is exported.
- The quality of the re-encoded frames, where ffmpeg is and how the video is decoded come from [`config.toml`](configuration.md).
- Ctrl+C cancels and removes the unfinished file; a second Ctrl+C ends the program at once.

The exit code is 0 when the file was written, 1 on an error, 2 for a wrong command line and 130 when cancelled.

### Other options

`hdcut --get-tools` (`-gt`) downloads ffmpeg and ffprobe, the ones that are missing or out of date, and exits. `hdcut --get-tools --force` downloads them again. See [Requirements](install.md#requirements).

`hdcut -h` (`--help`) shows all options and `-v` (`--version`) the version. The graphics settings can be given on the command line too, and override the environment variables: `-wb` (`--wgpu-backend`) chooses the backend like `WGPU_BACKEND`, `-wp` (`--wgpu-power`) `low`, `high` or `none` like `WGPU_POWER_PREF`, and on Windows `-wd` (`--wgpu-dx12-present`) `visual` or `hwnd` like `WGPU_DX12_PRESENTATION_SYSTEM`. See [Troubleshooting: graphics backend](install.md#troubleshooting-graphics-backend).
