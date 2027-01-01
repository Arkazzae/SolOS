//! The on-chip modules of the Hitachi SH7604 (the Saturn's SH-2): the interrupt controller, the free-running timer,
//! the watchdog, the 64/32 divider, the two DMA channels, the bus state controller's registers, the serial port
//! and the cache control. They sit at `0xFFFFFE00..=0xFFFFFFFF`, one set per CPU.
//!
//! Nothing here touches memory: a DMA channel that is started says so ([`OnChip::dma_started`]) and the machine
//! runs the transfer, since it owns the buses. Time comes in through [`OnChip::advance`], in CPU cycles; the
//! waits a register access costs (reading the divider early) accumulate in [`OnChip::stall`].
use savestate::state;

/// Priority of the on-chip sources among themselves at one interrupt level (lower is served first).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Divu,
    Dmac0,
    Dmac1,
    Wdt,
    Ref,
    Sci,
    FrtIc,
    FrtOca,
    FrtOcb,
    FrtOv,
}

const DVCR_OVF: u32 = 1;
const DVCR_OVFIE: u32 = 2;

/// Division takes 39 cycles on the chip; a read of its result before that stalls the CPU.
const DIV_CYCLES: u64 = 39;

#[derive(Clone)]
pub struct OnChip {
    // INTC
    pub ipra: u16,
    pub iprb: u16,
    pub vcra: u16,
    pub vcrb: u16,
    pub vcrc: u16,
    pub vcrd: u16,
    pub vcrwdt: u16,
    pub icr: u16,
    // FRT
    pub tier: u8,
    pub ftcsr: u8,
    pub frc: u16,
    pub ocra: u16,
    pub ocrb: u16,
    pub tcr: u8,
    pub tocr: u8,
    pub frt_icr: u16,
    frt_temp: u8,
    frt_acc: u32,
    // WDT
    pub wtcsr: u8,
    pub wtcnt: u8,
    pub rstcsr: u8,
    wdt_acc: u32,
    // DIVU
    pub dvsr: u32,
    pub dvdnt: u32,
    pub dvcr: u32,
    pub vcrdiv: u32,
    pub dvdnth: u32,
    pub dvdntl: u32,
    div_ready: u64,
    // DMAC
    pub sar: [u32; 2],
    pub dar: [u32; 2],
    pub tcr_dma: [u32; 2],
    pub chcr: [u32; 2],
    pub vcrdma: [u32; 2],
    pub drcr: [u8; 2],
    pub dmaor: u32,
    // BSC and the rest
    pub bcr1: u32,
    pub bcr2: u32,
    pub wcr: u32,
    pub mcr: u32,
    pub rtcsr: u32,
    pub rtcnt: u32,
    pub rtcor: u32,
    pub sbycr: u8,
    pub ccr: u8,
    // SCI
    pub smr: u8,
    pub brr: u8,
    pub scr: u8,
    pub tdr: u8,
    pub ssr: u8,
    pub rdr: u8,
    /// CPU cycles of this chip's own time, advanced by [`OnChip::advance`].
    pub cycle: u64,
    /// Wait cycles the last accesses cost beyond the bus's own; the machine drains it.
    pub stall: u32,
    /// A DMA channel has been enabled and may be able to run: the machine looks at it.
    pub dma_started: bool,
    /// The FTCSR flags the last read of it showed as set: only those can be cleared by writing 0.
    ftcsr_read: u8,
}

state!(OnChip {
    ipra, iprb, vcra, vcrb, vcrc, vcrd, vcrwdt, icr,
    tier, ftcsr, frc, ocra, ocrb, tcr, tocr, frt_icr, frt_temp, frt_acc,
    wtcsr, wtcnt, rstcsr, wdt_acc,
    dvsr, dvdnt, dvcr, vcrdiv, dvdnth, dvdntl, div_ready,
    sar, dar, tcr_dma, chcr, vcrdma, drcr, dmaor,
    bcr1, bcr2, wcr, mcr, rtcsr, rtcnt, rtcor, sbycr, ccr,
    smr, brr, scr, tdr, ssr, rdr, cycle, stall, dma_started, ftcsr_read
});

