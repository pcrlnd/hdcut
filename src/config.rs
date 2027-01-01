//! `config.toml`, stored next to the executable; inside a macOS app bundle in
//! `~/Library/Application Support/hdcut` (an update replaces the bundle).

use crate::edit::SelectionMode;
use crate::i18n::{tr, Lang};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FontChoice {
    /// Bundled Inter and JetBrains Mono.
    #[serde(rename = "inter-jetbrains")]
    InterJetBrains,
    /// Bundled IBM Plex Sans and IBM Plex Mono.
    #[serde(rename = "ibm-plex")]
    Plex,
    /// Bundled Geist and Geist Mono.
    #[serde(rename = "geist")]
    Geist,
    /// Bundled Fira Sans and Fira Code.
    #[serde(rename = "fira")]
    Fira,
    /// egui's built-in fonts (Ubuntu and Hack).
    Egui,
    /// The system's UI and monospace fonts.
    System,
}

impl FontChoice {
    /// All choices in menu order.
    pub const ALL: [FontChoice; 6] = [
        Self::InterJetBrains,
        Self::Plex,
        Self::Geist,
        Self::Fira,
        Self::Egui,
        Self::System,
    ];

    /// Whether the font has the characters of the language.
    pub fn supports(self, lang: Lang) -> bool {
        let cjk = matches!(lang, Lang::Ja | Lang::Ko | Lang::ZhHans | Lang::ZhHant);
        match self {
            Self::InterJetBrains | Self::System => true,
            Self::Plex | Self::Geist | Self::Fira => !cjk && !matches!(lang, Lang::Vi | Lang::Ru | Lang::Uk),
            Self::Egui => !cjk && lang != Lang::Vi,
        }
    }

    /// The font that is installed for `lang`: this one, or Inter + JetBrains Mono if it lacks the language.
    pub fn effective(self, lang: Lang) -> Self {
        if self.supports(lang) { self } else { Self::InterJetBrains }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Fira => "Fira Sans + Fira Code",
            Self::Plex => "IBM Plex Sans + IBM Plex Mono",
            Self::InterJetBrains => "Inter + JetBrains Mono",
            Self::Geist => "Geist + Geist Mono",
            Self::Egui => tr("egui default"),
            Self::System => tr("System default"),
        }
    }
}

/// How the menu and button icons are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IconStyle {
    Colored,
    Monochrome,
    None,
}

/// How ffmpeg and ffprobe are found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolsMode {
    /// The tools folder, the folder of hdcut, PATH, Homebrew.
    Auto,
    /// Only `ffmpeg_path`.
    Manual,
    /// Only the tools folder, where Tools setup downloads them.
    Downloaded,
}

/// The program that shows the video.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoPlayer {
    /// mpv, started by hdcut and driven through its IPC (the built-in preview when it is not found).
    Mpv,
    /// The preview in hdcut's main window.
    Builtin,
}

/// How the built-in preview decodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoDecoding {
    /// The graphics card first, the processor when that fails.
    Gpu,
    /// The processor only.
    Cpu,
}

/// What playback does at the removed parts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemovedParts {
    /// Jumps over them.
    Skip,
    /// Plays them, with a label saying they are removed.
    Play,
}

/// The container of the export.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportContainer {
    /// The container of the opened file.
    Source,
    Mkv,
    Mp4,
    Ts,
}

