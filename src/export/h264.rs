//! H.264 for the joins: parameter sets and slice headers, and the rewriting that makes a
//! copied piece start cleanly.
//!
//! A piece copied from a non-IDR key frame carries frame numbers and picture order counts that
//! do not follow what comes before it in the output, and ffmpeg then drops pictures without a
//! word. Its first picture is therefore made an IDR picture and the numbers of all pictures
//! after it are counted anew from there.

use super::bits::{BitReader, BitWriter, escape_into, nals, push_nal, unescape};
use std::collections::{BTreeMap, BTreeSet};

pub const SLICE: u8 = 1;
pub const IDR: u8 = 5;
pub const SPS: u8 = 7;
pub const PPS: u8 = 8;
pub const AUD: u8 = 9;

pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |b| b & 0x1f)
}

#[derive(Clone, Debug, Default)]
pub struct Sps {
    pub id: u32,
    pub profile: u8,
    pub compat: u8,
    pub level: u8,
    pub chroma_format: u32,
    pub separate_planes: bool,
    pub bit_depth: (u32, u32),
    pub frame_num_bits: u32,
    pub poc_type: u32,
    pub poc_lsb_bits: u32,
    pub delta_always_zero: bool,
    pub offsets_in_cycle: Vec<i32>,
    pub frame_mbs_only: bool,
    /// max_num_reorder_frames, when the usability information says it.
    pub reorder: Option<u32>,
    pub max_ref_frames: u32,
    /// Size of a frame in macroblocks.
    pub frame_mbs: u32,
}

fn high_profile(p: u8) -> bool {
    matches!(p, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135)
}

fn skip_scaling_list(r: &mut BitReader, size: u32) {
    let (mut last, mut next) = (8i32, 8i32);
    for _ in 0..size {
        if next != 0 {
            next = (last + r.se() + 256) % 256;
        }
        if next != 0 {
            last = next;
        }
    }
}

pub fn parse_sps(nal: &[u8]) -> Option<Sps> {
    read_sps(&unescape(nal.get(1..)?)).map(|s| s.0)
}

fn sps_end_of_frame_mbs(data: &[u8]) -> Option<usize> {
    read_sps(data).map(|s| s.1)
}

/// The set and the bit position after frame_mbs_only_flag.
fn read_sps(data: &[u8]) -> Option<(Sps, usize)> {
    let mut r = BitReader::new(data);
    let mut s = Sps { profile: r.u(8) as u8, compat: r.u(8) as u8, level: r.u(8) as u8, id: r.ue(), ..Sps::default() };
    s.chroma_format = 1;
    s.bit_depth = (8, 8);
    if high_profile(s.profile) {
        s.chroma_format = r.ue();
        if s.chroma_format == 3 {
            s.separate_planes = r.flag();
        }
        s.bit_depth = (r.ue() + 8, r.ue() + 8);
        r.flag(); // qpprime_y_zero_transform_bypass
        if r.flag() {
            for i in 0..if s.chroma_format == 3 { 12 } else { 8 } {
                if r.flag() {
                    skip_scaling_list(&mut r, if i < 6 { 16 } else { 64 });
                }
            }
        }
    }
    s.frame_num_bits = r.ue() + 4;
    s.poc_type = r.ue();
    if s.poc_type == 0 {
        s.poc_lsb_bits = r.ue() + 4;
    } else if s.poc_type == 1 {
        s.delta_always_zero = r.flag();
        r.se(); // offset_for_non_ref_pic
        r.se(); // offset_for_top_to_bottom_field
        let n = r.ue().min(256);
        s.offsets_in_cycle = (0..n).map(|_| r.se()).collect();
    }
    s.max_ref_frames = r.ue();
    r.flag(); // gaps_in_frame_num_value_allowed
    let width = r.ue().min(4095) + 1;
    let height = r.ue().min(4095) + 1;
    s.frame_mbs_only = r.flag();
    s.frame_mbs = width * height * (2 - s.frame_mbs_only as u32);
    if r.failed || s.frame_num_bits > 16 || s.poc_lsb_bits > 16 {
        return None;
    }
    let end = r.pos;
    s.reorder = match restriction(&mut r, s.frame_mbs_only) {
        Some(Restriction::There { reorder, .. }) => Some(reorder),
        _ => None,
    };
    Some((s, end))
}

/// Where the reorder depth of a sequence parameter set is, or would go.
enum Restriction {
    /// `at`: the bit position of max_num_reorder_frames.
    There { at: usize, reorder: u32, buffering: u32 },
    /// `at`: the bit position of bitstream_restriction_flag, which is 0.
    Missing { at: usize },
    /// `at`: the bit position of vui_parameters_present_flag, which is 0.
    NoUsability { at: usize },
}