impl Default for OnChip {
    fn default() -> Self {
        Self::new()
    }
}

impl OnChip {
    pub fn new() -> Self {
        Self {
            ipra: 0,
            iprb: 0,
            vcra: 0,
            vcrb: 0,
            vcrc: 0,
            vcrd: 0,
            vcrwdt: 0,
            icr: 0,
            tier: 0x01,
            ftcsr: 0,
            frc: 0,
            ocra: 0xffff,
            ocrb: 0xffff,
            tcr: 0,
            tocr: 0x01,
            frt_icr: 0,
            frt_temp: 0,
            frt_acc: 0,
            wtcsr: 0x18,
            wtcnt: 0,
            rstcsr: 0x1f,
            wdt_acc: 0,
            dvsr: 0,
            dvdnt: 0,
            dvcr: 0,
            vcrdiv: 0,
            dvdnth: 0,
            dvdntl: 0,
            div_ready: 0,
            sar: [0; 2],
            dar: [0; 2],
            tcr_dma: [0; 2],
            chcr: [0; 2],
            vcrdma: [0; 2],
            drcr: [0; 2],
            dmaor: 0,
            bcr1: 0x03f0,
            bcr2: 0x00fc,
            wcr: 0xaaff,
            mcr: 0,
            rtcsr: 0,
            rtcnt: 0,
            rtcor: 0,
            sbycr: 0,
            ccr: 0,
            smr: 0,
            brr: 0xff,
            scr: 0,
            tdr: 0xff,
            ssr: 0x84,
            rdr: 0,
            cycle: 0,
            stall: 0,
            dma_started: false,
            ftcsr_read: 0,
        }
    }

    /// FRT clock divider from TCR's CKS bits (8, 32, 128; 3 is the external clock, which nothing drives).
    fn frt_div(&self) -> u32 {
        match self.tcr & 3 {
            0 => 8,
            1 => 32,
            2 => 128,
            _ => 0,
        }
    }

    /// WDT clock divider from WTCSR's CKS bits.
    fn wdt_div(&self) -> u32 {
        [2, 64, 128, 256, 512, 1024, 4096, 8192][usize::from(self.wtcsr & 7)]
    }

    /// Time passes: the timer and the watchdog count, and so does the chip's own clock.
    pub fn advance(&mut self, cycles: u32) {
        self.cycle += u64::from(cycles);
        self.run_timers(cycles);
    }

    /// The timer and the watchdog count `cycles` of a clock that [`OnChip::cycle`] already follows.
    pub fn run_timers(&mut self, cycles: u32) {
        let div = self.frt_div();
        if div != 0 {
            let total = self.frt_acc + cycles;
            let ticks = total / div;
            self.frt_acc = total % div;
            for _ in 0..ticks {
                self.frt_tick();
            }
        }
        if self.wtcsr & 0x20 != 0 {
            let total = self.wdt_acc + cycles;
            let div = self.wdt_div();
            let ticks = total / div;
            self.wdt_acc = total % div;
            for _ in 0..ticks {
                let (n, over) = self.wtcnt.overflowing_add(1);
                self.wtcnt = n;
                if over {
                    if self.wtcsr & 0x40 == 0 {
                        self.wtcsr |= 0x80; // interval timer overflow
                    } else {
                        self.rstcsr |= 0x80; // watchdog overflow
                    }
                }
            }
        }
    }

    fn frt_tick(&mut self) {
        let clear = self.ftcsr & 1 != 0 && self.frc == self.ocra;
        if clear {
            self.frc = 0;
        } else {
            self.frc = self.frc.wrapping_add(1);
            if self.frc == 0 {
                self.ftcsr |= 0x02;
            }
        }
        if self.frc == self.ocra && !clear {
            self.ftcsr |= 0x08;
        }
        if self.frc == self.ocrb {
            self.ftcsr |= 0x04;
        }
    }

