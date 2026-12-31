//! mpv as the player: it shows the video, plays its own sound and is the clock. hdcut's position
//! follows mpv's, and seeking, stepping and pausing in either program move the other. Removed
//! parts are jumped over by a seek sent at the right moment, or labelled by a text on the screen.

use super::CutApp;
use super::tools_window::MpvSearch;
use crate::config::VideoPlayer;
use crate::i18n::tr;
use crate::index::Index;
use crate::mpv::{self, Action, Client, Clock, Event, Incoming, Kind, Msg, Tracker};
use serde_json::{Value, json};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A jump over a removed part is sent this long ahead of it.
const SCHEDULE_AHEAD: f64 = 0.5;
/// The id of the OSD overlay of the label.
const OVERLAY: u64 = 47;

/// What the application keeps about mpv.
#[derive(Default)]
pub(super) struct MpvPlayer {
    bridge: Option<Bridge>,
    /// The user closed mpv: the built-in player until asked again.
    off: bool,
    /// The missing mpv has been said.
    told_missing: bool,
}

impl MpvPlayer {
    pub(super) fn playing(&self) -> bool {
        self.bridge.as_ref().is_some_and(|b| b.playing)
    }
}

/// One running mpv and what is known of it.
struct Bridge {
    client: Option<Client>,
    tracker: Tracker,
    clock: Clock,
    path: std::path::PathBuf,
    index: Arc<Index>,
    loaded: bool,
    playing: bool,
    /// The unpause waits for the seek before it.
    unpause: bool,
    /// The frame to seek to next (the newest wish; one seek is out at a time).
    want: Option<u32>,
    /// mpv's latest `time-pos`.
    time: Option<f64>,
    speed: f64,
    /// The start of the removed range a jump is waiting for.
    scheduled: Option<u32>,
    /// The scheduled command is the pause before a removed part that reaches the end.
    pausing: bool,
    /// The ranges to jump over.
    removed: Vec<Range<u32>>,
    overlay: bool,
    volume: Option<(f32, bool)>,
    stream: Option<usize>,
}

impl Bridge {
    fn now(&self) -> f64 {
        self.client.as_ref().map_or(0.0, |c| c.secs(Instant::now()))
    }

    fn send(&mut self, command: Vec<Value>) -> u64 {
        self.client.as_mut().map_or(0, |c| c.send(command))
    }

    fn set_pause(&mut self, paused: bool) {
        let now = self.now();
        self.tracker.own_pause(paused, now);
        self.send(vec![json!("set_property"), json!("pause"), json!(paused)]);
    }

    fn seek_frame(&mut self, frame: u32) {
        let t = mpv::seek_time(&self.index, frame);
        let now = self.now();
        let id = self.send(vec![json!("seek"), json!(t), json!("absolute+exact")]);
        self.tracker.own_seek(t, id, now);
        self.clock.reset();
    }

    /// The file is loaded when mpv says so or shows something of it (it may have loaded before
    /// the connection was there).
    fn note_loaded(&mut self, m: &Msg) {
        self.loaded |= matches!(m, Msg::Event(Event::FileLoaded | Event::PlaybackRestart | Event::TimePos(Some(_))));
    }

    /// The pause before a removed tail has happened: the playing is over.
    fn note_stopped(&mut self, m: &Msg) {
        if self.pausing && matches!(m, Msg::Event(Event::Pause(true))) {
            self.pausing = false;
            self.scheduled = None;
            self.playing = false;
            self.tracker.set_playing(false);
        }
    }

    /// Drops a jump that has not been sent.
    fn unschedule(&mut self) {
        self.pausing = false;
        if self.scheduled.take().is_some() {
            if let Some(c) = &self.client {
                c.cancel_scheduled();
            }
            self.tracker.cancel_own_seek();
        }
    }

    fn pause(&mut self) {
        self.unschedule();
        self.unpause = false;
        if self.playing {
            self.playing = false;
            self.tracker.set_playing(false);
            self.set_pause(true);
        }
    }