fn skip_hrd(r: &mut BitReader) {
    let count = r.ue().min(31) + 1;
    r.skip(8);
    for _ in 0..count {
        r.ue();
        r.ue();
        r.skip(1);
    }
    r.skip(20);
}

/// Reads from after frame_mbs_only_flag to the bitstream restriction.
fn restriction(r: &mut BitReader, frame_mbs_only: bool) -> Option<Restriction> {
    if !frame_mbs_only {
        r.flag(); // mb_adaptive_frame_field
    }
    r.flag(); // direct_8x8_inference
    if r.flag() {
        for _ in 0..4 {
            r.ue();
        }
    }
    let vui = r.pos;
    if !r.flag() {
        return (!r.failed).then_some(Restriction::NoUsability { at: vui });
    }
    if r.flag() && r.u(8) == 255 {
        r.skip(32);
    }
    if r.flag() {
        r.skip(1);
    }
    if r.flag() {
        r.skip(4);
        if r.flag() {
            r.skip(24);
        }
    }
    if r.flag() {
        r.ue();
        r.ue();
    }
    if r.flag() {
        r.skip(65);
    }
    let nal = r.flag();
    if nal {
        skip_hrd(r);
    }
    let vcl = r.flag();
    if vcl {
        skip_hrd(r);
    }
    if nal || vcl {
        r.skip(1);
    }
    r.skip(1); // pic_struct_present
    let flag = r.pos;
    if !r.flag() {
        return (!r.failed).then_some(Restriction::Missing { at: flag });
    }
    r.skip(1);
    for _ in 0..4 {
        r.ue();
    }
    let at = r.pos;
    let (reorder, buffering) = (r.ue(), r.ue());
    (!r.failed).then_some(Restriction::There { at, reorder, buffering })
}

/// The frames a decoder can hold at this level and size.
fn buffer_frames(sps: &Sps) -> u32 {
    let mbs = match sps.level {
        ..=10 => 396,
        11 => 900,
        12..=20 => 2376,
        21 => 4752,
        22..=30 => 8100,
        31 => 18000,
        32 => 20480,
        33..=41 => 32768,
        42 => 34816,
        43..=50 => 110_400,
        51..=52 => 184_320,
        _ => 696_320,
    };
    (mbs / sps.frame_mbs.max(1)).min(16)
}

/// The sequence parameter set saying at least `reorder` as its reorder depth, added where it
/// says nothing. Without it a decoder guesses the depth and drops pictures when it finds it
/// guessed too little: a stream that starts with a set of depth 0 (the encoder's) loses those
/// of the copied pieces, and a copy of a broadcast, which names none, can lose some at its
/// start. `None`: nothing to change. The pictures stay as they are.
pub fn with_reorder(nal: &[u8], reorder: u32) -> Option<Vec<u8>> {
    let sps = parse_sps(nal)?;
    if sps.reorder.is_some_and(|r| r >= reorder) {
        return None;
    }
    let data = unescape(&nal[1..]);
    // The same reading as `parse_sps`, to the position of frame_mbs_only_flag.
    let mut r = BitReader::new(&data);
    r.skip(sps_end_of_frame_mbs(&data)?);
    let found = restriction(&mut r, sps.frame_mbs_only)?;
    let mut w = BitWriter::default();
    let buffering = match found {
        Restriction::There { at, buffering, .. } => {
            w.copy(&data, 0, at);
            buffering.max(reorder)
        }
        Restriction::Missing { at } | Restriction::NoUsability { at } => {
            w.copy(&data, 0, at);
            if matches!(found, Restriction::NoUsability { .. }) {
                w.bit(1);
                w.put(8, 0); // nothing else in it
            }
            w.bit(1); // bitstream_restriction_flag
            w.bit(1); // motion_vectors_over_pic_boundaries
            // The values that hold when nothing is said.
            for v in [2, 1, 16, 16] {
                w.ue(v);
            }
            buffer_frames(&sps).max(reorder).max(sps.max_ref_frames)
        }
    };
    w.ue(reorder);
    w.ue(buffering);
    w.bit(1);
    w.align(0);
    let mut out = vec![nal[0]];
    escape_into(&w.out, &mut out);
    Some(out)
}

#[derive(Clone, Debug, Default)]
pub struct Pps {
    pub id: u32,
    pub sps_id: u32,
    pub cabac: bool,
    pub bottom_field_poc: bool,
    pub slice_groups: u32,
    pub refs: (u32, u32),
    pub weighted_pred: bool,
    pub weighted_bipred: u32,
    pub deblocking_control: bool,
    pub redundant: bool,
}