    /// The input capture pin was triggered (MINIT or SINIT written by the other CPU): the counter is latched
    /// into the capture register and the flag is set.
    pub fn input_capture(&mut self) {
        self.frt_icr = self.frc;
        self.ftcsr |= 0x80;
    }

    /// The highest-priority on-chip interrupt that is asked for: its level and its vector.
    pub fn pending(&self) -> Option<(u32, u32)> {
        let mut best: Option<(u32, u32)> = None;
        let mut offer = |level: u32, vector: u32| {
            if level != 0 && best.is_none_or(|(l, _)| level > l) {
                best = Some((level, vector));
            }
        };
        let ipra = u32::from(self.ipra);
        let iprb = u32::from(self.iprb);
        if self.dvcr & DVCR_OVF != 0 && self.dvcr & DVCR_OVFIE != 0 {
            offer(ipra >> 12, self.vcrdiv & 0x7f);
        }
        for ch in 0..2 {
            if self.chcr[ch] & 0x06 == 0x06 {
                offer((ipra >> 8) & 15, self.vcrdma[ch] & 0xff);
            }
        }
        if self.wtcsr & 0x80 != 0 && self.wtcsr & 0x40 == 0 {
            offer((ipra >> 4) & 15, u32::from(self.vcrwdt >> 8) & 0x7f);
        }
        let frt = (iprb >> 8) & 15;
        let (vc, vd) = (u32::from(self.vcrc), u32::from(self.vcrd));
        if self.ftcsr & self.tier & 0x80 != 0 {
            offer(frt, (vc >> 8) & 0x7f);
        }
        if self.ftcsr & self.tier & 0x08 != 0 {
            offer(frt, vc & 0x7f);
        }
        if self.ftcsr & self.tier & 0x04 != 0 {
            offer(frt, vc & 0x7f);
        }
        if self.ftcsr & self.tier & 0x02 != 0 {
            offer(frt, (vd >> 8) & 0x7f);
        }
        best
    }

    // ---- registers ------------------------------------------------------------------------------------------

    /// Reads a register; `off` is the address's low 9 bits, `size` 1, 2 or 4 bytes.
    pub fn read(&mut self, off: u32, size: u32) -> u32 {
        let off = off & 0x1ff;
        if off >= 0x100 {
            let v = self.read_long(off & !3);
            return extract(v, off, size);
        }
        let mut v = 0u32;
        for i in 0..size {
            v = (v << 8) | u32::from(self.read_byte(off + i));
        }
        v
    }

    /// Writes a register.
    pub fn write(&mut self, off: u32, size: u32, value: u32) {
        let off = off & 0x1ff;
        if off >= 0x100 {
            self.write_long(off, size, value);
            return;
        }
        if off == 0x80 || off == 0x82 {
            // The watchdog takes words with a key in the upper byte; nothing else.
            if size == 2 {
                self.write_wdt(off, value as u16);
            }
            return;
        }
        for i in 0..size {
            let shift = 8 * (size - 1 - i);
            self.write_byte(off + i, (value >> shift) as u8);
        }
    }

    fn read_byte(&mut self, off: u32) -> u8 {
        match off {
            0x00 => self.smr,
            0x01 => self.brr,
            0x02 => self.scr,
            0x03 => self.tdr,
            0x04 => self.ssr,
            0x05 => self.rdr,
            0x10 => self.tier,
            0x11 => {
                self.ftcsr_read = self.ftcsr;
                self.ftcsr
            }
            0x12 => {
                self.frt_temp = self.frc as u8;
                (self.frc >> 8) as u8
            }
            0x13 => self.frt_temp,
            0x14 | 0x15 => {
                let v = if self.tocr & 0x10 == 0 { self.ocra } else { self.ocrb };
                if off == 0x14 {
                    self.frt_temp = v as u8;
                    (v >> 8) as u8
                } else {
                    self.frt_temp
                }
            }
            0x16 => self.tcr,
            0x17 => self.tocr,
            0x18 => {
                self.frt_temp = self.frt_icr as u8;
                (self.frt_icr >> 8) as u8
            }
            0x19 => self.frt_temp,
            0x60..=0x69 | 0xe0..=0xe5 => {
                let w = self.read_half_reg(off & !1);
                if off & 1 == 0 { (w >> 8) as u8 } else { w as u8 }
            }
            0x71 => self.drcr[0],
            0x72 => self.drcr[1],
            0x80 => self.wtcsr,
            0x81 => self.wtcnt,
            0x83 => self.rstcsr,
            0x91 => self.sbycr,
            0x92 => self.ccr,
            _ => 0,
        }
    }

