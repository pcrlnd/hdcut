# hdcut 0.3.0 - 2026.12.31.:
- added exporting from the command line without a window: `hdcut --input recording.ts --output cut.mkv --detection generic` (or `ozonetv`); the input can also be a project, whose parts are used
- the last segment is not exported by default when it runs to the end of the recording, since that is usually what came after the program; a check box in the export window or `--export-last-segment` exports it too
- added Clear cache folder to the Tools menu, with the size of the folder (the indexes and waveforms of opened videos)
- fixed closing the minimized window losing unsaved changes without asking; the window comes back with the question, also with a running export or after Ctrl+C in the terminal
- fixed Ctrl+C in the terminal ending a running export while the window still asks about it (Linux, macOS)
- fixed a video that finishes opening replacing the project while the question about its unsaved changes is still open
- fixed a sound that could go on after a stop, or a play staying silent, when the sound device hangs
- a sound device that cannot be opened no longer leaves a thread behind at every try
- the export window only scrolls when it does not fit on the screen
- I frames on the timeline are only told apart by their colour and letter, without the outline that made them look selected
- added a screenshot to the README
- audio is joined without gaps or overlaps at the cuts and is never more than half an audio packet off, however many cuts there are; before, every cut left a gap or an overlap of up to a packet
- zoomed in, the waveform shows the audio packets and which of them are kept and removed
- recordings opened before are read once more, as the index now has the audio packets too
- fixed the sound getting wrong times (or being lost) behind a place where the recording's clock jumps back by more than a minute, as in two recordings joined into one file

# hdcut 0.2.0 - 2026.12.31.:
- added a selection mode: the marked parts are either what to remove or what to keep (toolbar and Edit menu); switching turns the parts around, so the result stays the same, and projects remember it
- added playing around the cuts: a few seconds before and after every cut edge are played, also of the removed side, one after the other (the toolbar button with a slider from 1 to 10 seconds next to it, the button below the picture, `C`, or `Shift+C` from the current position)
- the "Removed: Skip" and "Play" buttons are now one that switches between the two
- added choosing which segments to export, for example 1-3 for one episode and then 4-6 for the next (export window); the proposed file name gets the numbers, and parts to keep show theirs in the list and on the timeline
- the logo printed by the installers is smaller

# hdcut 0.1.0 - 2026.12.31.:
- first release: cuts parts out of mp4, mkv and ts recordings frame by frame
- opens recordings with H.264, HEVC or MPEG-2 video from the File menu, by drag and drop or from the command line; the file is indexed once, so every seek is to the exact frame
- smart cutting: only the frames between a cut and the nearest I frame are re-encoded (libx264, libx265 or ffmpeg's MPEG-2 encoder), everything else is copied
- removed parts stay on the timeline, marked, and can be moved or restored at any time; only the export leaves them out and the opened file is never changed
- timeline with an overview bar, a ruler, a video lane and the waveform: it shows which frames will be copied, re-encoded or removed, and zoomed in the type of every frame (I, P and B have slightly different tints)
- marking with `I`, `O` and `Delete` or by dragging on the ruler; edges can be dragged (with `Alt` from I frame to I frame), moved by one frame or typed as a time or a frame number; undo and redo
- parts list with checkboxes to switch parts off, and the totals of the export
- commercial detection: a general detector for any channel (the Comskip method) and one for OzoneTV; the found parts are a proposal and can be fine-tuned
- playback that jumps over the removed parts or plays them with a "Removed" label, with a volume slider and a list of the audio streams
- built-in video preview decoded on the graphics card or the processor, or mpv in its own window, kept in step with hdcut in both directions
- export to the source's container, MKV, MP4 or TS with all audio and subtitle streams copied and the chapters moved with the cuts; what the container cannot hold is left out with a warning
- project files (`.hdcut`) with the parts, the position and the detector
- Tools setup: finds ffmpeg, ffprobe and mpv, and downloads ffmpeg and ffprobe (also with `hdcut --get-tools`)
- 21 languages (English and 20 translations), light and dark theme, scaling, fonts, and colored, monochrome or no icons
- keyboard shortcuts (`F1` lists them); settings are stored in `config.toml`
- installers for Windows, Linux and macOS, and updating from within the program
