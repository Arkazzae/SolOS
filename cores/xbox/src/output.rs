//! Guest audio and video shared by the console and desktop frontends.

use crate::aci::{PCM_OUT, SPDIF_OUT};
use crate::machine::Machine;

impl Machine {
    /// Drain stereo samples at 48 kHz, keeping the caller's allocation for reuse.
    pub fn drain_audio(&mut self, sound: &mut Vec<i16>) {
        sound.clear();
        if let Some(aci) = self.memory.aci_mut() {
            if let Some(pcm) = aci.played.get_mut(&PCM_OUT) {
                std::mem::swap(pcm, sound);
            }
            if let Some(digital) = aci.played.get_mut(&SPDIF_OUT) {
                digital.clear();
            }
        }
        // The encode DSP supplies the final stereo mix directly on its
        // first FIFO. Use it when active, even after AC'97 DMA has halted.
        if let Some(apu) = self.memory.apu_mut()
            && !apu.ep.io.pcm.is_empty()
        {
            sound.clear();
            std::mem::swap(sound, &mut apu.ep.io.pcm);
        }
    }

    /// Copy the current linear display surface into packed RGB565.
    /// No mode is available until AvSetDisplayMode has run.
    pub fn scanout(&self, picture: &mut Vec<u16>) -> Result<Option<(usize, usize)>, String> {
        let Some(mode) = self.kernel.display else {
            return Ok(None);
        };
        let (width, height) = (mode.width as usize, mode.height as usize);
        picture.resize(width * height, 0);
        if self.kernel.encoder.blank {
            picture.fill(0);
            return Ok(Some((width, height)));
        }
        let memory = &self.memory;
        let start = memory
            .nv2a()
            .map_or(mode.frame_buffer, |gpu| gpu.scanout_start())
            & 0x07ff_ffff;
        // The guest supplies the pitch. Only read visible pixels and keep all
        // arithmetic in range even for a bad mode on a 32-bit host.
        let mut row = vec![0; width * mode.bytes_per_pixel as usize];
        for (y, out) in picture.chunks_exact_mut(width).enumerate() {
            let at = u64::from(start) + y as u64 * u64::from(mode.pitch);
            if at + row.len() as u64 > 64 << 20 {
                return Err(format!("Xbox scanout row {y} outside RAM at {at:#x}"));
            }
            memory
                .read_bytes(0x8000_0000 | at as u32, &mut row)
                .map_err(|e| format!("Xbox scanout row {y}: {e}"))?;
            scanline(&row, mode.format, out);
        }
        Ok(Some((width, height)))
    }
}

/// The kernel has checked the linear scanout format and its minimum pitch.
fn scanline(row: &[u8], format: u32, out: &mut [u16]) {
    if matches!(format, 0x12 | 0x1e) {
        for (dst, src) in out.iter_mut().zip(row.chunks_exact(4)) {
            let [b, g, r] = [src[0] as u16, src[1] as u16, src[2] as u16];
            *dst = (r >> 3) << 11 | (g >> 2) << 5 | (b >> 3);
        }
    } else {
        for (dst, src) in out.iter_mut().zip(row.chunks_exact(2)) {
            let pixel = u16::from_le_bytes([src[0], src[1]]);
            *dst = if format == 0x11 {
                pixel
            } else {
                // A1R5G5B5 or X1R5G5B5. Repeat green's high bit in its new low bit.
                ((pixel & 0x7fe0) << 1) | ((pixel & 0x200) >> 4) | (pixel & 31)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_linear_scanout_formats_retain_rgb_order_and_ignore_alpha() {
        for format in [0x12, 0x1e] {
            let mut out = [0; 3];
            scanline(
                &[0, 0, 255, 0, 0, 255, 0, 127, 255, 0, 0, 255],
                format,
                &mut out,
            );
            assert_eq!(out, [0xf800, 0x07e0, 0x001f]);
        }
        for format in [0x10, 0x1c] {
            let mut out = [0; 3];
            scanline(&[0, 0xfc, 0xe0, 3, 0x1f, 0], format, &mut out);
            assert_eq!(out, [0xf800, 0x07e0, 0x001f]);
        }
        let mut out = [0; 2];
        scanline(&[0x34, 0x12, 0xcd, 0xab], 0x11, &mut out);
        assert_eq!(out, [0x1234, 0xabcd]);
    }
}