    fn label(&mut self, show: bool) {
        if show == self.overlay {
            return;
        }
        self.overlay = show;
        let data = if show {
            // Red text with a dark edge in the top left corner; ASS colours are blue, green, red.
            format!("{{\\an7\\b1\\fs36\\bord3\\1c&H4D48E5&\\3c&H101010&}}{}", tr("Removed"))
        } else {
            String::new()
        };
        let format = if show { "ass-events" } else { "none" };
        if let Some(c) = &mut self.client {
            c.send_named(json!({ "name": "osd-overlay", "id": OVERLAY, "format": format, "data": data }));
        }
    }

    /// The jumps over the removed parts while playing: `frame` is mpv's now.
    fn skip(&mut self, frame: u32) {
        if self.tracker.own_pending() && self.scheduled.is_none() {
            return;
        }
        let len = self.index.len();
        let now = self.now();
        if self.scheduled.is_none()
            && let Some(r) = self.removed.iter().find(|r| r.contains(&frame)).cloned()
        {
            if r.end < len {
                self.seek_frame(r.end);
            } else {
                self.pause();
                self.seek_frame(r.start.saturating_sub(1));
            }
            return;
        }
        let Some(r) = self.removed.iter().find(|r| r.start > frame).cloned() else { return };
        if self.scheduled.is_some() {
            return;
        }
        let at = self.clock.at(now).or(self.time).unwrap_or_else(|| self.index.time(frame));
        let lead = self.index.time(r.start) - at;
        if !(0.0..SCHEDULE_AHEAD).contains(&lead) {
            return;
        }
        let wait = ((lead - self.index.frame_duration() * 0.5) / self.speed.max(0.01)).max(0.0);
        let due = Instant::now() + Duration::from_secs_f64(wait);
        let Some(client) = &mut self.client else { return };
        if r.end < len {
            let t = mpv::seek_time(&self.index, r.end);
            let id = client.send_at(vec![json!("seek"), json!(t), json!("absolute+exact")], Some(due));
            self.tracker.own_seek(t, id, now + wait);
        } else {
            // Nothing follows: it stops before the part.
            client.send_at(vec![json!("set_property"), json!("pause"), json!(true)], Some(due));
            self.tracker.own_pause(true, now + wait);
            self.pausing = true;
        }
        self.scheduled = Some(r.start);
    }
}

impl Drop for Bridge {
    /// Waits until mpv is gone (about a second at most), so none is left when hdcut ends.
    fn drop(&mut self) {
        if let Some(c) = self.client.take() {
            c.close();
        }
    }
}

impl CutApp {
    /// Whether mpv shows the video.
    pub(super) fn mpv_active(&self) -> bool {
        self.cfg.video_player == VideoPlayer::Mpv
            && !self.player.mpv.off
            && matches!(self.mpv_finder.state(&self.cfg.mpv_path), MpvSearch::Found(..))
    }

    /// The user closed mpv.
    pub(super) fn mpv_closed(&self) -> bool {
        self.player.mpv.off
    }

    pub(super) fn mpv_show_again(&mut self) {
        self.stop_play();
        self.player.mpv.off = false;
    }

    pub(super) fn mpv_close(&mut self) {
        self.player.mpv.bridge = None;
    }

    pub(super) fn mpv_pause(&mut self) {
        if let Some(b) = self.player.mpv.bridge.as_mut() {
            b.pause();
        }
    }

    /// Plays from `pos` (when jumping, from the end of a skipped range it is in).
    pub(super) fn mpv_play(&mut self) {
        let (skipped, skip) = self.skipped();
        let Some(doc) = self.doc.as_ref() else { return };
        if skip && let Some(r) = skipped.into_iter().find(|r| r.contains(&self.pos)) {
            self.pos = r.end.min(doc.index.len().saturating_sub(1));
        }
        let pos = self.pos;
        // mpv may still be starting: it then plays once it is there.
        if !self.mpv_ensure() {
            return;
        }
        if let Some(b) = self.player.mpv.bridge.as_mut() {
            b.playing = true;
            b.unpause = true;
            b.want = Some(pos);
            b.tracker.set_playing(true);
        }
        self.player.pos_seen = pos;
    }

