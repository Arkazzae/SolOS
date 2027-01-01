//! The System Control Unit: the bridge between the CPU bus, the A-bus (cartridge, CD block) and the B-bus (VDP1,
//! VDP2, SCSP), the interrupt controller every interrupt of the machine passes through, three DMA levels and two
//! timers. (Its DSP is in [`crate::scudsp`].)
//!
//! Registers are at `0x05FE0000` (`0x25FE0000` uncached); the layout and the bit meanings are the SCU manual's, as
//! libraries such as Yaul use them.
//!
//! DMA runs to completion the moment it starts. The hardware does it in parallel with the CPUs, taking bus
//! cycles, which nothing here depends on yet; a game that polls for its end sees it done.
use crate::machine::Hw;
use savestate::state;

// Bits of IST and IMS.
pub const INT_VBLANK_IN: u32 = 0;
pub const INT_VBLANK_OUT: u32 = 1;
pub const INT_HBLANK_IN: u32 = 2;
pub const INT_TIMER0: u32 = 3;
pub const INT_TIMER1: u32 = 4;
pub const INT_DSP_END: u32 = 5;
pub const INT_SOUND_REQUEST: u32 = 6;
pub const INT_SYSTEM_MANAGER: u32 = 7;
pub const INT_PAD: u32 = 8;
pub const INT_DMA2_END: u32 = 9;
pub const INT_DMA1_END: u32 = 10;
pub const INT_DMA0_END: u32 = 11;
pub const INT_DMA_ILLEGAL: u32 = 12;
pub const INT_SPRITE_END: u32 = 13;
/// The first of the external (A-bus) interrupts; the CD block uses it.
pub const INT_EXTERNAL_0: u32 = 16;

/// The SH-2 interrupt level each internal source asks for (vector `0x40 + bit`).
const LEVEL: [u32; 14] = [15, 14, 13, 12, 11, 10, 9, 8, 8, 6, 6, 5, 3, 2];

/// What starts a waiting DMA transfer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Factor {
    VblankIn = 0,
    VblankOut = 1,
    HblankIn = 2,
    Timer0 = 3,
    Timer1 = 4,
    SoundRequest = 5,
    SpriteEnd = 6,
}

#[derive(Clone, Default)]
pub struct DmaLevel {
    pub read: u32,
    pub write: u32,
    pub count: u32,
    pub add: u32,
    pub enable: u32,
    pub mode: u32,
}

state!(DmaLevel { read, write, count, add, enable, mode });

#[derive(Clone)]
pub struct Scu {
    pub ims: u32,
    pub ist: u32,
    pub aiack: u32,
    pub dma: [DmaLevel; 3],
    pub t0c: u32,
    pub t1s: u32,
    pub t1md: u32,
    /// Lines counted since the frame began (Timer 0 compares it).
    pub t0_counter: u32,
    /// Timer 0 matched on this line (Timer 1, in its second mode, starts only then).
    t0_hit: bool,
    /// CPU cycles until Timer 1 fires, when it is running.
    pub t1_due: Option<u32>,
    pub asr0: u32,
    pub asr1: u32,
    pub aref: u32,
    pub rsel: u32,
    pub dstp: u32,
    pub dsp: crate::scudsp::Dsp,
    /// Every DMA that ran (level, read, write, count, add, mode), when the host wants them.
    pub dma_log: Option<Vec<String>>,
}

state!(Scu {
    ims, ist, aiack, dma, t0c, t1s, t1md, t0_counter, t0_hit, t1_due, asr0, asr1, aref, rsel, dstp, dsp
});

impl Default for Scu {
    fn default() -> Self {
        Self::new()
    }
}

impl Scu {
    pub fn new() -> Self {
        Self {
            ims: 0xffff_ffff,
            ist: 0,
            aiack: 0,
            dma: Default::default(),
            t0c: 0,
            t1s: 0,
            t1md: 0,
            t0_counter: 0,
            t0_hit: false,
            t1_due: None,
            asr0: 0,
            asr1: 0,
            aref: 0,
            rsel: 0,
            dstp: 0,
            dsp: crate::scudsp::Dsp::new(),
            dma_log: None,
        }
    }

