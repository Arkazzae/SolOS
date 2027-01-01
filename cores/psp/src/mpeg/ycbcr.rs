//! AVC YCbCr Query/Init descriptor, independently derived from execution of
//! the original sceMpeg_library shipped on the user's SW Battlefront II UMD.
//! The private module and raw dumps are not part of distributable tests.
//!
//! Mode 1 owns samples behind a 128-byte descriptor with eight pointers;
//! mode 2 is a descriptor whose eight pointers are the firmware sentinel 2.
//! Init does not produce a picture, write planes, or set decoded dimensions.
//! Intra-bank AVC sample tiling is NOT established by these observations.
//! The explicit functional model below uses raster bytes in striped 16-pixel
//! luma / 8-pixel chroma columns, with luma rows split by parity. The choice
//! reproduces the known hardware constant-bank vectors, but needs an actual
//! gradient dump before claiming native PSP tiling fidelity. All samples live
//! in the guest's eight RAM banks; CSC always rereads them, never an image cache.
//! Progressive mode 1 is implemented. Mode 2 without physical banks, nonzero
//! interlace/layout flags and non-RAM banks remain explicit unsupported cases.
//! CSC uses a functional fixed limited-range BT.601 matrix; raw PSP rounding,
//! VUI/range configuration and field/interlace behavior are not bit exact.

use super::decoder::{ColorMatrix, ColorRange, Crop, VideoFrame};
use super::{INVALID, Mpeg, MpegCall, MpegError, POINTER, pointer, ranges_overlap};
use crate::Memory;

const HEADER: u32 = 128;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Layout {
    size: u32,
    offsets: [u32; 8],
    lengths: [u32; 8],
}

impl Layout {
    fn new(mode: u32, width: u32, height: u32) -> Option<Self> {
        if mode == 2 {
            return Some(Self {
                size: HEADER,
                offsets: [2; 8],
                lengths: [0; 8],
            });
        }
        if mode != 1
            || width == 0
            || height == 0
            || width > 480
            || height > 272
            || (width | height) & 15 != 0
        {
            return None;
        }
        // The two groups have different capacities for an odd number of
        // macroblock columns. Two banks and two half-sized banks
        // form each contiguous group; their pointer order differs from their
        // allocation order. This matches all 120 independent firmware dumps.
        let macroblocks = width / 16;
        let first = macroblocks.div_ceil(2) * 16 * (height / 2);
        let second = (macroblocks / 2) * 16 * (height / 2);
        let group = 3 * first;
        Some(Self {
            size: HEADER + 3 * (first + second),
            offsets: [
                HEADER,
                HEADER + group,
                HEADER + first,
                HEADER + group + second,
                HEADER + 2 * first,
                HEADER + group + 2 * second,
                HEADER + 2 * first + first / 2,
                HEADER + group + 2 * second + second / 2,
            ],
            lengths: [
                first,
                second,
                first,
                second,
                first / 2,
                second / 2,
                first / 2,
                second / 2,
            ],
        })
    }
    fn header(self, mode: u32, address: u32) -> [u8; HEADER as usize] {
        let mut result = [0u8; HEADER as usize];
        for (index, offset) in self.offsets.into_iter().enumerate() {
            let value = if mode == 2 { 2 } else { address + offset };
            result[16 + index * 4..20 + index * 4].copy_from_slice(&value.to_le_bytes());
        }
        result
    }
}

/// Real RAM ranges, not host IDs. The descriptor can be copied or edited by
/// guest code: every conversion revalidates and rereads the actual pointers.
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Banks {
    address: u32,
    width: u32,
    height: u32,
    pointers: [u32; 8],
    lengths: [u32; 8],
}

fn ram(address: u32, len: u32) -> bool {
    let physical = address & 0x3fffffff;
    physical >= crate::memory::RAM_BASE
        && physical
            .checked_add(len)
            .is_some_and(|end| end <= crate::memory::USER_END)
}

