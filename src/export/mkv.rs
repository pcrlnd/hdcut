//! A streaming Matroska writer for one video track, read by the final ffmpeg from its stdin.
//! Time stamps are in nanoseconds; a cluster holds one block, as a block can only be 32767
//! units from its cluster.

use std::io::{self, Write};

/// Added to every block's duration: a duration of 0 would be replaced by the frame's.
pub const AHEAD_BIAS_NS: u64 = 1000;

pub struct VideoTrack {
    /// `V_MPEG4/ISO/AVC`, `V_MPEGH/ISO/HEVC` or `V_MPEG2`.
    pub codec_id: &'static str,
    pub private: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sar: (u32, u32),
    /// Duration of a frame in nanoseconds.
    pub frame_ns: u64,
    /// 0 progressive, 1 top field first, 6 bottom field first.
    pub field_order: u8,
    /// Matrix, transfer, primaries and range as Matroska numbers, 0 when unknown.
    pub colour: [u8; 4],
}

fn id(out: &mut Vec<u8>, id: u32) {
    let bytes = id.to_be_bytes();
    let skip = bytes.iter().take_while(|&&b| b == 0).count();
    out.extend_from_slice(&bytes[skip..]);
}

fn size(out: &mut Vec<u8>, n: u64) {
    let mut len = 1;
    while len < 8 && n >= (1u64 << (7 * len)) - 1 {
        len += 1;
    }
    let v = n | (1u64 << (7 * len));
    out.extend_from_slice(&v.to_be_bytes()[8 - len..]);
}

fn element(out: &mut Vec<u8>, tag: u32, data: &[u8]) {
    id(out, tag);
    size(out, data.len() as u64);
    out.extend_from_slice(data);
}

fn number(out: &mut Vec<u8>, tag: u32, v: u64) {
    let bytes = v.to_be_bytes();
    let skip = bytes.iter().take_while(|&&b| b == 0).count().min(7);
    element(out, tag, &bytes[skip..]);
}

pub struct Writer<W: Write> {
    out: W,
}

impl<W: Write> Writer<W> {
    pub fn new(mut out: W, track: &VideoTrack) -> io::Result<Self> {
        let mut head = Vec::new();
        let mut e = Vec::new();
        number(&mut e, 0x4286, 1);
        number(&mut e, 0x42f7, 1);
        number(&mut e, 0x42f2, 4);
        number(&mut e, 0x42f3, 8);
        element(&mut e, 0x4282, b"matroska");
        number(&mut e, 0x4287, 4);
        number(&mut e, 0x4285, 2);
        element(&mut head, 0x1a45_dfa3, &e);
        // The segment's size is unknown: it ends with the stream.
        id(&mut head, 0x1853_8067);
        head.extend_from_slice(&[0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);

        let mut info = Vec::new();
        number(&mut info, 0x2a_d7b1, 1);
        element(&mut info, 0x4d80, b"hdcut");
        element(&mut info, 0x5741, b"hdcut");
        element(&mut head, 0x1549_a966, &info);

        let mut video = Vec::new();
        number(&mut video, 0xb0, track.width as u64);
        number(&mut video, 0xba, track.height as u64);
        number(&mut video, 0x54b0, track.width as u64 * track.sar.0.max(1) as u64);
        number(&mut video, 0x54ba, track.height as u64 * track.sar.1.max(1) as u64);
        number(&mut video, 0x54b2, 3); // the display size is an aspect ratio
        if track.field_order != 0 {
            number(&mut video, 0x9a, 1);
            number(&mut video, 0x9d, track.field_order as u64);
        }
        let mut colour = Vec::new();
        for (tag, v) in [0x55b1, 0x55ba, 0x55bb, 0x55b9].into_iter().zip(track.colour) {
            if v != 0 {
                number(&mut colour, tag, v as u64);
            }
        }
        if !colour.is_empty() {
            element(&mut video, 0x55b0, &colour);
        }

        let mut entry = Vec::new();
        number(&mut entry, 0xd7, 1);
        number(&mut entry, 0x73c5, 1);
        number(&mut entry, 0x83, 1);
        number(&mut entry, 0x9c, 0);
        element(&mut entry, 0x86, track.codec_id.as_bytes());
        if !track.private.is_empty() {
            element(&mut entry, 0x63a2, &track.private);
        }
        number(&mut entry, 0x23_e383, track.frame_ns);
        element(&mut entry, 0x22_b59c, b"und");
        element(&mut entry, 0xe0, &video);
        let mut tracks = Vec::new();
        element(&mut tracks, 0xae, &entry);
        element(&mut head, 0x1654_ae6b, &tracks);
        out.write_all(&head)?;
        Ok(Writer { out })
    }

    /// One block: the whole coded frame (both fields of a pair). `ahead` is how long before its
    /// display it is decoded; it travels as the block's duration, from which the final ffmpeg
    /// sets the decode time (Matroska has no place for one).
    pub fn block(&mut self, time_ns: u64, ahead_ns: u64, key: bool, data: &[u8]) -> io::Result<()> {
        let mut time = Vec::new();
        number(&mut time, 0xe7, time_ns);
        let mut block_head = Vec::new();
        id(&mut block_head, 0xa1);
        size(&mut block_head, data.len() as u64 + 4);
        block_head.extend_from_slice(&[0x81, 0, 0, 0]);
        let mut after = Vec::new();
        number(&mut after, 0x9b, ahead_ns + AHEAD_BIAS_NS);
        if !key {
            // A reference to an earlier block: not a key frame.
            element(&mut after, 0xfb, &[0xff]);
        }
        let group = block_head.len() + data.len() + after.len();
        let mut group_head = Vec::new();
        id(&mut group_head, 0xa0);
        size(&mut group_head, group as u64);
        let mut cluster = Vec::with_capacity(64);
        id(&mut cluster, 0x1f43_b675);
        size(&mut cluster, (time.len() + group_head.len() + group) as u64);
        cluster.extend_from_slice(&time);
        cluster.extend_from_slice(&group_head);
        cluster.extend_from_slice(&block_head);
        self.out.write_all(&cluster)?;
        self.out.write_all(data)?;
        self.out.write_all(&after)
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.out.flush()
    }
}
