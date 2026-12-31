//! Every setting of the general detection, with the defaults of the specification.

/// Settings of the general detection. Sizes are in the pixels of a 1920x1080 picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    /// Grey levels above this count as bright.
    pub max_brightness: u8,
    /// Grey levels above this end a dark border line.
    pub test_brightness: u8,
    /// Largest mean brightness of a black frame.
    pub max_avg_brightness: u8,
    /// How many bright grey levels a black frame may have, per 720x480 pixels.
    pub maxbright: u32,
    /// A frame with a uniformity below this is flat.
    pub non_uniformity: u32,
    /// Differences from the mean up to this do not count for the uniformity.
    pub noise_level: u8,
    /// Margin that is not measured.
    pub border: u32,
    /// Candidates louder than this are dropped; 0 derives it and `max_silence` from the file.
    pub max_volume: u32,
    /// Volume below which a frame belongs to a silence.
    pub max_silence: u32,
    /// Frames a silence must be longer than.
    pub min_silence: u32,
    /// A cut gets the quietest volume within this many frames of it.
    pub volume_slip: u32,
    /// Shortest and longest commercial break, seconds.
    pub min_commercialbreak: f64,
    pub max_commercialbreak: f64,
    /// Deviation: with the logo in use a break without it may be this long (breaks of more than
    /// ten minutes are common in Europe). A longer one is shortened, not dropped.
    pub max_logo_break: f64,
    /// A stretch up to this long at the start or end of the file that touches a break belongs
    /// to it, seconds.
    pub edge_slack: f64,
    /// Longest single commercial, seconds (limits the combined lengths).
    pub max_commercial_size: f64,
    /// A block longer than this is not an advert, seconds.
    pub min_show_segment_length: f64,
    /// Blocks scoring above this are commercials.
    pub global_threshold: f64,
    /// Recording padding before and after the broadcast, seconds; H1 is bolder inside it.
    pub added_recording: f64,

    /// Cut groups: candidates closer than this many seconds are one cut.
    pub group_gap: f64,
    /// Blocks are merged into their predecessor below this many dark frames between them.
    pub min_black_frames_for_break: u32,
    /// Join blocks when the logo is there on both sides of the cut.
    pub connect_blocks_with_logo: bool,
    /// An aspect change that lasts less than this is ignored, seconds.
    pub ar_persist: f64,
    /// Ratios closer than this are the same.
    pub ar_delta: f32,
    /// Add cut candidates where the aspect ratio changes.
    pub cut_on_ar_change: bool,
    /// Add cut candidates where the audio channel count changes.
    pub cut_on_ac_change: bool,

    /// Score factors.
    pub length_strict_modifier: f64,
    pub length_nonstrict_modifier: f64,
    pub combined_length_strict_modifier: f64,
    pub combined_length_nonstrict_modifier: f64,
    pub logo_present_modifier: f64,
    /// Factor for a block without logo when the logo covers much of the file.
    pub no_logo_modifier: f64,
    pub excessive_length_modifier: f64,
    pub ar_wrong_modifier: f64,
    /// 1.0: the channel count is no evidence by itself.
    pub ac_wrong_modifier: f64,
    /// Heuristics that are off: bit n-1 disables Hn.
    pub disable_heuristics: u32,

    /// Logo: seconds between two samples.
    pub logo_interval: f64,
    pub logo_max_percentage_of_screen: f64,
    /// Fewest samples to learn graphics from.
    pub min_logo_samples: u32,
    /// Learning: a gradient this strong counts.
    pub overlay_edge: i8,
    /// Learning: a gradient belongs to a graphic when this share of the samples more has it with
    /// one sign than with the other.
    pub overlay_share: f64,
    /// A correlation from here on shows the graphic, one below `overlay_absent` its absence.
    pub overlay_present: f64,
    pub overlay_absent: f64,
    /// On a background brighter than this a missing white graphic says nothing.
    pub overlay_bright: u8,
    /// Longest stretch that cannot be told apart that is filled in between two sightings, and
    /// beside only one, seconds.
    pub unknown_bridge: f64,
    pub one_sided_bridge: f64,
    /// Shorter absences are ignored, seconds.
    pub logo_off_seconds: f64,
    /// Several graphics are one "logo" when they are all there for at least this share of the
    /// time of the rarest of them.
    pub joint_share: f64,
    /// Coverage below `logo_fraction - 0.05` or above `logo_percentile` disables the logo.
    pub logo_fraction: f64,
    pub logo_percentile: f64,
    /// Seconds cut from both ends of every logo interval.
    pub shrink_logo: f64,
    /// Seconds of positive samples that switch a logo interval on. Deviation: 15, not 10, so
    /// that a few samples that straddle two graphics in a break do not count as programme.
    pub logo_on_seconds: f64,
    /// ffmpeg processes that measure parts of the file at the same time (at most half the cores).
    pub max_decoders: u32,
    /// Only the pictures near quiet sound and near logo changes are all decoded (the rest of
    /// the file is judged by its key frames): seconds around a logo change, and the largest
    /// share of the file the quiet stretches may claim.
    pub window_margin: f64,
    pub max_window_share: f64,
    /// Sound this quiet (and no louder than `max_volume`) calls for a window. Narrower than
    /// the volume filter allows: quiet broadcasts are below `max_volume` most of the time.
    pub window_volume: u32,
    /// Frames on each side of a quiet stretch.
    pub window_slip: u32,
    /// Shorter quiet stretches get no window.
    pub window_min_frames: u32,

    // Separate steps that the specification does not have, for channels that cut without black.
    /// Add cut candidates where the logo appears or goes, at the strongest scene change near it.
    pub logo_cuts: bool,
    /// Seconds around a logo transition searched for that scene change.
    pub logo_cut_window: f64,
    /// Never remove frames on which the logo was found (the programme is safe, promos with the
    /// logo stay).
    pub keep_logo_frames: bool,
    /// With the logo in use, a shorter break is not proposed, seconds: a scene that hides the
    /// logo lasts seconds, a break lasts minutes.
    pub min_logo_break: f64,
}

