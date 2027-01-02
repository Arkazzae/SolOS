//! Holly, the system ASIC: its interrupt controller (SB_IST*, SB_IML*), the raster timing of the PowerVR2's
//! sync pulse generator (the lines, VBlank, HBlank), and the registers of the system bus, the G1/G2 buses
//! and the PowerVR2 that programs write and read back.

use crate::onchip::{CPU_HZ, extract, merge};
use std::collections::HashMap;

/// ISTNRM bits.
pub const NRM_VBLANK_IN: u32 = 1 << 3;
pub const NRM_VBLANK_OUT: u32 = 1 << 4;
pub const NRM_HBLANK: u32 = 1 << 5;
pub const NRM_YUV: u32 = 1 << 6;

const ISTNRM: u32 = 0x005F_6900;
const ISTEXT: u32 = 0x005F_6904;
const ISTERR: u32 = 0x005F_6908;
const SPG_HBLANK_INT: u32 = 0x005F_80C8;
const SPG_VBLANK_INT: u32 = 0x005F_80CC;
const SPG_LOAD: u32 = 0x005F_80D8;
const SPG_STATUS: u32 = 0x005F_810C;
const PVR_ID: u32 = 0x005F_8000;
const PVR_REVISION: u32 = 0x005F_8004;
pub(crate) const YUV_BASE: u32 = 0x005F_8148;
pub(crate) const YUV_CTRL: u32 = 0x005F_814C;
pub(crate) const YUV_COUNT: u32 = 0x005F_8150;
const SB_SBREV: u32 = 0x005F_689C;

#[derive(Clone, Debug)]
pub struct Holly {
    pub istnrm: u32,
    pub istext: u32,
    pub isterr: u32,
    /// SB_IML2/4/6 NRM, EXT and ERR: the masks that route a status bit to an interrupt level.
    iml: [[u32; 3]; 3],
    regs: HashMap<u32, u32>,
    /// The raster: the line being scanned, which field, and when the next line starts (in 1/65536 of a CPU cycle).
    pub line: u32,
    pub field: bool,
    pub frames: u64,
    /// How many VBlanks have begun, for the things that wait for one.
    pub vblank_ins: u64,
    next_line: u64,
    line_cycles: u64,
}

impl Default for Holly {
    fn default() -> Self {
        Holly::new()
    }
}

impl Holly {
    pub fn new() -> Holly {
        let mut h = Holly {
            istnrm: 0,
            istext: 0,
            isterr: 0,
            iml: [[0; 3]; 3],
            regs: HashMap::new(),
            line: 0,
            field: false,
            frames: 0,
            vblank_ins: 0,
            next_line: 0,
            line_cycles: 0,
        };
        // 480i NTSC, as the console's boot ROM leaves it before a game picks its own mode.
        h.regs.insert(SPG_LOAD, 0x0106_0359);
        h.regs.insert(SPG_VBLANK_INT, 0x0150_0104);
        h.regs.insert(SPG_HBLANK_INT, 0x0345_0000);
        h.regs.insert(0x005F_80D0, 0x0000_0150);
        h.update_timing();
        h.next_line = h.line_cycles;
        h
    }

    fn update_timing(&mut self) {
        let load = self.regs[&SPG_LOAD];
        let (hcount, vcount) = ((load & 0x3FF) + 1, ((load >> 16) & 0x3FF) + 1);
        // 525-line progressive modes (VGA) run the pixel clock at 27 MHz, the 15 kHz modes at 13.5 MHz.
        let pixel_clock: u64 = if vcount > 400 { 27_000_000 } else { 13_500_000 };
        self.line_cycles = ((CPU_HZ << 16) * hcount as u64 / pixel_clock).max(1 << 16);
    }

    /// Nominal rate for the host's 50/60 Hz pacing.
    pub fn frame_hz(&self) -> u32 {
        if self.line_cycles * u64::from(self.lines()) > (CPU_HZ << 16) / 55 { 50 } else { 60 }
    }

    fn lines(&self) -> u32 {
        ((self.regs[&SPG_LOAD] >> 16) & 0x3FF) + 1
    }

    /// Runs the raster up to `now`.
    pub fn tick(&mut self, now: u64) {
        let now = now << 16;
        while now >= self.next_line {
            self.next_line += self.line_cycles;
            self.line += 1;
            if self.line >= self.lines() {
                self.line = 0;
                self.field = !self.field;
                self.frames += 1;
            }
            let vint = self.regs[&SPG_VBLANK_INT];
            if self.line == vint & 0x3FF {
                self.istnrm |= NRM_VBLANK_IN;
                self.vblank_ins += 1;
            }
            if self.line == (vint >> 16) & 0x3FF {
                self.istnrm |= NRM_VBLANK_OUT;
            }
            let hint = self.regs[&SPG_HBLANK_INT];
            match (hint >> 12) & 3 {
                0 if self.line == hint & 0x3FF => self.istnrm |= NRM_HBLANK,
                2 => self.istnrm |= NRM_HBLANK,
                _ => {}
            }
        }
    }

    /// A register Holly keeps as a plain word (the Maple DMA's address, say).
    pub fn reg(&self, addr: u32) -> u32 {
        self.regs.get(&addr).copied().unwrap_or(0)
    }