    /// Starts mpv with the file unless it runs. False: there is none.
    fn mpv_ensure(&mut self) -> bool {
        let Some(doc) = self.doc.as_ref() else { return false };
        if self.player.mpv.bridge.as_ref().is_some_and(|b| b.path == doc.media.path && Arc::ptr_eq(&b.index, &doc.index)) {
            return true;
        }
        self.player.mpv.bridge = None;
        let MpvSearch::Found(program, _) = self.mpv_finder.state(&self.cfg.mpv_path) else { return false };
        let index = doc.index.clone();
        let path = doc.media.path.clone();
        let muted = self.player.muted();
        let options = vec![
            format!("--volume={:.1}", mpv::volume_of(self.cfg.play_volume_db)),
            format!("--mute={}", if muted { "yes" } else { "no" }),
            format!("--hr-seek-demuxer-offset={:.2}", mpv::demuxer_offset(&index)),
        ];
        let ctx = self.ctx.clone();
        match Client::start(&program, &path, &options, Arc::new(move || ctx.request_repaint())) {
            Ok(client) => {
                let mut b = Bridge {
                    client: Some(client),
                    tracker: Tracker::new(index.frame_duration()),
                    clock: Clock::new(),
                    path,
                    loaded: false,
                    playing: false,
                    unpause: false,
                    want: None,
                    time: None,
                    speed: 1.0,
                    scheduled: None,
                    pausing: false,
                    removed: Vec::new(),
                    overlay: false,
                    volume: Some((self.cfg.play_volume_db, muted)),
                    stream: None,
                    index,
                };
                let now = b.now();
                b.tracker.begin_load(b.index.frame_duration(), now);
                self.player.mpv.bridge = Some(b);
                true
            }
            Err(e) => {
                crate::console::log(format!("mpv: {e}"));
                self.error(e);
                self.player.mpv.off = true;
                false
            }
        }
    }

    /// Once per update. True while mpv is the player.
    pub(super) fn mpv_poll(&mut self) -> bool {
        if self.cfg.video_player != VideoPlayer::Mpv {
            self.player.mpv = MpvPlayer::default();
            return false;
        }
        if self.mpv_finder.state(&self.cfg.mpv_path) == MpvSearch::Missing && !self.player.mpv.told_missing {
            self.player.mpv.told_missing = true;
            self.info(tr("mpv was not found, using the built-in player"));
        }
        if !self.mpv_active() || !self.mpv_ensure() {
            self.player.mpv.bridge = None;
            return false;
        }
        loop {
            let Some(msg) = self.player.mpv.bridge.as_ref().and_then(|b| b.client.as_ref()?.try_recv()) else { break };
            if !self.mpv_take(msg) {
                return false;
            }
        }
        let acts = match self.player.mpv.bridge.as_mut() {
            Some(b) => {
                let now = b.now();
                b.tracker.tick(now)
            }
            None => Vec::new(),
        };
        for a in acts {
            self.mpv_apply(a);
        }
        self.mpv_follow();
        true
    }

    /// One message from mpv. False: mpv is gone.
    fn mpv_take(&mut self, msg: Incoming) -> bool {
        let Some(b) = self.player.mpv.bridge.as_mut() else { return false };
        match msg.kind {
            Kind::Connected => {}
            Kind::Closed(reason) => {
                crate::console::log(format!("mpv closed: {reason}"));
                self.player.mpv.bridge = None;
                self.player.mpv.off = true;
                self.info(tr("mpv was closed, using the built-in player"));
                return false;
            }
            Kind::Msg(m) => {
                let at = b.client.as_ref().map_or(0.0, |c| c.secs(msg.at));
                let was_loaded = b.loaded;
                b.note_loaded(&m);
                if b.loaded && !was_loaded {
                    b.want.get_or_insert(self.pos);
                }
                match &m {
                    Msg::Event(Event::Speed(v)) => {
                        b.speed = *v;
                        b.clock.set_speed(at, *v);
                    }
                    Msg::Event(Event::TimePos(Some(p))) if b.loaded => {
                        b.time = Some(*p);
                        // Playing, or still running after a pause of ours: mpv leads.
                        let own = b.playing || b.tracker.pause_pending();
                        if own && b.want.is_none() && (b.scheduled.is_some() || !b.tracker.busy()) {
                            if b.playing {
                                b.clock.note(at, *p);
                            }
                            self.pos = mpv::frame_of(&b.index, *p);
                            self.player.pos_seen = self.pos;
                        }
                    }
                    _ => {}
                }
                let acts = b.tracker.on_msg(at, &m);
                b.note_stopped(&m);
                // At the end of the file mpv stays on the last picture.
                if matches!(m, Msg::Event(Event::Eof(true))) && b.playing && !b.tracker.own_pending() {
                    b.playing = false;
                    b.tracker.set_playing(false);
                }
                for a in acts {
                    self.mpv_apply(a);
                }
            }
        }
        true
    }