impl Banks {
    pub(super) fn validate(
        memory: &Memory,
        address: u32,
        width: u32,
        height: u32,
        protected: &[(u32, u32)],
    ) -> Result<Option<Self>, MpegError> {
        let layout = Layout::new(1, width, height).ok_or(MpegError::Unsupported(
            "functional YCbCr progressive dimensions exceed 480x272 or are not macroblock aligned",
        ))?;
        if !pointer(memory, address, HEADER as usize) {
            return Ok(None);
        }
        if !ram(address, HEADER) {
            return Err(MpegError::Unsupported(
                "functional YCbCr descriptor requires RAM",
            ));
        }
        let bytes = memory.read_copy(address, HEADER as usize).unwrap();
        let word = |at| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        if word(8) != 0 || word(12) != 0 {
            return Err(MpegError::Unsupported("YCbCr interlace/layout flags"));
        }
        let pointers = std::array::from_fn(|i| word(16 + i * 4));
        if pointers == [2; 8] {
            return Err(MpegError::Unsupported(
                "YCbCr mode 2 has no physical guest sample banks",
            ));
        }
        if protected
            .iter()
            .any(|&(other, size)| ranges_overlap(address, HEADER, other, size))
        {
            return Ok(None);
        }
        for (index, (&pointer, &length)) in pointers.iter().zip(&layout.lengths).enumerate() {
            if length == 0 {
                continue;
            }
            if pointer == 0
                || pointer & 3 != 0
                || memory.check_range(pointer, length as usize).is_err()
            {
                return Ok(None);
            }
            if !ram(pointer, length) {
                return Err(MpegError::Unsupported(
                    "functional YCbCr sample banks require RAM",
                ));
            }
            if ranges_overlap(pointer, length, address, HEADER)
                || protected
                    .iter()
                    .any(|&(other, size)| ranges_overlap(pointer, length, other, size))
                || pointers[..index]
                    .iter()
                    .zip(&layout.lengths[..index])
                    .any(|(&other, &size)| {
                        size != 0 && ranges_overlap(pointer, length, other, size)
                    })
            {
                return Ok(None);
            }
        }
        Ok(Some(Self {
            address,
            width,
            height,
            pointers,
            lengths: layout.lengths,
        }))
    }

    pub(super) fn overlaps(&self, address: u32, len: u32) -> bool {
        ranges_overlap(self.address, HEADER, address, len)
            || self
                .pointers
                .iter()
                .zip(&self.lengths)
                .any(|(&pointer, &size)| size != 0 && ranges_overlap(pointer, size, address, len))
    }

    fn y_index(&self, x: u32, y: u32) -> (usize, usize) {
        let column_bank = (x / 16) & 1;
        let stride = if column_bank == 0 {
            (self.width / 16).div_ceil(2) * 16
        } else {
            (self.width / 32) * 16
        };
        let bank = column_bank + 2 * (y & 1);
        let offset = (y / 2) * stride + (x / 32) * 16 + x % 16;
        (bank as usize, offset as usize)
    }

    fn chroma_index(&self, x: u32, y: u32) -> (usize, usize) {
        let bank = (x / 8) & 1;
        let stride = if bank == 0 {
            (self.width / 16).div_ceil(2) * 8
        } else {
            (self.width / 32) * 8
        };
        (bank as usize, (y * stride + (x / 16) * 8 + x % 8) as usize)
    }

    pub(super) fn write(&self, memory: &mut Memory, frame: &VideoFrame) -> Result<(), MpegError> {
        if (frame.width, frame.height) != (self.width, self.height) {
            return Err(MpegError::Unsupported(
                "YCbCr frame geometry changed after validation",
            ));
        }
        let mut samples: [Vec<u8>; 8] = std::array::from_fn(|i| vec![0; self.lengths[i] as usize]);
        // Every active byte is filled from a genuine decoded plane sample.
        for y in 0..self.height {
            for x in 0..self.width {
                let (bank, offset) = self.y_index(x, y);
                samples[bank][offset] = frame.planes[0][y as usize * frame.strides[0] + x as usize];
            }
        }
        for y in 0..self.height / 2 {
            for x in 0..self.width / 2 {
                let (bank, offset) = self.chroma_index(x, y);
                samples[4 + bank][offset] =
                    frame.planes[1][y as usize * frame.strides[1] + x as usize];
                samples[6 + bank][offset] =
                    frame.planes[2][y as usize * frame.strides[2] + x as usize];
            }
        }
        for (i, bytes) in samples.iter().enumerate() {
            if !bytes.is_empty() {
                memory.load(self.pointers[i], bytes).unwrap();
            }
        }
        // These first four words are the native CSC descriptor's proven MB
        // geometry/settings. Leave all other reserved header bytes untouched.
        memory.write_u32(self.address, self.height / 16).unwrap();
        memory.write_u32(self.address + 4, self.width / 16).unwrap();
        Ok(())
    }