    pub fn set_reg(&mut self, addr: u32, value: u32) {
        self.regs.insert(addr, value);
    }

    /// The cycle at which the raster next changes, so the machine can run up to it.
    pub fn next_event(&self) -> u64 {
        self.next_line >> 16
    }

    /// What the boot ROM's own interrupt handler does before a program has installed one: clears the status
    /// bits that are asking for an interrupt (and masks external ones that cannot be cleared from here), so the
    /// interrupt does not fire again the moment the handler returns.
    pub fn acknowledge_all(&mut self) {
        let masks = |i: usize| self.iml.iter().fold(0, |acc, m| acc | m[i]);
        let (nrm, ext, err) = (masks(0), masks(1), masks(2));
        self.istnrm &= !nrm;
        self.isterr &= !err;
        for level in &mut self.iml {
            level[1] &= !self.istext;
        }
        let _ = ext;
    }

    /// The highest interrupt level Holly asserts and the INTEVT of the pin that carries it.
    pub fn irq(&self) -> Option<(u32, u32)> {
        [(6u32, 2usize, 0x320u32), (4, 1, 0x360), (2, 0, 0x3A0)].into_iter().find_map(|(level, i, intevt)| {
            let m = &self.iml[i];
            (self.istnrm & m[0] != 0 || self.istext & m[1] != 0 || self.isterr & m[2] != 0).then_some((level, intevt))
        })
    }

    pub fn read(&mut self, addr: u32, size: u32) -> (u32, bool) {
        let at = addr & !3;
        let value = match at {
            // The top two bits say that ISTEXT (bit 30) and ISTERR (bit 31) have something in them.
            ISTNRM => self.istnrm | if self.istext != 0 { 1 << 30 } else { 0 } | if self.isterr != 0 { 1 << 31 } else { 0 },
            ISTEXT => self.istext,
            ISTERR => self.isterr,
            0x005F_6910..=0x005F_6938 if (at & 0xF) < 12 => self.iml[((at - 0x005F_6910) >> 4) as usize][((at & 0xF) >> 2) as usize],
            PVR_ID => 0x17FD_11DB,
            PVR_REVISION => 0x0000_0011,
            YUV_BASE | YUV_CTRL | YUV_COUNT => self.reg(at),
            SB_SBREV => 0x0B,
            SPG_STATUS => {
                let vint = self.regs[&SPG_VBLANK_INT];
                let (vin, vout) = (vint & 0x3FF, (vint >> 16) & 0x3FF);
                let vblank = if vin < vout { self.line >= vin && self.line < vout } else { self.line >= vin || self.line < vout };
                self.line | (self.field as u32) << 10 | (vblank as u32) << 11 | (vblank as u32) << 13
            }
            _ => return (extract(self.regs.get(&at).copied().unwrap_or(0), addr, size), false),
        };
        (extract(value, addr, size), true)
    }

    /// Returns whether the register is one Holly models.
    pub fn write(&mut self, addr: u32, size: u32, value: u32) -> bool {
        let at = addr & !3;
        let value = if size == 4 { value } else { merge(self.read(at, 4).0, addr, size, value) };
        match at {
            // Writing a 1 acknowledges a status bit.
            ISTNRM => self.istnrm &= !(value & 0x3FFF_FFFF),
            ISTEXT => {}
            ISTERR => self.isterr &= !value,
            0x005F_6910..=0x005F_6938 if (at & 0xF) < 12 => {
                self.iml[((at - 0x005F_6910) >> 4) as usize][((at & 0xF) >> 2) as usize] = value;
            }
            PVR_ID | PVR_REVISION | SB_SBREV | SPG_STATUS | YUV_COUNT => {}
            YUV_BASE | YUV_CTRL => {
                self.set_reg(at, if at == YUV_BASE { value & 0x00FF_FFF8 } else { value });
                self.set_reg(YUV_COUNT, 0);
            }
            _ => {
                self.regs.insert(at, value);
                if at == SPG_LOAD {
                    self.update_timing();
                }
                return false;
            }
        }
        true
    }
}

impl savestate::State for Holly {
    fn save(&self, out: &mut Vec<u8>) {
        self.istnrm.save(out);
        self.istext.save(out);
        self.isterr.save(out);
        self.iml.save(out);
        crate::state::save_map(&self.regs, out);
        self.line.save(out);
        self.field.save(out);
        self.frames.save(out);
        self.vblank_ins.save(out);
        self.next_line.save(out);
        self.line_cycles.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.istnrm.load(input)?;
        self.istext.load(input)?;
        self.isterr.load(input)?;
        self.iml.load(input)?;
        crate::state::load_map(&mut self.regs, input)?;
        self.line.load(input)?;
        self.field.load(input)?;
        self.frames.load(input)?;
        self.vblank_ins.load(input)?;
        self.next_line.load(input)?;
        self.line_cycles.load(input)?;
        if ![SPG_LOAD, SPG_VBLANK_INT, SPG_HBLANK_INT].iter().all(|reg| self.regs.contains_key(reg))
            || !(1 << 16..=1 << 32).contains(&self.line_cycles)
        {
            return Err(savestate::BadState);
        }
        Ok(())
    }
}
