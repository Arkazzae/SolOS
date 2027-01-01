//! Slice data (7.3.4 and 7.3.5): each macroblock's syntax read with CABAC (9.3), its motion vectors
//! predicted (8.4.1), and its samples reconstructed (8.3 to 8.5) into the picture.

use super::cabac::Cabac;
use super::predict::{self, Edges, Frame, ZIGZAG};
use super::syntax::{SliceHeader, invalid};
use super::tables::CHROMA_QP;
use crate::mpeg::decoder::DecoderError;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Kind {
    #[default]
    Skip,
    Inter,
    I4x4,
    I16x16,
    Pcm,
}

impl Kind {
    pub(super) fn intra(self) -> bool {
        matches!(self, Kind::I4x4 | Kind::I16x16 | Kind::Pcm)
    }
}

// Bits of `Mb::coded`: the luma 4x4 blocks by raster index, then these.
const LUMA_DC: u32 = 1 << 16;
const CHROMA_DC: u32 = 1 << 17;
const CHROMA_AC: u32 = 19;

/// What later macroblocks, later pictures (direct prediction) and the deblocking filter need of a decoded
/// macroblock.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Mb {
    /// The slice it was decoded in (1 up); 0 before it is decoded in this picture.
    pub slice: u32,
    pub kind: Kind,
    /// QPY, which the deblocking filter takes as 0 for I_PCM.
    pub qp: i32,
    /// Luma coded_block_pattern bits 0 to 3, chroma (0 to 2) in bits 4 and 5.
    pub cbp: u8,
    pub chroma_mode: u8,
    /// Intra4x4PredMode by 4x4 block (raster).
    pub modes: [u8; 16],
    /// coded_block_flag of each block: luma 4x4 by raster index, LUMA_DC, CHROMA_DC << component, and from
    /// bit CHROMA_AC the chroma 4x4 blocks, component by component.
    pub coded: u32,
    /// Motion vectors by list and 4x4 block (raster); zero where the list is not used.
    pub mv: [[[i16; 2]; 16]; 2],
    /// Reference index by list and 8x8 block (raster), -1 where the list is not used (or intra).
    pub ref_idx: [[i8; 4]; 2],
    /// The referenced picture's identity by list and 8x8 block, -1 where unused, which deblocking compares.
    pub ref_pic: [[i32; 4]; 2],
    /// |mvd| by list, 4x4 block and component, for CABAC contexts.
    pub mvd: [[[u8; 2]; 16]; 2],
    /// The 8x8 blocks predicted in direct mode (all four for B_Skip and B_Direct_16x16), for ref_idx contexts.
    pub direct: u8,
    /// B_Skip or B_Direct_16x16, for mb_type contexts.
    pub direct16: bool,
}

/// A picture in a reference list: its samples, its identity in the decoded picture buffer, and its
/// macroblocks, whose motion direct prediction reads from the co-located picture.
#[derive(Clone, Copy)]
pub(super) struct RefPic<'a> {
    pub frame: &'a Frame,
    pub id: i32,
    pub mbs: &'a [Mb],
}

pub(super) struct SliceDecoder<'a> {
    pub cabac: Cabac<'a>,
    pub header: &'a SliceHeader,
    pub width_mbs: usize,
    pub height_mbs: usize,
    pub mbs: &'a mut [Mb],
    pub frame: &'a mut Frame,
    /// RefPicList0 and RefPicList1.
    pub lists: [Vec<RefPic<'a>>; 2],
    pub direct_8x8_inference: bool,
    pub slice_id: u32,
    pub chroma_qp_offset: i32,
    pub qp: i32,
    pub last_qp_delta: i32,
}

/// A partition of an inter macroblock: its position and size in luma samples, and the lists that predict
/// it (bit 0 list 0, bit 1 list 1; 0 for a B_8x8 sub-macroblock in direct mode).
#[derive(Clone, Copy, Debug)]
struct Part {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    pred: u8,
}

/// B mb_type 1 to 21 (Table 7-14): the shape (0 16x16, 1 16x8, 2 8x16) and each partition's lists.
const B_TYPES: [(u8, [u8; 2]); 22] = [
    (0, [0, 0]),
    (0, [1, 0]),
    (0, [2, 0]),
    (0, [3, 0]),
    (1, [1, 1]),
    (2, [1, 1]),
    (1, [2, 2]),
    (2, [2, 2]),
    (1, [1, 2]),
    (2, [1, 2]),
    (1, [2, 1]),
    (2, [2, 1]),
    (1, [1, 3]),
    (2, [1, 3]),
    (1, [2, 3]),
    (2, [2, 3]),
    (1, [3, 1]),
    (2, [3, 1]),
    (1, [3, 2]),
    (2, [3, 2]),
    (1, [3, 3]),
    (2, [3, 3]),
];

/// B sub_mb_type 0 to 12 (Table 7-18): the shape (0 8x8, 1 8x4, 2 4x8, 3 4x4) and lists (0 direct).
const B_SUB_TYPES: [(u8, u8); 13] =
    [(0, 0), (0, 1), (0, 2), (0, 3), (1, 1), (2, 1), (1, 2), (2, 2), (1, 3), (2, 3), (3, 1), (3, 2), (3, 3)];

/// The 8x8 block (raster) holding a 4x4 block (raster).
fn block8(block: usize) -> usize {
    (block / 8) * 2 + (block % 4) / 2
}

/// The sub-partitions of the 8x8 block at (x0, y0) of shape 0 8x8, 1 8x4, 2 4x8 or 3 4x4.
fn sub_parts(x0: i32, y0: i32, shape: u8, pred: u8) -> Vec<Part> {
    let (w, h) = [(8, 8), (8, 4), (4, 8), (4, 4)][usize::from(shape)];
    let mut parts = Vec::new();
    for y in (0..8).step_by(h as usize) {
        for x in (0..8).step_by(w as usize) {
            parts.push(Part { x: x0 + x, y: y0 + y, w, h, pred });
        }
    }
    parts
}

/// The luma4x4BlkIdx order: block index to raster index.
const BLOCK_RASTER: [usize; 16] = [0, 1, 4, 5, 2, 3, 6, 7, 8, 9, 12, 13, 10, 11, 14, 15];

