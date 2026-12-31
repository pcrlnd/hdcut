//! `.hdcut` project files: the video, the parts, the position and the detector
//! (docs/project_file.md).

use crate::edit::{CutList, Origin, SelectionMode};
use crate::i18n::{tr, trf};
use crate::index::Index;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The newest version this program writes; newer files are refused.
pub const VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub version: u32,
    pub video: Video,
    /// Whether the parts are removed or kept.
    #[serde(default)]
    pub selection: SelectionMode,
    #[serde(default)]
    pub parts: Vec<SavedPart>,
    /// The current frame.
    #[serde(default)]
    pub position: u32,
    #[serde(default)]
    pub detector: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Video {
    /// Relative to the folder of the project file, with `/`; empty on another drive.
    #[serde(default)]
    pub relative: String,
    pub absolute: String,
    pub size: u64,
    pub frames: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedPart {
    /// Frames, `start..end`.
    pub start: u32,
    pub end: u32,
    /// The same in seconds; used when the video has another number of frames.
    pub start_time: f64,
    pub end_time: f64,
    pub on: bool,
    pub origin: Origin,
}

/// `path` as seen from `base`, when they share a root.
fn relative_to(path: &Path, base: &Path) -> Option<String> {
    let mut a = path.components().peekable();
    let mut b = base.components().peekable();
    let mut shared = 0;
    while let (Some(x), Some(y)) = (a.peek(), b.peek()) {
        if x != y {
            break;
        }
        shared += 1;
        a.next();
        b.next();
    }
    if shared == 0 {
        return None;
    }
    let mut out: Vec<String> = b.map(|_| "..".to_owned()).collect();
    out.extend(a.map(|c| c.as_os_str().to_string_lossy().into_owned()));
    Some(out.join("/"))
}

impl Project {
    /// The project of `video` for a file that will be written to `file`.
    pub fn new(file: &Path, video: &Path, size: u64, index: &Index, cuts: &CutList, position: u32, detector: &str) -> Project {
        let full = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
        let video = full(video);
        let relative = full(file).parent().and_then(|dir| relative_to(&video, dir)).unwrap_or_default();
        let time = |n: u32| {
            let t = if n >= index.len() { index.end_time() } else { index.time(n) };
            (t * 1000.0).round() / 1000.0
        };
        Project {
            // hdcut 0.1.0 would remove the parts to keep: version 2 makes it refuse such a file.
            version: if cuts.mode() == SelectionMode::Keep { VERSION } else { 1 },
            video: Video { relative, absolute: video.to_string_lossy().into_owned(), size, frames: index.len() },
            selection: cuts.mode(),
            parts: cuts
                .parts()
                .iter()
                .map(|p| SavedPart { start: p.start, end: p.end, start_time: time(p.start), end_time: time(p.end), on: p.on, origin: p.origin })
                .collect(),
            position,
            detector: detector.to_owned(),
        }
    }

    pub fn parse(text: &str) -> Result<Project, String> {
        let value: serde_json::Value = serde_json::from_str(text).map_err(|e| trf!("Not a valid project file: {error}", error = e))?;
        if value["version"].as_u64().is_some_and(|v| v > VERSION as u64) {
            return Err(tr("The project was made by a newer version of hdcut").to_owned());
        }
        serde_json::from_value(value).map_err(|e| trf!("Not a valid project file: {error}", error = e))
    }

    pub fn load(path: &Path) -> Result<Project, String> {
        let text = std::fs::read_to_string(path).map_err(|e| trf!("Could not read the project: {error}", error = e))?;
        Project::parse(&text)
    }

    /// Writes through a temporary file, so that a failed write keeps the old project.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let fail = |e: String| trf!("Could not save the project: {error}", error = e);
        let text = serde_json::to_string_pretty(self).map_err(|e| fail(e.to_string()))?;
        let mut temp = path.as_os_str().to_owned();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);
        std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, path)).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            fail(e.to_string())
        })
    }

    /// The video of the project at `file`: by the relative path first (the two were moved
    /// together), then by the absolute one.
    pub fn find_video(&self, file: &Path) -> Option<PathBuf> {
        let relative = file
            .parent()
            .filter(|_| !self.video.relative.is_empty())
            .map(|dir| dir.join(&self.video.relative));
        relative.into_iter().chain([PathBuf::from(&self.video.absolute)]).find(|p| p.is_file())
    }

    /// The parts for `index`, and whether the video is the one the project was made with.
    pub fn cuts(&self, size: u64, index: &Index) -> (CutList, bool) {
        let same = self.video.frames == index.len();
        let parts: Vec<serde_json::Value> = self
            .parts
            .iter()
            .map(|p| {
                let at = |t: f64| {
                    let n = index.frame_at(t);
                    let next = if n + 1 >= index.len() { index.end_time() } else { index.time(n + 1) };
                    if (next - t).abs() < (index.time(n) - t).abs() { n + 1 } else { n }
                };
                let (start, end) = if same { (p.start, p.end) } else { (at(p.start_time), at(p.end_time)) };
                serde_json::json!({ "start": start, "end": end, "on": p.on, "origin": p.origin })
            })
            .collect();
        let mut cuts: CutList = serde_json::from_value(serde_json::json!({ "mode": self.selection, "parts": parts })).unwrap_or_default();
        cuts.validate(index.len());
        (cuts, same && self.video.size == size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::RawPacket;

    fn index(frames: u32) -> Index {
        let list: Vec<RawPacket> = (0..frames as i64)
            .map(|i| RawPacket { pts: Some(i * 3600), dts: Some(i * 3600), duration: Some(3600), size: 1, pos: 0, key: i % 25 == 0, discard: false })
            .collect();
        Index::from_raw(&list, (1, 90000), (25, 1), 0.0, false)
    }

    #[test]
    fn round_trip() {
        let index = index(100);
        let mut cuts = CutList::default();
        cuts.add(10, 20, Origin::Manual);
        cuts.add(30, 100, Origin::Detected);
        cuts.split(1, 60);
        cuts.toggle(2);
        let dir = std::env::temp_dir().join(format!("hdcut-project-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let video = dir.join("a.ts");
        std::fs::write(&video, b"x").unwrap();
        let file = dir.join("sub/a.hdcut");
        let project = Project::new(&file, &video, 1, &index, &cuts, 42, "ozonetv");
        assert_eq!(project.video.relative, "../a.ts");
        assert_eq!((project.version, project.selection), (1, SelectionMode::Remove));
        assert_eq!(project.parts[1].end_time, 2.4);
        project.save(&file).unwrap();
        let read = Project::load(&file).unwrap();
        assert_eq!(read, project);
        assert_eq!(read.find_video(&file).unwrap().file_name().unwrap(), "a.ts");
        assert_eq!(read.cuts(1, &index), (cuts.clone(), true));
        assert!(!read.cuts(2, &index).1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_list_of_parts_to_keep_round_trips() {
        let index = index(100);
        let mut cuts = CutList::new(SelectionMode::Keep);
        cuts.add(10, 20, Origin::Manual);
        let project = Project::new(Path::new("/p/a.hdcut"), Path::new("/p/a.ts"), 1, &index, &cuts, 0, "");
        assert_eq!((project.version, project.selection), (2, SelectionMode::Keep));
        let text = serde_json::to_string(&project).unwrap();
        assert!(text.contains("\"selection\":\"keep\""), "{text}");
        let read = Project::parse(&text).unwrap();
        assert_eq!(read, project);
        assert_eq!(read.cuts(1, &index), (cuts, true));
    }

    #[test]
    fn another_video_maps_by_time() {
        let mut cuts = CutList::default();
        cuts.add(10, 50, Origin::Manual);
        let project = Project::new(Path::new("/p/a.hdcut"), Path::new("/p/a.ts"), 1, &index(100), &cuts, 0, "");
        let (cuts, same) = project.cuts(1, &index(30));
        assert!(!same);
        assert_eq!(cuts.removed(30), [10..30]);
    }

    #[test]
    fn newer_and_broken_files_are_refused() {
        assert!(Project::parse("{\"version\": 9}").is_err());
        assert!(Project::parse("nonsense").is_err());
    }
}