pub fn parse_pps(nal: &[u8]) -> Option<Pps> {
    let data = unescape(nal.get(1..)?);
    let mut r = BitReader::new(&data);
    let mut p = Pps { id: r.ue(), sps_id: r.ue(), cabac: r.flag(), bottom_field_poc: r.flag(), slice_groups: r.ue() + 1, ..Pps::default() };
    if p.slice_groups > 1 {
        // Flexible macroblock order: the rest is not parsed, such slices are not rewritten.
        return (!r.failed).then_some(p);
    }
    p.refs = (r.ue() + 1, r.ue() + 1);
    p.weighted_pred = r.flag();
    p.weighted_bipred = r.u(2);
    r.se(); // pic_init_qp
    r.se(); // pic_init_qs
    r.se(); // chroma_qp_index_offset
    p.deblocking_control = r.flag();
    r.flag(); // constrained_intra_pred
    p.redundant = r.flag();
    (!r.failed).then_some(p)
}

/// The parameter sets seen last, by id.
#[derive(Clone, Debug, Default)]
pub struct Params {
    pub sps: BTreeMap<u32, (Sps, Vec<u8>)>,
    pub pps: BTreeMap<u32, (Pps, Vec<u8>)>,
}

impl Params {
    /// Takes in every parameter set of an Annex B access unit.
    pub fn learn(&mut self, au: &[u8]) {
        for nal in nals(au) {
            self.learn_nal(nal);
        }
    }

    fn learn_nal(&mut self, nal: &[u8]) {
        match nal_type(nal) {
            SPS => {
                if let Some(s) = parse_sps(nal) {
                    self.sps.insert(s.id, (s, nal.to_vec()));
                }
            }
            PPS => {
                if let Some(p) = parse_pps(nal) {
                    self.pps.insert(p.id, (p, nal.to_vec()));
                }
            }
            _ => {}
        }
    }

    /// The smallest id that neither a sequence nor a picture parameter set uses.
    pub fn free_id(&self) -> u32 {
        (0..32).find(|i| !self.sps.contains_key(i) && !self.pps.contains_key(i)).unwrap_or(31)
    }

    /// The decoder configuration record of Matroska and MP4 with all the sets.
    pub fn avcc(&self, also: &Params) -> Option<Vec<u8>> {
        let sps: Vec<_> = self.sps.values().chain(also.sps.values()).collect();
        let pps: Vec<_> = self.pps.values().chain(also.pps.values()).collect();
        let first = &sps.first()?.0;
        let mut out = vec![1, first.profile, first.compat, first.level, 0xff, 0xe0 | sps.len().min(31) as u8];
        for (_, nal) in sps.iter().take(31) {
            out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            out.extend_from_slice(nal);
        }
        out.push(pps.len().min(255) as u8);
        for (_, nal) in pps.iter().take(255) {
            out.extend_from_slice(&(nal.len() as u16).to_be_bytes());
            out.extend_from_slice(nal);
        }
        if matches!(first.profile, 100 | 110 | 122 | 144) {
            out.push(0xfc | first.chroma_format as u8);
            out.push(0xf8 | (first.bit_depth.0 - 8) as u8);
            out.push(0xf8 | (first.bit_depth.1 - 8) as u8);
            out.push(0);
        }
        Some(out)
    }
}

/// A memory management operation of dec_ref_pic_marking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mmco {
    pub op: u32,
    pub a: u32,
    pub b: u32,
}

/// One entry of the reference list modification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Modification {
    pub idc: u32,
    pub value: u32,
}

/// A slice header, with the bit positions of what may be rewritten.
#[derive(Clone, Debug, Default)]
pub struct Slice {
    pub ref_idc: u8,
    pub nal_type: u8,
    pub slice_type: u32,
    pub pps_id: u32,
    pub frame_num: u32,
    pub field: bool,
    pub bottom: bool,
    pub idr_pic_id: u32,
    pub poc_lsb: u32,
    pub delta_bottom: Option<i32>,
    pub delta_poc: [Option<i32>; 2],
    pub mods: [Option<Vec<Modification>>; 2],
    /// num_ref_idx_l0_active of this slice.
    pub refs0: u32,
    pub long_term: (bool, bool),
    pub mmco: Option<Vec<Mmco>>,
    at_frame_num: usize,
    after_frame_num: usize,
    at_idr_id: usize,
    after_idr_id: usize,
    after_poc: usize,
    mods_at: (usize, usize),
    marking_at: (usize, usize),
    end: usize,
}

impl Slice {
    pub fn is_i(&self) -> bool {
        matches!(self.slice_type % 5, 2 | 4)
    }

    pub fn is_idr(&self) -> bool {
        self.nal_type == IDR
    }