    /// An interrupt source asks for service.
    pub fn raise(&mut self, bit: u32) {
        self.ist |= 1 << bit;
    }

    /// The interrupt the SCU presents to the master: its level and vector, or none when every pending source is
    /// masked.
    pub fn pending(&self) -> Option<(u32, u32)> {
        let live = self.ist & !self.ims;
        if live == 0 {
            return None;
        }
        let mut best: Option<(u32, u32)> = None;
        for bit in 0..14 {
            if live & (1 << bit) != 0 && best.is_none_or(|(l, _)| LEVEL[bit as usize] > l) {
                best = Some((LEVEL[bit as usize], 0x40 + bit));
            }
        }
        // External interrupts (A-bus), all masked together by IMS bit 15.
        if self.ims & 0x8000 == 0 {
            for n in 0..16u32 {
                if live & (1 << (16 + n)) != 0 {
                    let level = [7, 7, 7, 7, 4, 4, 4, 4, 1, 1, 1, 1, 1, 1, 1, 1][n as usize];
                    if best.is_none_or(|(l, _)| level > l) {
                        best = Some((level, 0x50 + n));
                    }
                }
            }
        }
        best
    }

    /// The CPU accepted the interrupt with this vector: an internal source's status bit goes (the external ones wait
    /// for the A-bus acknowledge).
    pub fn accepted(&mut self, vector: u32) {
        if (0x40..0x4e).contains(&vector) {
            self.ist &= !(1 << (vector - 0x40));
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off & 0xfc {
            o @ (0x00..=0x14 | 0x20..=0x34 | 0x40..=0x54) => {
                let lv = &self.dma[(o / 0x20) as usize];
                match o & 0x1c {
                    0x00 => lv.read,
                    0x04 => lv.write,
                    0x08 => lv.count,
                    0x0c => lv.add,
                    0x10 => lv.enable,
                    _ => lv.mode,
                }
            }
            0x60 => self.dstp,
            0x7c => self.dsp.dma_status(),
            0x80 => self.dsp.read_ppaf(),
            0x84 => self.dsp.read_ppd(),
            0x88 => self.dsp.read_pda(),
            0x8c => self.dsp.read_pdd(),
            0x90 => self.t0c,
            0x94 => self.t1s,
            0x98 => self.t1md,
            0xa0 => self.ims,
            0xa4 => self.ist,
            0xa8 => self.aiack,
            0xb0 => self.asr0,
            0xb4 => self.asr1,
            0xb8 => self.aref,
            0xc4 => self.rsel,
            0xc8 => 4, // version
            _ => 0,
        }
    }
}

/// Which bus an address is on, as the DMA sees it.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Bus {
    A,
    B,
    Cpu,
}

fn bus_of(addr: u32) -> Bus {
    match addr & 0x07ff_ffff {
        0x0200_0000..=0x058f_ffff => Bus::A,
        0x05a0_0000..=0x05ff_ffff => Bus::B,
        _ => Bus::Cpu,
    }
}

impl Hw {
    pub fn scu_read(&mut self, size: u32, off: u32) -> u32 {
        let v = self.scu.read(off);
        match size {
            4 => v,
            2 => (v >> (16 - 8 * (off & 2))) & 0xffff,
            _ => (v >> (24 - 8 * (off & 3))) & 0xff,
        }
    }