    /// What the tracker found out becomes a change in mpv or in hdcut.
    fn mpv_apply(&mut self, a: Action) {
        let Some(b) = self.player.mpv.bridge.as_mut() else { return };
        match a {
            Action::QueryPos => {
                let id = b.send(vec![json!("get_property"), json!("time-pos")]);
                b.tracker.note_query(id);
            }
            // Seen by `note_loaded`.
            Action::Loaded => {}
            Action::OwnSeekDone(t) => {
                b.time = Some(t);
                b.scheduled = None;
                b.clock.reset();
                if b.playing && b.want.is_none() {
                    self.pos = mpv::frame_of(&b.index, t);
                    self.player.pos_seen = self.pos;
                }
            }
            Action::OwnSeekLost => b.scheduled = None,
            // The user's speed is the user's.
            Action::ResetSpeed => {}
            Action::UserSeek(t) => {
                self.player.around_cuts = false;
                b.unschedule();
                b.want = None;
                b.time = Some(t);
                b.clock.reset();
                self.pos = mpv::frame_of(&b.index, t);
                self.player.pos_seen = self.pos;
            }
            Action::UserPause => {
                b.unschedule();
                b.unpause = false;
                b.playing = false;
                b.tracker.set_playing(false);
            }
            Action::UserPlay(t) => {
                b.playing = true;
                b.tracker.set_playing(true);
                b.time = Some(t);
                b.clock.reset();
            }
        }
    }

    /// Brings mpv up to hdcut: position, playing, removed parts, volume and audio stream.
    fn mpv_follow(&mut self) {
        let (skipped, skip) = self.skipped();
        let volume = (self.cfg.play_volume_db, self.player.muted());
        let stream = self.player.stream;
        let Some(doc) = self.doc.as_ref() else { return };
        let pos = self.pos;
        let gone = doc.cuts.is_removed(pos);
        // Around the cuts some removed frames are played; those are labelled too.
        let jumped = skip && skipped.iter().any(|r| r.contains(&pos));
        let Some(b) = self.player.mpv.bridge.as_mut() else { return };
        if b.removed != skipped {
            b.unschedule();
            b.removed = skipped;
        }
        if !b.loaded {
            self.ctx.request_repaint_after(Duration::from_millis(40));
            return;
        }
        if pos != self.player.pos_seen {
            // hdcut moved: the newest place wins.
            b.unschedule();
            b.want = Some(pos);
            b.clock.reset();
            self.player.pos_seen = pos;
        }
        if let Some(frame) = b.want
            && !b.tracker.own_pending()
        {
            b.want = None;
            b.seek_frame(frame);
        }
        if b.unpause && b.want.is_none() && !b.tracker.own_pending() {
            b.unpause = false;
            b.set_pause(false);
        }
        if b.playing && skip && !b.unpause && b.want.is_none() {
            let now = b.now();
            let t = b.clock.at(now).or(b.time);
            if let Some(t) = t {
                let frame = mpv::frame_of(&b.index, t);
                b.skip(frame);
            }
        } else if !skip {
            b.unschedule();
        }
        b.label(gone && !(b.playing && jumped));
        if b.volume != Some(volume) {
            b.volume = Some(volume);
            b.send(vec![json!("set_property"), json!("volume"), json!(mpv::volume_of(volume.0))]);
            b.send(vec![json!("set_property"), json!("mute"), json!(volume.1)]);
        }
        if b.stream != Some(stream) {
            // mpv's own choice is left until another stream is chosen here.
            if b.stream.is_some() || stream > 0 {
                b.send(vec![json!("set_property"), json!("aid"), json!(stream + 1)]);
            }
            b.stream = Some(stream);
        }
        if let Some(c) = &b.client {
            c.set_fast(b.playing);
        }
        let wait = if b.playing {
            10
        } else if b.tracker.timers_pending() || b.want.is_some() {
            40
        } else {
            200
        };
        self.ctx.request_repaint_after(Duration::from_millis(wait));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffmpeg;
    use crate::{index, media};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU32};