    pub fn has_mmco5(&self) -> bool {
        self.mmco.as_ref().is_some_and(|m| m.iter().any(|o| o.op == 5))
    }
}

fn modifications(r: &mut BitReader) -> Option<Vec<Modification>> {
    if !r.flag() {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let idc = r.ue();
        if idc == 3 || r.failed || out.len() > 64 {
            return Some(out);
        }
        out.push(Modification { idc, value: r.ue() });
    }
}

/// The header of the slice `nal`; `data` is its payload without emulation prevention.
fn parse_slice(nal: &[u8], data: &[u8], params: &Params) -> Result<Slice, String> {
    let bad = |what: &str| Err(format!("H.264 slice: {what}"));
    let mut r = BitReader::new(data);
    let mut s = Slice { ref_idc: (nal[0] >> 5) & 3, nal_type: nal_type(nal), ..Slice::default() };
    r.ue(); // first_mb_in_slice
    s.slice_type = r.ue();
    s.pps_id = r.ue();
    let Some((pps, _)) = params.pps.get(&s.pps_id) else { return bad("unknown picture parameter set") };
    let Some((sps, _)) = params.sps.get(&pps.sps_id) else { return bad("unknown sequence parameter set") };
    if pps.slice_groups > 1 {
        return bad("slice groups");
    }
    if sps.separate_planes {
        r.u(2);
    }
    s.at_frame_num = r.pos;
    s.frame_num = r.u(sps.frame_num_bits);
    s.after_frame_num = r.pos;
    if !sps.frame_mbs_only {
        s.field = r.flag();
        if s.field {
            s.bottom = r.flag();
        }
    }
    s.at_idr_id = r.pos;
    if s.nal_type == IDR {
        s.idr_pic_id = r.ue();
    }
    s.after_idr_id = r.pos;
    if sps.poc_type == 0 {
        s.poc_lsb = r.u(sps.poc_lsb_bits);
        if pps.bottom_field_poc && !s.field {
            s.delta_bottom = Some(r.se());
        }
    } else if sps.poc_type == 1 && !sps.delta_always_zero {
        s.delta_poc[0] = Some(r.se());
        if pps.bottom_field_poc && !s.field {
            s.delta_poc[1] = Some(r.se());
        }
    }
    s.after_poc = r.pos;
    if pps.redundant {
        r.ue();
    }
    let kind = s.slice_type % 5;
    if kind == 1 {
        r.flag(); // direct_spatial_mv_pred
    }
    let mut refs = pps.refs;
    if matches!(kind, 0 | 1 | 3) && r.flag() {
        refs.0 = r.ue() + 1;
        if kind == 1 {
            refs.1 = r.ue() + 1;
        }
    }
    s.refs0 = refs.0;
    s.mods_at.0 = r.pos;
    if !matches!(kind, 2 | 4) {
        s.mods[0] = modifications(&mut r);
    }
    if kind == 1 {
        s.mods[1] = modifications(&mut r);
    }
    s.mods_at.1 = r.pos;
    if (pps.weighted_pred && matches!(kind, 0 | 3)) || (pps.weighted_bipred == 1 && kind == 1) {
        let chroma = !sps.separate_planes && sps.chroma_format != 0;
        r.ue(); // luma_log2_weight_denom
        if chroma {
            r.ue();
        }
        let lists = [refs.0, if kind == 1 { refs.1 } else { 0 }];
        for &n in &lists {
            for _ in 0..n.min(32) {
                if r.flag() {
                    r.se();
                    r.se();
                }
                if chroma && r.flag() {
                    for _ in 0..4 {
                        r.se();
                    }
                }
            }
        }
    }
    s.marking_at.0 = r.pos;
    if s.ref_idc != 0 {
        if s.nal_type == IDR {
            s.long_term = (r.flag(), r.flag());
        } else if r.flag() {
            let mut ops = Vec::new();
            loop {
                let op = r.ue();
                if op == 0 || r.failed || ops.len() > 70 {
                    break;
                }
                let mut o = Mmco { op, a: 0, b: 0 };
                if matches!(op, 1..=4 | 6) {
                    o.a = r.ue();
                }
                if op == 3 {
                    o.b = r.ue();
                }
                ops.push(o);
            }
            s.mmco = Some(ops);
        }
    }
    s.marking_at.1 = r.pos;
    if pps.cabac && !matches!(kind, 2 | 4) {
        r.ue(); // cabac_init_idc
    }
    r.se(); // slice_qp_delta
    if matches!(kind, 3 | 4) {
        if kind == 3 {
            r.flag(); // sp_for_switch
        }
        r.se(); // slice_qs_delta
    }
    if pps.deblocking_control && r.ue() != 1 {
        r.se();
        r.se();
    }
    s.end = r.pos;
    if r.failed { bad("too short") } else { Ok(s) }
}