    fn write_byte(&mut self, off: u32, v: u8) {
        match off {
            0x00 => self.smr = v,
            0x01 => self.brr = v,
            0x02 => self.scr = v,
            0x03 => self.tdr = v,
            0x04 => {} // nothing ever sends or receives: the transmitter stays empty
            0x10 => self.tier = (v & 0x8e) | 0x01,
            0x11 => {
                // A flag is cleared by writing 0 to it after reading it as 1; CCLRA is plain.
                let flags = 0x8e & !v & self.ftcsr_read;
                self.ftcsr = (self.ftcsr & !flags & !1) | (v & 1);
                self.ftcsr_read &= !flags;
            }
            0x12 => self.frt_temp = v,
            0x13 => self.frc = u16::from(self.frt_temp) << 8 | u16::from(v),
            0x14 => self.frt_temp = v,
            0x15 => {
                let w = u16::from(self.frt_temp) << 8 | u16::from(v);
                if self.tocr & 0x10 == 0 {
                    self.ocra = w;
                } else {
                    self.ocrb = w;
                }
            }
            0x16 => self.tcr = v & 0x83,
            0x17 => self.tocr = v | 0xe0,
            0x60..=0x69 | 0xe0..=0xe5 => {
                let a = off & !1;
                let old = self.read_half_reg(a);
                let new = if off & 1 == 0 { (old & 0x00ff) | u16::from(v) << 8 } else { (old & 0xff00) | u16::from(v) };
                self.write_half_reg(a, new);
            }
            0x71 => self.drcr[0] = v & 3,
            0x72 => self.drcr[1] = v & 3,
            0x91 => self.sbycr = v,
            0x92 => {
                self.ccr = v & !0x10; // the purge bit always reads 0
            }
            _ => {}
        }
    }

    fn read_half_reg(&self, off: u32) -> u16 {
        match off {
            0x60 => self.iprb,
            0x62 => self.vcra,
            0x64 => self.vcrb,
            0x66 => self.vcrc,
            0x68 => self.vcrd,
            0xe0 => self.icr,
            0xe2 => self.ipra,
            0xe4 => self.vcrwdt,
            _ => 0,
        }
    }

    fn write_half_reg(&mut self, off: u32, v: u16) {
        match off {
            0x60 => self.iprb = v & 0xff00,
            0x62 => self.vcra = v & 0x7f7f,
            0x64 => self.vcrb = v & 0x7f7f,
            0x66 => self.vcrc = v & 0x7f7f,
            0x68 => self.vcrd = v & 0x7f00,
            0xe0 => self.icr = v & 0x0101,
            0xe2 => self.ipra = v,
            0xe4 => self.vcrwdt = v & 0x7f7f,
            _ => {}
        }
    }

    fn write_wdt(&mut self, off: u32, v: u16) {
        let (key, data) = ((v >> 8) as u8, v as u8);
        if off == 0x80 {
            match key {
                0xa5 => {
                    self.wtcsr = (self.wtcsr & 0x80 & !data) | (data & 0x7f) | 0x18;
                    if data & 0x20 == 0 {
                        self.wdt_acc = 0;
                    }
                }
                0x5a => self.wtcnt = data,
                _ => {}
            }
        } else {
            match key {
                0xa5 => {
                    if data & 0x80 == 0 {
                        self.rstcsr &= !0x80;
                    }
                }
                0x5a => self.rstcsr = (self.rstcsr & 0x80) | (data & 0x60) | 0x1f,
                _ => {}
            }
        }
    }

