//! H.264 (MPEG-4 AVC) video, the PSP's movies: our own decoder, written from the ITU-T H.264
//! specification with FFmpeg's decoder (LGPL) as the behaviour reference and its tables generated from
//! FFmpeg's by tools/generate-h264-tables.py.
//!
//! It decodes what the PSP's movies use (Main profile, CABAC, progressive frames, I, P and B slices, several
//! reference pictures, spatial direct prediction, explicit weighted prediction of P slices, the deblocking
//! filter) and reports the rest (CAVLC, interlace, temporal direct, weighted bi-prediction, reference list
//! modification, long-term references) as unsupported, for which the codec interface gives stand-in
//! pictures. Pictures come out in display order (picture order count), held back as the stream's reorder
//! depth needs.

#![allow(clippy::needless_range_loop)]

mod cabac;
mod deblock;
mod predict;
mod slice;
mod syntax;
mod tables;

use crate::mpeg::decoder::{
    ColorMatrix, ColorRange, Crop, Decoder, DecoderError, EncodedAu, Receive, SubmitStatus, VideoFrame,
};
use cabac::Cabac;
use deblock::SliceFilter;
use predict::Frame;
use slice::{Mb, RefPic, SliceDecoder};
use std::collections::{HashMap, VecDeque};
use syntax::{Bits, Pps, SliceHeader, Sps, invalid, nal_units, unescape};

/// A decoded picture: its three planes at the coded size and the SPS's crop.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// Y, Cb and Cr, the chroma planes at half the width and height.
    pub planes: [Vec<u8>; 3],
    /// Cropped luma samples: left, right, top, bottom.
    pub crop: [u32; 4],
}

/// A reference picture kept for later pictures: its samples, its macroblocks (whose motion direct
/// prediction reads), its identity, frame_num and picture order count.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Stored {
    frame: Frame,
    mbs: Vec<Mb>,
    id: i32,
    frame_num: u32,
    poc: i32,
}

impl Stored {
    fn view(&self) -> RefPic<'_> {
        RefPic { frame: &self.frame, id: self.id, mbs: &self.mbs }
    }
}

/// A decoded picture waiting for its turn in display order, with the tag (timestamp) of its access unit.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Pending {
    poc: i32,
    picture: Picture,
    tag: Option<i64>,
}

/// The decoder's state across access units: parameter sets, reference pictures, the picture order count
/// state, and the pictures waiting to be output.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct H264 {
    sps: HashMap<u32, Sps>,
    pps: HashMap<u32, Pps>,
    /// Short-term reference pictures, in decoding order.
    refs: Vec<Stored>,
    next_id: i32,
    /// pic_order_cnt_type 0: PicOrderCntMsb and pic_order_cnt_lsb of the last reference picture.
    prev_poc: (i32, i32),
    /// pic_order_cnt_type 2: FrameNumOffset and frame_num of the last picture.
    prev_frame: (i64, u32),
    pending: Vec<Pending>,
    /// The size and crop of the last picture decoded, for stand-in pictures.
    last_size: Option<(usize, usize, [u32; 4])>,
}

impl H264 {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decodes one access unit (Annex B, its parameter sets in band) and returns the pictures now due in
    /// display order (none while the reorder buffer fills). A slice whose data is damaged leaves the rest of
    /// its macroblocks as they were in the last reference picture; the error is returned only when no slice
    /// could be read at all.
    pub fn decode(&mut self, au: &[u8]) -> Result<Vec<Picture>, DecoderError> {
        Ok(self.decode_tagged(au, None)?.into_iter().map(|(picture, _)| picture).collect())
    }

    /// The pictures still held back, in display order: at the end of a stream.
    pub fn flush(&mut self) -> Vec<Picture> {
        self.flush_tagged().into_iter().map(|(picture, _)| picture).collect()
    }

    fn flush_tagged(&mut self) -> Vec<(Picture, Option<i64>)> {
        self.pending.sort_by_key(|p| p.poc);
        self.pending.drain(..).map(|p| (p.picture, p.tag)).collect()
    }