/// The header of the first slice of an access unit.
pub fn first_slice(au: &[u8], params: &Params) -> Result<Slice, String> {
    for nal in nals(au) {
        if matches!(nal_type(nal), SLICE | IDR) {
            return parse_slice(nal, &unescape(&nal[1..]), params);
        }
    }
    Err("H.264 access unit without a slice".to_owned())
}

/// Writes the NAL unit of `s` again: `data` is the old payload, `new` the changed header.
fn write_slice(data: &[u8], old: &Slice, new: &Slice, pps: &Pps, sps: &Sps) -> Vec<u8> {
    let mut w = BitWriter::default();
    w.copy(data, 0, old.at_frame_num);
    w.put(sps.frame_num_bits, new.frame_num);
    w.copy(data, old.after_frame_num, old.at_idr_id);
    if new.nal_type == IDR {
        w.ue(new.idr_pic_id);
    }
    if sps.poc_type == 0 {
        w.put(sps.poc_lsb_bits, new.poc_lsb);
        if let Some(d) = new.delta_bottom {
            w.se(d);
        }
    } else {
        for d in new.delta_poc.iter().flatten() {
            w.se(*d);
        }
    }
    w.copy(data, old.after_poc, old.mods_at.0);
    let kind = old.slice_type % 5;
    for (list, mods) in new.mods.iter().enumerate() {
        let present = if list == 0 { !matches!(kind, 2 | 4) } else { kind == 1 };
        if !present {
            continue;
        }
        match mods {
            None => w.bit(0),
            Some(m) => {
                w.bit(1);
                for x in m {
                    w.ue(x.idc);
                    w.ue(x.value);
                }
                w.ue(3);
            }
        }
    }
    w.copy(data, old.mods_at.1, old.marking_at.0);
    if new.ref_idc != 0 {
        if new.nal_type == IDR {
            w.bit(new.long_term.0 as u32);
            w.bit(new.long_term.1 as u32);
        } else {
            match &new.mmco {
                None => w.bit(0),
                Some(ops) => {
                    w.bit(1);
                    for o in ops {
                        w.ue(o.op);
                        if matches!(o.op, 1..=4 | 6) {
                            w.ue(o.a);
                        }
                        if o.op == 3 {
                            w.ue(o.b);
                        }
                    }
                    w.ue(0);
                }
            }
        }
    }
    w.copy(data, old.marking_at.1, old.end);
    if pps.cabac {
        // cabac_alignment_one_bit, then the arithmetic coded bytes as they are.
        w.align(1);
        w.bytes(data.get(old.end.div_ceil(8)..).unwrap_or(&[]));
    } else {
        // Everything up to the stop bit moves by whole bits.
        let mut last = data.len();
        while last > 0 && data[last - 1] == 0 {
            last -= 1;
        }
        let stop = if last == 0 { old.end } else { last * 8 - 1 - data[last - 1].trailing_zeros() as usize };
        w.copy(data, old.end, stop.max(old.end));
        w.bit(1);
        w.align(0);
    }
    let mut out = vec![(new.ref_idc << 5) | new.nal_type];
    escape_into(&w.out, &mut out);
    out
}

/// The modification that puts picture number `to` next in the list, after `from`.
fn modification(to: i64, from: i64, max: i64) -> Modification {
    let diff = (to - from).rem_euclid(max);
    if diff != 0 && diff <= max / 2 {
        Modification { idc: 1, value: (diff - 1) as u32 }
    } else {
        Modification { idc: 0, value: ((max - diff) - 1) as u32 }
    }
}

/// The reference list 0 of a P frame slice as the source's decoder builds it (`held`: the short
/// term references, by their counts), with pictures that are left out replaced by the key
/// picture, so that every other picture keeps its place. `None`: nothing moves.
fn explicit_list(held: &[i64], dropped: &BTreeSet<i64>, slice: &Slice, current: i64, max: i64) -> Option<Vec<i64>> {
    // The default order: the most recent first.
    let mut list: Vec<i64> = held.iter().rev().copied().collect();
    let mut pred = current.rem_euclid(max);
    for (at, m) in slice.mods[0].iter().flatten().enumerate() {
        if m.idc > 1 {
            return None;
        }
        let by = m.value as i64 + 1;
        pred = (pred + if m.idc == 0 { -by } else { by }).rem_euclid(max);
        let target = current - (current - pred).rem_euclid(max);
        let from = list.iter().skip(at).position(|&h| h == target).map(|i| i + at);
        if let Some(from) = from {
            list.remove(from);
        }
        list.insert(at.min(list.len()), target);
    }
    list.truncate(slice.refs0 as usize);
    let first_dropped = list.iter().position(|h| dropped.contains(h))?;
    // Nothing that stays is behind it, and the slice names it nowhere: the list is the same.
    let moves = list[first_dropped..].iter().any(|h| !dropped.contains(h));
    let named = first_dropped < slice.mods[0].as_ref().map_or(0, Vec::len);
    // Any picture that stays can hold the place of one that is gone.
    let stand_in = held.iter().rev().copied().find(|h| !dropped.contains(h))?;
    (moves || named).then(|| list.into_iter().map(|h| if dropped.contains(&h) { stand_in } else { h }).collect())
}