    pub fn scu_write(&mut self, size: u32, off: u32, value: u32) {
        let mut value = value;
        if size != 4 {
            let old = self.scu.read(off);
            let shift = 32 - 8 * size - 8 * (off & 3);
            let mask = (if size == 2 { 0xffff } else { 0xff }) << shift;
            value = (old & !mask) | ((value << shift) & mask);
        }
        let o = off & 0xfc;
        match o {
            0x00..=0x14 | 0x20..=0x34 | 0x40..=0x54 => {
                let level = (o / 0x20) as usize;
                let lv = &mut self.scu.dma[level];
                match o & 0x1c {
                    0x00 => lv.read = value & 0x07ff_ffff,
                    0x04 => lv.write = value & 0x07ff_ffff,
                    0x08 => lv.count = value & if level == 0 { 0x000f_ffff } else { 0x0000_0fff },
                    0x0c => lv.add = value & 0x0107,
                    0x10 => {
                        lv.enable = value & 0x101;
                        if lv.enable == 0x101 && lv.mode & 7 == 7 {
                            self.scu_dma(level);
                        }
                    }
                    _ => lv.mode = value & 0x0101_0107,
                }
            }
            0x60 => self.scu.dstp = value & 1,
            0x80 => self.scu.dsp.write_ppaf(value),
            0x84 => self.scu.dsp.write_ppd(value),
            0x88 => self.scu.dsp.write_pda(value),
            0x8c => self.scu.dsp.write_pdd(value),
            0x90 => self.scu.t0c = value & 0x3ff,
            0x94 => self.scu.t1s = value & 0x1ff,
            0x98 => self.scu.t1md = value & 0x101,
            0xa0 => {
                self.scu.ims = value;
                self.irq_dirty[0] = true;
            }
            0xa4 => {
                // Writing 0 clears a status bit; writing 1 leaves it.
                self.scu.ist &= value;
                self.irq_dirty[0] = true;
            }
            0xa8 => self.scu.aiack = value & 1,
            0xb0 => self.scu.asr0 = value,
            0xb4 => self.scu.asr1 = value,
            0xb8 => self.scu.aref = value,
            0xc4 => self.scu.rsel = value & 1,
            _ => {}
        }
        if self.scu.dsp.step_pending() {
            self.scu_dsp_run(0);
        }
    }

    /// An SCU interrupt source fires.
    pub fn scu_raise(&mut self, bit: u32) {
        self.scu.raise(bit);
        self.irq_dirty[0] = true;
    }

    /// A DMA start factor happened: waiting transfers whose factor it is run.
    pub fn scu_factor(&mut self, factor: Factor) {
        for level in 0..3 {
            let lv = &self.scu.dma[level];
            if lv.enable & 0x100 != 0 && lv.mode & 7 == factor as u32 {
                self.scu_dma(level);
            }
        }
    }

    /// Runs a DMA level to its end and raises its end interrupt.
    pub fn scu_dma(&mut self, level: usize) {
        let lv = self.scu.dma[level].clone();
        if let Some(log) = self.scu.dma_log.as_mut() {
            log.push(format!("level {level}: read {:08x} write {:08x} count {:x} add {:03x} mode {:08x}", lv.read, lv.write, lv.count, lv.add, lv.mode));
        }
        let max = if level == 0 { 0x10_0000 } else { 0x1000 };
        let stride = [0u32, 2, 4, 8, 16, 32, 64, 128][(lv.add & 7) as usize];
        let read_add = if lv.add & 0x100 != 0 { 4 } else { 0 };
        let (mut r, mut w) = (lv.read, lv.write);
        if lv.mode & 0x0100_0000 == 0 {
            let count = if lv.count == 0 { max } else { lv.count };
            self.dma_run(r, w, count, read_add, stride, &mut r, &mut w);
            if lv.mode & 0x0001_0000 != 0 {
                self.scu.dma[level].read = r;
            }
            if lv.mode & 0x0000_0100 != 0 {
                self.scu.dma[level].write = w;
            }
        } else {
            // Indirect: DnW points at a table of (count, write address, read address); the last read address
            // has bit 31 set.
            let mut table = lv.write;
            loop {
                let count = self.dma_word(table);
                let dst = self.dma_word(table + 4);
                let src_raw = self.dma_word(table + 8);
                table = table.wrapping_add(12);
                let src = src_raw & 0x07ff_ffff;
                let count = if count == 0 { max } else { count };
                if let Some(log) = self.scu.dma_log.as_mut() {
                    log.push(format!("    entry: count {count:x} write {dst:08x} read {src_raw:08x}"));
                }
                let (mut rr, mut ww) = (src, dst & 0x07ff_ffff);
                self.dma_run(src, dst & 0x07ff_ffff, count, read_add, stride, &mut rr, &mut ww);
                if src_raw & 0x8000_0000 != 0 {
                    break;
                }
            }
            if lv.mode & 0x0001_0000 != 0 {
                self.scu.dma[level].write = table;
            }
        }
        self.scu.dma[level].enable &= !0x101;
        self.scu_raise([INT_DMA0_END, INT_DMA1_END, INT_DMA2_END][level]);
    }