    /// [`H264::decode`], each picture with the `tag` of the access unit it came from.
    pub fn decode_tagged(&mut self, au: &[u8], tag: Option<i64>) -> Result<Vec<(Picture, Option<i64>)>, DecoderError> {
        let mut picture: Option<Current> = None;
        let mut first_error = None;
        let mut out = Vec::new();
        for nal in nal_units(au) {
            let header = nal[0];
            if header & 0x80 != 0 {
                return Err(invalid("forbidden_zero_bit"));
            }
            let (ref_idc, kind) = (header >> 5, header & 31);
            let rbsp = unescape(&nal[1..]);
            let mut bits = Bits::new(&rbsp);
            match kind {
                7 => {
                    let (id, sps) = Sps::parse(&mut bits)?;
                    self.sps.insert(id, sps);
                }
                8 => {
                    let (id, pps) = Pps::parse(&mut bits)?;
                    self.pps.insert(id, pps);
                }
                1 | 5 => {
                    let lookup = |id: u32| {
                        let pps = self.pps.get(&id)?;
                        Some((self.sps.get(&pps.sps)?.clone(), pps.clone()))
                    };
                    let header = SliceHeader::parse(&mut bits, kind, ref_idc, lookup)?;
                    let pps = self.pps[&header.pps].clone();
                    let sps = self.sps[&pps.sps].clone();
                    let (width, height) = (sps.width_mbs * 16, sps.height_mbs * 16);
                    if picture.is_none() {
                        if header.idr {
                            // Everything before an IDR picture is shown before it, and none of it is referenced.
                            out.extend(self.flush_tagged());
                            self.refs.clear();
                            self.prev_poc = (0, 0);
                            self.prev_frame = (0, 0);
                        }
                        let poc = self.picture_order(&sps, &header);
                        let frame = match self.refs.last() {
                            Some(r) if r.frame.width == width && r.frame.height == height => r.frame.clone(),
                            _ => Frame::new(width, height),
                        };
                        let mbs = vec![Mb::default(); sps.width_mbs * sps.height_mbs];
                        picture = Some(Current {
                            frame,
                            mbs,
                            filters: Vec::new(),
                            width_mbs: sps.width_mbs,
                            reference: false,
                            crop: sps.crop,
                            poc,
                            frame_num: header.frame_num,
                            max_refs: sps.max_ref_frames.max(1) as usize,
                            frame_num_bits: sps.frame_num_bits,
                            reorder: sps.reorder.map_or(usize::from(sps.poc_type != 2), |r| r as usize),
                            marking: header.marking.clone(),
                        });
                    }
                    let current = picture.as_mut().unwrap();
                    current.reference |= ref_idc != 0;
                    if current.frame.width != width || current.frame.height != height {
                        return Err(invalid("slices of one picture with different sizes"));
                    }
                    current.filters.push(SliceFilter {
                        disable: header.disable_deblocking,
                        alpha_offset: header.alpha_offset,
                        beta_offset: header.beta_offset,
                        chroma_qp_offset: pps.chroma_qp_offset,
                    });
                    let lists = self.lists(&header, current.poc, sps.frame_num_bits);
                    if !header.intra && lists[0].is_empty() {
                        first_error.get_or_insert(invalid("an inter slice with no reference picture"));
                    }
                    // cabac_alignment_one_bit: the slice data starts byte-aligned.
                    let start = bits.position().div_ceil(8);
                    let mut decoder = SliceDecoder {
                        cabac: Cabac::new(bits.data(), start, header.intra, header.cabac_init_idc, header.qp),
                        header: &header,
                        width_mbs: sps.width_mbs,
                        height_mbs: sps.height_mbs,
                        mbs: &mut current.mbs,
                        frame: &mut current.frame,
                        lists,
                        direct_8x8_inference: sps.direct_8x8_inference,
                        slice_id: current.filters.len() as u32,
                        chroma_qp_offset: pps.chroma_qp_offset,
                        qp: header.qp,
                        last_qp_delta: 0,
                    };
                    if let Err(error) = decoder.decode() {
                        first_error.get_or_insert(error);
                    }
                    if current.filters.len() == 1 {
                        // The picture order count state moves on once per picture.
                        self.after_first_slice(&sps, &header, current.poc);
                    }
                }
                _ => {}
            }
        }
        let Some(current) = picture else {
            return match first_error {
                Some(error) => Err(error),
                None => Ok(out),
            };
        };
        let Current { mut frame, mbs, filters, width_mbs, reference, crop, poc, frame_num, max_refs, frame_num_bits, reorder, marking } =
            current;
        deblock::deblock(&mut frame, &mbs, width_mbs, &filters);
        self.last_size = Some((frame.width, frame.height, crop));
        let planes = if reference { frame.planes.clone() } else { std::mem::take(&mut frame.planes) };
        if reference {
            let max_frame_num = 1i64 << frame_num_bits;
            if let Some(unused) = &marking {
                // Adaptive marking (8.2.5.4.1): the pictures named by their distance in PicNum go.
                for &diff in unused {
                    let target = i64::from(frame_num) - (i64::from(diff) + 1);
                    let pic_num = |r: &Stored| {
                        let n = i64::from(r.frame_num);
                        if n > i64::from(frame_num) { n - max_frame_num } else { n }
                    };
                    self.refs.retain(|r| pic_num(r) != target);
                }
            }
            // The sliding window (8.2.5.3): the picture with the smallest FrameNumWrap goes first.
            while self.refs.len() >= max_refs {
                let wrap = |r: &Stored| {
                    let n = i64::from(r.frame_num);
                    if n > i64::from(frame_num) { n - max_frame_num } else { n }
                };
                let oldest = (0..self.refs.len()).min_by_key(|&i| wrap(&self.refs[i])).unwrap();
                self.refs.remove(oldest);
            }
            self.next_id = self.next_id.wrapping_add(1).max(0);
            self.refs.push(Stored { frame, mbs, id: self.next_id, frame_num, poc });
        }
        self.pending.push(Pending { poc, picture: Picture { width: width_mbs * 16, height: planes[0].len() / (width_mbs * 16), planes, crop }, tag });
        while self.pending.len() > reorder {
            let first = (0..self.pending.len()).min_by_key(|&i| self.pending[i].poc).unwrap();
            let p = self.pending.remove(first);
            out.push((p.picture, p.tag));
        }
        Ok(out)
    }

