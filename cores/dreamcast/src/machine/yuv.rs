//! PowerVR2 YUV FIFO. One input macroblock supplies 16x16 texels of UYVY.

use super::{Machine, VRAM_SIZE};
use crate::holly::{NRM_YUV, YUV_BASE, YUV_COUNT, YUV_CTRL};
use savestate::{BadState, State, take};

const SEPARATE_TEXTURES: u32 = 1 << 16;
const INPUT_422: u32 = 1 << 24;

fn block_bytes(ctrl: u32) -> usize {
    if ctrl & INPUT_422 == 0 { 384 } else { 512 }
}

fn columns(ctrl: u32) -> u32 {
    (ctrl & 63) + 1
}

fn block_count(ctrl: u32) -> u32 {
    columns(ctrl) * (((ctrl >> 8) & 63) + 1)
}

impl Machine {
    pub(super) fn write_yuv(&mut self, mut bytes: &[u8]) {
        let ctrl = self.holly.reg(YUV_CTRL);
        let len = block_bytes(ctrl);
        while !bytes.is_empty() {
            // The final count remains visible until the next transfer starts.
            if self.yuv.is_empty() && self.holly.reg(YUV_COUNT) >= block_count(ctrl) {
                self.holly.set_reg(YUV_COUNT, 0);
            }
            let n = bytes.len().min(len - self.yuv.len());
            self.yuv.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if self.yuv.len() == len {
                let index = self.holly.reg(YUV_COUNT);
                self.convert_yuv(ctrl, index as usize);
                self.yuv.clear();
                self.holly.set_reg(YUV_COUNT, index + 1);
                if index + 1 == block_count(ctrl) {
                    self.holly.istnrm |= NRM_YUV;
                }
            }
        }
    }

    fn convert_yuv(&mut self, ctrl: u32, index: usize) {
        // Separate textures have the same layout as a grid one block wide.
        let width = if ctrl & SEPARATE_TEXTURES != 0 { 1 } else { columns(ctrl) as usize };
        let stride = width * 32;
        let base = (self.holly.reg(YUV_BASE) & 0x00FF_FFF8) as usize;
        let first = base + (index / width) * 16 * stride + (index % width) * 32;
        let data = &self.yuv;
        for row in 0..16 {
            // 4:2:0 has one pair of U,V tiles followed by four Y tiles.
            // 4:2:2 has two strips, each containing U,V and two Y tiles.
            let (uv, y) = if ctrl & INPUT_422 == 0 {
                (row / 2 * 8, 128 + row / 8 * 128 + row % 8 * 8)
            } else {
                let strip = row / 8 * 256 + row % 8 * 8;
                (strip, strip + 128)
            };
            for pair in 0..8 {
                let c = uv + pair;
                let l = y + pair / 4 * 64 + pair % 4 * 2;
                let word = u32::from_le_bytes([data[c], data[l], data[c + 64], data[l + 1]]);
                let at = (first + row * stride + pair * 4) & (VRAM_SIZE - 1);
                self.vram.write(at, 4, word as u64);
            }
        }
    }

    // Only an unfinished block needs a trailer. Older SOLDC v1 states end at the register map.
    pub(super) fn save_yuv(&self, out: &mut Vec<u8>) {
        if !self.yuv.is_empty() {
            out.extend_from_slice(b"YUV\x01");
            (self.yuv.len() as u16).save(out);
            out.extend_from_slice(&self.yuv);
        }
    }

    pub(super) fn load_yuv(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        self.yuv.clear();
        if input.starts_with(b"YUV\x01") {
            take(input, 4)?;
            let mut len = 0u16;
            len.load(input)?;
            let ctrl = self.holly.reg(YUV_CTRL);
            if len == 0 || len as usize >= block_bytes(ctrl) || self.holly.reg(YUV_COUNT) >= block_count(ctrl) {
                return Err(BadState);
            }
            self.yuv.extend_from_slice(take(input, len as usize)?);
        }
        Ok(())
    }
}