    fn tool(name: &str) -> PathBuf {
        std::env::var_os("HDCUT_TEST_FFMPEG").map(PathBuf::from).unwrap_or_default().join(name)
    }

    /// 300 numbered MPEG-2 frames with B pictures, starting 0.88 s after the sound. (Not H.264:
    /// some Linux builds of mpv only have OpenH264, which cannot decode it exactly.)
    fn clip(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hdcut-mpv-bridge-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let video = "color=c=black:s=640x360:r=25,format=yuv420p,\
                     geq=lum='if(gt(mod(floor(N/pow(2,floor(X/40))),2),0.5),235,16)':cb=128:cr=128";
        let status = ffmpeg::command(&tool("ffmpeg"))
            .args(["-v", "error", "-y", "-itsoffset", "0.88", "-f", "lavfi", "-i", video, "-f", "lavfi", "-i", "sine=r=48000"])
            .args(["-map", "0:v", "-map", "1:a", "-frames:v", "300", "-t", "13", "-c:v", "mpeg2video", "-b:v", "2M", "-g", "25", "-bf", "2", "-c:a", "mp2"])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "cannot make {name}");
        path
    }

    fn open(path: &Path) -> Arc<Index> {
        let tools = ffmpeg::Tools { ffmpeg: tool("ffmpeg"), ffprobe: tool("ffprobe") };
        let media = media::probe(&tools, path).unwrap();
        Arc::new(index::build(&tools, &media, &AtomicU32::new(0), &AtomicBool::new(false)).unwrap())
    }

    fn bridge(path: &Path, index: Arc<Index>) -> Bridge {
        let program = crate::mpv::find("").expect("mpv").0;
        let options = vec![format!("--hr-seek-demuxer-offset={:.2}", mpv::demuxer_offset(&index)), "--no-config".into(), "--vo=null".into(), "--ao=null".into()];
        let client = Client::start(&program, path, &options, Arc::new(|| {})).unwrap();
        let mut b = Bridge {
            client: Some(client),
            tracker: Tracker::new(index.frame_duration()),
            clock: Clock::new(),
            path: path.to_owned(),
            loaded: false,
            playing: false,
            unpause: false,
            want: None,
            time: None,
            speed: 1.0,
            scheduled: None,
            pausing: false,
            removed: Vec::new(),
            overlay: false,
            volume: None,
            stream: None,
            index,
        };
        let now = b.now();
        b.tracker.begin_load(0.04, now);
        b
    }

    /// Takes the messages as the application does; gives every new `time-pos` and what the user
    /// did (nothing, here).
    fn pump(b: &mut Bridge, seen: &mut Vec<f64>, user: &mut Vec<Action>) {
        let mut acts = Vec::new();
        while let Some(msg) = b.client.as_ref().and_then(Client::try_recv) {
            let at = b.client.as_ref().map_or(0.0, |c| c.secs(msg.at));
            if let Kind::Closed(reason) = &msg.kind {
                println!("mpv closed: {reason}");
            }
            if let Kind::Msg(m) = msg.kind {
                b.note_loaded(&m);
                if let Msg::Event(Event::TimePos(Some(p))) = m {
                    b.time = Some(p);
                    seen.push(p);
                    if b.playing {
                        b.clock.note(at, p);
                    }
                }
                acts.extend(b.tracker.on_msg(at, &m));
                b.note_stopped(&m);
            }
        }
        let now = b.now();
        acts.extend(b.tracker.tick(now));
        for a in acts {
            match a {
                Action::QueryPos => {
                    let id = b.send(vec![json!("get_property"), json!("time-pos")]);
                    b.tracker.note_query(id);
                }
                Action::Loaded => {}
                Action::OwnSeekDone(t) => {
                    b.time = Some(t);
                    b.scheduled = None;
                    b.clock.reset();
                }
                Action::ResetSpeed => {}
                other => user.push(other),
            }
        }
    }

    #[track_caller]
    fn wait_for(b: &mut Bridge, seen: &mut Vec<f64>, user: &mut Vec<Action>, done: impl Fn(&Bridge) -> bool) {
        let t = Instant::now();
        while !done(b) {
            pump(b, seen, user);
            assert!(t.elapsed() < Duration::from_secs(40), "mpv does not answer: loaded {}, seeking {}, at {:?}", b.loaded, b.tracker.own_pending(), b.time);
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    #[ignore = "needs ffmpeg and mpv"]
    fn mpv_seeks_to_the_exact_frame_and_jumps_over_removed_parts() {
        for name in ["m.ts", "m.mkv", "m.mp4"] {
            let path = clip(name);
            let index = open(&path);
            let (mut seen, mut user) = (Vec::new(), Vec::new());
            // A busy machine can take longer than the connection is tried: then another one.
            let mut b = bridge(&path, index.clone());
            for _ in 0..3 {
                let started = Instant::now();
                while !b.loaded && started.elapsed() < Duration::from_secs(12) {
                    pump(&mut b, &mut seen, &mut user);
                    std::thread::sleep(Duration::from_millis(2));
                }
                if b.loaded {
                    break;
                }
                b = bridge(&path, index.clone());
            }
            wait_for(&mut b, &mut seen, &mut user, |b| b.loaded && !b.tracker.own_pending());
            let shot = path.with_extension("png");
            // Every kind of place: the start, around key frames, the end.
            let mut wrong = Vec::new();
            for n in [200, 0, 1, 2, 24, 25, 26, 27, 150, 3, 49, 50, 51, 101, 299, 57] {
                b.seek_frame(n);
                wait_for(&mut b, &mut seen, &mut user, |b| !b.tracker.own_pending());
                let _ = std::fs::remove_file(&shot);
                b.send(vec![json!("screenshot-to-file"), json!(shot.to_string_lossy()), json!("video")]);
                let t = Instant::now();
                let mut number = None;
                while number.is_none() && t.elapsed() < Duration::from_secs(10) {
                    std::thread::sleep(Duration::from_millis(50));
                    number = image::open(&shot).ok().map(|img| {
                        let img = img.to_luma8();
                        (0..16u32).map(|k| u32::from(img.get_pixel(k * 40 + 20, 180).0[0] > 128) << k).sum::<u32>()
                    });
                }
                let reported = b.time.map(|t| mpv::frame_of(&index, t));
                if number != Some(n) || reported != Some(n) {
                    wrong.push((n, number, reported));
                }
            }
            assert_eq!(wrong, [], "{name}: (wanted, pictured, reported)");

            // Playing over two removed parts.
            b.removed = vec![30..60, 80..90];
            b.seek_frame(10);
            wait_for(&mut b, &mut seen, &mut user, |b| !b.tracker.own_pending());
            user.clear();
            seen.clear();
            b.playing = true;
            b.tracker.set_playing(true);
            b.set_pause(false);
            let t = Instant::now();
            while b.time.is_none_or(|t| mpv::frame_of(&index, t) < 110) {
                pump(&mut b, &mut seen, &mut user);
                let now = b.now();
                if let Some(t) = b.clock.at(now).or(b.time) {
                    let frame = mpv::frame_of(&index, t);
                    b.skip(frame);
                }
                assert!(t.elapsed() < Duration::from_secs(15), "{name}: stuck at {:?}", b.time);
                std::thread::sleep(Duration::from_millis(5));
            }
            let frames: Vec<u32> = seen.iter().map(|&t| mpv::frame_of(&index, t)).collect();
            let inside: Vec<u32> = frames.iter().copied().filter(|&f| b.removed.iter().any(|r| r.contains(&f))).collect();
            let kept = (10..30).chain(60..80).chain(90..110).filter(|f| frames.contains(f)).count();
            println!("{name}: removed pictures shown {inside:?}, kept pictures reported {kept} of 60");
            for part in &b.removed {
                let shown = inside.iter().filter(|f| part.contains(f)).count();
                assert!(shown <= 1, "{name}: {inside:?}");
            }
            assert!(kept >= 54, "{name}: {frames:?}");
            assert_eq!(user, [], "{name}: taken for the user's doing");
            // A removed part up to the end stops the playing before it.
            b.removed = vec![250..300];
            b.seek_frame(230);
            wait_for(&mut b, &mut seen, &mut user, |b| !b.tracker.own_pending());
            user.clear();
            b.playing = true;
            b.tracker.set_playing(true);
            b.set_pause(false);
            let t = Instant::now();
            while b.playing {
                pump(&mut b, &mut seen, &mut user);
                let now = b.now();
                if let Some(t) = b.clock.at(now).or(b.time).filter(|_| b.playing) {
                    let frame = mpv::frame_of(&index, t);
                    b.skip(frame);
                }
                assert!(t.elapsed() < Duration::from_secs(15), "{name}: did not stop, at {:?}", b.time);
                std::thread::sleep(Duration::from_millis(5));
            }
            let at = b.time.map(|t| mpv::frame_of(&index, t));
            assert!(b.scheduled.is_none() && at.is_some_and(|f| (248..=250).contains(&f)), "{name}: stopped at {at:?}");
            assert_eq!(user, [], "{name}: taken for the user's doing");

            // A seek in mpv is the user's.
            b.set_pause(true);
            b.playing = false;
            b.tracker.set_playing(false);
            wait_for(&mut b, &mut seen, &mut user, |b| !b.tracker.pause_pending());
            user.clear();
            b.send(vec![json!("seek"), json!(mpv::seek_time(&index, 200)), json!("absolute+exact")]);
            let t = Instant::now();
            while !user.iter().any(|a| matches!(a, Action::UserSeek(p) if mpv::frame_of(&index, *p) == 200)) {
                pump(&mut b, &mut seen, &mut user);
                assert!(t.elapsed() < Duration::from_secs(10), "{name}: {user:?}");
                std::thread::sleep(Duration::from_millis(5));
            }

            // Playing the removed parts too: every frame is passed, with the label on the inside.
            b.seek_frame(20);
            wait_for(&mut b, &mut seen, &mut user, |b| !b.tracker.own_pending());
            user.clear();
            seen.clear();
            b.playing = true;
            b.tracker.set_playing(true);
            b.set_pause(false);
            let t = Instant::now();
            while b.time.is_none_or(|t| mpv::frame_of(&index, t) < 70) {
                pump(&mut b, &mut seen, &mut user);
                if let Some(t) = b.time {
                    let frame = mpv::frame_of(&index, t);
                    b.label(b.removed.iter().any(|r| r.contains(&frame)));
                }
                assert!(t.elapsed() < Duration::from_secs(15), "{name}: stuck at {:?}", b.time);
                std::thread::sleep(Duration::from_millis(5));
            }
            let played = (30..60).filter(|&f| seen.iter().any(|&t| mpv::frame_of(&index, t) == f)).count();
            println!("{name}: played through, {played} of 30 removed frames reported");
            assert!(played >= 27, "{name}: {played}");
            assert!(!b.overlay, "{name}: the label stayed");
            assert_eq!(user, [], "{name}: taken for the user's doing");

            // Closing mpv is noticed.
            b.send(vec![json!("quit")]);
            let t = Instant::now();
            let mut closed = false;
            while !closed {
                while let Some(msg) = b.client.as_ref().and_then(Client::try_recv) {
                    closed |= matches!(msg.kind, Kind::Closed(_));
                }
                assert!(t.elapsed() < Duration::from_secs(10), "{name}: the end of mpv went unnoticed");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}