    fn read(&self, memory: &Memory) -> VideoFrame {
        let samples: [Vec<u8>; 8] = std::array::from_fn(|i| {
            if self.lengths[i] == 0 {
                Vec::new()
            } else {
                memory
                    .read_copy(self.pointers[i], self.lengths[i] as usize)
                    .unwrap()
            }
        });
        let mut y_plane = vec![0; (self.width * self.height) as usize];
        let mut cb = vec![0; (self.width * self.height / 4) as usize];
        let mut cr = cb.clone();
        for y in 0..self.height {
            for x in 0..self.width {
                let (bank, offset) = self.y_index(x, y);
                y_plane[(y * self.width + x) as usize] = samples[bank][offset];
            }
        }
        for y in 0..self.height / 2 {
            for x in 0..self.width / 2 {
                let (bank, offset) = self.chroma_index(x, y);
                cb[(y * (self.width / 2) + x) as usize] = samples[4 + bank][offset];
                cr[(y * (self.width / 2) + x) as usize] = samples[6 + bank][offset];
            }
        }
        VideoFrame {
            width: self.width,
            height: self.height,
            planes: [y_plane, cb, cr],
            strides: [
                self.width as usize,
                (self.width / 2) as usize,
                (self.width / 2) as usize,
            ],
            crop: Crop::default(),
            matrix: ColorMatrix::Bt601,
            range: ColorRange::Limited,
            pts: None,
        }
    }
}

impl Mpeg {
    pub(super) fn ycbcr_copy(
        &mut self,
        args: [u32; 8],
        memory: &mut Memory,
    ) -> Result<MpegCall, MpegError> {
        let context = match self.state.context_address(args[0], memory) {
            Ok(context) => context,
            Err(error) => return Ok(MpegCall::value(error)),
        };
        let [handle, destination, source, ..] = args;
        if !pointer(memory, source, HEADER as usize) {
            return Ok(MpegCall::value(POINTER));
        }
        let Some(height) = memory.read_u32(source).unwrap().checked_mul(16) else {
            return Ok(MpegCall::value(INVALID));
        };
        let Some(width) = memory.read_u32(source + 4).unwrap().checked_mul(16) else {
            return Ok(MpegCall::value(INVALID));
        };
        if width == 0 || height == 0 {
            return Ok(MpegCall::value(INVALID));
        }
        let protected = [(handle, 4), (context, self.state.context_size(context))];
        let Some(src) = Banks::validate(memory, source, width, height, &protected)? else {
            return Ok(MpegCall::value(POINTER));
        };
        if source & 0x3fff_ffff == destination & 0x3fff_ffff {
            return Ok(MpegCall::value(0));
        }
        let mut protected = protected.to_vec();
        protected.push((source, HEADER));
        protected.extend(
            src.pointers
                .iter()
                .copied()
                .zip(src.lengths)
                .filter(|&(_, size)| size != 0),
        );
        let Some(dst) = Banks::validate(memory, destination, width, height, &protected)? else {
            return Ok(MpegCall::value(POINTER));
        };
        if src.overlaps(destination, HEADER) {
            return Ok(MpegCall::value(POINTER));
        }
        // The original wrapper passes destination, source and MB geometry to
        // sceMpegBaseYCrCbCopy. Within the declared functional bank layout this
        // copies genuine physical bytes; no host picture cache participates.
        // Read every bank before writing anything. Hazardous partial aliases
        // are rejected above rather than inventing hardware DMA overlap rules.
        let bytes: [Vec<u8>; 8] = std::array::from_fn(|i| {
            if src.lengths[i] == 0 {
                Vec::new()
            } else {
                memory
                    .read_copy(src.pointers[i], src.lengths[i] as usize)
                    .unwrap()
            }
        });
        for (pointer, bytes) in dst.pointers.into_iter().zip(&bytes) {
            if !bytes.is_empty() {
                memory.load(pointer, bytes).unwrap();
            }
        }
        memory.write_u32(destination, height / 16).unwrap();
        memory.write_u32(destination + 4, width / 16).unwrap();
        memory.write_u32(destination + 8, 0).unwrap();
        memory.write_u32(destination + 12, 0).unwrap();
        Ok(MpegCall::value(0))
    }