    fn read_long(&mut self, off: u32) -> u32 {
        match off {
            0x100 | 0x120 => self.dvsr,
            0x104 | 0x124 => {
                self.wait_divider();
                self.dvdnt
            }
            0x108 | 0x128 => self.dvcr,
            0x10c | 0x12c => self.vcrdiv,
            0x110 | 0x118 | 0x130 | 0x138 => {
                self.wait_divider();
                self.dvdnth
            }
            0x114 | 0x11c | 0x134 | 0x13c => {
                self.wait_divider();
                self.dvdntl
            }
            0x180 => self.sar[0],
            0x184 => self.dar[0],
            0x188 => self.tcr_dma[0],
            0x18c => self.chcr[0],
            0x190 => self.sar[1],
            0x194 => self.dar[1],
            0x198 => self.tcr_dma[1],
            0x19c => self.chcr[1],
            0x1a0 => self.vcrdma[0],
            0x1a8 => self.vcrdma[1],
            0x1b0 => self.dmaor,
            0x1e0 => self.bcr1,
            0x1e4 => self.bcr2,
            0x1e8 => self.wcr,
            0x1ec => self.mcr,
            0x1f0 => self.rtcsr,
            0x1f4 => self.rtcnt,
            0x1f8 => self.rtcor,
            _ => 0,
        }
    }

    fn wait_divider(&mut self) {
        if self.div_ready > self.cycle {
            self.stall += (self.div_ready - self.cycle) as u32;
        }
    }

    fn write_long(&mut self, off: u32, size: u32, value: u32) {
        let base = off & !3;
        if size != 4 {
            // A narrower write to one of these registers lands in its byte lane.
            let old = self.read_long(base);
            let shift = 8 * (4 - (off & 3) - size);
            let mask = (if size == 4 { u32::MAX } else { (1u32 << (8 * size)) - 1 }) << shift;
            let new = (old & !mask) | ((value << shift) & mask);
            return self.write_long(base, 4, new);
        }
        let v = value;
        match base {
            0x100 | 0x120 => self.dvsr = v,
            0x104 | 0x124 => {
                self.dvdnt = v;
                self.divide32();
            }
            0x108 | 0x128 => {
                self.dvcr = (self.dvcr & DVCR_OVF & v) | (v & DVCR_OVFIE);
            }
            0x10c | 0x12c => self.vcrdiv = v & 0x7f,
            0x110 | 0x118 | 0x130 | 0x138 => self.dvdnth = v,
            0x114 | 0x11c | 0x134 | 0x13c => {
                self.dvdntl = v;
                self.divide64();
            }
            0x180 => self.sar[0] = v,
            0x184 => self.dar[0] = v,
            0x188 => self.tcr_dma[0] = v & 0x00ff_ffff,
            0x18c => self.write_chcr(0, v),
            0x190 => self.sar[1] = v,
            0x194 => self.dar[1] = v,
            0x198 => self.tcr_dma[1] = v & 0x00ff_ffff,
            0x19c => self.write_chcr(1, v),
            0x1a0 => self.vcrdma[0] = v & 0xff,
            0x1a8 => self.vcrdma[1] = v & 0xff,
            0x1b0 => {
                // AE and NMIF are cleared by writing 0; DME and the priority are plain.
                self.dmaor = (self.dmaor & 6 & v) | (v & 0x0f & !6);
                self.dma_started = true;
            }
            0x1e0 => self.bcr1 = v & 0xffff,
            0x1e4 => self.bcr2 = v & 0xffff,
            0x1e8 => self.wcr = v & 0xffff,
            0x1ec => self.mcr = v & 0xffff,
            0x1f0 => self.rtcsr = v & 0xff,
            0x1f4 => self.rtcnt = v & 0xff,
            0x1f8 => self.rtcor = v & 0xff,
            _ => {}
        }
    }

    fn write_chcr(&mut self, ch: usize, v: u32) {
        // TE is cleared by writing 0 to it (after reading it as 1); the rest is plain.
        let te = self.chcr[ch] & 2 & v;
        self.chcr[ch] = (v & 0xfffd) | te;
        self.dma_started = true;
    }