    fn dma_word(&mut self, addr: u32) -> u32 {
        self.read(2, addr & 0x07ff_ffff, 4)
    }

    /// One transfer of `count` bytes. A B-bus destination takes the data as halfwords, each advancing the
    /// address by the stride; any other as longwords.
    #[allow(clippy::too_many_arguments)]
    fn dma_run(&mut self, src: u32, dst: u32, count: u32, read_add: u32, stride: u32, r_end: &mut u32, w_end: &mut u32) {
        let (src_bus, dst_bus) = (bus_of(src), bus_of(dst));
        let (mut r, mut w, mut left) = (src, dst, count);
        if dst_bus == Bus::B {
            // The B-bus takes halfwords, and the source need not be longword aligned (a block of registers is
            // copied from wherever it starts): move halfword by halfword, the read address stepping by half its
            // longword stride and the write address by the write stride.
            while left > 0 {
                let v = self.read(2, r, 2);
                self.write(2, w, 2, v);
                w = w.wrapping_add(stride);
                r = r.wrapping_add(read_add / 2);
                left = left.saturating_sub(2);
            }
            *r_end = r;
            *w_end = w;
            return;
        }
        while left > 0 {
            let value = if src_bus == Bus::B {
                let hi = self.read(2, r, 2);
                let lo = self.read(2, r + 2, 2);
                hi << 16 | lo
            } else {
                self.read(2, r, 4)
            };
            self.write(2, w, 4, value);
            w = w.wrapping_add(stride);
            r = r.wrapping_add(read_add);
            left = left.saturating_sub(4);
        }
        *r_end = r;
        *w_end = w;
    }