/// Where the renumbering of a piece stands.
#[derive(Debug)]
enum State {
    /// The next picture is the piece's key picture.
    Start,
    /// The second field of the key picture may follow.
    Renumber(Numbers),
    /// Nothing to change: a real IDR picture of the source came.
    Pass,
}

/// Frame numbers are counted from the key picture, without wrapping.
#[derive(Debug)]
struct Numbers {
    /// pic_order_cnt_lsb and delta_pic_order_cnt of the key picture.
    base_poc: u32,
    base_delta: i32,
    /// The last reference picture: its frame_num and the unwrapped count.
    prev: (u32, i64),
    /// Counts of the reference frames that were left out.
    dropped: BTreeSet<i64>,
    /// Counts of the reference frames that are there.
    kept: BTreeSet<i64>,
    /// Counts of the frames a decoder of the source would hold as short term references,
    /// left out ones included.
    held: BTreeSet<i64>,
}

impl Numbers {
    /// The new count of the old count `u`.
    fn renumber(&self, u: i64) -> i64 {
        u - self.dropped.range(..u).count() as i64
    }
}

/// Rewrites one copied piece, picture by picture in decode order.
pub struct Rewriter {
    params: Params,
    state: State,
    idr_pic_id: u32,
}

impl Rewriter {
    /// `params` are the source's parameter sets; `idr_pic_id` must differ from the one of the
    /// IDR picture before.
    pub fn new(params: Params, idr_pic_id: u32) -> Self {
        Rewriter { params, state: State::Start, idr_pic_id }
    }

    pub fn params(&self) -> &Params {
        &self.params
    }