pub const DEFAULT_DETECTOR: &str = "general";
pub const DEFAULT_EXPORT_QUALITY: f32 = 16.0;
pub const DEFAULT_PREVIEW_FRACTION: f32 = 0.62;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub theme: Theme,
    /// Language of the UI (`en`, `hu`, `de`, `zh-hans`, ...; see `Lang`).
    pub language: Lang,
    /// UI scaling in percent: 80 to 150 in steps of 10.
    pub ui_scale: u32,
    pub font: FontChoice,
    /// Menu and button icons: `colored`, `monochrome` (text colour) or `none` (no decorative icons).
    pub icons: IconStyle,
    /// Master volume of the playback in dB, -40..=0 (-40 is almost silent).
    pub play_volume_db: f32,
    /// How ffmpeg and ffprobe are found: `auto` (the tools folder, the folder of hdcut, PATH,
    /// Homebrew), `manual` (`ffmpeg_path`), `downloaded` (only the tools folder where Tools setup
    /// downloads them).
    pub tools_mode: ToolsMode,
    /// Manual mode: the folder of ffmpeg and ffprobe, or ffmpeg's file. Remembered in the other modes.
    pub ffmpeg_path: String,
    pub last_dir: String,
    pub window_width: f32,
    pub window_height: f32,
    /// The program of the video preview.
    pub video_player: VideoPlayer,
    /// mpv's file or folder; empty: found automatically.
    pub mpv_path: String,
    /// Decoding of the built-in preview.
    pub video_decoding: VideoDecoding,
    /// Whether playback jumps over the removed parts or plays them with a label.
    pub removed_parts: RemovedParts,
    /// Whether the marked parts are removed or kept, for the next opened video.
    pub selection_mode: SelectionMode,
    /// Seconds played before and after every cut edge when playing around the cuts, 1 to 10.
    pub cut_preview_seconds: u32,
    /// Id of the commercial detector used last.
    pub detector: String,
    /// Container of the export: `source`, `mkv`, `mp4` or `ts`.
    pub export_container: ExportContainer,
    /// CRF-like quality of the re-encoded frames, 0..=40 (lower is better).
    pub export_quality: f32,
    /// Folder of the last export; empty: the folder of the source.
    pub export_dir: String,
    /// Also export a last segment that ends at the end of the file, when none are named.
    pub export_last_segment: bool,
    /// Show the list of the removed parts.
    pub show_parts_list: bool,
    /// Show the waveform on the timeline.
    pub show_waveform: bool,
    /// Share of the height the preview takes, 0.2..=0.85.
    pub preview_fraction: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            theme: Theme::System,
            language: Lang::En,
            ui_scale: 100,
            font: FontChoice::InterJetBrains,
            icons: IconStyle::Colored,
            play_volume_db: 0.0,
            tools_mode: ToolsMode::Auto,
            ffmpeg_path: String::new(),
            last_dir: String::new(),
            window_width: 1400.0,
            window_height: 820.0,
            video_player: VideoPlayer::Builtin,
            mpv_path: String::new(),
            video_decoding: VideoDecoding::Gpu,
            removed_parts: RemovedParts::Skip,
            selection_mode: SelectionMode::Remove,
            cut_preview_seconds: 3,
            detector: DEFAULT_DETECTOR.into(),
            export_container: ExportContainer::Source,
            export_quality: DEFAULT_EXPORT_QUALITY,
            export_dir: String::new(),
            export_last_segment: false,
            show_parts_list: true,
            show_waveform: true,
            preview_fraction: DEFAULT_PREVIEW_FRACTION,
        }
    }
}

pub fn path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    path_for(cfg!(target_os = "macos"), &exe, home.as_deref())
}

fn path_for(mac: bool, exe: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if mac && crate::update::bundle_from_exe(exe).is_some() {
        return Some(home?.join("Library/Application Support/hdcut/config.toml"));
    }
    Some(exe.parent()?.join("config.toml"))
}

/// Copies a config that is still at the `old` place when there is none at the `new` one.
fn take_over(old: &Path, new: &Path) {
    if old == new || new.exists() || !old.is_file() {
        return;
    }
    let result = new.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::copy(old, new));
    if let Err(e) = result {
        eprintln!("cannot take over {}: {e}", old.display());
    }
}

/// A config.toml that could not be read.
pub struct Broken {
    pub error: String,
    /// It was copied to config.toml.bak.
    pub kept: bool,
}

impl Config {
    /// Brings values that are out of range (a hand-edited file) back.
    fn clamp(&mut self) {
        let finite = |v: f32, lo: f32, hi: f32, default: f32| if v.is_finite() { v.clamp(lo, hi) } else { default };
        self.ui_scale = (self.ui_scale.saturating_add(5) / 10 * 10).clamp(80, 150);
        self.play_volume_db = finite(self.play_volume_db, -40.0, 0.0, 0.0);
        self.export_quality = finite(self.export_quality, 0.0, 40.0, DEFAULT_EXPORT_QUALITY);
        self.preview_fraction = finite(self.preview_fraction, 0.2, 0.85, DEFAULT_PREVIEW_FRACTION);
        self.cut_preview_seconds = self.cut_preview_seconds.clamp(1, 10);
        if self.detector.trim().is_empty() {
            self.detector = DEFAULT_DETECTOR.into();
        }
    }

