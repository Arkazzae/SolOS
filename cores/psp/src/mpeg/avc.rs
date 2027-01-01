//! Independent Annex B access-unit assembly. Transport/PES boundaries do not
//! delimit NAL units. AUD and primary-picture slice fields delimit pictures.
use super::demux::PesPacket;
use std::collections::{BTreeMap, VecDeque};

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_UNITS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AvcError {
    Invalid(&'static str),
    Unsupported(&'static str),
    Capacity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    pub crop_left: u32,
    pub crop_top: u32,
    pub crop_right: u32,
    pub crop_bottom: u32,
}
impl VideoInfo {
    pub fn visible_width(self) -> u32 {
        self.width - self.crop_left - self.crop_right
    }
    pub fn visible_height(self) -> u32 {
        self.height - self.crop_top - self.crop_bottom
    }
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccessUnit {
    pub bytes: Vec<u8>,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub source_start: u64,
    pub source_end: u64,
    pub info: VideoInfo,
    /// True for a sequence that permits field/MBAFF coding. The current
    /// functional YCbCr bank model handles progressive pictures only.
    pub interlaced: bool,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Sps {
    info: VideoInfo,
    frame_bits: u32,
    poc_type: u32,
    poc_bits: u32,
    delta_zero: bool,
    frame_only: bool,
}
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Pps {
    sps: u32,
    bottom_poc: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Picture {
    frame: u32,
    pps: u32,
    field: bool,
    bottom: bool,
    reference: bool,
    idr: bool,
    idr_id: u32,
    poc: u32,
    delta_bottom: i32,
    delta0: i32,
    delta1: i32,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Piece {
    start: u64,
    end: u64,
    source_start: u64,
    source_end: u64,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Stamp {
    at: u64,
    end: u64,
    pts: Option<i64>,
    dts: Option<i64>,
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Assembler {
    pending: Vec<u8>,
    base: u64,
    received: u64,
    pieces: VecDeque<Piece>,
    stamps: VecDeque<Stamp>,
    current: Vec<u8>,
    current_start: Option<u64>,
    current_end: u64,
    pts: Option<i64>,
    dts: Option<i64>,
    picture: Option<Picture>,
    info: Option<VideoInfo>,
    sps: BTreeMap<u32, Sps>,
    pps: BTreeMap<u32, Pps>,
    ready: VecDeque<AccessUnit>,
    seeking: bool,
    sync_start: Option<u64>,
}
impl Assembler {
    /// Flush queued transport/AUs while retaining the registered SPS/PPS.
    pub fn reset(&mut self) {
        let sps = std::mem::take(&mut self.sps);
        let pps = std::mem::take(&mut self.pps);
        *self = Self::default();
        self.sps = sps;
        self.pps = pps;
        // Only an explicit transport discontinuity permits dropping a partial
        // old NAL. A fresh/default stream remains strict about junk prefixes.
        self.seeking = true;
    }
    pub fn buffered_bytes(&self) -> usize {
        self.pending.len()
            + self.current.len()
            + self.ready.iter().map(|au| au.bytes.len()).sum::<usize>()
    }
    pub fn release_before(&self) -> Option<u64> {
        self.pieces
            .iter()
            .map(|piece| piece.source_start)
            .chain(self.current_start)
            .chain(self.ready.iter().map(|au| au.source_start))
            .min()
    }
    pub fn pop(&mut self) -> Option<AccessUnit> {
        self.ready.pop_front()
    }
    pub fn has_ready(&self) -> bool {
        !self.ready.is_empty()
    }
    pub fn push(&mut self, packet: PesPacket) -> Result<(), AvcError> {
        if self.pieces.len() >= 4096
            || self.stamps.len() >= 4096
            || packet.payload.len() > MAX_BYTES.saturating_sub(self.buffered_bytes())
        {
            return Err(AvcError::Capacity);
        }
        let mut next = self.clone();
        let end = next
            .received
            .checked_add(packet.payload.len() as u64)
            .ok_or(AvcError::Capacity)?;
        if packet.pts.is_some() || packet.dts.is_some() {
            next.stamps.push_back(Stamp {
                at: next.received,
                end,
                pts: packet.pts,
                dts: packet.dts,
            });
        }
        if !packet.payload.is_empty() {
            next.pieces.push_back(Piece {
                start: next.received,
                end,
                source_start: packet.source_start,
                source_end: packet.source_end,
            });
        }
        next.received = end;
        next.pending.extend(packet.payload);
        next.parse(false)?;
        *self = next;
        Ok(())
    }
    pub fn finish(&mut self) -> Result<(), AvcError> {
        let mut next = self.clone();
        next.parse(true)?;
        if next.seeking {
            next.skip_partial_picture(next.received);
        } else {
            next.emit()?;
        }
        *self = next;
        Ok(())
    }
    fn parse(&mut self, end: bool) -> Result<(), AvcError> {
        let starts = start_codes(&self.pending);
        if starts.is_empty() {
            if self.seeking {
                // A start code may cross the next PES boundary. Everything
                // older than those three suffix bytes is an incomplete tail.
                let discard = if end {
                    self.pending.len()
                } else {
                    self.pending.len().saturating_sub(3)
                };
                self.discard_prefix(discard);
            } else if end && self.pending.iter().any(|&byte| byte != 0) {
                return Err(AvcError::Invalid("Annex B start code"));
            }
            return Ok(());
        }
        if starts[0].0 != 0 && self.seeking {
            self.discard_prefix(starts[0].0);
            return self.parse(end);
        }
        if self.pending[..starts[0].0].iter().any(|&byte| byte != 0) {
            return Err(AvcError::Invalid("bytes before Annex B"));
        }
        let count = if end { starts.len() } else { starts.len() - 1 };
        let mut consumed = starts[0].0;
        for index in 0..count {
            let (start, prefix) = starts[index];
            let stop = starts
                .get(index + 1)
                .map_or(self.pending.len(), |entry| entry.0);
            if start + prefix >= stop {
                return Err(AvcError::Invalid("empty NAL"));
            }
            let nal = self.pending[start..stop].to_vec();
            let absolute = self.base + start as u64;
            let source_start = self
                .pieces
                .iter()
                .filter(|piece| piece.start < self.base + stop as u64 && piece.end > absolute)
                .map(|piece| piece.source_start)
                .min()
                .ok_or(AvcError::Invalid("NAL ownership"))?;
            let source_end = self
                .pieces
                .iter()
                .filter(|piece| piece.start < self.base + stop as u64 && piece.end > absolute)
                .map(|piece| piece.source_end)
                .max()
                .unwrap();
            self.nal(nal, prefix, absolute, source_start, source_end)?;
            consumed = stop;
        }
        self.pending.drain(..consumed);
        self.base += consumed as u64;
        while self
            .pieces
            .front()
            .is_some_and(|piece| piece.end <= self.base)
        {
            self.pieces.pop_front();
        }
        Ok(())
    }
    fn discard_prefix(&mut self, count: usize) {
        self.pending.drain(..count);
        self.base += count as u64;
        self.stamps.retain(|stamp| stamp.end > self.base);
        while self
            .pieces
            .front()
            .is_some_and(|piece| piece.end <= self.base)
        {
            self.pieces.pop_front();
        }
    }
    fn skip_partial_picture(&mut self, at: u64) {
        self.current.clear();
        self.current_start = None;
        self.current_end = 0;
        self.picture = None;
        self.info = None;
        self.pts = None;
        self.dts = None;
        self.sync_start = None;
        self.stamps.retain(|stamp| stamp.end > at);
    }
    fn assign_stamp(&mut self, at: u64) {
        let mut stamp = None;
        while self.stamps.front().is_some_and(|stamp| stamp.at <= at) {
            stamp = self.stamps.pop_front();
        }
        if let Some(stamp) = stamp {
            self.pts = stamp.pts;
            self.dts = stamp.dts;
        }
    }
    fn nal(
        &mut self,
        bytes: Vec<u8>,
        prefix: usize,
        at: u64,
        source_start: u64,
        source_end: u64,
    ) -> Result<(), AvcError> {
        let header = bytes[prefix];
        if header & 0x80 != 0 {
            return Err(AvcError::Invalid("forbidden NAL bit"));
        }
        let kind = header & 31;
        if matches!(kind, 14..=21) {
            return Err(AvcError::Unsupported("extended AVC NAL"));
        }
        if self.picture.is_some() && matches!(kind, 6..=9) {
            self.emit()?;
        }
        let rbsp = unescape(&bytes[prefix + 1..])?;
        if kind == 7 {
            let (id, sps) = parse_sps(&rbsp)?;
            self.sps.insert(id, sps);
        } else if kind == 8 {
            let mut bits = Bits::new(&rbsp);
            let id = bits.ue()?;
            let sps = bits.ue()?;
            if id > 255 || sps > 31 {
                return Err(AvcError::Invalid("PPS identifiers"));
            }
            bits.read(1)?;
            let bottom_poc = bits.read(1)? != 0;
            self.pps.insert(id, Pps { sps, bottom_poc });
        } else if matches!(kind, 1 | 2 | 5) {
            if self.seeking {
                let mut bits = Bits::new(&rbsp);
                let first_mb = bits.ue()?;
                let slice_type = bits.ue()?;
                if slice_type > 9 {
                    return Err(AvcError::Invalid("slice type"));
                }
                let pps_id = bits.ue()?;
                if first_mb != 0
                    || self
                        .pps
                        .get(&pps_id)
                        .is_none_or(|pps| !self.sps.contains_key(&pps.sps))
                {
                    self.skip_partial_picture(at);
                    return Ok(());
                }
                let start = self.sync_start.unwrap_or(at);
                // A stamp attached to the discarded old picture must not
                // migrate to the first later complete AU in another PES.
                self.stamps.retain(|stamp| stamp.end > start);
                self.assign_stamp(start);
                self.seeking = false;
                self.sync_start = None;
            }
            let (picture, info) = self.slice(&rbsp, header)?;
            if self.picture.is_some_and(|previous| previous != picture) {
                self.emit()?;
            }
            self.picture = Some(picture);
            self.info = Some(info);
        } else if matches!(kind, 3 | 4) && self.seeking {
            self.skip_partial_picture(at);
            return Ok(());
        } else if kind == 9 && self.seeking {
            self.sync_start.get_or_insert(at);
        } else if matches!(kind, 3 | 4) && self.picture.is_none() {
            return Err(AvcError::Unsupported(
                "slice partition without primary header",
            ));
        }
        // A PES timestamp belongs to the first access unit which begins in
        // that PES, never a NAL continuation or another slice of an old AU.
        if self.current.is_empty() {
            if self.seeking {
                self.sync_start = Some(at);
            } else {
                self.assign_stamp(at);
            }
        }
        self.current_start = Some(
            self.current_start
                .map_or(source_start, |old| old.min(source_start)),
        );
        self.current_end = self.current_end.max(source_end);
        self.current.extend(bytes);
        if matches!(kind, 10 | 11) {
            self.emit()?;
        }
        Ok(())
    }
    fn slice(&self, rbsp: &[u8], header: u8) -> Result<(Picture, VideoInfo), AvcError> {
        let mut bits = Bits::new(rbsp);
        bits.ue()?;
        let slice_type = bits.ue()?;
        if slice_type > 9 {
            return Err(AvcError::Invalid("slice type"));
        }
        let pps_id = bits.ue()?;
        let pps = self
            .pps
            .get(&pps_id)
            .ok_or(AvcError::Invalid("missing PPS"))?;
        let sps = self
            .sps
            .get(&pps.sps)
            .ok_or(AvcError::Invalid("missing SPS"))?;
        let frame = bits.read(sps.frame_bits)?;
        let mut field = false;
        let mut bottom = false;
        if !sps.frame_only {
            field = bits.read(1)? != 0;
            if field {
                bottom = bits.read(1)? != 0;
            }
        }
        let idr = header & 31 == 5;
        let idr_id = if idr { bits.ue()? } else { 0 };
        let mut poc = 0;
        let mut delta_bottom = 0;
        let mut delta0 = 0;
        let mut delta1 = 0;
        if sps.poc_type == 0 {
            poc = bits.read(sps.poc_bits)?;
            if pps.bottom_poc && !field {
                delta_bottom = bits.se()?;
            }
        }
        if sps.poc_type == 1 && !sps.delta_zero {
            delta0 = bits.se()?;
            if pps.bottom_poc && !field {
                delta1 = bits.se()?;
            }
        }
        Ok((
            Picture {
                frame,
                pps: pps_id,
                field,
                bottom,
                reference: header & 0x60 != 0,
                idr,
                idr_id,
                poc,
                delta_bottom,
                delta0,
                delta1,
            },
            sps.info,
        ))
    }
    fn emit(&mut self) -> Result<(), AvcError> {
        if self.picture.is_none() {
            return Ok(());
        }
        if self.ready.len() == MAX_UNITS {
            return Err(AvcError::Capacity);
        }
        let picture = self.picture.unwrap();
        let pps = self.pps[&picture.pps];
        let interlaced = !self.sps[&pps.sps].frame_only;
        self.ready.push_back(AccessUnit {
            bytes: std::mem::take(&mut self.current),
            pts: self.pts.take(),
            dts: self.dts.take(),
            source_start: self.current_start.take().unwrap(),
            source_end: self.current_end,
            info: self.info.unwrap(),
            interlaced,
        });
        self.current_end = 0;
        self.picture = None;
        self.info = None;
        Ok(())
    }
}

/// The coded size and crop of the first sequence parameter set in an Annex B access unit.
/// Whether the access unit's SPS orders pictures as they are decoded (pic_order_cnt_type 2): such a
/// stream has no B-frame reordering, so a decoder gives each picture out as soon as it is decoded.
pub fn sps_low_delay(au: &[u8]) -> Option<bool> {
    let codes = start_codes(au);
    codes.iter().enumerate().find_map(|(index, &(at, prefix))| {
        let start = at + prefix;
        let end = codes.get(index + 1).map_or(au.len(), |&(next, _)| next);
        let header = *au.get(start)?;
        if header & 31 != 7 || start + 1 > end {
            return None;
        }
        let rbsp = unescape(&au[start + 1..end]).ok()?;
        parse_sps(&rbsp).ok().map(|(_, sps)| sps.poc_type == 2)
    })
}

pub fn sps_info(au: &[u8]) -> Option<VideoInfo> {
    let codes = start_codes(au);
    codes.iter().enumerate().find_map(|(index, &(at, prefix))| {
        let start = at + prefix;
        let end = codes.get(index + 1).map_or(au.len(), |&(next, _)| next);
        let header = *au.get(start)?;
        if header & 31 != 7 || start + 1 > end {
            return None;
        }
        let rbsp = unescape(&au[start + 1..end]).ok()?;
        parse_sps(&rbsp).ok().map(|(_, sps)| sps.info)
    })
}
fn start_codes(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 3 <= bytes.len() {
        if at + 4 <= bytes.len() && bytes[at..at + 4] == [0, 0, 0, 1] {
            out.push((at, 4));
            at += 4;
        } else if bytes[at..at + 3] == [0, 0, 1] {
            out.push((at, 3));
            at += 3;
        } else {
            at += 1;
        }
    }
    out
}
fn unescape(bytes: &[u8]) -> Result<Vec<u8>, AvcError> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut zeros = 0;
    for &byte in bytes {
        // 00 00 03 is always an escape, whatever follows: FFmpeg's reading, which Soulcalibur: Broken
        // Destiny's movies need (an escape before a byte above 3).
        if zeros == 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        out.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        zeros = zeros.min(2);
    }
    Ok(out)
}
struct Bits<'a> {
    bytes: &'a [u8],
    bit: usize,
}
impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit: 0 }
    }
    fn read(&mut self, count: u32) -> Result<u32, AvcError> {
        if count > 32
            || self
                .bit
                .checked_add(count as usize)
                .is_none_or(|end| end > self.bytes.len() * 8)
        {
            return Err(AvcError::Invalid("truncated AVC bits"));
        }
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | u32::from((self.bytes[self.bit / 8] >> (7 - self.bit % 8)) & 1);
            self.bit += 1;
        }
        Ok(value)
    }
    fn ue(&mut self) -> Result<u32, AvcError> {
        let mut zeros = 0;
        while self.read(1)? == 0 {
            zeros += 1;
            if zeros > 30 {
                return Err(AvcError::Invalid("Exp-Golomb overflow"));
            }
        }
        Ok((1u32 << zeros) - 1 + self.read(zeros)?)
    }
    fn se(&mut self) -> Result<i32, AvcError> {
        let value = self.ue()?;
        Ok(if value & 1 == 0 {
            -(value as i32 / 2)
        } else {
            (value as i32 + 1) / 2
        })
    }
}
fn parse_sps(bytes: &[u8]) -> Result<(u32, Sps), AvcError> {
    let mut bits = Bits::new(bytes);
    let profile = bits.read(8)?;
    bits.read(8)?;
    bits.read(8)?;
    let id = bits.ue()?;
    if id > 31 {
        return Err(AvcError::Invalid("SPS identifier"));
    }
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        if bits.ue()? != 1 || bits.ue()? != 0 || bits.ue()? != 0 {
            return Err(AvcError::Unsupported("non-8-bit YUV420 SPS"));
        }
        bits.read(1)?;
        if bits.read(1)? != 0 {
            for index in 0..8 {
                if bits.read(1)? != 0 {
                    let mut last = 8;
                    let mut next = 8;
                    for _ in 0..if index < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + bits.se()? + 256).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    let frame_bits = bits.ue()? + 4;
    if frame_bits > 16 {
        return Err(AvcError::Invalid("frame_num size"));
    }
    let poc_type = bits.ue()?;
    let mut poc_bits = 0;
    let mut delta_zero = false;
    if poc_type == 0 {
        poc_bits = bits.ue()? + 4;
        if poc_bits > 16 {
            return Err(AvcError::Invalid("POC size"));
        }
    } else if poc_type == 1 {
        delta_zero = bits.read(1)? != 0;
        bits.se()?;
        bits.se()?;
        let count = bits.ue()?;
        if count > 255 {
            return Err(AvcError::Capacity);
        }
        for _ in 0..count {
            bits.se()?;
        }
    } else if poc_type != 2 {
        return Err(AvcError::Invalid("POC type"));
    }
    bits.ue()?;
    bits.read(1)?;
    let width = bits
        .ue()?
        .checked_add(1)
        .and_then(|n| n.checked_mul(16))
        .ok_or(AvcError::Capacity)?;
    let maps = bits.ue()?.checked_add(1).ok_or(AvcError::Capacity)?;
    let frame_only = bits.read(1)? != 0;
    if !frame_only {
        bits.read(1)?;
    }
    bits.read(1)?;
    let height = maps
        .checked_mul(if frame_only { 16 } else { 32 })
        .ok_or(AvcError::Capacity)?;
    let mut crop = [0; 4];
    if bits.read(1)? != 0 {
        for value in &mut crop {
            *value = bits.ue()?;
        }
    }
    let info = VideoInfo {
        width,
        height,
        crop_left: crop[0].checked_mul(2).ok_or(AvcError::Capacity)?,
        crop_right: crop[1].checked_mul(2).ok_or(AvcError::Capacity)?,
        crop_top: crop[2]
            .checked_mul(if frame_only { 2 } else { 4 })
            .ok_or(AvcError::Capacity)?,
        crop_bottom: crop[3]
            .checked_mul(if frame_only { 2 } else { 4 })
            .ok_or(AvcError::Capacity)?,
    };
    if width > 720
        || height > 576
        || info
            .crop_left
            .checked_add(info.crop_right)
            .is_none_or(|sum| sum >= width)
        || info
            .crop_top
            .checked_add(info.crop_bottom)
            .is_none_or(|sum| sum >= height)
    {
        return Err(AvcError::Unsupported("coded/cropped video dimensions"));
    }
    Ok((
        id,
        Sps {
            info,
            frame_bits,
            poc_type,
            poc_bits,
            delta_zero,
            frame_only,
        },
    ))
}