impl Default for Params {
    fn default() -> Params {
        Params {
            max_brightness: 60,
            test_brightness: 40,
            max_avg_brightness: 19,
            maxbright: 1,
            non_uniformity: 500,
            noise_level: 5,
            border: 10,
            max_volume: 500,
            max_silence: 100,
            min_silence: 12,
            volume_slip: 40,
            min_commercialbreak: 20.0,
            max_commercialbreak: 600.0,
            max_logo_break: 1200.0,
            edge_slack: 10.0,
            max_commercial_size: 120.0,
            min_show_segment_length: 120.0,
            global_threshold: 1.05,
            added_recording: 14.0 * 60.0,
            group_gap: 1.0,
            min_black_frames_for_break: 1,
            connect_blocks_with_logo: true,
            ar_persist: 0.8,
            ar_delta: 0.08,
            cut_on_ar_change: true,
            cut_on_ac_change: true,
            length_strict_modifier: 3.0,
            length_nonstrict_modifier: 1.5,
            combined_length_strict_modifier: 2.0,
            combined_length_nonstrict_modifier: 1.25,
            logo_present_modifier: 0.01,
            no_logo_modifier: 2.0,
            excessive_length_modifier: 0.01,
            ar_wrong_modifier: 2.0,
            ac_wrong_modifier: 1.0,
            disable_heuristics: 0,
            logo_interval: 1.0,
            logo_max_percentage_of_screen: 0.12,
            min_logo_samples: 50,
            overlay_edge: 5,
            overlay_share: 0.33,
            overlay_present: 0.45,
            overlay_absent: 0.25,
            overlay_bright: 215,
            unknown_bridge: 60.0,
            one_sided_bridge: 10.0,
            logo_off_seconds: 5.0,
            joint_share: 0.75,
            logo_fraction: 0.40,
            logo_percentile: 0.92,
            shrink_logo: 5.0,
            logo_on_seconds: 15.0,
            max_decoders: 4,
            window_margin: 1.5,
            max_window_share: 0.25,
            window_volume: 100,
            window_slip: 25,
            window_min_frames: 3,
            logo_cuts: true,
            logo_cut_window: 3.0,
            keep_logo_frames: true,
            min_logo_break: 60.0,
        }
    }
}