    /// The picture order count of a picture from its first slice (8.2.1): from pic_order_cnt_lsb (type 0) or
    /// from frame_num (type 2, decoding order).
    fn picture_order(&self, sps: &Sps, header: &SliceHeader) -> i32 {
        if sps.poc_type == 0 {
            let max_lsb = 1i32 << sps.poc_lsb_bits;
            let lsb = header.poc_lsb as i32;
            let (prev_msb, prev_lsb) = self.prev_poc;
            let msb = if lsb < prev_lsb && prev_lsb - lsb >= max_lsb / 2 {
                prev_msb + max_lsb
            } else if lsb > prev_lsb && lsb - prev_lsb > max_lsb / 2 {
                prev_msb - max_lsb
            } else {
                prev_msb
            };
            let top = msb + lsb;
            top.min(top + header.delta_poc_bottom)
        } else {
            if header.idr {
                return 0;
            }
            let (prev_offset, prev_frame_num) = self.prev_frame;
            let offset = if prev_frame_num > header.frame_num { prev_offset + (1i64 << sps.frame_num_bits) } else { prev_offset };
            let poc = 2 * (offset + i64::from(header.frame_num)) - i64::from(header.nal_ref_idc == 0);
            poc as i32
        }
    }

    fn after_first_slice(&mut self, sps: &Sps, header: &SliceHeader, poc: i32) {
        if sps.poc_type == 0 {
            if header.nal_ref_idc != 0 {
                let lsb = header.poc_lsb as i32;
                let top = poc.max(poc - header.delta_poc_bottom);
                self.prev_poc = (top - lsb, lsb);
            }
        } else {
            let (prev_offset, prev_frame_num) = self.prev_frame;
            let offset = if header.idr {
                0
            } else if prev_frame_num > header.frame_num {
                prev_offset + (1i64 << sps.frame_num_bits)
            } else {
                prev_offset
            };
            self.prev_frame = (offset, header.frame_num);
        }
    }

