//! HEVC for the joins. A copied piece starts with its key picture (IDR, CRA or BLA); the
//! leading pictures that belong before it are left out, an end of sequence before the piece
//! makes the decoder start anew there, and the parameter sets are put in front.

use super::bits::{BitReader, nals, push_nal, unescape};
use std::collections::BTreeMap;

const VPS: u8 = 32;
const SPS: u8 = 33;
const PPS: u8 = 34;
const AUD: u8 = 35;
pub const END_OF_SEQUENCE: [u8; 2] = [36 << 1, 1];

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| (b >> 1) & 0x3f)
}

/// The parameter sets seen, by type and id.
#[derive(Clone, Debug, Default)]
pub struct Params {
    sets: BTreeMap<(u8, u32), Vec<u8>>,
}

/// Of a sequence parameter set, what the configuration record needs.
struct SpsInfo {
    /// profile_tier_level up to general_level_idc: 12 bytes.
    ptl: [u8; 12],
    sub_layers: u8,
    nested: bool,
    id: u32,
    chroma: u32,
    depth: (u32, u32),
}

fn parse_sps(nal: &[u8]) -> Option<SpsInfo> {
    let data = unescape(nal.get(2..)?);
    let mut r = BitReader::new(&data);
    r.u(4); // sps_video_parameter_set_id
    let max_sub = r.u(3);
    let nested = r.flag();
    let ptl: [u8; 12] = data.get(1..13)?.try_into().ok()?;
    r.skip(96);
    let present: Vec<(bool, bool)> = (0..max_sub).map(|_| (r.flag(), r.flag())).collect();
    if max_sub > 0 {
        for _ in max_sub..8 {
            r.u(2);
        }
    }
    for (profile, level) in present {
        if profile {
            r.skip(88);
        }
        if level {
            r.skip(8);
        }
    }
    let id = r.ue();
    let chroma = r.ue();
    if chroma == 3 {
        r.flag();
    }
    r.ue(); // width
    r.ue(); // height
    if r.flag() {
        for _ in 0..4 {
            r.ue();
        }
    }
    let depth = (r.ue() + 8, r.ue() + 8);
    (!r.failed).then_some(SpsInfo { ptl, sub_layers: max_sub as u8 + 1, nested, id, chroma, depth })
}

fn set_id(nal: &[u8]) -> Option<u32> {
    match nal_type(nal) {
        VPS => Some((*nal.get(2)? >> 4) as u32),
        SPS => Some(parse_sps(nal)?.id),
        PPS => {
            let data = unescape(nal.get(2..)?);
            Some(BitReader::new(&data).ue())
        }
        _ => None,
    }
}

impl Params {
    pub fn learn(&mut self, au: &[u8]) {
        for nal in nals(au) {
            if let Some(id) = set_id(nal) {
                self.sets.insert((nal_type(nal), id), nal.to_vec());
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.sets.is_empty()
    }

    /// The first picture of a piece with the parameter sets it lacks in front of it.
    pub fn start_piece(&mut self, au: &[u8]) -> Vec<u8> {
        self.learn(au);
        let mut own = Params::default();
        own.learn(au);
        let mut out = Vec::with_capacity(au.len() + 256);
        let mut done = false;
        for nal in nals(au) {
            if nal_type(nal) != AUD && !done {
                for (key, set) in &self.sets {
                    if !own.sets.contains_key(key) {
                        push_nal(&mut out, set);
                    }
                }
                done = true;
            }
            push_nal(&mut out, nal);
        }
        out
    }

    /// The decoder configuration record of Matroska and MP4.
    pub fn hvcc(&self) -> Option<Vec<u8>> {
        let sps = self.sets.iter().find(|(k, _)| k.0 == SPS).and_then(|(_, n)| parse_sps(n))?;
        let mut out = vec![1];
        out.extend_from_slice(&sps.ptl);
        out.extend_from_slice(&[0xf0, 0, 0xfc, 0xfc | sps.chroma as u8]);
        out.push(0xf8 | (sps.depth.0 - 8) as u8);
        out.push(0xf8 | (sps.depth.1 - 8) as u8);
        out.extend_from_slice(&[0, 0, (sps.sub_layers << 3) | ((sps.nested as u8) << 2) | 3]);
        let types: Vec<u8> = [VPS, SPS, PPS].into_iter().filter(|t| self.sets.keys().any(|k| k.0 == *t)).collect();
        out.push(types.len() as u8);
        for t in types {
            out.push(0x80 | t);
            let list: Vec<_> = self.sets.iter().filter(|(k, _)| k.0 == t).map(|(_, v)| v).collect();
            out.extend_from_slice(&(list.len() as u16).to_be_bytes());
            for nal in list {
                out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
                out.extend_from_slice(nal);
            }
        }
        Some(out)
    }
}
