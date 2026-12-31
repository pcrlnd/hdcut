//! Bit reading and writing and the NAL unit plumbing of H.264 and HEVC.

/// Removes the emulation prevention bytes of a NAL unit.
pub fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// Appends `rbsp` with emulation prevention bytes.
pub fn escape_into(rbsp: &[u8], out: &mut Vec<u8>) {
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    // A NAL unit must not end in a zero byte pair (cabac_zero_words).
    if zeros >= 2 {
        out.push(3);
    }
}

/// The position of the next `00 00 01` at or after `from`.
fn start_code(data: &[u8], from: usize) -> Option<usize> {
    let mut i = from + 2;
    while i < data.len() {
        match data[i] {
            1 if data[i - 1] == 0 && data[i - 2] == 0 => return Some(i - 2),
            0 => i += 1,
            _ => i += 3,
        }
    }
    None
}

/// The NAL units of an Annex B stream, without start codes.
pub fn nals(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let Some(mut at) = start_code(data, 0) else { return out };
    loop {
        let begin = at + 3;
        let next = start_code(data, begin);
        let mut end = next.unwrap_or(data.len());
        // Zeros before a start code belong to it.
        while end > begin && data[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            out.push(&data[begin..end]);
        }
        match next {
            Some(n) => at = n,
            None => return out,
        }
    }
}

pub fn push_nal(out: &mut Vec<u8>, nal: &[u8]) {
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
}

/// Reads bits, most significant first. Reading past the end gives zeros and sets `failed`.
pub struct BitReader<'a> {
    data: &'a [u8],
    pub pos: usize,
    pub failed: bool,
}

impl<'a> BitReader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        BitReader { data, pos: 0, failed: false }
    }

    pub fn bit(&mut self) -> u32 {
        let Some(&byte) = self.data.get(self.pos / 8) else {
            self.failed = true;
            return 0;
        };
        let v = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        v as u32
    }

    pub fn flag(&mut self) -> bool {
        self.bit() == 1
    }

    pub fn u(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| (v << 1) | self.bit())
    }

    pub fn skip(&mut self, n: usize) {
        self.pos += n;
        if self.pos > self.data.len() * 8 {
            self.failed = true;
        }
    }

    pub fn ue(&mut self) -> u32 {
        let mut zeros = 0;
        while self.bit() == 0 {
            zeros += 1;
            if zeros > 31 || self.failed {
                self.failed = true;
                return 0;
            }
        }
        ((1u64 << zeros) - 1 + self.u(zeros) as u64) as u32
    }

    pub fn se(&mut self) -> i32 {
        let v = self.ue() as i64;
        (if v % 2 == 1 { (v + 1) / 2 } else { -(v / 2) }) as i32
    }
}

#[derive(Default)]
pub struct BitWriter {
    pub out: Vec<u8>,
    /// Bits used in the last byte, 0 when it is full.
    used: u32,
}

impl BitWriter {
    pub fn bit(&mut self, b: u32) {
        if self.used == 0 {
            self.out.push(0);
        }
        if b != 0
            && let Some(last) = self.out.last_mut()
        {
            *last |= 0x80 >> self.used;
        }
        self.used = (self.used + 1) % 8;
    }

    pub fn put(&mut self, n: u32, v: u32) {
        for i in (0..n).rev() {
            self.bit((v >> i) & 1);
        }
    }

    pub fn ue(&mut self, v: u32) {
        let x = v as u64 + 1;
        let len = 64 - x.leading_zeros();
        for _ in 1..len {
            self.bit(0);
        }
        for i in (0..len).rev() {
            self.bit(((x >> i) & 1) as u32);
        }
    }

    pub fn se(&mut self, v: i32) {
        let v = v as i64;
        self.ue(if v > 0 { 2 * v - 1 } else { -2 * v } as u32);
    }

    /// Copies the bits `from..to` of `data`.
    pub fn copy(&mut self, data: &[u8], from: usize, to: usize) {
        for i in from..to {
            self.bit(((data[i / 8] >> (7 - i % 8)) & 1) as u32);
        }
    }

    pub fn aligned(&self) -> bool {
        self.used == 0
    }

    /// Fills the last byte with `bit`.
    pub fn align(&mut self, bit: u32) {
        while !self.aligned() {
            self.bit(bit);
        }
    }

    /// Appends whole bytes; the writer must be aligned.
    pub fn bytes(&mut self, data: &[u8]) {
        debug_assert!(self.aligned());
        self.out.extend_from_slice(data);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golomb_round_trip() {
        let mut w = BitWriter::default();
        for v in [0, 1, 2, 5, 255, 65535, 1 << 20] {
            w.ue(v);
        }
        for v in [0, 1, -1, 26, -26, 100000] {
            w.se(v);
        }
        let mut r = BitReader::new(&w.out);
        for v in [0, 1, 2, 5, 255, 65535, 1 << 20] {
            assert_eq!(r.ue(), v);
        }
        for v in [0, 1, -1, 26, -26, 100000] {
            assert_eq!(r.se(), v);
        }
        assert!(!r.failed);
    }

    #[test]
    fn emulation_prevention_round_trip() {
        let raw = [1, 0, 0, 0, 0, 0, 1, 0, 0, 3, 7, 0, 0];
        let mut e = Vec::new();
        escape_into(&raw, &mut e);
        assert!(!e.windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] < 3));
        let back = unescape(&e);
        assert_eq!(back, raw);
    }

    #[test]
    fn splits_annex_b() {
        let data = [0, 0, 0, 1, 9, 0x10, 0, 0, 1, 0x67, 0, 5, 0, 0, 0, 0, 1, 0x68, 1];
        assert_eq!(nals(&data), [&[9, 0x10][..], &[0x67, 0, 5], &[0x68, 1]]);
        assert!(nals(&[1, 2, 3]).is_empty());
    }
}