    /// The next access unit of the piece. `keep` is false for a picture that is not part of the
    /// output (a leading picture of the key frame); it is only counted. An error means the piece
    /// cannot be rewritten without losing pictures.
    pub fn push(&mut self, au: &[u8], keep: bool) -> Result<Option<Vec<u8>>, String> {
        let first = matches!(self.state, State::Start);
        self.params.learn(au);
        if matches!(self.state, State::Pass) {
            return Ok(keep.then(|| au.to_vec()));
        }
        let head = first_slice(au, &self.params)?;
        let pps = self.params.pps.get(&head.pps_id).map(|p| p.0.clone()).ok_or("H.264: no picture parameter set")?;
        let sps = self.params.sps.get(&pps.sps_id).map(|p| p.0.clone()).ok_or("H.264: no sequence parameter set")?;
        if first {
            if !keep {
                return Err("H.264: the key picture is not kept".to_owned());
            }
            if sps.poc_type == 1 && sps.offsets_in_cycle.len() > 1 && sps.offsets_in_cycle.windows(2).any(|w| w[0] != w[1]) {
                return Err("H.264: uneven picture order count cycle".to_owned());
            }
        }
        if !first && head.is_idr() {
            self.state = State::Pass;
            return Ok(keep.then(|| au.to_vec()));
        }
        if head.has_mmco5() {
            return Err("H.264: memory reset inside the piece".to_owned());
        }
        let max_fn = 1u32 << sps.frame_num_bits;
        if first {
            self.state = State::Renumber(Numbers {
                base_poc: head.poc_lsb.wrapping_add(head.delta_bottom.unwrap_or(0).min(0) as u32),
                base_delta: head.delta_poc[0].unwrap_or(0),
                prev: (head.frame_num, 0),
                dropped: BTreeSet::new(),
                kept: BTreeSet::new(),
                held: BTreeSet::new(),
            });
        }
        let State::Renumber(n) = &mut self.state else { return Err("H.264: bad state".to_owned()) };
        let u = n.prev.1 + (head.frame_num.wrapping_sub(n.prev.0) % max_fn) as i64;
        if head.ref_idc != 0 {
            n.prev = (head.frame_num, u);
            if keep {
                n.kept.insert(u);
            } else {
                n.dropped.insert(u);
            }
        }
        if !keep {
            return Ok(None);
        }
        let new_u = n.renumber(u);
        // Where a decoder of the source had this picture among its references.
        let held: Vec<i64> = n.held.iter().copied().filter(|&h| h != u).collect();
        if head.ref_idc != 0 {
            n.held.insert(u);
            while n.held.len() > sps.max_ref_frames.max(1) as usize {
                n.held.pop_first();
            }
        }
        let mut out = Vec::with_capacity(au.len() + 64);
        let parts = nals(au);
        let mut params_done = !first;
        for nal in parts {
            let t = nal_type(nal);
            // Of a field pair in one packet, only the first field of the key picture becomes
            // the IDR picture; the second is a picture that follows it.
            if t != AUD && !params_done {
                self.params.write_missing(au, &mut out);
                params_done = true;
            }
            match t {
                SLICE | IDR => {}
                2..=4 => return Err("H.264: data partitioning".to_owned()),
                14 | 15 | 20 => return Err("H.264: scalable or multiview stream".to_owned()),
                _ => {
                    push_nal(&mut out, nal);
                    continue;
                }
            }
            let data = unescape(&nal[1..]);
            let old = parse_slice(nal, &data, &self.params)?;
            let mut new = old.clone();
            let second_field = first && old.field && old.bottom != head.bottom;
            let key_slice = first && !second_field;
            if key_slice {
                if !old.is_i() {
                    return Err("H.264: the key picture is not made of I slices".to_owned());
                }
                new.nal_type = IDR;
                new.ref_idc = old.ref_idc.max(1);
                new.frame_num = 0;
                new.idr_pic_id = self.idr_pic_id;
                new.long_term = (false, false);
                new.mmco = None;
            } else {
                new.frame_num = (new_u.rem_euclid(max_fn as i64)) as u32;
            }
            if sps.poc_type == 0 {
                let max = 1u32 << sps.poc_lsb_bits;
                new.poc_lsb = old.poc_lsb.wrapping_sub(n.base_poc) % max;
            } else if sps.poc_type == 1
                && let Some(d) = old.delta_poc[0]
            {
                new.delta_poc[0] = Some(d - n.base_delta);
            }
            if !key_slice {
                let field_max = if old.field { 2 * max_fn as i64 } else { max_fn as i64 };
                // CurrPicNum before and after.
                let now = if old.field { 2 * u + 1 } else { u };
                let now_new = if old.field { 2 * new_u + 1 } else { new_u };
                // The new picture number of the old one, None when that picture is gone.
                let map = |num: i64| -> Option<i64> {
                    let (frame, parity) = if old.field { (num.div_euclid(2), num.rem_euclid(2)) } else { (num, 0) };
                    n.kept.contains(&frame).then(|| if old.field { 2 * n.renumber(frame) + parity } else { n.renumber(frame) })
                };
                for mods in new.mods.iter_mut().flatten() {
                    let mut pred = now.rem_euclid(field_max);
                    let mut pred_new = now_new.rem_euclid(field_max);
                    for m in mods.iter_mut() {
                        if m.idc > 1 {
                            continue;
                        }
                        let step = m.value as i64 + 1;
                        pred = (pred + if m.idc == 0 { -step } else { step }).rem_euclid(field_max);
                        let target = now - (now - pred).rem_euclid(field_max);
                        let Some(t) = map(target) else {
                            return Err("H.264: a picture before the key frame is referenced".to_owned());
                        };
                        let t = t.rem_euclid(field_max);
                        *m = modification(t, pred_new, field_max);
                        pred_new = t;
                    }
                }
                // A P slice whose default list held a picture that is left out: the entries
                // behind it would move up. The list is written out as it was.
                if matches!(old.slice_type % 5, 0 | 3) {
                    let dropped: Vec<i64> = held.iter().copied().filter(|h| n.dropped.contains(h)).collect();
                    if !dropped.is_empty() {
                        if old.field {
                            if old.mods[0].as_ref().map_or(0, Vec::len) < old.refs0 as usize {
                                return Err("H.264: a field refers past a picture that is left out".to_owned());
                            }
                        } else if let Some(list) = explicit_list(&held, &n.dropped, &old, u, max_fn as i64) {
                            let mut pred_new = now_new;
                            let mods = list
                                .into_iter()
                                .map(|target| {
                                    let t = n.renumber(target).rem_euclid(field_max);
                                    let m = modification(t, pred_new, field_max);
                                    pred_new = t;
                                    m
                                })
                                .collect();
                            new.mods[0] = Some(mods);
                        }
                    }
                }
                if let Some(ops) = &mut new.mmco {
                    ops.retain_mut(|o| {
                        if !matches!(o.op, 1 | 3) {
                            return true;
                        }
                        match map(now - (o.a as i64 + 1)) {
                            Some(t) => {
                                o.a = (now_new - t - 1).max(0) as u32;
                                true
                            }
                            // Removing a picture that is not there.
                            None => false,
                        }
                    });
                }
            }
            if !old.field
                && let Some(ops) = &old.mmco
            {
                for o in ops.iter().filter(|o| matches!(o.op, 1 | 3)) {
                    n.held.remove(&(u - (o.a as i64 + 1)));
                }
            }
            push_nal(&mut out, &write_slice(&data, &old, &new, &pps, &sps));
        }
        Ok(Some(out))
    }
}