impl SliceDecoder<'_> {
    /// Decodes macroblocks from the slice's first to its end_of_slice_flag.
    pub(super) fn decode(&mut self) -> Result<(), DecoderError> {
        let total = self.width_mbs * self.height_mbs;
        let mut addr = self.header.first_mb;
        loop {
            if self.header.b && self.skip_flag(addr, 24) {
                self.b_skip(addr);
            } else if !self.header.intra && !self.header.b && self.skip_flag(addr, 11) {
                self.p_skip(addr);
            } else {
                self.macroblock(addr)?;
            }
            if self.cabac.overrun() {
                return Err(invalid("slice data past its end"));
            }
            if self.cabac.terminate() {
                return Ok(());
            }
            addr += 1;
            if addr >= total {
                return Err(invalid("slice past the picture's last macroblock"));
            }
        }
    }

    fn available(&self, addr: Option<usize>) -> Option<usize> {
        addr.filter(|&a| self.mbs[a].slice == self.slice_id)
    }

    fn left_mb(&self, addr: usize) -> Option<usize> {
        self.available((!addr.is_multiple_of(self.width_mbs)).then(|| addr - 1))
    }

    fn top_mb(&self, addr: usize) -> Option<usize> {
        self.available(addr.checked_sub(self.width_mbs))
    }

    fn top_right_mb(&self, addr: usize) -> Option<usize> {
        self.available((addr % self.width_mbs + 1 < self.width_mbs).then(|| addr.checked_sub(self.width_mbs - 1)).flatten())
    }

    fn top_left_mb(&self, addr: usize) -> Option<usize> {
        self.available((!addr.is_multiple_of(self.width_mbs)).then(|| addr.checked_sub(self.width_mbs + 1)).flatten())
    }

    /// The macroblock and 4x4 block (raster) holding luma location (x, y) relative to macroblock `addr`
    /// (Table 6-3), if available; locations in `addr` itself are returned as such.
    fn neighbour(&self, addr: usize, x: i32, y: i32) -> Option<(usize, usize)> {
        let mb = match (x, y) {
            (x, y) if y > 15 || (x > 15 && y >= 0) => return None,
            (x, y) if x < 0 && y < 0 => self.top_left_mb(addr)?,
            (x, _) if x < 0 => self.left_mb(addr)?,
            (x, y) if x <= 15 && y < 0 => self.top_mb(addr)?,
            (x, _) if x > 15 => self.top_right_mb(addr)?,
            _ => addr,
        };
        let (xw, yw) = (((x + 16) % 16) as usize, ((y + 16) % 16) as usize);
        Some((mb, (yw / 4) * 4 + xw / 4))
    }

    fn skip_flag(&mut self, addr: usize, base: usize) -> bool {
        let cond = |n: Option<usize>| n.is_some_and(|n| self.mbs[n].kind != Kind::Skip) as usize;
        let ctx = base + cond(self.left_mb(addr)) + cond(self.top_mb(addr));
        self.cabac.decision(ctx) == 1
    }

    fn begin(&mut self, addr: usize, kind: Kind) {
        self.mbs[addr] = Mb {
            slice: self.slice_id,
            kind,
            qp: self.qp,
            ref_idx: [[-1; 4]; 2],
            ref_pic: [[-1; 4]; 2],
            ..Mb::default()
        };
    }

    /// The picture identities of the macroblock's reference indices, once they are all known.
    fn resolve_refs(&mut self, addr: usize) {
        for list in 0..2 {
            for b8 in 0..4 {
                let r = self.mbs[addr].ref_idx[list][b8];
                self.mbs[addr].ref_pic[list][b8] =
                    if r < 0 { -1 } else { self.lists[list].get(r as usize).map_or(-2 - list as i32, |p| p.id) };
            }
        }
    }

    fn p_skip(&mut self, addr: usize) {
        self.begin(addr, Kind::Skip);
        self.mbs[addr].ref_idx[0] = [0; 4];
        self.last_qp_delta = 0;
        // 8.4.1.1: no motion where a neighbour is missing or still with reference 0.
        let a = self.motion_neighbour(addr, -1, 0, 0, 0);
        let b = self.motion_neighbour(addr, 0, -1, 0, 0);
        let mv = match (a, b) {
            (None, _) | (_, None) => [0, 0],
            (Some((0, [0, 0])), _) | (_, Some((0, [0, 0]))) => [0, 0],
            _ => self.predict_mv(addr, (0, 0, 16, 16), 0, 0, 0),
        };
        self.mbs[addr].mv[0] = [mv; 16];
        self.resolve_refs(addr);
        self.inter_prediction(addr);
    }

    fn b_skip(&mut self, addr: usize) {
        self.begin(addr, Kind::Skip);
        self.last_qp_delta = 0;
        self.mbs[addr].direct = 0xf;
        self.mbs[addr].direct16 = true;
        let direct = self.spatial_direct(addr);
        for b8 in 0..4 {
            self.apply_direct(addr, b8, &direct, [true, true]);
        }
        self.resolve_refs(addr);
        self.inter_prediction(addr);
    }

    /// The reference index and motion vector in `list` of the partition covering luma location (x, y)
    /// relative to `addr`, None where not available; intra partitions, and those not predicted from the
    /// list, are available with reference -1 and no motion. `done` marks which of the current macroblock's
    /// 4x4 blocks have their motion in this list already.
    fn motion_neighbour(&self, addr: usize, x: i32, y: i32, done: u16, list: usize) -> Option<(i8, [i16; 2])> {
        let (mb, block) = self.neighbour(addr, x, y)?;
        if mb == addr && done & (1 << block) == 0 {
            return None;
        }
        let info = &self.mbs[mb];
        if info.kind.intra() {
            return Some((-1, [0, 0]));
        }
        Some((info.ref_idx[list][block8(block)], info.mv[list][block]))
    }

    /// 8.4.1.3: the motion vector predictor in `list` of the partition (x, y, w, h) with reference `ref_idx`.
    fn predict_mv(&self, addr: usize, (x, y, w, h): (i32, i32, i32, i32), done: u16, list: usize, ref_idx: i8) -> [i16; 2] {
        let a = self.motion_neighbour(addr, x - 1, y, done, list);
        let b = self.motion_neighbour(addr, x, y - 1, done, list);
        let c = self
            .motion_neighbour(addr, x + w, y - 1, done, list)
            .or_else(|| self.motion_neighbour(addr, x - 1, y - 1, done, list));
        let unpack = |n: Option<(i8, [i16; 2])>| n.unwrap_or((-1, [0, 0]));
        // Directional prediction of 16x8 and 8x16 partitions.
        if (w, h) == (16, 8) {
            let n = if y == 0 { unpack(b) } else { unpack(a) };
            if n.0 == ref_idx {
                return n.1;
            }
        } else if (w, h) == (8, 16) {
            let n = if x == 0 { unpack(a) } else { unpack(c) };
            if n.0 == ref_idx {
                return n.1;
            }
        }
        let (a, b, c) = if b.is_none() && c.is_none() && a.is_some() { (a, a, a) } else { (a, b, c) };
        let (a, b, c) = (unpack(a), unpack(b), unpack(c));
        let matches = [a, b, c].iter().filter(|n| n.0 == ref_idx).count();
        if matches == 1 {
            return [a, b, c].into_iter().find(|n| n.0 == ref_idx).unwrap().1;
        }
        let median = |p: i16, q: i16, r: i16| p.max(q).min(p.min(q).max(r));
        [median(a.1[0], b.1[0], c.1[0]), median(a.1[1], b.1[1], c.1[1])]
    }

    /// Spatial direct prediction's macroblock-wide part (8.4.1.2.2): the reference index of each list
    /// (negative where unused) and its predicted motion vector, and whether both lists fall back to
    /// reference 0 with no motion.
    fn spatial_direct(&self, addr: usize) -> ([i8; 2], [[i16; 2]; 2], bool) {
        let min_positive = |x: i8, y: i8| if x >= 0 && y >= 0 { x.min(y) } else { x.max(y) };
        let mut refs = [-1i8; 2];
        for (list, r) in refs.iter_mut().enumerate() {
            let get = |x, y| self.motion_neighbour(addr, x, y, 0, list);
            let a = get(-1, 0).map_or(-1, |n| n.0);
            let b = get(0, -1).map_or(-1, |n| n.0);
            let c = get(16, -1).or_else(|| get(-1, -1)).map_or(-1, |n| n.0);
            *r = min_positive(a, min_positive(b, c));
        }
        let zero = refs[0] < 0 && refs[1] < 0;
        if zero {
            return ([0, 0], [[0, 0]; 2], true);
        }
        let mut mvs = [[0i16; 2]; 2];
        for list in 0..2 {
            if refs[list] >= 0 {
                mvs[list] = self.predict_mv(addr, (0, 0, 16, 16), 0, list, refs[list]);
            }
        }
        (refs, mvs, false)
    }

    /// Whether the co-located 4x4 block of `block` barely moves with reference 0 (colZeroFlag, 8.4.1.2.2).
    fn col_zero(&self, addr: usize, block: usize) -> bool {
        let Some(col) = self.lists[1].first() else {
            return false;
        };
        let Some(m) = col.mbs.get(addr) else {
            return false;
        };
        if m.slice == 0 || m.kind.intra() {
            return false;
        }
        // With direct_8x8_inference the corner block of each 8x8 stands for all four.
        let block = if self.direct_8x8_inference { [0, 3, 12, 15][block8(block)] } else { block };
        let b8 = block8(block);
        let (r, mv) = if m.ref_idx[0][b8] >= 0 { (m.ref_idx[0][b8], m.mv[0][block]) } else { (m.ref_idx[1][b8], m.mv[1][block]) };
        r == 0 && (-1..=1).contains(&mv[0]) && (-1..=1).contains(&mv[1])
    }

    /// Spatial direct prediction of the 8x8 block `b8` from the macroblock-wide `direct` result, for the
    /// lists in `lists`.
    fn apply_direct(&mut self, addr: usize, b8: usize, direct: &([i8; 2], [[i16; 2]; 2], bool), lists: [bool; 2]) {
        let (refs, mvs, zero) = *direct;
        let first = (b8 / 2) * 8 + (b8 % 2) * 2;
        for block in [first, first + 1, first + 4, first + 5] {
            let col_zero = !zero && self.col_zero(addr, block);
            for list in 0..2 {
                if !lists[list] {
                    continue;
                }
                let mb = &mut self.mbs[addr];
                mb.ref_idx[list][b8] = refs[list];
                mb.mv[list][block] = if refs[list] < 0 || zero || (refs[list] == 0 && col_zero) { [0, 0] } else { mvs[list] };
            }
        }
    }

    fn macroblock(&mut self, addr: usize) -> Result<(), DecoderError> {
        let mb_type = if self.header.intra {
            let cond = |n: Option<usize>| n.is_some_and(|n| self.mbs[n].kind != Kind::I4x4) as usize;
            let ctx = 3 + cond(self.left_mb(addr)) + cond(self.top_mb(addr));
            if self.cabac.decision(ctx) == 0 { Some(0) } else { Some(self.intra_suffix(5, true)) }
        } else if self.header.b {
            match self.b_mb_type(addr) {
                Ok(b_type) => return self.b_macroblock(addr, b_type),
                Err(0) => Some(0),
                Err(_) => Some(self.intra_suffix(32, false)),
            }
        } else if self.cabac.decision(14) == 0 {
            // P macroblock types: 0 16x16, 1 16x8, 2 8x16, 3 8x8.
            let p_type = if self.cabac.decision(15) == 0 {
                3 * self.cabac.decision(16)
            } else {
                2 - self.cabac.decision(17)
            };
            return self.inter_macroblock(addr, p_type);
        } else if self.cabac.decision(17) == 0 {
            Some(0)
        } else {
            Some(self.intra_suffix(17, false))
        };
        match mb_type {
            Some(0) => self.intra4x4_macroblock(addr),
            Some(25) => self.pcm_macroblock(addr),
            Some(t) => self.intra16x16_macroblock(addr, t),
            None => unreachable!(),
        }
    }

    fn intra_suffix(&mut self, base: usize, intra_slice: bool) -> u32 {
        if self.cabac.terminate() {
            return 25;
        }
        let i = usize::from(intra_slice);
        let mut mb_type = 1 + 12 * self.cabac.decision(base + 1);
        if self.cabac.decision(base + 2) == 1 {
            mb_type += 4 + 4 * self.cabac.decision(base + 2 + i);
        }
        mb_type += 2 * self.cabac.decision(base + 3 + i);
        mb_type + self.cabac.decision(base + 3 + 2 * i)
    }

    fn pcm_macroblock(&mut self, addr: usize) -> Result<(), DecoderError> {
        self.begin(addr, Kind::Pcm);
        let samples = self.cabac.pcm_samples(384).ok_or_else(|| invalid("I_PCM samples past the slice"))?;
        let (mx, my) = (addr % self.width_mbs, addr / self.width_mbs);
        for y in 0..16 {
            let at = (my * 16 + y) * self.frame.width + mx * 16;
            self.frame.planes[0][at..at + 16].copy_from_slice(&samples[y * 16..y * 16 + 16]);
        }
        for c in 0..2 {
            let stride = self.frame.width / 2;
            for y in 0..8 {
                let at = (my * 8 + y) * stride + mx * 8;
                let from = 256 + c * 64 + y * 8;
                self.frame.planes[1 + c][at..at + 8].copy_from_slice(&samples[from..from + 8]);
            }
        }
        let mb = &mut self.mbs[addr];
        mb.qp = 0;
        mb.cbp = 0x2f;
        mb.coded = u32::MAX;
        self.last_qp_delta = 0;
        Ok(())
    }

    fn intra_chroma_mode(&mut self, addr: usize) -> u8 {
        let cond = |n: Option<usize>| {
            n.is_some_and(|n| {
                let m = &self.mbs[n];
                m.kind.intra() && m.kind != Kind::Pcm && m.chroma_mode != 0
            }) as usize
        };
        let ctx = 64 + cond(self.left_mb(addr)) + cond(self.top_mb(addr));
        if self.cabac.decision(ctx) == 0 {
            return 0;
        }
        if self.cabac.decision(67) == 0 {
            return 1;
        }
        if self.cabac.decision(67) == 0 { 2 } else { 3 }
    }

    fn intra4x4_macroblock(&mut self, addr: usize) -> Result<(), DecoderError> {
        self.begin(addr, Kind::I4x4);
        let mut modes = [0u8; 16];
        for blk in 0..16 {
            let raster = BLOCK_RASTER[blk];
            let (x, y) = ((raster % 4) as i32 * 4, (raster / 4) as i32 * 4);
            let mode_of = |n: Option<(usize, usize)>, mbs: &[Mb], current: &[u8; 16]| -> Option<u8> {
                let (mb, block) = n?;
                let m = &mbs[mb];
                Some(if mb == addr {
                    current[block]
                } else if m.kind == Kind::I4x4 {
                    m.modes[block]
                } else {
                    2
                })
            };
            let a = mode_of(self.neighbour(addr, x - 1, y), self.mbs, &modes);
            let b = mode_of(self.neighbour(addr, x, y - 1), self.mbs, &modes);
            let predicted = match (a, b) {
                (Some(a), Some(b)) => a.min(b),
                _ => 2,
            };
            modes[raster] = if self.cabac.decision(68) == 1 {
                predicted
            } else {
                let rem = (self.cabac.decision(69) | self.cabac.decision(69) << 1 | self.cabac.decision(69) << 2) as u8;
                if rem < predicted { rem } else { rem + 1 }
            };
        }
        self.mbs[addr].modes = modes;
        let chroma_mode = self.intra_chroma_mode(addr);
        self.mbs[addr].chroma_mode = chroma_mode;
        let cbp = self.coded_block_pattern(addr);
        self.mbs[addr].cbp = cbp;
        let mut levels = Levels::default();
        if cbp != 0 {
            self.qp_delta()?;
            self.residual(addr, cbp, false, &mut levels);
        } else {
            self.last_qp_delta = 0;
        }
        self.mbs[addr].qp = self.qp;
        // Prediction and reconstruction, block by block in decoding order.
        let (mx, my) = (addr % self.width_mbs, addr / self.width_mbs);
        let w = self.frame.width;
        for blk in 0..16 {
            let raster = BLOCK_RASTER[blk];
            let (bx, by) = (raster % 4 * 4, raster / 4 * 4);
            let (px, py) = (mx * 16 + bx, my * 16 + by);
            let plane = &self.frame.planes[0];
            let has = |x: i32, y: i32| {
                self.neighbour(addr, x, y).is_some_and(|(mb, block)| {
                    mb != addr || BLOCK_RASTER.iter().position(|&r| r == block).unwrap() < blk
                })
            };
            let (bxi, byi) = (bx as i32, by as i32);
            let top = has(bxi, byi - 1).then(|| {
                let mut t = [0i32; 8];
                for (i, v) in t.iter_mut().enumerate().take(4) {
                    *v = i32::from(plane[(py - 1) * w + px + i]);
                }
                if has(bxi + 4, byi - 1) {
                    for i in 4..8 {
                        t[i] = i32::from(plane[(py - 1) * w + px + i]);
                    }
                } else {
                    for i in 4..8 {
                        t[i] = t[3];
                    }
                }
                t
            });
            let left = has(bxi - 1, byi).then(|| std::array::from_fn(|i| i32::from(plane[(py + i) * w + px - 1])));
            let corner = has(bxi - 1, byi - 1).then(|| i32::from(plane[(py - 1) * w + px - 1]));
            let pred = predict::intra4x4(modes[raster], top, left, corner);
            for row in 0..4 {
                self.frame.planes[0][(py + row) * w + px..(py + row) * w + px + 4].copy_from_slice(&pred[row * 4..row * 4 + 4]);
            }
            if self.mbs[addr].coded & (1 << raster) != 0 {
                let mut block = levels.luma[raster];
                predict::dequantise(&mut block, self.qp, false);
                predict::idct_add(&block, &mut self.frame.planes[0], py * w + px, w);
            }
        }
        self.chroma_reconstruct(addr, &levels, true);
        Ok(())
    }

    fn intra16x16_macroblock(&mut self, addr: usize, mb_type: u32) -> Result<(), DecoderError> {
        self.begin(addr, Kind::I16x16);
        let pred_mode = ((mb_type - 1) % 4) as u8;
        let chroma_cbp = ((mb_type - 1) / 4 % 3) as u8;
        let luma_cbp = if mb_type >= 13 { 15 } else { 0 };
        let chroma_mode = self.intra_chroma_mode(addr);
        self.mbs[addr].chroma_mode = chroma_mode;
        let cbp = luma_cbp | chroma_cbp << 4;
        self.mbs[addr].cbp = cbp;
        self.qp_delta()?;
        self.mbs[addr].qp = self.qp;
        let mut levels = Levels::default();
        self.residual(addr, cbp, true, &mut levels);
        let (mx, my) = (addr % self.width_mbs, addr / self.width_mbs);
        let edges = self.edges(addr, 0);
        let pred = predict::intra16x16(pred_mode, &edges);
        let w = self.frame.width;
        for row in 0..16 {
            let at = (my * 16 + row) * w + mx * 16;
            self.frame.planes[0][at..at + 16].copy_from_slice(&pred[row * 16..row * 16 + 16]);
        }
        let dc = predict::luma_dc(&levels.luma_dc, self.qp);
        for raster in 0..16 {
            let mut block = levels.luma[raster];
            predict::dequantise(&mut block, self.qp, true);
            block[0] = dc[raster];
            if block.iter().any(|&v| v != 0) {
                let at = (my * 16 + raster / 4 * 4) * w + mx * 16 + raster % 4 * 4;
                predict::idct_add(&block, &mut self.frame.planes[0], at, w);
            }
        }
        self.chroma_reconstruct(addr, &levels, true);
        Ok(())
    }

    /// The edges of a whole macroblock in `plane` (16 luma or 8 chroma samples) for intra prediction.
    fn edges(&self, addr: usize, plane: usize) -> Edges {
        let size = if plane == 0 { 16 } else { 8 };
        let (mx, my) = (addr % self.width_mbs, addr / self.width_mbs);
        let stride = self.frame.stride(plane);
        let samples = &self.frame.planes[plane];
        let (x0, y0) = (mx * size, my * size);
        let top = self.top_mb(addr).map(|_| {
            let mut t = [0i32; 16];
            for (i, v) in t.iter_mut().enumerate().take(size) {
                *v = i32::from(samples[(y0 - 1) * stride + x0 + i]);
            }
            t
        });
        let left = self.left_mb(addr).map(|_| {
            let mut l = [0i32; 16];
            for (i, v) in l.iter_mut().enumerate().take(size) {
                *v = i32::from(samples[(y0 + i) * stride + x0 - 1]);
            }
            l
        });
        let corner = self.top_left_mb(addr).map(|_| i32::from(samples[(y0 - 1) * stride + x0 - 1]));
        Edges { corner, top, left }
    }

    fn coded_block_pattern(&mut self, addr: usize) -> u8 {
        let left = self.left_mb(addr);
        let top = self.top_mb(addr);
        // A neighbour's luma bit: 1 (condition false) where it is missing, I_PCM, or has that 8x8 coded.
        let luma_bit = |n: Option<usize>, b8: usize| -> u32 {
            match n {
                None => 0,
                Some(n) => {
                    let m = &self.mbs[n];
                    let set = m.kind == Kind::Pcm || (m.kind != Kind::Skip && m.cbp >> b8 & 1 != 0);
                    u32::from(!set)
                }
            }
        };
        let mut cbp = 0u8;
        for b8 in 0..4usize {
            let (bx, by) = (b8 % 2, b8 / 2);
            let a = if bx == 1 { u32::from(cbp >> (b8 - 1) & 1 == 0) } else { luma_bit(left, b8 + 1) };
            let b = if by == 1 { u32::from(cbp >> (b8 - 2) & 1 == 0) } else { luma_bit(top, b8 + 2) };
            let bin = self.cabac.decision(73 + (a + 2 * b) as usize);
            cbp |= (bin as u8) << b8;
        }
        let chroma_of = |n: Option<usize>| -> Option<u8> {
            let m = &self.mbs[n?];
            Some(match m.kind {
                Kind::Pcm => 2,
                Kind::Skip => 0,
                _ => m.cbp >> 4,
            })
        };
        let (a, b) = (chroma_of(left).unwrap_or(0), chroma_of(top).unwrap_or(0));
        let ctx = 77 + usize::from(a > 0) + 2 * usize::from(b > 0);
        if self.cabac.decision(ctx) == 0 {
            return cbp;
        }
        let ctx = 77 + 4 + usize::from(a == 2) + 2 * usize::from(b == 2);
        cbp | (1 + self.cabac.decision(ctx) as u8) << 4
    }

    fn qp_delta(&mut self) -> Result<(), DecoderError> {
        let mut ctx = 60 + usize::from(self.last_qp_delta != 0);
        let mut count = 0u32;
        while self.cabac.decision(ctx) == 1 {
            count += 1;
            ctx = if count == 1 { 62 } else { 63 };
            if count > 52 {
                return Err(invalid("mb_qp_delta"));
            }
        }
        let delta = if count % 2 == 1 { count.div_ceil(2) as i32 } else { -((count / 2) as i32) };
        if !(-26..=25).contains(&delta) {
            return Err(invalid("mb_qp_delta"));
        }
        self.last_qp_delta = delta;
        self.qp = (self.qp + delta + 52) % 52;
        Ok(())
    }

    /// The coded_block_flag context increment's term for a neighbouring block (9.3.3.1.1.9).
    fn cbf_term(&self, addr: usize, neighbour: Option<usize>, current_intra: bool, block_coded: impl Fn(&Mb) -> Option<bool>) -> u32 {
        match neighbour {
            None => u32::from(current_intra),
            Some(n) => {
                let m = &self.mbs[n];
                if m.kind == Kind::Pcm {
                    return 1;
                }
                let _ = addr;
                match block_coded(m) {
                    Some(flag) => u32::from(flag),
                    None => 0,
                }
            }
        }
    }

    /// One residual block's levels (9.3.2 and 9.3.3.1.3) into `out` in scan order from `first`: category
    /// `cat` (0 luma DC, 1 luma AC, 2 luma 4x4, 3 chroma DC, 4 chroma AC); returns coded_block_flag.
    fn residual_block(&mut self, cat: usize, cbf_ctx: usize, out: &mut [i32], first: usize, count: usize) -> bool {
        const CBF: [usize; 5] = [0, 4, 8, 12, 16];
        const SIG: [usize; 5] = [0, 15, 29, 44, 47];
        const ABS: [usize; 5] = [0, 10, 20, 30, 39];
        if self.cabac.decision(85 + CBF[cat] + cbf_ctx) == 0 {
            return false;
        }
        let max = count;
        let mut significant = [false; 16];
        let mut numbered = 0;
        let mut i = 0;
        while i < max - 1 {
            let inc = if cat == 3 { i.min(2) } else { i };
            if self.cabac.decision(105 + SIG[cat] + inc) == 1 {
                significant[i] = true;
                numbered = i + 1;
                if self.cabac.decision(166 + SIG[cat] + inc) == 1 {
                    break;
                }
            }
            i += 1;
        }
        if i == max - 1 {
            significant[max - 1] = true;
            numbered = max;
        }
        let (mut gt1, mut eq1) = (0usize, 0usize);
        for k in (0..numbered).rev() {
            if !significant[k] {
                continue;
            }
            let base = 227 + ABS[cat];
            let ctx0 = if gt1 != 0 { 0 } else { (1 + eq1).min(4) };
            let mut level: i32 = if self.cabac.decision(base + ctx0) == 0 {
                eq1 += 1;
                1
            } else {
                let ctx = base + 5 + gt1.min(4 - usize::from(cat == 3));
                let mut prefix = 1;
                while prefix < 14 && self.cabac.decision(ctx) == 1 {
                    prefix += 1;
                }
                gt1 += 1;
                if prefix == 14 {
                    // The UEG0 suffix.
                    let mut k = 0;
                    while self.cabac.bypass() == 1 && k < 23 {
                        k += 1;
                    }
                    let mut suffix = (1i32 << k) - 1;
                    for bit in (0..k).rev() {
                        suffix += (self.cabac.bypass() as i32) << bit;
                    }
                    prefix += suffix;
                }
                prefix + 1
            };
            if self.cabac.bypass() == 1 {
                level = -level;
            }
            out[first + k] = level;
        }
        true
    }

    /// The macroblock's residual (7.3.5.3) into `levels`, raster ordered within each block, setting `coded`.
    fn residual(&mut self, addr: usize, cbp: u8, intra16: bool, levels: &mut Levels) {
        let intra = self.mbs[addr].kind.intra();
        let left = self.left_mb(addr);
        let top = self.top_mb(addr);
        if intra16 {
            let a = self.cbf_term(addr, left, intra, |m| (m.kind == Kind::I16x16).then_some(m.coded & LUMA_DC != 0));
            let b = self.cbf_term(addr, top, intra, |m| (m.kind == Kind::I16x16).then_some(m.coded & LUMA_DC != 0));
            let mut scan = [0i32; 16];
            if self.residual_block(0, (a + 2 * b) as usize, &mut scan, 0, 16) {
                self.mbs[addr].coded |= LUMA_DC;
                for (s, &r) in ZIGZAG.iter().enumerate() {
                    levels.luma_dc[r] = scan[s];
                }
            }
        }
        for blk in 0..16 {
            let raster = BLOCK_RASTER[blk];
            if cbp >> (blk / 4) & 1 == 0 {
                continue;
            }
            let (x, y) = ((raster % 4) as i32 * 4, (raster / 4) as i32 * 4);
            let term = |s: &Self, n: Option<(usize, usize)>| -> u32 {
                match n {
                    None => u32::from(intra),
                    Some((mb, block)) if mb == addr => u32::from(s.mbs[addr].coded >> block & 1 != 0),
                    Some((mb, block)) => s.cbf_term(addr, Some(mb), intra, |m| {
                        (m.kind != Kind::Skip && m.cbp >> ((block / 8) * 2 + (block % 4) / 2) & 1 != 0)
                            .then_some(m.coded >> block & 1 != 0)
                    }),
                }
            };
            let a = term(self, self.neighbour(addr, x - 1, y));
            let b = term(self, self.neighbour(addr, x, y - 1));
            let mut scan = [0i32; 16];
            let (cat, first, count) = if intra16 { (1, 1, 15) } else { (2, 0, 16) };
            if self.residual_block(cat, (a + 2 * b) as usize, &mut scan[..], first, count) {
                self.mbs[addr].coded |= 1 << raster;
                for s in first..16 {
                    levels.luma[raster][ZIGZAG[s]] = scan[s];
                }
            }
        }
        let chroma = cbp >> 4;
        if chroma != 0 {
            for c in 0..2 {
                let dc = |m: &Mb| -> Option<bool> {
                    (m.kind != Kind::Skip && m.cbp >> 4 != 0).then_some(m.coded & (CHROMA_DC << c) != 0)
                };
                let a = self.cbf_term(addr, left, intra, dc);
                let b = self.cbf_term(addr, top, intra, dc);
                let mut scan = [0i32; 4];
                if self.residual_block(3, (a + 2 * b) as usize, &mut scan, 0, 4) {
                    self.mbs[addr].coded |= CHROMA_DC << c;
                    levels.chroma_dc[c] = scan;
                }
            }
        }
        if chroma == 2 {
            for c in 0..2 {
                for blk in 0..4usize {
                    let (x, y) = ((blk % 2) as i32 * 4, (blk / 2) as i32 * 4);
                    let bit = |b: usize| CHROMA_AC as usize + c * 4 + b;
                    // Neighbouring chroma blocks: inside this macroblock or the next one's edge block.
                    let term = |s: &Self, inside: Option<usize>, outside: Option<usize>, edge_block: usize| -> u32 {
                        if let Some(b) = inside {
                            return u32::from(s.mbs[addr].coded >> bit(b) & 1 != 0);
                        }
                        s.cbf_term(addr, outside, intra, |m| {
                            (m.kind != Kind::Skip && m.cbp >> 4 == 2).then_some(m.coded >> bit(edge_block) & 1 != 0)
                        })
                    };
                    let a = if x > 0 { term(self, Some(blk - 1), None, 0) } else { term(self, None, left, blk + 1) };
                    let b = if y > 0 { term(self, Some(blk - 2), None, 0) } else { term(self, None, top, blk + 2) };
                    let mut scan = [0i32; 16];
                    if self.residual_block(4, (a + 2 * b) as usize, &mut scan, 1, 15) {
                        self.mbs[addr].coded |= 1 << bit(blk);
                        for s in 1..16 {
                            levels.chroma[c][blk][ZIGZAG[s]] = scan[s];
                        }
                    }
                }
            }
        }
    }

    fn chroma_qp(&self) -> i32 {
        i32::from(CHROMA_QP[(self.qp + self.chroma_qp_offset).clamp(0, 51) as usize])
    }

    /// Chroma prediction (intra, when `intra`) and residual for a macroblock whose luma is done.
    fn chroma_reconstruct(&mut self, addr: usize, levels: &Levels, intra: bool) {
        let (mx, my) = (addr % self.width_mbs, addr / self.width_mbs);
        let stride = self.frame.width / 2;
        let qpc = self.chroma_qp();
        for c in 0..2 {
            if intra {
                let edges = self.edges(addr, 1 + c);
                let pred = predict::intra_chroma(self.mbs[addr].chroma_mode, &edges);
                for row in 0..8 {
                    let at = (my * 8 + row) * stride + mx * 8;
                    self.frame.planes[1 + c][at..at + 8].copy_from_slice(&pred[row * 8..row * 8 + 8]);
                }
            }
            if self.mbs[addr].cbp >> 4 == 0 {
                continue;
            }
            let dc = predict::chroma_dc(levels.chroma_dc[c], qpc);
            for blk in 0..4 {
                let mut block = levels.chroma[c][blk];
                predict::dequantise(&mut block, qpc, true);
                block[0] = dc[blk];
                if block.iter().any(|&v| v != 0) {
                    let at = (my * 8 + blk / 2 * 4) * stride + mx * 8 + blk % 2 * 4;
                    predict::idct_add(&block, &mut self.frame.planes[1 + c], at, stride);
                }
            }
        }
    }

    fn sub_mb_type(&mut self) -> u8 {
        if self.cabac.decision(21) == 1 {
            return 0;
        }
        if self.cabac.decision(22) == 0 {
            return 1;
        }
        if self.cabac.decision(23) == 1 { 2 } else { 3 }
    }

    /// A B slice's mb_type: Ok with 0 (B_Direct_16x16) to 22 (B_8x8), or Err(0) for I_NxN and Err(1) for the
    /// other intra types, whose suffix follows.
    fn b_mb_type(&mut self, addr: usize) -> Result<u32, u32> {
        let cond = |n: Option<usize>| {
            n.is_some_and(|n| {
                let m = &self.mbs[n];
                !(m.kind == Kind::Skip || m.direct16)
            }) as usize
        };
        let ctx = 27 + cond(self.left_mb(addr)) + cond(self.top_mb(addr));
        if self.cabac.decision(ctx) == 0 {
            return Ok(0);
        }
        if self.cabac.decision(30) == 0 {
            return Ok(1 + self.cabac.decision(32));
        }
        let mut bits = self.cabac.decision(31) << 3;
        bits |= self.cabac.decision(32) << 2;
        bits |= self.cabac.decision(32) << 1;
        bits |= self.cabac.decision(32);
        match bits {
            0..=7 => Ok(bits + 3),
            13 => Err(if self.cabac.decision(32) == 0 { 0 } else { 1 }),
            14 => Ok(11),
            15 => Ok(22),
            _ => Ok(((bits << 1) | self.cabac.decision(32)) - 4),
        }
    }

    fn b_sub_mb_type(&mut self) -> u8 {
        if self.cabac.decision(36) == 0 {
            return 0;
        }
        if self.cabac.decision(37) == 0 {
            return 1 + self.cabac.decision(39) as u8;
        }
        let mut sub = 3;
        if self.cabac.decision(38) == 1 {
            if self.cabac.decision(39) == 1 {
                return 11 + self.cabac.decision(39) as u8;
            }
            sub += 4;
        }
        sub += 2 * self.cabac.decision(39) as u8;
        sub + self.cabac.decision(39) as u8
    }

    /// One motion vector difference component (9.3.3.1.1.7 and UEG3).
    fn mvd(&mut self, base: usize, sum: u32) -> i32 {
        let inc = if sum < 3 {
            0
        } else if sum <= 32 {
            1
        } else {
            2
        };
        if self.cabac.decision(base + inc) == 0 {
            return 0;
        }
        let mut value = 1;
        let mut ctx = base + 3;
        while value < 9 && self.cabac.decision(ctx) == 1 {
            if value < 4 {
                ctx += 1;
            }
            value += 1;
        }
        if value >= 9 {
            let mut k = 3;
            while self.cabac.bypass() == 1 && k < 24 {
                value += 1 << k;
                k += 1;
            }
            while k > 0 {
                k -= 1;
                value += (self.cabac.bypass() as i32) << k;
            }
        }
        if self.cabac.bypass() == 1 { -value } else { value }
    }

    /// The |mvd| sums in `list` of the partitions left of and above luma location (x, y), per component.
    fn mvd_sums(&self, addr: usize, x: i32, y: i32, list: usize) -> [u32; 2] {
        let get = |n: Option<(usize, usize)>| -> [u32; 2] {
            match n {
                Some((mb, block)) => {
                    let m = &self.mbs[mb];
                    if m.kind == Kind::Inter { m.mvd[list][block].map(u32::from) } else { [0, 0] }
                }
                None => [0, 0],
            }
        };
        let (a, b) = (get(self.neighbour(addr, x - 1, y)), get(self.neighbour(addr, x, y - 1)));
        [a[0] + b[0], a[1] + b[1]]
    }

    /// ref_idx_lX of the partition at (x, y) (9.3.3.1.1.6): unary, its first bin's context from the
    /// neighbours' reference indices above 0 (not counting direct-predicted ones).
    fn ref_idx(&mut self, addr: usize, x: i32, y: i32, list: usize) -> i8 {
        let cond = |n: Option<(usize, usize)>| -> usize {
            n.is_some_and(|(mb, block)| {
                let m = &self.mbs[mb];
                let b8 = block8(block);
                !m.kind.intra() && m.kind != Kind::Skip && m.direct >> b8 & 1 == 0 && m.ref_idx[list][b8] > 0
            }) as usize
        };
        let mut ctx = 54 + cond(self.neighbour(addr, x - 1, y)) + 2 * cond(self.neighbour(addr, x, y - 1));
        let mut value = 0i8;
        while self.cabac.decision(ctx) == 1 {
            value += 1;
            ctx = if ctx < 58 { 58 } else { 59 };
            if value >= 32 {
                break;
            }
        }
        value
    }

    /// The parse and motion of an inter macroblock from its partitions in decoding order (7.3.5.1 and
    /// 7.3.5.2): reference indices (per partition, or per 8x8 block for 8x8 types), then each list's
    /// motion vector differences, each vector predicted as its partition is reached. `direct` holds the
    /// spatial direct result for B_8x8's direct blocks.
    fn inter_motion(&mut self, addr: usize, parts: &[Part], sub8x8: bool, direct: Option<([i8; 2], [[i16; 2]; 2], bool)>) {
        for list in 0..2 {
            let count = self.header.ref_count[list];
            let mut seen = 0u8;
            for part in parts {
                if part.pred & (1 << list) == 0 {
                    continue;
                }
                let b8 = block8(((part.y / 4) * 4 + part.x / 4) as usize);
                if sub8x8 && seen >> b8 & 1 == 1 {
                    continue;
                }
                seen |= 1 << b8;
                let r = if count > 1 { self.ref_idx(addr, part.x, part.y, list) } else { 0 };
                // Every 8x8 block the partition covers takes its reference index.
                for by in (part.y..part.y + part.h).step_by(8) {
                    for bx in (part.x..part.x + part.w).step_by(8) {
                        self.mbs[addr].ref_idx[list][((by / 8) * 2 + bx / 8) as usize] = r;
                    }
                }
            }
        }
        for list in 0..2 {
            let mut done = 0u16;
            for part in parts {
                let blocks: Vec<usize> = (part.y / 4..(part.y + part.h) / 4)
                    .flat_map(|by| (part.x / 4..(part.x + part.w) / 4).map(move |bx| (by * 4 + bx) as usize))
                    .collect();
                if part.pred == 0 {
                    let mut lists = [false; 2];
                    lists[list] = true;
                    self.apply_direct(addr, block8(blocks[0]), direct.as_ref().unwrap(), lists);
                } else if part.pred & (1 << list) != 0 {
                    let sums = self.mvd_sums(addr, part.x, part.y, list);
                    let dx = self.mvd(40, sums[0]);
                    let dy = self.mvd(47, sums[1]);
                    let r = self.mbs[addr].ref_idx[list][block8(blocks[0])];
                    let pred = self.predict_mv(addr, (part.x, part.y, part.w, part.h), done, list, r);
                    let mv = [pred[0].wrapping_add(dx as i16), pred[1].wrapping_add(dy as i16)];
                    let abs = [dx.unsigned_abs().min(127) as u8, dy.unsigned_abs().min(127) as u8];
                    for &block in &blocks {
                        self.mbs[addr].mv[list][block] = mv;
                        self.mbs[addr].mvd[list][block] = abs;
                    }
                }
                for &block in &blocks {
                    done |= 1 << block;
                }
            }
        }
        self.resolve_refs(addr);
    }

    fn p_parts(p_type: u32) -> (Vec<Part>, bool) {
        let whole = |pred| Part { x: 0, y: 0, w: 16, h: 16, pred };
        match p_type {
            0 => (vec![whole(1)], false),
            1 => (vec![Part { h: 8, ..whole(1) }, Part { y: 8, h: 8, ..whole(1) }], false),
            2 => (vec![Part { w: 8, ..whole(1) }, Part { x: 8, w: 8, ..whole(1) }], false),
            _ => (Vec::new(), true),
        }
    }

    fn inter_macroblock(&mut self, addr: usize, p_type: u32) -> Result<(), DecoderError> {
        self.begin(addr, Kind::Inter);
        let (mut parts, sub8x8) = Self::p_parts(p_type);
        if sub8x8 {
            let subs = [self.sub_mb_type(), self.sub_mb_type(), self.sub_mb_type(), self.sub_mb_type()];
            for (i, &sub) in subs.iter().enumerate() {
                parts.extend(sub_parts((i % 2) as i32 * 8, (i / 2) as i32 * 8, sub, 1));
            }
        }
        self.inter_motion(addr, &parts, sub8x8, None);
        self.inter_residual(addr)
    }

    fn b_macroblock(&mut self, addr: usize, b_type: u32) -> Result<(), DecoderError> {
        self.begin(addr, Kind::Inter);
        if b_type == 0 {
            // B_Direct_16x16.
            self.mbs[addr].direct = 0xf;
            self.mbs[addr].direct16 = true;
            let direct = self.spatial_direct(addr);
            for b8 in 0..4 {
                self.apply_direct(addr, b8, &direct, [true, true]);
            }
            self.resolve_refs(addr);
            return self.inter_residual(addr);
        }
        if b_type == 22 {
            let subs = [self.b_sub_mb_type(), self.b_sub_mb_type(), self.b_sub_mb_type(), self.b_sub_mb_type()];
            let mut parts = Vec::new();
            let mut direct = None;
            for (i, &sub) in subs.iter().enumerate() {
                let (shape, pred) = B_SUB_TYPES[usize::from(sub)];
                if pred == 0 {
                    self.mbs[addr].direct |= 1 << i;
                    direct.get_or_insert_with(|| self.spatial_direct(addr));
                }
                parts.extend(sub_parts((i % 2) as i32 * 8, (i / 2) as i32 * 8, shape, pred));
            }
            self.inter_motion(addr, &parts, true, direct);
            return self.inter_residual(addr);
        }
        let (shape, preds) = B_TYPES[b_type as usize];
        let parts = match shape {
            0 => vec![Part { x: 0, y: 0, w: 16, h: 16, pred: preds[0] }],
            1 => vec![Part { x: 0, y: 0, w: 16, h: 8, pred: preds[0] }, Part { x: 0, y: 8, w: 16, h: 8, pred: preds[1] }],
            _ => vec![Part { x: 0, y: 0, w: 8, h: 16, pred: preds[0] }, Part { x: 8, y: 0, w: 8, h: 16, pred: preds[1] }],
        };
        self.inter_motion(addr, &parts, false, None);
        self.inter_residual(addr)
    }

    /// An inter macroblock's coded_block_pattern, residual, prediction and reconstruction.
    fn inter_residual(&mut self, addr: usize) -> Result<(), DecoderError> {
        let cbp = self.coded_block_pattern(addr);
        self.mbs[addr].cbp = cbp;
        let mut levels = Levels::default();
        if cbp != 0 {
            self.qp_delta()?;
            self.residual(addr, cbp, false, &mut levels);
        } else {
            self.last_qp_delta = 0;
        }
        self.mbs[addr].qp = self.qp;
        self.inter_prediction(addr);
        let (mx, my) = (addr % self.width_mbs, addr / self.width_mbs);
        let w = self.frame.width;
        for raster in 0..16 {
            if self.mbs[addr].coded & (1 << raster) != 0 {
                let mut block = levels.luma[raster];
                predict::dequantise(&mut block, self.qp, false);
                let at = (my * 16 + raster / 4 * 4) * w + mx * 16 + raster % 4 * 4;
                predict::idct_add(&block, &mut self.frame.planes[0], at, w);
            }
        }
        self.chroma_reconstruct(addr, &levels, false);
        Ok(())
    }

    /// A 4x4 block's motion: its reference index and vector in each list.
    fn block_motion(&self, addr: usize, block: usize) -> ([i8; 2], [[i16; 2]; 2]) {
        let m = &self.mbs[addr];
        let b8 = block8(block);
        ([m.ref_idx[0][b8], m.ref_idx[1][b8]], [m.mv[0][block], m.mv[1][block]])
    }

    /// Motion-compensated prediction of a whole inter or skipped macroblock, in the largest blocks of equal
    /// motion: the whole macroblock, its 8x8 quarters, or 4x4 blocks. Each sample's prediction depends only
    /// on its own motion, so this gives the partitions' samples.
    fn inter_prediction(&mut self, addr: usize) {
        let motion: Vec<_> = (0..16).map(|b| self.block_motion(addr, b)).collect();
        if motion.iter().all(|&m| m == motion[0]) {
            self.predict_block(addr, 0, 0, 16, motion[0]);
            return;
        }
        for quarter in 0..4 {
            let (bx, by) = (quarter % 2 * 8, quarter / 2 * 8);
            let first = by / 4 * 4 + bx / 4;
            let blocks = [first, first + 1, first + 4, first + 5];
            if blocks.iter().all(|&b| motion[b] == motion[first]) {
                self.predict_block(addr, bx, by, 8, motion[first]);
            } else {
                for b in blocks {
                    self.predict_block(addr, b % 4 * 4, b / 4 * 4, 4, motion[b]);
                }
            }
        }
    }

    /// Motion-compensated prediction of the `size` x `size` luma block at (bx, by) in macroblock `addr` and
    /// its chroma from one or both lists (averaged), with explicit weights when a P slice has them.
    fn predict_block(&mut self, addr: usize, bx: usize, by: usize, size: usize, (refs, mvs): ([i8; 2], [[i16; 2]; 2])) {
        let pics: [Option<&Frame>; 2] =
            std::array::from_fn(|l| (refs[l] >= 0).then(|| self.lists[l].get(refs[l] as usize).map(|p| p.frame)).flatten());
        if pics[0].is_none() && pics[1].is_none() {
            return;
        }
        let (mx, my) = (addr % self.width_mbs, addr / self.width_mbs);
        let (fw, fh) = (self.frame.width, self.frame.height);
        let (px, py) = (mx * 16 + bx, my * 16 + by);
        let half = size / 2;
        let (cx, cy) = (px / 2, py / 2);
        // Planes 0 to 2 for each list.
        let mut samples = [[[0u8; 256]; 3]; 2];
        for list in 0..2 {
            let Some(pic) = pics[list] else { continue };
            let s = &mut samples[list];
            predict::luma_mc(&pic.planes[0], (fw, fh), (px as i32, py as i32), mvs[list], (size, size), &mut s[0][..size * size]);
            for c in 0..2 {
                let at = (cx as i32, cy as i32);
                predict::chroma_mc(&pic.planes[1 + c], (fw / 2, fh / 2), at, mvs[list], (half, half), &mut s[1 + c][..half * half]);
            }
            if let (false, Some((luma_wd, chroma_wd, weights))) = (self.header.b, &self.header.weights)
                && let Some(w) = weights.get(refs[0] as usize)
            {
                predict::weight(&mut s[0][..size * size], *luma_wd, w.luma.0, w.luma.1);
                for c in 0..2 {
                    predict::weight(&mut s[1 + c][..half * half], *chroma_wd, w.chroma[c].0, w.chroma[c].1);
                }
            }
        }
        let both = pics[0].is_some() && pics[1].is_some();
        let only = if pics[0].is_some() { 0 } else { 1 };
        for plane in 0..3 {
            let (n, stride, (x0, y0)) = if plane == 0 { (size, fw, (px, py)) } else { (half, fw / 2, (cx, cy)) };
            for row in 0..n {
                let at = (y0 + row) * stride + x0;
                let dst = &mut self.frame.planes[plane][at..at + n];
                if both {
                    let (a, b) = (&samples[0][plane][row * n..row * n + n], &samples[1][plane][row * n..row * n + n]);
                    for i in 0..n {
                        dst[i] = ((u16::from(a[i]) + u16::from(b[i]) + 1) >> 1) as u8;
                    }
                } else {
                    dst.copy_from_slice(&samples[only][plane][row * n..row * n + n]);
                }
            }
        }
    }
}

/// A macroblock's residual levels before scaling, raster ordered within each 4x4 block.
#[derive(Default)]
pub(super) struct Levels {
    luma_dc: [i32; 16],
    luma: [[i32; 16]; 16],
    chroma_dc: [[i32; 4]; 2],
    chroma: [[[i32; 16]; 4]; 2],
}