    /// Runs the DSP for `n` of its instructions, with the machine's buses for its DMA.
    pub fn scu_dsp_run(&mut self, n: u32) {
        struct Buses<'a>(&'a mut Hw);
        impl crate::scudsp::DspBus for Buses<'_> {
            fn read16(&mut self, addr: u32) -> u32 {
                self.0.read(2, addr & 0x07ff_ffff, 2)
            }
            fn write16(&mut self, addr: u32, value: u32) {
                self.0.write(2, addr & 0x07ff_ffff, 2, value);
            }
        }
        let mut dsp = std::mem::take(&mut self.scu.dsp);
        dsp.run(n, &mut Buses(self));
        let ended = dsp.take_end();
        self.scu.dsp = dsp;
        if ended {
            self.scu_raise(INT_DSP_END);
        }
    }

    // ---- timers ---------------------------------------------------------------------------------------------

    /// A frame begins (VBlank-IN): Timer 0 starts counting lines again.
    pub fn scu_frame_start(&mut self) {
        self.scu.t0_counter = 0;
    }

    /// HBlank-IN of a visible line: Timer 0 counts it, and the interrupt and Timer 1 follow from it.
    pub fn scu_hblank_in(&mut self) {
        self.scu_raise(INT_HBLANK_IN);
        self.scu_factor(Factor::HblankIn);
        self.scu.t0_hit = false;
        if self.scu.t0_counter == self.scu.t0c {
            self.scu.t0_hit = true;
            self.scu_raise(INT_TIMER0);
            self.scu_factor(Factor::Timer0);
        }
        self.scu.t0_counter += 1;
        // Timer 1 runs when enabled, every line or only on the line Timer 0 matched.
        let (enabled, every_line) = (self.scu.t1md & 1 != 0, self.scu.t1md & 0x100 == 0);
        if enabled && (every_line || self.scu.t0_hit) {
            self.scu.t1_due = Some(self.scu.t1s * 4);
        } else {
            self.scu.t1_due = None;
        }
    }

    /// Time passes (the master's cycles): the DSP runs at half the CPU clock, and Timer 1 may fire.
    pub fn scu_tick(&mut self, cycles: u32) {
        if self.scu.dsp.executing() || self.scu.dsp.step_pending() {
            self.scu_dsp_run(cycles / 2);
        }
        if let Some(due) = self.scu.t1_due {
            if due <= cycles {
                self.scu.t1_due = None;
                self.scu_raise(INT_TIMER1);
                self.scu_factor(Factor::Timer1);
            } else {
                self.scu.t1_due = Some(due - cycles);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::Hw;

    #[test]
    fn interrupts_pick_the_highest_level_and_ims_masks() {
        let mut s = Scu::new();
        s.ims = 0;
        s.raise(INT_HBLANK_IN);
        s.raise(INT_VBLANK_IN);
        s.raise(INT_SYSTEM_MANAGER);
        assert_eq!(s.pending(), Some((15, 0x40)));
        s.ims = 1;
        assert_eq!(s.pending(), Some((13, 0x42)));
        s.ims = 0xffff_ffff;
        assert_eq!(s.pending(), None);
        // an external interrupt needs bit 15 clear too
        s.ims = 0;
        s.ist = 0;
        s.ist = 1 << 16;
        assert_eq!(s.pending(), Some((7, 0x50)));
        s.ims = 0x8000;
        assert_eq!(s.pending(), None);
    }

    #[test]
    fn a_taken_interrupt_clears_its_status_bit_and_writing_zero_clears_too() {
        let mut hw = Hw::new();
        hw.scu.ims = 0;
        hw.scu_raise(INT_TIMER0);
        hw.scu_raise(INT_SPRITE_END);
        assert_eq!(hw.scu.pending(), Some((12, 0x43)));
        hw.scu.accepted(0x43);
        assert_eq!(hw.scu.ist, 1 << INT_SPRITE_END);
        hw.scu_write(4, 0xa4, !(1 << INT_SPRITE_END));
        assert_eq!(hw.scu.ist, 0);
    }

    fn put(hw: &mut Hw, addr: u32, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            hw.write(0, addr + 4 * i as u32, 4, *w);
        }
    }

    #[test]
    fn direct_dma_copies_with_the_strides_and_updates_addresses() {
        let mut hw = Hw::new();
        hw.scu.ims = 0;
        put(&mut hw, 0x0600_0000, &[1, 2, 3, 4]);
        hw.scu_write(4, 0x00, 0x0600_0000);
        hw.scu_write(4, 0x04, 0x0600_1000);
        hw.scu_write(4, 0x08, 16);
        hw.scu_write(4, 0x0c, 0x0102); // read +4, write +4
        hw.scu_write(4, 0x14, 0x0001_0107); // factor 7, update read and write addresses
        hw.scu_write(4, 0x10, 0x101);
        for i in 0..4 {
            assert_eq!(hw.read(0, 0x0600_1000 + 4 * i, 4), i + 1);
        }
        assert_eq!(hw.scu.dma[0].read, 0x0600_0010);
        assert_eq!(hw.scu.dma[0].write, 0x0600_1010 & if hw.scu.dma[0].mode & 0x100 != 0 { !0 } else { 0x0600_1000 });
        assert!(hw.scu.ist & (1 << INT_DMA0_END) != 0);
        assert_eq!(hw.scu.dma[0].enable, 0);
    }

    #[test]
    fn a_fixed_source_repeats_one_word() {
        let mut hw = Hw::new();
        put(&mut hw, 0x0600_0000, &[0xdead_beef]);
        hw.scu_write(4, 0x20, 0x0600_0000);
        hw.scu_write(4, 0x24, 0x0600_2000);
        hw.scu_write(4, 0x28, 12);
        hw.scu_write(4, 0x2c, 0x002); // read fixed, write +4
        hw.scu_write(4, 0x34, 7);
        hw.scu_write(4, 0x30, 0x101);
        for i in 0..3 {
            assert_eq!(hw.read(0, 0x0600_2000 + 4 * i, 4), 0xdead_beef);
        }
        assert!(hw.scu.ist & (1 << INT_DMA1_END) != 0);
    }

    #[test]
    fn indirect_dma_follows_its_table_to_the_flagged_entry() {
        let mut hw = Hw::new();
        put(&mut hw, 0x0600_0000, &[0xa, 0xb, 0xc, 0xd]);
        // two entries: 8 bytes 0x06000000 -> 0x06003000, then 8 bytes 0x06000008 -> 0x06003100 (last)
        put(&mut hw, 0x0600_0100, &[8, 0x0600_3000, 0x0600_0000, 8, 0x0600_3100, 0x8600_0008]);
        hw.scu_write(4, 0x40, 0);
        hw.scu_write(4, 0x44, 0x0600_0100);
        hw.scu_write(4, 0x4c, 0x0102);
        hw.scu_write(4, 0x54, 0x0100_0007);
        hw.scu_write(4, 0x50, 0x101);
        assert_eq!(hw.read(0, 0x0600_3000, 4), 0xa);
        assert_eq!(hw.read(0, 0x0600_3004, 4), 0xb);
        assert_eq!(hw.read(0, 0x0600_3100, 4), 0xc);
        assert_eq!(hw.read(0, 0x0600_3104, 4), 0xd);
        assert!(hw.scu.ist & (1 << INT_DMA2_END) != 0);
    }

    #[test]
    fn dma_waits_for_its_factor() {
        let mut hw = Hw::new();
        put(&mut hw, 0x0600_0000, &[0x1234_5678]);
        hw.scu_write(4, 0x00, 0x0600_0000);
        hw.scu_write(4, 0x04, 0x0600_4000);
        hw.scu_write(4, 0x08, 4);
        hw.scu_write(4, 0x0c, 0x102);
        hw.scu_write(4, 0x14, Factor::VblankIn as u32);
        hw.scu_write(4, 0x10, 0x100);
        assert_eq!(hw.read(0, 0x0600_4000, 4), 0);
        hw.scu_factor(Factor::HblankIn);
        assert_eq!(hw.read(0, 0x0600_4000, 4), 0);
        hw.scu_factor(Factor::VblankIn);
        assert_eq!(hw.read(0, 0x0600_4000, 4), 0x1234_5678);
    }

    #[test]
    fn timer0_matches_a_line_and_timer1_follows() {
        let mut hw = Hw::new();
        hw.scu_write(4, 0x90, 2);
        hw.scu_write(4, 0x94, 10);
        hw.scu_write(4, 0x98, 0x101); // enabled, only on the line Timer 0 matched
        hw.scu_frame_start();
        hw.scu_hblank_in();
        hw.scu_hblank_in();
        assert_eq!(hw.scu.ist & (1 << INT_TIMER0), 0);
        assert!(hw.scu.t1_due.is_none());
        hw.scu_hblank_in();
        assert_ne!(hw.scu.ist & (1 << INT_TIMER0), 0);
        assert_eq!(hw.scu.t1_due, Some(40));
        hw.scu_tick(39);
        assert_eq!(hw.scu.ist & (1 << INT_TIMER1), 0);
        hw.scu_tick(1);
        assert_ne!(hw.scu.ist & (1 << INT_TIMER1), 0);
    }

    #[test]
    fn narrow_register_writes_merge_into_the_word() {
        let mut hw = Hw::new();
        hw.scu_write(4, 0xa0, 0);
        hw.scu_write(2, 0xa2, 0x00ff); // low half only
        assert_eq!(hw.scu.ims, 0x0000_00ff);
        assert_eq!(hw.scu_read(2, 0xa2), 0x00ff);
        assert_eq!(hw.scu_read(1, 0xa3), 0xff);
        assert_eq!(hw.scu_read(4, 0xc8), 4);
    }
}