/// The access unit with `with_reorder` applied to its sequence parameter sets.
pub fn set_reorder(au: Vec<u8>, reorder: u32) -> Vec<u8> {
    if reorder == 0 || !nals(&au).iter().any(|n| nal_type(n) == SPS) {
        return au;
    }
    let mut out = Vec::with_capacity(au.len() + 8);
    for nal in nals(&au) {
        match (nal_type(nal) == SPS).then(|| with_reorder(nal, reorder)).flatten() {
            Some(new) => push_nal(&mut out, &new),
            None => push_nal(&mut out, nal),
        }
    }
    out
}

impl Params {
    /// Applies `with_reorder` to the sequence parameter sets.
    pub fn set_reorder(&mut self, reorder: u32) {
        if reorder == 0 {
            return;
        }
        for (sps, nal) in self.sps.values_mut() {
            if let Some(new) = with_reorder(nal, reorder) {
                sps.reorder = Some(reorder);
                *nal = new;
            }
        }
    }

    /// The deepest reorder depth the sets name.
    pub fn reorder(&self) -> u32 {
        self.sps.values().filter_map(|s| s.0.reorder).max().unwrap_or(0)
    }

    /// Appends the sets the access unit does not bring itself.
    fn write_missing(&self, au: &[u8], out: &mut Vec<u8>) {
        let mut own = Params::default();
        own.learn(au);
        for (id, (_, nal)) in &self.sps {
            if !own.sps.contains_key(id) {
                push_nal(out, nal);
            }
        }
        for (id, (_, nal)) in &self.pps {
            if !own.pps.contains_key(id) {
                push_nal(out, nal);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_left_out_reference_keeps_its_place_in_the_list() {
        let slice = Slice { refs0: 3, ..Slice::default() };
        // Held: the key (0), a leading reference (1), a trailing one (2).
        let held = [0, 1, 2];
        let dropped = BTreeSet::from([1]);
        assert_eq!(explicit_list(&held, &dropped, &slice, 3, 256), Some(vec![2, 2, 0]));
        // Last in the list: nothing moves. Nothing left out: nothing to write.
        let short = Slice { refs0: 1, ..Slice::default() };
        assert_eq!(explicit_list(&held, &dropped, &short, 3, 256), None);
        assert_eq!(explicit_list(&held, &BTreeSet::new(), &slice, 3, 256), None);
        // The slice asks for the key first: picture number 0, three below 3.
        let asks = Slice { refs0: 2, mods: [Some(vec![Modification { idc: 0, value: 2 }]), None], ..Slice::default() };
        assert_eq!(explicit_list(&held, &dropped, &asks, 3, 256), None);
        assert_eq!(modification(0, 3, 256), Modification { idc: 0, value: 2 });
    }

    /// A High profile 1080i set without a restriction, with and without usability information.
    fn sps(usability: bool) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.put(8, 100);
        w.put(8, 0);
        w.put(8, 40);
        w.ue(0); // id
        w.ue(1); // 4:2:0
        w.ue(0);
        w.ue(0);
        w.put(2, 0);
        w.ue(4); // frame_num bits
        w.ue(0); // poc type
        w.ue(4);
        w.ue(4); // max_num_ref_frames
        w.bit(0);
        w.ue(119);
        w.ue(33);
        w.bit(0); // fields
        w.bit(1); // mbaff
        w.bit(1); // direct_8x8
        w.bit(0); // no cropping
        w.bit(usability as u32);
        if usability {
            w.put(8, 0);
            w.bit(0); // no restriction
        }
        w.bit(1);
        w.align(0);
        let mut out = vec![0x67];
        escape_into(&w.out, &mut out);
        out
    }

    #[test]
    fn a_restriction_is_added_and_raised() {
        for usability in [false, true] {
            let old = sps(usability);
            assert_eq!(parse_sps(&old).unwrap().reorder, None);
            let new = with_reorder(&old, 2).unwrap();
            let parsed = parse_sps(&new).unwrap();
            assert_eq!((parsed.reorder, parsed.max_ref_frames, parsed.frame_mbs), (Some(2), 4, 120 * 68));
            assert!(with_reorder(&new, 2).is_none());
            assert_eq!(parse_sps(&with_reorder(&new, 3).unwrap()).unwrap().reorder, Some(3));
        }
    }
}