    /// RefPicList0 and RefPicList1 of a slice (8.2.4): a P slice's references by descending FrameNumWrap; a
    /// B slice's by picture order count, the earlier ones nearest first in list 0, the later ones nearest
    /// first in list 1.
    fn lists(&self, header: &SliceHeader, poc: i32, frame_num_bits: u32) -> [Vec<RefPic<'_>>; 2] {
        if header.intra {
            return [Vec::new(), Vec::new()];
        }
        let mut lists: [Vec<&Stored>; 2] = [Vec::new(), Vec::new()];
        if header.b {
            let mut before: Vec<&Stored> = self.refs.iter().filter(|r| r.poc < poc).collect();
            let mut after: Vec<&Stored> = self.refs.iter().filter(|r| r.poc > poc).collect();
            before.sort_by_key(|r| std::cmp::Reverse(r.poc));
            after.sort_by_key(|r| r.poc);
            lists[0] = before.iter().chain(after.iter()).copied().collect();
            lists[1] = after.iter().chain(before.iter()).copied().collect();
            if lists[1].len() > 1 && lists[0].iter().map(|r| r.id).eq(lists[1].iter().map(|r| r.id)) {
                lists[1].swap(0, 1);
            }
        } else {
            let max_frame_num = 1i64 << frame_num_bits;
            let wrap = |r: &Stored| {
                let n = i64::from(r.frame_num);
                if n > i64::from(header.frame_num) { n - max_frame_num } else { n }
            };
            let mut all: Vec<&Stored> = self.refs.iter().collect();
            all.sort_by_key(|r| std::cmp::Reverse(wrap(r)));
            lists[0] = all;
        }
        let max_frame_num = 1i64 << frame_num_bits;
        let pic_num = |r: &Stored| {
            let n = i64::from(r.frame_num);
            if n > i64::from(header.frame_num) { n - max_frame_num } else { n }
        };
        for (list, initial) in lists.iter_mut().enumerate() {
            let count = header.ref_count[list] as usize;
            initial.truncate(count);
            // 8.2.4.3.1: each command moves the short-term picture it names to the next index.
            let mut pred = i64::from(header.frame_num);
            for (index, &(idc, diff)) in header.modifications[list].iter().enumerate() {
                let delta = i64::from(diff) + 1;
                let mut no_wrap = if idc == 0 { pred - delta } else { pred + delta };
                if no_wrap < 0 {
                    no_wrap += max_frame_num;
                } else if no_wrap >= max_frame_num {
                    no_wrap -= max_frame_num;
                }
                pred = no_wrap;
                let target = if no_wrap > i64::from(header.frame_num) { no_wrap - max_frame_num } else { no_wrap };
                let Some(picture) = self.refs.iter().find(|r| pic_num(r) == target) else {
                    continue;
                };
                if index > initial.len() {
                    continue;
                }
                initial.insert(index, picture);
                let mut seen = false;
                let mut k = index + 1;
                while k < initial.len() {
                    if initial[k].id == picture.id && !seen {
                        initial.remove(k);
                        seen = true;
                    } else {
                        k += 1;
                    }
                }
                initial.truncate(count);
            }
        }
        let [l0, l1] = lists;
        [l0.into_iter().map(Stored::view).collect(), l1.into_iter().map(Stored::view).collect()]
    }
}

impl H264 {
    /// A picture for an access unit this decoder cannot decode (a stream outside what it supports, or
    /// damaged data): the last reference picture, or black, at the size of the access unit's sequence
    /// parameter set or of the last picture; None before any size is known.
    pub fn stand_in(&mut self, au: &[u8]) -> Option<Picture> {
        let (width, height, crop) = crate::mpeg::avc::sps_info(au)
            .map(|info| {
                let crop = [info.crop_left, info.crop_right, info.crop_top, info.crop_bottom];
                (info.width as usize, info.height as usize, crop)
            })
            .or(self.last_size)?;
        self.last_size = Some((width, height, crop));
        let planes = match self.refs.last() {
            Some(r) if r.frame.width == width && r.frame.height == height => r.frame.planes.clone(),
            _ => Frame::new(width, height).planes,
        };
        Some(Picture { width, height, planes, crop })
    }

    /// Forgets the reference pictures and the pictures waiting for output, as after a seek.
    fn forget(&mut self) {
        self.refs.clear();
        self.pending.clear();
        self.prev_poc = (0, 0);
        self.prev_frame = (0, 0);
    }
}