    // ---- divider --------------------------------------------------------------------------------------------

    /// 32 / 32: the dividend is DVDNT, the quotient goes back to it (and to DVDNTL), the remainder to DVDNTH.
    fn divide32(&mut self) {
        let n = self.dvdnt as i32;
        let d = self.dvsr as i32;
        self.div_ready = self.cycle + DIV_CYCLES;
        if d == 0 || (n == i32::MIN && d == -1) {
            self.overflow(i64::from(n), d, n < 0);
            return;
        }
        let q = n / d;
        let r = n % d;
        self.dvdnt = q as u32;
        self.dvdntl = q as u32;
        self.dvdnth = r as u32;
    }

    /// 64 / 32: the dividend is DVDNTH:DVDNTL.
    fn divide64(&mut self) {
        let n = (u64::from(self.dvdnth) << 32 | u64::from(self.dvdntl)) as i64;
        let d = self.dvsr as i32;
        self.div_ready = self.cycle + DIV_CYCLES;
        if d == 0 {
            self.overflow(n, d, n < 0);
            return;
        }
        let q = n.wrapping_div(i64::from(d));
        let r = n.wrapping_rem(i64::from(d));
        if q > i64::from(i32::MAX) || q < i64::from(i32::MIN) {
            self.overflow(n, d, n < 0);
            return;
        }
        self.dvdnt = q as u32;
        self.dvdntl = q as u32;
        self.dvdnth = r as u32;
    }

    /// The quotient does not fit, or the divisor is zero: OVF is set and the quotient is the largest number of the
    /// dividend's sign. (What the remainder holds then is the divider's partial work; here the low half of the
    /// dividend, shifted as the hardware's first steps leave it, is the closest simple choice.)
    fn overflow(&mut self, n: i64, d: i32, negative: bool) {
        self.dvcr |= DVCR_OVF;
        let q: u32 = if negative { 0x8000_0000 } else { 0x7fff_ffff };
        self.dvdnt = q;
        self.dvdntl = q;
        self.dvdnth = if d == 0 { (n << 1) as u32 } else { 0 };
    }

    // ---- DMAC -----------------------------------------------------------------------------------------------

    /// Whether channel `ch` has a transfer to run: it and the master enable are set, nothing flags an address
    /// error, the channel has not finished, and its request is automatic. (Requests from on-chip modules are
    /// not used on the Saturn.)
    pub fn dma_ready(&self, ch: usize) -> bool {
        self.dmaor & 1 != 0 && self.dmaor & 6 == 0 && self.chcr[ch] & 3 == 1 && self.chcr[ch] & 0x200 != 0
    }
}

