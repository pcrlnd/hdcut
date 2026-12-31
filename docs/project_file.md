# The hdcut project file

File > Save project (Ctrl+S) writes `<video name>.hdcut` next to the video; you can choose another name. It is JSON. Open it by dropping it on the window, as the only command-line argument (`hdcut file.hdcut`) or File > Open project.... It does not contain the video, only where it is and which parts are removed.

Example:

```json
{
  "version": 1,
  "video": {
    "relative": "recording.ts",
    "absolute": "X:\\recordings\\recording.ts",
    "size": 4712345678,
    "frames": 98234
  },
  "parts": [
    {
      "start": 0,
      "end": 7858,
      "start_time": 0.882,
      "end_time": 315.202,
      "on": true,
      "origin": "detected"
    }
  ],
  "position": 7858,
  "detector": "ozonetv"
}
```

## Keys

- `version`: the format version, `1`. A file with a newer version is refused.
- `video.relative`: the video's path relative to the folder of the project file, with `/` (left empty when they are on different drives). It is tried first, so a project and its video can be moved together.
- `video.absolute`: the video's full path, tried second. When neither exists, hdcut asks where the video is.
- `video.size`, `video.frames`: the size in bytes and the number of frames. When they differ from the opened file, the message bar says so.
- `parts`: the parts, in order, never overlapping.
  - `start`, `end`: frame numbers (display order, from 0). The part is `start` up to but not including `end`.
  - `start_time`, `end_time`: the same in seconds from the start of the container. Used instead of the frame numbers when the video has another number of frames.
  - `on`: `true` when the export leaves the part out; `false` for a part that is listed but kept.
  - `origin`: `manual`, or `detected` when a commercial detector made it and it has not been moved since.
- `position`: the current frame.
- `detector`: the id of the commercial detector used last.

Unknown keys are ignored.
