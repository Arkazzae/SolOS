//! Some games clear the screen with a strip of small, adjacent rectangles.
//! Recognize an exact fill before staging the whole strip on worker threads.
use super::{GeError, Memory, Pipeline, Vertex};
use crate::memory::VRAM_SIZE;

impl Pipeline<'_> {
    /// Each consecutive pair is a vertical edge shared by two rectangles.
    /// Fall back before writing anything unless every pixel is covered once
    /// and all interpolated values agree with the ordinary triangle path.
    pub(super) fn clear_strip(&self, memory: &mut Memory, vertices: &[Vertex]) -> Result<Option<u64>, GeError> {
        if !self.through || self.format != 3 || self.clear & 0x100 == 0
            || vertices.len() < 4 || vertices.len() % 2 != 0
        {
            return Ok(None);
        }
        let first = vertices[0];
        let z = first.position[2];
        let integer = |v: f32, max: u16| v == f32::from(v as u16) && v <= f32::from(max);
        if !integer(z, u16::MAX) || !first.color.iter().all(|&v| integer(v, 255)) {
            return Ok(None);
        }
        let top = first.position[1];
        let bottom = vertices[1].position[1];
        let left = first.position[0];
        // At pixel centres a right triangle with power-of-two sides <= 128
        // has weights in multiples of 1/256. Even 65535 * 256 fits in the
        // 24 significant bits of f32, so products and partial sums are exact.
        let side = |s: f32| integer(s, 128) && (s as u16).is_power_of_two();
        if !integer(top, 1024) || !integer(bottom, 1024) || !side(bottom - top) {
            return Ok(None);
        }
        let mut right = left;
        for (i, pair) in vertices.chunks_exact(2).enumerate() {
            let x = pair[0].position[0];
            if !integer(x, 1024) || (i != 0 && !side(x - right))
                || pair[0].position != [x, top, z, 1.0]
                || pair[1].position != [x, bottom, z, 1.0]
                || pair[0].color != first.color || pair[1].color != first.color
            {
                return Ok(None);
            }
            right = x;
        }
        let left = (left as i32).max(self.bounds.left) as usize;
        let right = (right as i32).min(self.bounds.right) as usize;
        let top = (top as i32).max(self.bounds.top) as usize;
        let bottom = (bottom as i32).min(self.bounds.bottom) as usize;
        if left >= right || top >= bottom {
            return Ok(Some(0));
        }
        let width = right - left;
        let frame = self.frame as usize & (VRAM_SIZE - 1);
        let frame_end = frame + ((bottom - 1) * self.stride + right) * 4;
        if self.stride < width || frame_end > VRAM_SIZE {
            return Ok(None);
        }
        let depth = self.clear & 0x400 != 0;
        if depth {
            // The translated depth view permutes bytes within 64 KiB blocks.
            // If a block may alias colour, keep the original write order.
            let base = self.depth as usize & (VRAM_SIZE - 1);
            let start = base + (top * self.depth_stride + left) * 2;
            let end = base + ((bottom - 1) * self.depth_stride + right) * 2;
            if self.depth_stride < width || end > VRAM_SIZE
                || (frame < end.next_multiple_of(65536) && (start & !65535) < frame_end)
            {
                return Ok(None);
            }
        }
        let color = first.color.map(|v| v as u8);
        let mut depths = [0u8; 2048];
        if depth {
            for pair in depths[..width * 2].chunks_exact_mut(2) {
                pair.copy_from_slice(&(z as u16).to_le_bytes());
            }
        }
        for y in top..bottom {
            if depth {
                memory.load(self.depth + ((y * self.depth_stride + left) * 2) as u32, &depths[..width * 2])?;
            }
            let addr = self.frame + ((y * self.stride + left) * 4) as u32;
            let row = memory.plain_row(addr, width * 4).expect("checked linear VRAM");
            if self.clear & 0x200 != 0 {
                for pixel in row.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&color);
                }
            } else {
                for pixel in row.chunks_exact_mut(4) {
                    pixel[..3].copy_from_slice(&color[..3]);
                }
            }
        }
        Ok(Some((width * (bottom - top)) as u64))
    }
}
