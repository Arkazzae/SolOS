//! VDP2, the Saturn's background and display processor: its 512 KB of VRAM, 4 KB of colour RAM, the registers that set
//! up the scroll planes and the colour and window machinery, and the raster timing the whole machine runs on (lines,
//! HBlank, VBlank and the field).
//!
//! Registers are 16-bit words at `0x05F80000`. The picture is made a line at a time by [`crate::vdp2_render`] from this
//! state, as the beam would, so a program that changes a register between lines (a raster effect) gets it.
use savestate::state;

pub const VRAM_SIZE: usize = 0x8_0000;
pub const CRAM_SIZE: usize = 0x1000;
pub const REG_WORDS: usize = 0x90;

// Registers, as word indexes.
pub const TVMD: usize = 0;
pub const EXTEN: usize = 1;
pub const TVSTAT: usize = 2;
pub const VRSIZE: usize = 3;
pub const HCNT: usize = 4;
pub const VCNT: usize = 5;
pub const RAMCTL: usize = 7;

/// Events the raster timing produces as time passes.
pub const EV_HBLANK_IN: u32 = 1;
pub const EV_VBLANK_IN: u32 = 2;
pub const EV_VBLANK_OUT: u32 = 4;
/// A line's visible part begins: time to draw it.
pub const EV_LINE: u32 = 8;

#[derive(Clone)]
pub struct Vdp2 {
    pub vram: Box<[u8; VRAM_SIZE]>,
    pub cram: Box<[u8; CRAM_SIZE]>,
    pub regs: [u16; REG_WORDS],
    /// The raster position: the line, and the CPU cycles into it.
    pub line: u32,
    pub line_cycle: u32,
    /// The second field of an interlaced frame (or the odd one in progress).
    pub odd: bool,
    pub frames: u64,
    pub pal: bool,
    hblank: bool,
    vblank: bool,
    /// The visible line has been announced.
    line_started: bool,
    /// Events [`Vdp2::advance`] produced and the line each happened on, for the machine to take.
    pub events: Vec<(u32, u32)>,
    /// The picture so far: `frame_size` pixels of 0x00RRGGBB, line after line.
    pub frame: Vec<u32>,
    pub frame_size: (u32, u32),
    /// Every register write (byte offset, value), when the host wants them.
    pub write_log: Option<Vec<(u32, u16)>>,
}

state!(Vdp2 { vram, cram, regs, line, line_cycle, odd, frames, pal, hblank, vblank, line_started });

impl Default for Vdp2 {
    fn default() -> Self {
        Self::new()
    }
}

fn ram<const N: usize>() -> Box<[u8; N]> {
    vec![0u8; N].into_boxed_slice().try_into().unwrap()
}

impl Vdp2 {
    pub fn new() -> Self {
        Self {
            vram: ram(),
            cram: ram(),
            regs: [0; REG_WORDS],
            line: 0,
            line_cycle: 0,
            odd: false,
            frames: 0,
            pal: false,
            hblank: false,
            vblank: false,
            line_started: false,
            events: Vec::new(),
            frame: Vec::new(),
            frame_size: (0, 0),
            write_log: None,
        }
    }

    // ---- the mode ---------------------------------------------------------------------------------------------

    /// Horizontal resolution in pixels from TVMD (the 31 kHz modes are not drawn).
    pub fn width(&self) -> u32 {
        [320, 352, 640, 704][(self.regs[TVMD] & 3) as usize]
    }

    /// Visible lines per field.
    pub fn visible_lines(&self) -> u32 {
        match (self.regs[TVMD] >> 4) & 3 {
            0 => 224,
            1 => 240,
            _ => 256,
        }
        .min(if self.pal { 256 } else { 240 })
    }

    pub fn display_on(&self) -> bool {
        self.regs[TVMD] & 0x8000 != 0
    }

    /// Whether the picture is double density (interlaced into 448/480 lines).
    pub fn double_density(&self) -> bool {
        (self.regs[TVMD] >> 6) & 3 == 3
    }

    pub fn total_lines(&self) -> u32 {
        if self.pal { 313 } else { 263 }
    }

    /// CPU cycles in a line: 63.56 microseconds at the clock the dot clock sets (26.8 MHz for 320 and 640, 28.6 for 352
    /// and 704 pixels).
    pub fn line_cycles(&self) -> u32 {
        if self.regs[TVMD] & 1 == 0 { 1706 } else { 1820 }
    }

    fn hblank_start(&self) -> u32 {
        let (visible, total) = if self.regs[TVMD] & 1 == 0 { (320, 427) } else { (352, 455) };
        self.line_cycles() * visible / total
    }

    /// The register block restarts when the dot clock changes.
    pub fn clock_changed(&mut self, dot352: bool) {
        self.regs[TVMD] = (self.regs[TVMD] & !1) | u16::from(dot352);
        self.line_cycle = 0;
    }

    // ---- time -------------------------------------------------------------------------------------------------

