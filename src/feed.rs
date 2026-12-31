//! The exact input of an ffmpeg run that starts at a key frame, for the preview, the export and
//! the detection.
//!
//! An MPEG-TS recording is never sought by time: its bytes from the key frame's position on are
//! written to ffmpeg's stdin, after a PAT and the PMT that is in the file. mp4 and mkv are sought
//! with `-ss`. Both keep the time stamps (`-copyts`), so the caller picks its pictures by exact
//! pts, never by counting time.

#![allow(dead_code)]

use crate::index::Index;
use crate::media::{Container, MediaInfo};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread::JoinHandle;

/// Video packets fed beyond the last wanted one, so the decoder has all it needs.
const MARGIN_PACKETS: usize = 40;
/// How much of the start of a TS file is looked at for the packet size and the tables.
const HEAD: usize = 2 * 1024 * 1024;
/// TS packets read at once.
const CHUNK_PACKETS: usize = 2048;

#[derive(Clone, Debug, PartialEq)]
pub struct FeedSpec {
    pub path: PathBuf,
    pub container: Container,
    /// The key frame the input starts at.
    pub from: u32,
    /// mp4 and mkv: the `-ss` time (none at the start of the file).
    pub seek: Option<f64>,
    /// TS: the bytes to feed, `end` exclusive (none: to the end of the file).
    pub begin: u64,
    pub end: Option<u64>,
    pub h264: bool,
}

impl FeedSpec {
    /// The input that starts at key frame `from` (see `Index::decode_start`) and holds at least
    /// the frames before `until` (`None`: all of them).
    pub fn new(media: &MediaInfo, index: &Index, from: u32, until: Option<u32>) -> FeedSpec {
        let ts = media.container == Container::Ts;
        let from = from.min(index.len().saturating_sub(1));
        let mut spec = FeedSpec {
            path: media.path.clone(),
            container: media.container,
            from,
            seek: None,
            begin: 0,
            end: None,
            h264: media.video.codec == "h264",
        };
        let Some(frame) = index.frames.get(from as usize) else { return spec };
        if !ts {
            // Half a millisecond later than the key frame, so that rounding cannot seek before it.
            spec.seek = (from > 0).then(|| index.time(from) + 0.0005);
            return spec;
        }
        let start = frame.packet as usize;
        spec.begin = index.packets[..=start].iter().rev().find(|p| p.pos >= 0).map_or(0, |p| p.pos as u64);
        if let Some(until) = until.filter(|&u| u < index.len()) {
            let last = index.frames[from as usize..until.max(from + 1) as usize]
                .iter()
                .map(|f| f.packet as usize + f.packets as usize - 1)
                .max()
                .unwrap_or(start);
            spec.end = index
                .packets
                .get(last + MARGIN_PACKETS..)
                .and_then(|rest| rest.iter().find(|p| p.pos >= 0))
                .map(|p| p.pos as u64);
        }
        spec
    }

    /// The options up to and including `-i`.
    pub fn input_args(&self) -> Vec<OsString> {
        let mut a: Vec<OsString> = Vec::new();
        // Recordings with non-IDR key frames: without this ffmpeg's H.264 decoder guesses too few
        // reordered pictures and drops some after a scene change.
        if self.h264 {
            a.extend(["-strict", "1"].map(OsString::from));
        }
        if self.container == Container::Ts {
            a.extend(["-f", "mpegts", "-copyts", "-i", "pipe:0"].map(OsString::from));
        } else {
            if let Some(t) = self.seek {
                a.extend(["-ss".into(), format!("{t:.6}").into(), "-noaccurate_seek".into()]);
            }
            a.extend(["-copyts".into(), "-i".into(), self.path.clone().into()]);
        }
        a
    }

    /// The `-map` value of a stream. In a TS fed from the middle the order of the streams can
    /// differ, so it is named by its pid.
    pub fn map(&self, stream_index: usize, stream_id: Option<u32>) -> String {
        match stream_id {
            Some(pid) if self.container == Container::Ts => format!("0:i:{pid:#x}"),
            _ => format!("0:{stream_index}"),
        }
    }