/// Splits a raw Annex B stream (not the PSP's, which arrives as access units) into access units, for tools
/// and tests: a new one starts at a slice whose first_mb_in_slice is 0, or at
/// a parameter set, SEI or delimiter after a slice.
pub fn access_units(stream: &[u8]) -> Vec<Vec<u8>> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= stream.len() {
        if stream[at..at + 3] == [0, 0, 1] {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let mut units = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    let mut has_slice = false;
    for (index, &start) in starts.iter().enumerate() {
        let end = starts.get(index + 1).map_or(stream.len(), |&next| next - 3);
        let nal = &stream[start..end];
        let Some(&header) = nal.first() else { continue };
        let kind = header & 31;
        let first_slice = matches!(kind, 1 | 5) && nal.get(1).is_some_and(|byte| byte & 0x80 != 0);
        if has_slice && (first_slice || matches!(kind, 6..=9)) {
            units.push(std::mem::take(&mut current));
            has_slice = false;
        }
        has_slice |= matches!(kind, 1 | 5);
        current.extend_from_slice(&[0, 0, 0, 1]);
        current.extend_from_slice(nal);
    }
    if has_slice {
        units.push(current);
    }
    units
}

/// The picture being decoded: its samples, macroblocks, slices' filter settings, width in macroblocks, whether
/// it is a reference picture, its crop, picture order count and frame_num, and its sequence's limits.
struct Current {
    frame: Frame,
    mbs: Vec<Mb>,
    filters: Vec<SliceFilter>,
    width_mbs: usize,
    reference: bool,
    crop: [u32; 4],
    poc: i32,
    frame_num: u32,
    /// max_num_ref_frames (at least 1), frame_num's width and the reorder depth of its sequence.
    max_refs: usize,
    frame_num_bits: u32,
    reorder: usize,
    /// The adaptive reference marking of its first slice, if it has one.
    marking: Option<Vec<u32>>,
}

/// [`H264`] behind the host codec interface: the pictures out in display order.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct H264Decoder {
    decoder: H264,
    ready: VecDeque<Result<VideoFrame, DecoderError>>,
    draining: bool,
}

fn video_frame(picture: Picture, pts: Option<i64>) -> VideoFrame {
    let [left, right, top, bottom] = picture.crop;
    let (width, height) = (picture.width, picture.height);
    VideoFrame {
        width: width as u32,
        height: height as u32,
        planes: picture.planes,
        strides: [width, width / 2, width / 2],
        crop: Crop { left, top, right, bottom },
        matrix: ColorMatrix::Bt601,
        range: ColorRange::Limited,
        pts,
    }
}

impl Decoder for H264Decoder {
    fn checkpoint(&self) -> Option<crate::codecs::Checkpoint<'_>> {
        Some(crate::codecs::Checkpoint::H264(self))
    }

    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        if self.ready.len() >= 8 {
            return Ok(SubmitStatus::NeedOutput);
        }
        match self.decoder.decode_tagged(au.bytes, au.pts) {
            Ok(pictures) => {
                self.ready.extend(pictures.into_iter().map(|(picture, pts)| Ok(video_frame(picture, pts))));
            }
            // What cannot be decoded shows the last picture rather than stopping the game.
            Err(error) => self.ready.push_back(match self.decoder.stand_in(au.bytes) {
                Some(picture) => Ok(video_frame(picture, au.pts)),
                None => Err(error),
            }),
        }
        Ok(SubmitStatus::Accepted)
    }

    fn receive(&mut self) -> Result<Receive, DecoderError> {
        match self.ready.pop_front() {
            Some(Ok(frame)) => Ok(Receive::Video(frame)),
            Some(Err(error)) => Err(error),
            None if self.draining => Ok(Receive::Drained),
            None => Ok(Receive::NeedInput),
        }
    }

    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        if !self.draining {
            let held = self.decoder.flush_tagged();
            self.ready.extend(held.into_iter().map(|(picture, pts)| Ok(video_frame(picture, pts))));
        }
        self.draining = true;
        Ok(())
    }

    fn reset(&mut self) -> Result<(), DecoderError> {
        self.ready.clear();
        self.draining = false;
        self.decoder.forget();
        Ok(())
    }
}