    /// Time passes; the raster events that happened are left in [`Vdp2::events`] as (`EV_` bit, line).
    pub fn advance(&mut self, cycles: u32) {
        let mut left = cycles;
        while left > 0 {
            let lc = self.line_cycles();
            let hb = self.hblank_start();
            // The next boundary: the end of the visible part, then the end of the line.
            let target = if self.line_cycle < hb { hb } else { lc };
            let step = (target - self.line_cycle).min(left);
            if !self.line_started && self.line < self.visible_lines() {
                self.line_started = true;
                self.events.push((EV_LINE, self.line));
            }
            self.line_cycle += step;
            left -= step;
            if self.line_cycle == hb && !self.hblank {
                self.hblank = true;
                self.set_status();
                if self.line < self.visible_lines() {
                    self.events.push((EV_HBLANK_IN, self.line));
                }
            }
            if self.line_cycle >= lc {
                self.line_cycle = 0;
                self.hblank = false;
                self.line_started = false;
                self.line += 1;
                if self.line == self.visible_lines() {
                    self.vblank = true;
                    self.set_status();
                    self.events.push((EV_VBLANK_IN, self.line));
                }
                if self.line >= self.total_lines() {
                    self.line = 0;
                    self.frames += 1;
                    if self.regs[TVMD] >> 6 & 3 != 0 {
                        self.odd = !self.odd;
                    }
                    self.vblank = false;
                    self.set_status();
                    self.events.push((EV_VBLANK_OUT, self.line));
                }
                self.set_status();
            }
        }
    }

    fn set_status(&mut self) {
        let mut v = self.regs[TVSTAT] & !0x000f;
        v |= u16::from(self.pal);
        // Without interlace the field is always the odd one; programs wait for the bit.
        let interlaced = self.regs[TVMD] >> 6 & 3 != 0;
        v |= u16::from(self.odd || !interlaced) << 1;
        v |= u16::from(self.hblank) << 2;
        v |= u16::from(self.vblank) << 3;
        self.regs[TVSTAT] = v;
    }

    // ---- the bus ---------------------------------------------------------------------------------------------

    pub fn read_reg(&self, off: u32) -> u16 {
        let i = (off as usize & 0x1fe) / 2;
        if i >= REG_WORDS {
            return 0;
        }
        match i {
            HCNT => ((self.line_cycle * if self.regs[TVMD] & 1 == 0 { 427 } else { 455 } / self.line_cycles()) >> 1) as u16,
            VCNT => self.line as u16,
            VRSIZE => 0x0000,
            _ => self.regs[i],
        }
    }

    pub fn write_reg(&mut self, off: u32, v: u16) {
        let i = (off as usize & 0x1fe) / 2;
        if let Some(log) = self.write_log.as_mut() {
            log.push((off & 0x1fe, v));
        }
        if i >= REG_WORDS || matches!(i, TVSTAT | HCNT | VCNT) {
            return;
        }
        self.regs[i] = v;
    }

    /// The word of colour RAM at a byte offset (mirrored through its 4 KB).
    pub fn cram_word(&self, off: usize) -> u16 {
        let o = off & (CRAM_SIZE - 2);
        u16::from_be_bytes([self.cram[o], self.cram[o + 1]])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(v: &mut Vdp2, cycles: u32) -> Vec<(u32, u32)> {
        v.advance(cycles);
        std::mem::take(&mut v.events)
    }

    #[test]
    fn a_frame_has_224_visible_lines_vblank_in_and_out_and_60_a_second() {
        let mut v = Vdp2::new();
        v.regs[TVMD] = 0x8000; // 320 x 224
        let frame = v.line_cycles() * v.total_lines();
        let ev = events(&mut v, frame);
        let count = |e: u32| ev.iter().filter(|(x, _)| *x == e).count();
        assert_eq!(count(EV_HBLANK_IN), 224);
        assert_eq!(count(EV_LINE), 224);
        assert_eq!(count(EV_VBLANK_IN), 1);
        assert_eq!(count(EV_VBLANK_OUT), 1);
        assert!(ev.contains(&(EV_VBLANK_IN, 224)));
        assert_eq!(v.frames, 1);
        // 26.85 MHz / (1706 * 263) = 59.8 Hz
        let hz = 26_846_600.0 / f64::from(frame);
        assert!((hz - 59.83).abs() < 0.1);
    }

    #[test]
    fn tvstat_shows_vblank_and_hblank() {
        let mut v = Vdp2::new();
        v.regs[TVMD] = 0x8000;
        let n = v.line_cycles() * 100 + v.hblank_start() + 1;
        events(&mut v, n);
        assert_eq!(v.read_reg(4) & 0xc, 0x4, "HBlank in a visible line");
        let n = v.line_cycles() * 130;
        events(&mut v, n);
        assert_eq!(v.line, 230);
        assert_eq!(v.read_reg(4) & 0x8, 0x8, "VBlank");
        let n = v.line_cycles() * 40;
        events(&mut v, n);
        assert_eq!(v.read_reg(4) & 0x8, 0, "VBlank is over in the next frame");
    }

    #[test]
    fn the_resolution_comes_from_tvmd() {
        let mut v = Vdp2::new();
        v.regs[TVMD] = 0x8000 | 1 | 1 << 4;
        assert_eq!((v.width(), v.visible_lines(), v.line_cycles()), (352, 240, 1820));
        v.regs[TVMD] = 0x8000 | 2;
        assert_eq!((v.width(), v.line_cycles()), (640, 1706));
    }

    #[test]
    fn counters_and_read_only_registers() {
        let mut v = Vdp2::new();
        v.regs[TVMD] = 0x8000;
        let n = v.line_cycles() * 7 + 100;
        events(&mut v, n);
        assert_eq!(v.read_reg(0x0a), 7);
        v.write_reg(0x0a, 99);
        v.write_reg(4, 0xffff);
        assert_eq!(v.read_reg(0x0a), 7);
        assert_eq!(v.read_reg(4) & 0x3, 2, "the odd field, as there is no interlace");
        v.write_reg(0x20, 0x1234);
        assert_eq!(v.read_reg(0x20), 0x1234);
    }
}