    /// Starts `command` (which has `input_args` in it) and, for TS, the thread that writes the
    /// file into its stdin. `video` is the video pid, to choose the program.
    pub fn spawn(&self, mut command: Command, video_pid: Option<u32>) -> io::Result<Feed> {
        if self.container != Container::Ts {
            return Ok(Feed { child: command.stdin(Stdio::null()).spawn()?, writer: None });
        }
        let file = File::open(&self.path)?;
        let mut child = command.stdin(Stdio::piped()).spawn()?;
        let stdin = child.stdin.take();
        let (begin, end) = (self.begin, self.end);
        let writer = stdin.map(|pipe| {
            std::thread::spawn(move || {
                // A broken pipe is ffmpeg having what it wants.
                let _ = write_ts(file, begin, end, video_pid, pipe);
            })
        });
        Ok(Feed { child, writer })
    }
}

/// A running ffmpeg with its input; killed when dropped.
pub struct Feed {
    pub child: Child,
    writer: Option<JoinHandle<()>>,
}

impl Feed {
    pub fn kill(&mut self) {
        let _ = self.child.kill();
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        }
    }
}

// --- MPEG-TS ---

/// The layout of a transport stream: the size of its packets and where the first sync byte is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// 188, 192 (m2ts: 4 bytes of time in front) or 204 (with error correction).
    pub stride: usize,
    pub phase: usize,
}

pub fn layout(head: &[u8]) -> Option<Layout> {
    for stride in [188, 192, 204] {
        for phase in 0..stride {
            let mut n = 0;
            while n < 8 && head.get(phase + n * stride) == Some(&0x47) {
                n += 1;
            }
            if n == 8 || (n >= 2 && head.len() < phase + n * stride + 1) {
                return Some(Layout { stride, phase });
            }
        }
    }
    None
}

fn pid_of(packet: &[u8]) -> u16 {
    u16::from_be_bytes([packet[1] & 0x1f, packet[2]])
}

/// The payload of a 188 byte packet and whether a unit starts in it.
fn payload(packet: &[u8]) -> Option<(&[u8], bool)> {
    let control = packet[3] >> 4 & 3;
    if control & 1 == 0 {
        return None;
    }
    let mut at = 4;
    if control & 2 != 0 {
        at += 1 + packet[4] as usize;
    }
    Some((packet.get(at..)?, packet[1] & 0x40 != 0))
}

/// The first whole section with `table_id` on `pid` for which `want` is true.
fn find_section(packets: &[&[u8]], pid: u16, table_id: u8, want: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut open = false;
    for p in packets.iter().filter(|p| pid_of(p) == pid) {
        let Some((mut data, start)) = payload(p) else { continue };
        if start {
            let pointer = *data.first()? as usize;
            if open {
                buf.extend_from_slice(data.get(1..1 + pointer)?);
                if let Some(s) = whole_section(&buf, table_id).filter(|s| want(s)) {
                    return Some(s);
                }
            }
            data = data.get(1 + pointer..)?;
            buf.clear();
            open = true;
        }
        if open {
            buf.extend_from_slice(data);
            if let Some(s) = whole_section(&buf, table_id) {
                if want(&s) {
                    return Some(s);
                }
                open = false;
            }
        }
    }
    None
}

fn whole_section(buf: &[u8], table_id: u8) -> Option<Vec<u8>> {
    if buf.len() < 3 || buf[0] != table_id {
        return None;
    }
    let len = 3 + (u16::from_be_bytes([buf[1] & 0x0f, buf[2]]) as usize);
    (len >= 12 && buf.len() >= len).then(|| buf[..len].to_vec())
}

/// (program number, PMT pid) of a PAT section.
fn programs(pat: &[u8]) -> Vec<(u16, u16)> {
    pat[8..pat.len() - 4]
        .chunks_exact(4)
        .map(|c| (u16::from_be_bytes([c[0], c[1]]), u16::from_be_bytes([c[2] & 0x1f, c[3]])))
        .filter(|(n, _)| *n != 0)
        .collect()
}