    pub(super) fn ycbcr_csc(
        &mut self,
        args: [u32; 8],
        memory: &mut Memory,
    ) -> Result<MpegCall, MpegError> {
        let context = match self.state.context_address(args[0], memory) {
            Ok(c) => c,
            Err(e) => return Ok(MpegCall::value(e)),
        };
        let [handle, source, range, requested_stride, destination, ..] = args;
        if !pointer(memory, source, HEADER as usize) || !pointer(memory, range, 16) {
            return Ok(MpegCall::value(POINTER));
        }
        let height = match memory.read_u32(source).unwrap().checked_mul(16) {
            Some(h) => h,
            None => return Ok(MpegCall::value(INVALID)),
        };
        let width = match memory.read_u32(source + 4).unwrap().checked_mul(16) {
            Some(w) => w,
            None => return Ok(MpegCall::value(INVALID)),
        };
        if width == 0 || height == 0 {
            return Ok(MpegCall::value(INVALID));
        }
        let Some(banks) = Banks::validate(
            memory,
            source,
            width,
            height,
            &[(handle, 4), (context, self.state.context_size(context)), (range, 16)],
        )?
        else {
            return Ok(MpegCall::value(POINTER));
        };
        let rectangle: [u32; 4] =
            std::array::from_fn(|i| memory.read_u32(range + i as u32 * 4).unwrap());
        let [x, y, w, h] = rectangle;
        if rectangle
            .iter()
            .any(|&v| v & 15 != 0 || v & 0x80000000 != 0)
            || w == 0
            || h == 0
            || x.checked_add(w).is_none_or(|end| end > width)
            || y.checked_add(h).is_none_or(|end| end > height)
        {
            return Ok(MpegCall::value(INVALID));
        }
        let stride = if requested_stride == 0 {
            self.state.contexts[&context].frame_width
        } else {
            requested_stride
        };
        let mode = self.state.contexts[&context].pixel_format;
        let bpp = if mode == 3 { 4 } else { 2 };
        if stride < w || stride > 2048 {
            return Ok(MpegCall::value(INVALID));
        }
        let Some(extent) = (h - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(w))
            .and_then(|n| n.checked_mul(bpp))
        else {
            return Ok(MpegCall::value(POINTER));
        };
        if destination == 0
            || memory.check_range(destination, extent as usize).is_err()
            || banks.overlaps(destination, extent)
            || [(handle, 4), (context, self.state.context_size(context)), (range, 16)]
                .iter()
                .any(|&(other, size)| ranges_overlap(destination, extent, other, size))
        {
            return Ok(MpegCall::value(POINTER));
        }
        let frame = banks.read(memory);
        let rgb = super::csc::rgb(&frame, mode)?;
        for row in 0..h {
            let start = (((y + row) * width + x) * bpp) as usize;
            memory
                .load(
                    destination + row * stride * bpp,
                    &rgb[start..start + (w * bpp) as usize],
                )
                .unwrap();
        }
        self.state.csc_calls = self.state.csc_calls.wrapping_add(1);
        Ok(MpegCall::value(0))
    }

    pub(super) fn ycbcr_descriptor_call(
        &mut self,
        nid: u32,
        args: [u32; 8],
        memory: &mut Memory,
    ) -> Result<MpegCall, MpegError> {
        let context = match self.state.context_address(args[0], memory) {
            Ok(context) => context,
            Err(error) => return Ok(MpegCall::value(error)),
        };
        let [handle, mode, width, height, output, ..] = args;
        let layout = Layout::new(mode, width, height);
        let query = nid == 0x211a057c;
        let footprint = if query {
            4
        } else {
            layout.map_or(HEADER, |layout| layout.size)
        };
        // Safe bounds/alias checks precede writes. Firmware itself can fault
        // or clobber its handle for hazardous pointers; that is not reproduced.
        if !pointer(memory, output, footprint as usize)
            || ranges_overlap(output, footprint, handle, 4)
            || ranges_overlap(output, footprint, context, self.state.context_size(context))
        {
            return Ok(MpegCall::value(POINTER));
        }
        if query {
            // The original Query first clears its valid u32 output, including
            // on invalid geometry/mode, then writes the size on success.
            memory
                .write_u32(output, layout.map_or(0, |layout| layout.size))
                .unwrap();
        } else {
            // The original Init clears exactly 128 bytes even for a bad mode
            // or geometry; it never fills the as-yet undecoded sample payload.
            let bytes = layout.map_or([0; HEADER as usize], |layout| layout.header(mode, output));
            memory.load(output, &bytes).unwrap();
        }
        Ok(MpegCall::value(if layout.is_some() { 0 } else { INVALID }))
    }
}