    /// The config of `text`, clamped.
    fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let mut c: Self = toml::from_str(text)?;
        c.clamp();
        Ok(c)
    }

    pub fn load() -> Self {
        Self::load_checked().0
    }

    /// Like `load`, also telling about a file that could not be read (the defaults are used then).
    pub fn load_checked() -> (Self, Option<Broken>) {
        let Some(path) = path() else {
            return (Self::default(), None);
        };
        if let Ok(exe) = std::env::current_exe() {
            take_over(&exe.with_file_name("config.toml"), &path);
        }
        Self::load_from(&path)
    }

    fn load_from(path: &Path) -> (Self, Option<Broken>) {
        let text = match std::fs::read(path) {
            Ok(bytes) => String::from_utf8(bytes).map_err(|e| e.to_string()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => Err(e.to_string()),
        };
        match text.and_then(|t| Self::parse(&t).map_err(|e| e.message().to_owned())) {
            Ok(config) => (config, None),
            Err(error) => {
                eprintln!("config.toml: {error}; using defaults");
                let kept = std::fs::copy(path, path.with_file_name("config.toml.bak")).is_ok();
                (Self::default(), Some(Broken { error, kept }))
            }
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = path().ok_or(tr("cannot find the program folder"))?;
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_without_a_language_fall_back_to_inter() {
        use FontChoice::{Egui, Fira, Geist, InterJetBrains, Plex, System};
        for (font, lang, supported) in [
            (Plex, Lang::Hu, true),
            (Plex, Lang::Ru, false),
            (Geist, Lang::Vi, false),
            (Fira, Lang::Uk, false),
            (Fira, Lang::Ja, false),
            (Egui, Lang::Ru, true),
            (Egui, Lang::Vi, false),
            (Egui, Lang::ZhHant, false),
            (System, Lang::Ko, true),
        ] {
            assert_eq!(font.supports(lang), supported, "{font:?} {lang:?}");
            assert_eq!(font.effective(lang), if supported { font } else { InterJetBrains }, "{font:?} {lang:?}");
        }
        assert!(Lang::ALL.into_iter().all(|lang| InterJetBrains.supports(lang)));
    }

    #[test]
    fn language_round_trip_and_default() {
        assert_eq!(toml::from_str::<Config>("").unwrap().language, Lang::En);
        for language in Lang::ALL {
            let c = Config { language, ..Config::default() };
            let text = toml::to_string_pretty(&c).unwrap();
            assert!(text.contains(&format!("language = \"{}\"", language.code())));
            assert_eq!(toml::from_str::<Config>(&text).unwrap(), c);
        }
    }

    #[test]
    fn defaults_round_trip() {
        let d = Config::default();
        assert_eq!((d.video_player, d.video_decoding, d.removed_parts, d.export_container), (VideoPlayer::Builtin, VideoDecoding::Gpu, RemovedParts::Skip, ExportContainer::Source));
        assert_eq!((d.detector.as_str(), d.export_quality, d.preview_fraction), ("general", 16.0, 0.62));
        assert_eq!((d.selection_mode, d.cut_preview_seconds), (SelectionMode::Remove, 3));
        assert!(!d.export_last_segment);
        assert_eq!(Config::parse("").unwrap(), d);
        let c = Config {
            video_player: VideoPlayer::Mpv,
            video_decoding: VideoDecoding::Cpu,
            mpv_path: "/opt/mpv".into(),
            removed_parts: RemovedParts::Play,
            selection_mode: SelectionMode::Keep,
            cut_preview_seconds: 7,
            export_container: ExportContainer::Mkv,
            export_last_segment: true,
            show_waveform: false,
            ..Config::default()
        };
        let text = toml::to_string_pretty(&c).unwrap();
        for line in ["video_player = \"mpv\"", "video_decoding = \"cpu\"", "mpv_path = \"/opt/mpv\"", "removed_parts = \"play\"", "selection_mode = \"keep\"", "cut_preview_seconds = 7", "export_container = \"mkv\"", "export_last_segment = true"] {
            assert!(text.contains(line), "{line}");
        }
        assert_eq!(Config::parse(&text).unwrap(), c);
    }

    #[test]
    fn values_out_of_range_are_clamped() {
        let c = Config::parse("ui_scale = 4000\nplay_volume_db = 7.0\nexport_quality = 99\npreview_fraction = 0.0\ndetector = \"\"").unwrap();
        assert_eq!((c.ui_scale, c.play_volume_db, c.export_quality, c.preview_fraction, c.detector.as_str()), (150, 0.0, 40.0, 0.2, "general"));
        for (given, seconds) in [(0, 1), (99, 10)] {
            assert_eq!(Config::parse(&format!("cut_preview_seconds = {given}")).unwrap().cut_preview_seconds, seconds);
        }
        let c = Config::parse("export_quality = nan\npreview_fraction = inf\nui_scale = 114").unwrap();
        assert_eq!((c.export_quality, c.preview_fraction, c.ui_scale), (16.0, 0.62, 110));
    }

    #[test]
    fn inside_a_bundle_the_config_is_outside_it() {
        let exe = Path::new("/Applications/hdcut.app/Contents/MacOS/hdcut");
        let home = Some(Path::new("/Users/a"));
        assert_eq!(path_for(true, exe, home), Some(PathBuf::from("/Users/a/Library/Application Support/hdcut/config.toml")));
        assert_eq!(path_for(false, exe, home), Some(exe.with_file_name("config.toml")));
        assert_eq!(path_for(true, Path::new("/opt/hdcut"), home), Some(PathBuf::from("/opt/config.toml")));
    }

    #[test]
    fn a_broken_file_is_kept_and_an_old_one_taken_over() {
        let dir = std::env::temp_dir().join(format!("hdcut-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (old, new) = (dir.join("old.toml"), dir.join("new/config.toml"));
        std::fs::write(&old, "ui_scale = 120").unwrap();
        take_over(&old, &new);
        assert_eq!(Config::load_from(&new).0.ui_scale, 120);
        std::fs::write(&new, "ui_scale = ").unwrap();
        take_over(&old, &new);
        let (config, broken) = Config::load_from(&new);
        assert_eq!(config, Config::default());
        assert!(broken.is_some_and(|b| b.kept));
        assert_eq!(std::fs::read_to_string(new.with_file_name("config.toml.bak")).unwrap(), "ui_scale = ");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unknown_keys_are_ignored() {
        assert_eq!(Config::parse("zoom = 3\nui_scale = 120").unwrap().ui_scale, 120);
    }
}