/// The part of a long register that a narrower access at `off` covers.
fn extract(v: u32, off: u32, size: u32) -> u32 {
    match size {
        4 => v,
        2 => (v >> (8 * (2 - (off & 2)))) & 0xffff,
        _ => (v >> (8 * (3 - (off & 3)))) & 0xff,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip() -> OnChip {
        OnChip::new()
    }

    #[test]
    fn divider_32_by_32() {
        let mut c = chip();
        c.write(0x100, 4, 7);
        c.write(0x104, 4, (-100i32) as u32);
        assert_eq!(c.read(0x104, 4) as i32, -14);
        assert_eq!(c.read(0x110, 4) as i32, -2);
        assert_eq!(c.read(0x114, 4) as i32, -14);
    }

    #[test]
    fn divider_64_by_32() {
        let mut c = chip();
        c.write(0x100, 4, 1000);
        c.write(0x110, 4, 1);
        c.write(0x114, 4, 5);
        // (1 << 32 | 5) / 1000
        assert_eq!(c.read(0x114, 4), (((1u64 << 32) + 5) / 1000) as u32);
        assert_eq!(c.read(0x110, 4), (((1u64 << 32) + 5) % 1000) as u32);
        assert_eq!(c.dvcr & DVCR_OVF, 0);
    }

    #[test]
    fn divider_overflow_sets_the_flag_and_saturates() {
        let mut c = chip();
        c.write(0x108, 4, DVCR_OVFIE);
        c.write(0x100, 4, 0);
        c.write(0x104, 4, 5);
        assert_eq!(c.dvcr & DVCR_OVF, DVCR_OVF);
        assert_eq!(c.read(0x104, 4), 0x7fff_ffff);
        c.ipra = 0x4000;
        c.vcrdiv = 0x45;
        assert_eq!(c.pending(), Some((4, 0x45)));
        c.write(0x108, 4, DVCR_OVFIE); // OVF cleared by writing 0
        assert_eq!(c.pending(), None);
        // 64/32 whose quotient does not fit
        c.write(0x100, 4, 1);
        c.write(0x110, 4, 1);
        c.write(0x114, 4, 0);
        assert_eq!(c.dvcr & DVCR_OVF, DVCR_OVF);
        assert_eq!(c.read(0x114, 4), 0x7fff_ffff);
    }

    #[test]
    fn reading_the_divider_early_stalls() {
        let mut c = chip();
        c.write(0x100, 4, 3);
        c.write(0x104, 4, 9);
        c.advance(10);
        c.read(0x104, 4);
        assert_eq!(c.stall, 29);
    }

    #[test]
    fn frt_counts_matches_and_interrupts() {
        let mut c = chip();
        c.write(0x16, 1, 0); // phi / 8
        c.write(0x14, 2, 5); // OCRA = 5
        c.write(0x10, 1, 0x08); // OCIAE
        c.write(0x66, 2, 0x0045); // VCRC: FOCV = 0x45
        c.write(0x60, 2, 0x0300); // IPRB: FRT level 3
        c.advance(8 * 5);
        assert_eq!(c.frc, 5);
        assert_eq!(c.ftcsr & 0x08, 0x08);
        assert_eq!(c.pending(), Some((3, 0x45)));
        // reading FTCSR and writing 0 to the flag clears it
        c.read(0x11, 1);
        c.write(0x11, 1, 0);
        assert_eq!(c.ftcsr & 0x08, 0);
        assert_eq!(c.pending(), None);
    }

    #[test]
    fn frt_clears_on_match_a_and_overflows() {
        let mut c = chip();
        c.write(0x14, 2, 3);
        c.write(0x11, 1, 1); // CCLRA
        c.advance(8 * 4);
        assert_eq!(c.frc, 0);
        let mut d = chip();
        d.frc = 0xfffe;
        d.advance(8 * 2);
        assert_eq!(d.frc, 0);
        assert_eq!(d.ftcsr & 2, 2);
    }

    #[test]
    fn frt_byte_access_goes_through_the_temp_register() {
        let mut c = chip();
        c.write(0x12, 1, 0x12);
        c.write(0x13, 1, 0x34);
        assert_eq!(c.frc, 0x1234);
        c.frc = 0xabcd;
        assert_eq!(c.read(0x12, 1), 0xab);
        c.frc = 0;
        assert_eq!(c.read(0x13, 1), 0xcd, "the low byte was latched with the high one");
    }

    #[test]
    fn input_capture_latches_the_counter() {
        let mut c = chip();
        c.frc = 0x4321;
        c.input_capture();
        assert_eq!(c.frt_icr, 0x4321);
        assert_eq!(c.read(0x11, 1) & 0x80, 0x80);
    }

    #[test]
    fn watchdog_interval_timer_overflows() {
        let mut c = chip();
        c.write(0x80, 2, 0x5aff); // WTCNT = 0xff
        c.write(0x80, 2, 0xa520); // WTCSR: TME, interval timer, clock /2
        c.advance(2);
        assert_eq!(c.read(0x80, 1) & 0x80, 0x80);
    }

    #[test]
    fn dma_channel_is_ready_only_when_enabled_everywhere() {
        let mut c = chip();
        c.write(0x18c, 4, 0x0201); // DE and AR
        assert!(!c.dma_ready(0), "DME is off");
        c.write(0x1b0, 4, 1);
        assert!(c.dma_ready(0));
        assert!(!c.dma_ready(1));
    }
}
