//! MPEG-2 for the joins: a sequence header in front of a copied piece, the group header of its
//! first group marked closed and the temporal references of that group counted without the
//! leading B pictures that are left out.

const PICTURE: u8 = 0x00;
const SEQUENCE: u8 = 0xb3;
const GROUP: u8 = 0xb8;

/// The position of the start code `00 00 01 code`.
fn find(data: &[u8], code: u8) -> Option<usize> {
    data.windows(4).position(|w| w == [0, 0, 1, code])
}

/// The sequence header and its extensions at the start of an access unit.
pub fn sequence_header(au: &[u8]) -> Option<Vec<u8>> {
    let from = find(au, SEQUENCE)?;
    let rest = &au[from..];
    let end = rest
        .windows(4)
        .position(|w| w[..3] == [0, 0, 1] && (w[3] == GROUP || w[3] == PICTURE))
        .unwrap_or(rest.len());
    Some(rest[..end].to_vec())
}

fn temporal_reference(au: &[u8]) -> Option<(usize, u16)> {
    let at = find(au, PICTURE)? + 4;
    let b = au.get(at..at + 2)?;
    Some((at, ((b[0] as u16) << 2) | (b[1] >> 6) as u16))
}

fn set_temporal_reference(au: &mut [u8], at: usize, value: u16) {
    au[at] = (value >> 2) as u8;
    au[at + 1] = (au[at + 1] & 0x3f) | ((value & 3) << 6) as u8;
}

/// Rewrites one copied piece.
pub struct Rewriter {
    header: Vec<u8>,
    first: bool,
    /// In the first group of the piece.
    in_first: bool,
    /// Subtracted from the temporal references of the first group.
    shift: u16,
}

impl Rewriter {
    /// `header` is the source's sequence header with its extensions.
    pub fn new(header: Vec<u8>) -> Self {
        Rewriter { header, first: true, in_first: true, shift: 0 }
    }

    /// The next access unit. `keep` is false for a leading picture that is left out;
    /// `dropped` is the number of frames left out of the whole piece.
    pub fn push(&mut self, au: &[u8], keep: bool, dropped: u16) -> Option<Vec<u8>> {
        if !keep {
            return None;
        }
        let first = std::mem::take(&mut self.first);
        if !first && (find(au, GROUP).is_some() || find(au, SEQUENCE).is_some()) {
            self.in_first = false;
        }
        let mut out = Vec::with_capacity(au.len() + self.header.len());
        if first {
            self.shift = dropped;
            if find(au, SEQUENCE).is_none() {
                out.extend_from_slice(&self.header);
            }
        }
        out.extend_from_slice(au);
        if first
            && dropped > 0
            && let Some(at) = find(&out, GROUP)
            && let Some(flags) = out.get_mut(at + 7)
        {
            // closed_gop set, broken_link clear.
            *flags = (*flags | 0x40) & !0x20;
        }
        if self.in_first
            && self.shift > 0
            && let Some((at, value)) = temporal_reference(&out)
        {
            set_temporal_reference(&mut out, at, value.saturating_sub(self.shift));
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(tr: u16) -> Vec<u8> {
        vec![0, 0, 1, 0, (tr >> 2) as u8, ((tr & 3) << 6) as u8 | 0x0f, 0xff]
    }

    #[test]
    fn first_group_is_closed_and_renumbered() {
        let header = vec![0, 0, 1, SEQUENCE, 1, 2, 3];
        let mut key = vec![0, 0, 1, GROUP, 0, 8, 0, 0x20];
        key.extend(picture(2));
        let mut w = Rewriter::new(header.clone());
        let out = w.push(&key, true, 2).unwrap();
        assert!(out.starts_with(&header));
        assert_eq!(out[header.len() + 7], 0x40);
        assert_eq!(temporal_reference(&out).unwrap().1, 0);
        assert!(w.push(&picture(0), false, 2).is_none());
        assert_eq!(temporal_reference(&w.push(&picture(5), true, 2).unwrap()).unwrap().1, 3);
        // The next group is left alone.
        assert_eq!(temporal_reference(&w.push(&key, true, 2).unwrap()).unwrap().1, 2);
        assert_eq!(sequence_header(&out).unwrap(), header);
    }
}