/// The elementary stream pids of a PMT section.
fn pmt_streams(pmt: &[u8]) -> Vec<u16> {
    let info = u16::from_be_bytes([pmt[10] & 0x0f, pmt[11]]) as usize;
    let end = pmt.len() - 4;
    let mut at = 12 + info;
    let mut out = Vec::new();
    while at + 5 <= end {
        out.push(u16::from_be_bytes([pmt[at + 1] & 0x1f, pmt[at + 2]]));
        at += 5 + u16::from_be_bytes([pmt[at + 3] & 0x0f, pmt[at + 4]]) as usize;
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= (b as u32) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 { (crc << 1) ^ 0x04c1_1db7 } else { crc << 1 };
        }
    }
    crc
}

/// A PAT that lists only this program.
fn single_pat(pat: &[u8], program: u16, pmt_pid: u16) -> Vec<u8> {
    let mut s = vec![0x00, 0xb0, 13, pat[3], pat[4], pat[5], 0, 0];
    s.extend_from_slice(&program.to_be_bytes());
    s.extend_from_slice(&(pmt_pid | 0xe000).to_be_bytes());
    let crc = crc32(&s);
    s.extend_from_slice(&crc.to_be_bytes());
    s
}

/// A section as TS packets.
fn packetize(section: &[u8], pid: u16, counter: &mut u8) -> Vec<u8> {
    let mut data = vec![0u8];
    data.extend_from_slice(section);
    let mut out = Vec::new();
    for (i, chunk) in data.chunks(184).enumerate() {
        let unit = if i == 0 { 0x40 } else { 0 };
        out.extend_from_slice(&[0x47, unit | (pid >> 8) as u8, pid as u8, 0x10 | (*counter & 0x0f)]);
        *counter = counter.wrapping_add(1);
        out.extend_from_slice(chunk);
        out.resize(out.len() + 184 - chunk.len(), 0xff);
    }
    out
}

/// The tables written in front of the stream: the PAT reduced to the video's program and its PMT.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tables {
    pub pat: Vec<u8>,
    pub pmt_pid: u16,
    pub pmt: Vec<u8>,
}

/// `packets` are 188 byte TS packets.
pub fn tables(packets: &[&[u8]], video_pid: u16) -> Option<Tables> {
    let pat = find_section(packets, 0, 0, |_| true)?;
    for (program, pmt_pid) in programs(&pat) {
        if let Some(pmt) = find_section(packets, pmt_pid, 2, |s| pmt_streams(s).contains(&video_pid)) {
            return Some(Tables { pat: single_pat(&pat, program, pmt_pid), pmt_pid, pmt });
        }
    }
    None
}

