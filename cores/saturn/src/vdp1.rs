//! VDP1, the sprite and polygon processor. A program fills VRAM with a list of commands (draw a sprite, fill a
//! quadrilateral, set the clipping window...) and starts the processor, which draws them into one of two frame
//! buffers while VDP2 shows the other. The buffers swap at the frame boundary as the frame change mode says.
//!
//! This file is the processor's state and registers and the frame logic; the drawing itself is in [`crate::vdp1_draw`].
//!
//! Registers are 16-bit at `0x05D00000`: TVMR (0), FBCR (2), PTMR (4), EWDR (6), EWLR (8), EWRR (0xA), ENDR (0xC),
//! EDSR (0x10), LOPR (0x12), COPR (0x14), MODR (0x16).
use savestate::state;

pub const VRAM_SIZE: usize = 0x8_0000;
pub const FB_SIZE: usize = 0x4_0000;

#[derive(Clone)]
pub struct Vdp1 {
    pub vram: Box<[u8; VRAM_SIZE]>,
    pub fb: [Box<[u8; FB_SIZE]>; 2],
    /// The buffer being drawn into (and that the CPU sees); the other is shown.
    pub draw_fb: usize,
    pub tvmr: u16,
    pub fbcr: u16,
    pub ptmr: u16,
    pub ewdr: u16,
    pub ewlr: u16,
    pub ewrr: u16,
    /// Bit 1 (CEF): the last drawing has ended. Bit 0 (BEF): the one before it had. A drawing's start moves CEF to
    /// BEF and clears it, so CEF stays set between drawings (a program that polls for it later still finds it).
    pub edsr: u16,
    pub lopr: u16,
    pub copr: u16,
    /// The clipping windows and the local origin the commands left: they stay until a command changes them, across
    /// frames.
    pub sys_clip: [i32; 2],
    pub user_clip: [i32; 4],
    pub origin: [i32; 2],
    /// CPU cycles until the drawing in progress ends, if there is one.
    pub busy: Option<u32>,
    /// The draw-end interrupt is due.
    pub end_irq: bool,
}

state!(Vdp1 {
    vram, fb, draw_fb, tvmr, fbcr, ptmr, ewdr, ewlr, ewrr, edsr, lopr, copr, sys_clip, user_clip, origin, busy, end_irq
});

impl Default for Vdp1 {
    fn default() -> Self {
        Self::new()
    }
}

fn ram<const N: usize>() -> Box<[u8; N]> {
    vec![0u8; N].into_boxed_slice().try_into().unwrap()
}

impl Vdp1 {
    pub fn new() -> Self {
        Self {
            vram: ram(),
            fb: [ram(), ram()],
            draw_fb: 0,
            tvmr: 0,
            fbcr: 0,
            ptmr: 0,
            ewdr: 0,
            ewlr: 0,
            ewrr: 0,
            edsr: 0,
            lopr: 0,
            copr: 0,
            sys_clip: [511, 255],
            user_clip: [0, 0, 511, 255],
            origin: [0, 0],
            busy: None,
            end_irq: false,
        }
    }

    /// The frame buffer VDP2 shows.
    pub fn front(&self) -> &[u8; FB_SIZE] {
        &self.fb[1 - self.draw_fb]
    }

    /// Whether the buffers hold 8-bit pixels (the 16-bit ones are the usual).
    pub fn pixels_8bit(&self) -> bool {
        self.tvmr & 1 != 0
    }

    pub fn read_reg(&self, off: u32) -> u16 {
        match off & 0x1e {
            0x10 => self.edsr,
            0x12 => self.lopr,
            0x14 => self.copr,
            0x16 => 0x1000 | (self.ptmr & 3) << 8 | (self.fbcr & 0x1e),
            _ => 0,
        }
    }

    /// A register write; returns whether drawing is to start now.
    pub fn write_reg(&mut self, off: u32, v: u16) -> bool {
        match off & 0x1e {
            0x00 => self.tvmr = v & 0xf,
            0x02 => self.fbcr = v & 0x1f,
            0x04 => {
                self.ptmr = v & 3;
                return v & 3 == 1;
            }
            0x06 => self.ewdr = v,
            0x08 => self.ewlr = v,
            0x0a => self.ewrr = v,
            0x0c => {
                // ENDR: stop drawing
                self.busy = None;
                self.edsr |= 2;
            }
            _ => {}
        }
        false
    }

    /// The frame boundary: the buffers swap and the new drawing buffer is erased as FBCR says. Returns whether the
    /// drawing of the new frame should start (PTMR = 2).
    pub fn frame_change(&mut self) -> bool {
        let manual = self.fbcr & 2 != 0;
        let change = self.fbcr & 1 != 0;
        // TVMR bit 3, VBE: erase during the vertical blank (what a program in manual mode asks for when it has changed
        // the buffers and wants the new drawing buffer clean)
        let vbe = self.tvmr & 8 != 0;
        let swap = !manual || change;
        let erase = !manual || vbe;
        if swap {
            self.draw_fb ^= 1;
            if manual {
                self.fbcr &= !1;
            }
        }
        if erase {
            self.erase();
        }
        self.ptmr == 2
    }

