//! Reads the access units back out of the MPEG-TS a piece's ffmpeg writes to its pipe: one PES
//! packet per picture, with its time stamp.

use std::io::{self, Read};

/// One coded picture.
#[derive(Clone, Debug, Default)]
pub struct AccessUnit {
    /// In 90 kHz ticks, as written (33 bit).
    pub pts: Option<i64>,
    pub data: Vec<u8>,
}

/// The video PES packets of a stream of 188 byte packets that carries one video stream.
pub struct Reader<R: Read> {
    input: R,
    buf: Vec<u8>,
    at: usize,
    len: usize,
    pid: Option<u16>,
    /// The PES packet being collected.
    pes: Vec<u8>,
    ended: bool,
}

fn timestamp(b: &[u8]) -> i64 {
    ((b[0] as i64 >> 1) & 7) << 30 | (b[1] as i64) << 22 | (b[2] as i64 >> 1) << 15 | (b[3] as i64) << 7 | b[4] as i64 >> 1
}

fn unit(pes: &[u8]) -> Option<AccessUnit> {
    if pes.len() < 9 || pes[..3] != [0, 0, 1] {
        return None;
    }
    let start = 9 + pes[8] as usize;
    let pts = (pes[7] & 0x80 != 0 && pes.len() >= 14).then(|| timestamp(&pes[9..14]));
    Some(AccessUnit { pts, data: pes.get(start..)?.to_vec() })
}

impl<R: Read> Reader<R> {
    pub fn new(input: R) -> Self {
        Reader { input, buf: vec![0; 188 * 1024], at: 0, len: 0, pid: None, pes: Vec::new(), ended: false }
    }

    /// The next 188 bytes, `None` at the end.
    fn fill(&mut self) -> io::Result<bool> {
        if self.len - self.at >= 188 {
            return Ok(true);
        }
        self.buf.copy_within(self.at..self.len, 0);
        self.len -= self.at;
        self.at = 0;
        while self.len < 188 {
            match self.input.read(&mut self.buf[self.len..]) {
                Ok(0) => return Ok(false),
                Ok(n) => self.len += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    pub fn next_unit(&mut self) -> io::Result<Option<AccessUnit>> {
        while !self.ended {
            if !self.fill()? {
                self.ended = true;
                return Ok(unit(&std::mem::take(&mut self.pes)));
            }
            let packet = &self.buf[self.at..self.at + 188];
            self.at += 188;
            if packet[0] != 0x47 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "not a transport stream"));
            }
            let pid = u16::from_be_bytes([packet[1] & 0x1f, packet[2]]);
            let start = packet[1] & 0x40 != 0;
            let control = packet[3] >> 4 & 3;
            if control & 1 == 0 {
                continue;
            }
            let skip = if control & 2 != 0 { 5 + packet[4] as usize } else { 4 };
            let Some(payload) = packet.get(skip..) else { continue };
            if self.pid.is_none() && start && payload.len() > 4 && payload[..3] == [0, 0, 1] && payload[3] & 0xf0 == 0xe0 {
                self.pid = Some(pid);
            }
            if self.pid != Some(pid) {
                continue;
            }
            if start {
                let done = unit(&self.pes);
                self.pes.clear();
                self.pes.extend_from_slice(payload);
                if done.is_some() {
                    return Ok(done);
                }
            } else {
                self.pes.extend_from_slice(payload);
            }
        }
        Ok(None)
    }
}