/// Writes the tables and then the 188 byte packets of `[begin, end)` of the file. Every PAT in
/// the stream is replaced by the reduced one.
fn write_ts(mut file: File, begin: u64, end: Option<u64>, video_pid: Option<u32>, mut out: impl Write) -> io::Result<()> {
    let mut head = vec![0u8; HEAD];
    let n = read_full(&mut file, &mut head)?;
    head.truncate(n);
    let Some(Layout { stride, phase }) = layout(&head) else {
        // Not a recognisable layout: ffmpeg gets the bytes as they are.
        file.seek(SeekFrom::Start(begin))?;
        let length = end.map_or(u64::MAX, |e| e.saturating_sub(begin));
        io::copy(&mut file.take(length), &mut out)?;
        return Ok(());
    };
    let packets: Vec<&[u8]> = head[phase..].chunks(stride).filter_map(|c| c.get(..188)).filter(|c| c[0] == 0x47).collect();
    let tables = video_pid.and_then(|pid| tables(&packets, pid as u16));
    let (mut pat_count, mut pmt_count) = (0u8, 0u8);
    if let Some(t) = &tables {
        out.write_all(&packetize(&t.pat, 0, &mut pat_count))?;
        out.write_all(&packetize(&t.pmt, t.pmt_pid, &mut pmt_count))?;
    }
    drop(packets);
    drop(head);
    // Back to the start of the packet that holds `begin`.
    let (stride64, phase64) = (stride as u64, phase as u64);
    let mut at = phase64 + begin.saturating_sub(phase64) / stride64 * stride64;
    file.seek(SeekFrom::Start(at))?;
    let mut buf = vec![0u8; stride * CHUNK_PACKETS];
    let mut pass = Vec::with_capacity(188 * CHUNK_PACKETS);
    let mut have = 0;
    loop {
        if end.is_some_and(|e| at >= e) {
            break;
        }
        let got = read_full(&mut file, &mut buf[have..])?;
        have += got;
        let mut used = 0;
        pass.clear();
        while used + 188 <= have && end.is_none_or(|e| at < e) {
            if buf[used] != 0x47 {
                // Damaged: find the next place with two sync bytes one packet apart.
                let skip = (used + 1..have)
                    .find(|&i| buf[i] == 0x47 && buf.get(i + stride).is_none_or(|&b| b == 0x47))
                    .unwrap_or(have)
                    - used;
                used += skip;
                at += skip as u64;
                continue;
            }
            let packet = &buf[used..used + 188];
            match &tables {
                Some(t) if pid_of(packet) == 0 => {
                    if packet[1] & 0x40 != 0 {
                        pass.extend_from_slice(&packetize(&t.pat, 0, &mut pat_count));
                    }
                }
                _ => pass.extend_from_slice(packet),
            }
            let step = stride.min(have - used);
            used += step;
            at += step as u64;
        }
        out.write_all(&pass)?;
        if got == 0 {
            break;
        }
        buf.copy_within(used..have, 0);
        have -= used;
    }
    out.flush()
}

/// Fills `buf` unless the file ends first.
fn read_full(file: &mut File, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(stride: usize, phase: usize, packets: &[Vec<u8>]) -> Vec<u8> {
        let mut v = vec![0u8; phase];
        for p in packets {
            v.extend_from_slice(p);
            v.resize(v.len() + stride - 188, 0);
        }
        v
    }

    fn pmt(video: u16) -> Vec<u8> {
        let mut s = vec![0x02, 0xb0, 18, 0, 7, 0xc1, 0, 0, 0xe0 | (video >> 8) as u8, video as u8, 0xf0, 0];
        s.extend_from_slice(&[0x1b, 0xe0 | (video >> 8) as u8, video as u8, 0xf0, 0]);
        let crc = crc32(&s);
        s.extend_from_slice(&crc.to_be_bytes());
        s
    }

    #[test]
    fn finds_the_layout() {
        let p: Vec<Vec<u8>> = (0..10).map(|_| packetize(&pmt(0x100), 0x100, &mut 0)).collect();
        assert_eq!(layout(&stream(188, 0, &p)), Some(Layout { stride: 188, phase: 0 }));
        assert_eq!(layout(&stream(192, 4, &p)), Some(Layout { stride: 192, phase: 4 }));
    }

    #[test]
    fn keeps_only_the_video_program() {
        // A PAT of two programs; only the second one has its PMT in the file.
        let mut pat = vec![0x00, 0xb0, 17, 0, 1, 0xc1, 0, 0, 0, 1, 0xe0, 0x20, 0, 2, 0xe0, 0x30];
        let crc = crc32(&pat);
        pat.extend_from_slice(&crc.to_be_bytes());
        let mut all = packetize(&pat, 0, &mut 0);
        all.extend(packetize(&pmt(0x1f5), 0x30, &mut 0));
        let packets: Vec<&[u8]> = all.chunks(188).collect();
        let t = tables(&packets, 0x1f5).unwrap();
        assert_eq!(t.pmt_pid, 0x30);
        assert_eq!(programs(&t.pat), [(2, 0x30)]);
        assert_eq!(crc32(&t.pat), 0);
        assert!(tables(&packets, 0x99).is_none());
    }

    #[test]
    fn maps_a_ts_stream_by_pid() {
        let spec = FeedSpec { path: "a.ts".into(), container: Container::Ts, from: 0, seek: None, begin: 0, end: None, h264: false };
        assert_eq!(spec.map(0, Some(501)), "0:i:0x1f5");
        assert_eq!(spec.map(2, None), "0:2");
    }
}