    /// Fills the erase window of the drawing buffer with EWDR. The window's X is in units of 8 pixels, its Y in lines.
    pub fn erase(&mut self) {
        let (x1, y1) = (usize::from(self.ewlr >> 9) & 0x3f, usize::from(self.ewlr) & 0x1ff);
        let (x3, y3) = (usize::from(self.ewrr >> 9) & 0x7f, usize::from(self.ewrr) & 0x1ff);
        let eight = self.pixels_8bit();
        let width = if eight { 1024 } else { 512 };
        let fb = &mut self.fb[self.draw_fb];
        let (xa, xb) = (x1 * 8, (x3 * 8).min(width));
        for y in y1..=y3.min(255) {
            for x in xa..xb {
                if eight {
                    fb[y * 1024 + x] = if x & 1 == 0 { (self.ewdr >> 8) as u8 } else { self.ewdr as u8 };
                } else {
                    let at = (y * 512 + x) * 2;
                    fb[at..at + 2].copy_from_slice(&self.ewdr.to_be_bytes());
                }
            }
        }
    }

    /// Time passes: a drawing in progress ends when its cycles are used.
    pub fn tick(&mut self, cycles: u32) {
        if let Some(left) = self.busy {
            if left > cycles {
                self.busy = Some(left - cycles);
            } else {
                self.busy = None;
                self.edsr |= 2;
                self.end_irq = true;
            }
        }
    }

    pub fn fb_read(&self, off: usize, size: u32) -> u32 {
        crate::machine::load(&self.fb[self.draw_fb][..], off & (FB_SIZE - 1), size)
    }

    pub fn fb_write(&mut self, off: usize, size: u32, v: u32) {
        crate::machine::store(&mut self.fb[self.draw_fb][..], off & (FB_SIZE - 1), size, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_mode_swaps_and_erases_every_frame() {
        let mut v = Vdp1::new();
        v.ewdr = 0x1234;
        v.ewlr = 0;
        v.ewrr = 1 << 9 | 1; // 8 pixels wide, 2 lines
        v.fb[0][0] = 0xff;
        let start = v.frame_change();
        assert!(!start);
        assert_eq!(v.draw_fb, 1);
        assert_eq!(v.fb[1][0..2], [0x12, 0x34]);
        assert_eq!(v.fb[1][512 * 2..512 * 2 + 2], [0x12, 0x34], "second line");
        assert_eq!(v.fb[1][2 * 8..2 * 8 + 2], [0, 0], "outside the window");
        assert_eq!(v.front()[0], 0xff, "the old drawing buffer is shown now");
    }

    #[test]
    fn manual_mode_changes_only_on_fct_and_clears_it() {
        let mut v = Vdp1::new();
        v.fbcr = 2; // FCM = 1, FCT = 0: no change
        v.frame_change();
        assert_eq!(v.draw_fb, 0);
        v.fbcr = 3; // FCT = 1: change
        v.frame_change();
        assert_eq!(v.draw_fb, 1);
        assert_eq!(v.fbcr & 1, 0);
    }

    #[test]
    fn manual_mode_erases_only_when_vblank_erase_is_on() {
        let mut v = Vdp1::new();
        v.ewdr = 0x1234;
        v.ewrr = 1 << 9 | 1;
        v.fbcr = 3; // manual, change
        v.frame_change();
        assert_eq!(v.fb[1][0..2], [0, 0], "no VBE: the new drawing buffer keeps what it had");
        v.fbcr = 3;
        v.tvmr = 8; // VBE
        v.frame_change();
        assert_eq!(v.draw_fb, 0);
        assert_eq!(v.fb[0][0..2], [0x12, 0x34], "VBE: it is erased after the change");
        v.fb[0][0] = 0x77;
        v.fbcr = 2; // manual, no change, no VBE: the drawing is left alone
        v.tvmr = 0;
        v.frame_change();
        assert_eq!(v.fb[0][0], 0x77);
    }

    #[test]
    fn ptmr_1_starts_drawing_and_2_waits_for_the_frame() {
        let mut v = Vdp1::new();
        assert!(v.write_reg(4, 1));
        assert!(!v.write_reg(4, 2));
        assert!(v.frame_change(), "PTMR = 2 draws at the frame change");
    }

    #[test]
    fn the_end_of_drawing_sets_the_flag_and_asks_for_the_interrupt() {
        let mut v = Vdp1::new();
        v.busy = Some(100);
        v.tick(60);
        assert_eq!(v.edsr & 2, 0);
        v.tick(60);
        assert_eq!(v.edsr & 2, 2);
        assert!(v.end_irq);
    }
}
