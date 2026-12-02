//! SA-1 cartridge: a second 65C816, Super MMC, shared RAM, interrupts,
//! timer, arithmetic/bit ports and memory/character conversion DMA.
//! Scheduling is by instruction; shared-bus contention is not yet modelled.

use crate::{cart::mirror, cpu};
use savestate::state;

#[derive(Clone)]
pub(crate) struct Sa1 {
    cpu: cpu::Cpu,
    bus: ChipBus,
    /// Not saved: found again after a state loads.
    poll: Poll,
}
state!(Sa1 { cpu, bus });

/// A loop the SA-1 polls memory in, waiting for the CPU: a load, then a
/// branch back to it (`LDA d` or `LDA a`, then `BPL`, `BMI`, `BNE` or `BEQ`).
/// Once a turn of it leaves the registers as they were, and with no timer,
/// DMA, conversion or product under way, it repeats exactly until the CPU
/// writes to the cartridge: the SA-1 is parked. Then nothing the CPU reads
/// changes, it cannot raise the CPU's IRQ, and catching up skips whole turns.
#[derive(Clone, Copy)]
struct Poll {
    /// The load's and the branch's addresses (NONE: no loop known).
    head: u32,
    branch: u32,
    /// Instructions since the head, and the registers and clock there.
    steps: u32,
    seen: cpu::Registers,
    at: u64,
    /// Clocks of a turn, while parked; 0 otherwise.
    period: u64,
    /// The PCs the last two runs ended at, and one found not to be a loop.
    ends: [u32; 2],
    rejected: u32,
}

const NONE: u32 = u32::MAX;

impl Poll {
    fn new() -> Poll {
        Poll { head: NONE, branch: NONE, steps: 0, seen: cpu::Cpu::new().r, at: 0, period: 0, ends: [NONE; 2],
            rejected: NONE }
    }

    fn pc(cpu: &cpu::Cpu) -> u32 {
        u32::from(cpu.r.pbr) << 16 | u32::from(cpu.r.pc)
    }

    /// A parked SA-1 to the loop's head and then on by whole turns, short of
    /// `target`: the turns it skips are the ones it would run.
    fn skip_turns(&mut self, cpu: &mut cpu::Cpu, view: &mut View<'_>, target: u64) {
        while Self::pc(cpu) != self.head {
            if view.bus.clocks >= target {
                return;
            }
            // In the loop nothing changes the run's checks before a step.
            cpu.step(view);
            if Self::pc(cpu) != self.head && Self::pc(cpu) != self.branch {
                self.period = 0;
                return;
            }
        }
        if view.bus.clocks < target {
            let turns = (target - 1 - view.bus.clocks) / self.period;
            let mut clocks = turns * self.period;
            while clocks != 0 {
                let part = clocks.min(1 << 30);
                view.bus.tick(part as u32);
                clocks -= part;
            }
        }
        // The next visit's turn did not run as one.
        self.steps = u32::MAX / 2;
    }

    /// At the loop's head: parks when the turn since the last visit was the
    /// loop's two instructions and left the registers as they were.
    fn visit_head(&mut self, cpu: &cpu::Cpu, view: &View<'_>) {
        let bus = &view.bus;
        if self.period == 0
            && self.steps == 2
            && self.seen == cpu.r
            && !cpu.waiting
            && bus.regs[0x10] & 3 == 0
            && !bus.dma
            && !bus.conversion
            && bus.math_until == 0
            && Self::branch(view, self.head, &cpu.r) == Some(self.branch)
        {
            self.period = bus.clocks - self.at;
        }
        (self.seen, self.at, self.steps) = (cpu.r, bus.clocks, 0);
    }

    /// The branch's address if a polling loop starts at `head` and, with
    /// these registers, reads no SA-1 register.
    fn branch(view: &View<'_>, head: u32, r: &cpu::Registers) -> Option<u32> {
        let byte = |offset: u32| view.memory_read(head & 0xff0000 | (head + offset) & 0xffff);
        let (length, address) = match byte(0) {
            0xa5 => (2, u32::from(r.d.wrapping_add(u16::from(byte(1))))),
            0xad => (3, u32::from(r.dbr) << 16 | u32::from(byte(1)) | u32::from(byte(2)) << 8),
            _ => return None,
        };
        let back = (-(length as i8 + 2)) as u8;
        let register = |address: u32| address & 0x40fe00 == 0x002200;
        (matches!(byte(length), 0x10 | 0x30 | 0xd0 | 0xf0)
            && byte(length + 1) == back
            && !register(address)
            && !register((address + 1) & 0xffffff)
            && !register(address & 0xff0000 | (address + 1) & 0xffff))
        .then_some(head & 0xff0000 | (head + length) & 0xffff)
    }

    /// After a run: a PC it ended at before may be in a polling loop.
    fn find(&mut self, cpu: &cpu::Cpu, view: &View<'_>) {
        let pc = Self::pc(cpu);
        if self.period == 0 && pc != self.head && pc != self.branch && pc != self.rejected && self.ends.contains(&pc) {
            let found = [0, 2, 3].into_iter().find_map(|back: u32| {
                let head = pc & 0xff0000 | pc.wrapping_sub(back) & 0xffff;
                Self::branch(view, head, &cpu.r).filter(|&branch| back == 0 || branch == pc).map(|branch| (head, branch))
            });
            match found {
                Some((head, branch)) => (self.head, self.branch, self.steps) = (head, branch, u32::MAX / 2),
                None => self.rejected = pc,
            }
        }
        self.ends = [pc, self.ends[0]];
    }
}

#[derive(Clone)]
struct ChipBus {
    regs: [u8; 96],
    iram: [u8; 2048],
    clocks: u64,
    h: u16,
    v: u16,
    lines: u16,
    latch_h: u16,
    latch_v: u16,
    host_flags: u8,
    flags: u8,
    dma: bool,
    conversion: bool,
    conversion_line: u8,
    result: u64,
    overflow: bool,
    math_until: u64,
    math_result: u64,
    math_overflow: bool,
    bit: u8,
    mdr: u8,
    /// Each 8 KiB page of the SA-1's own reads, for its banks as they are
    /// set (not saved: remapped after a state loads).
    pages: [u32; 2048],
}
state!(ChipBus {
    regs,
    iram,
    clocks,
    h,
    v,
    lines,
    latch_h,
    latch_v,
    host_flags,
    flags,
    dma,
    conversion,
    conversion_line,
    result,
    overflow,
    math_until,
    math_result,
    math_overflow,
    bit,
    mdr
});

/// A page of the SA-1's own reads that is decoded at each read: I-RAM,
/// registers, bitmap BW-RAM and open bus.
const DECODED: u32 = 1 << 31;
/// A page of BW-RAM read as bytes, from this offset; others are ROM.
const BW_RAM: u32 = 1 << 30;

struct View<'a> {
    bus: &'a mut ChipBus,
    rom: &'a [u8],
    ram: &'a mut [u8],
}

impl Sa1 {
    pub fn new(pal: bool) -> Self {
        let mut regs = [0; 96];
        regs[0] = 0x20;
        regs[0x20..0x24].copy_from_slice(&[0, 1, 2, 3]);
        regs[0x28] = 15;
        Self {
            cpu: cpu::Cpu::new(),
            bus: ChipBus {
                regs,
                iram: [0; 2048],
                clocks: 0,
                h: 0,
                v: 0,
                lines: if pal { 312 } else { 262 },
                latch_h: 0,
                latch_v: 0,
                host_flags: 0,
                flags: 0,
                dma: false,
                conversion: false,
                conversion_line: 0,
                result: 0,
                overflow: false,
                math_until: 0,
                math_result: 0,
                math_overflow: false,
                bit: 0,
                mdr: 0,
                pages: [DECODED; 2048],
            },
            poll: Poll::new(),
        }
    }

    /// Maps the SA-1's pages for its banks (when the ROM is known and after
    /// a state loads; register writes remap them themselves).
    pub fn map_pages(&mut self, rom: &[u8]) {
        self.bus.map_pages(rom, |_| true);
        self.poll = Poll::new();
    }

    /// Parked in a polling loop (see `Poll`).
    #[inline]
    pub fn parked(&self) -> bool {
        self.poll.period != 0
    }


    pub fn valid(&self) -> bool {
        self.cpu.valid_state()
            && self.bus.h < 2048
            && self.bus.h & 1 == 0
            && self.bus.v < 512
            && matches!(self.bus.lines, 262 | 312)
            && self.bus.latch_h < 512
            && self.bus.latch_v < 512
            && self.bus.host_flags & !0xa0 == 0
            && self.bus.flags & 15 == 0
            && self.bus.conversion_line < 16
            && self.bus.bit < 8
            && self.bus.result < 1 << 40
            && self.bus.math_result < 1 << 40
    }

    pub fn run_until(&mut self, target: u64, rom: &[u8], ram: &mut [u8]) {
        let mut view = View {
            bus: &mut self.bus,
            rom,
            ram,
        };
        let (cpu, poll) = (&mut self.cpu, &mut self.poll);
        if poll.period != 0 {
            poll.skip_turns(cpu, &mut view, target);
        }
        while view.bus.clocks < target {
            if view.bus.dma {
                view.dma_byte();
                poll.steps = u32::MAX / 2;
                continue;
            }
            if view.bus.regs[0] & 0x60 != 0 || cpu.stopped {
                view.bus.tick(2);
                poll.steps = u32::MAX / 2;
                continue;
            }
            // CCNT requests are level-sensitive until acknowledged; timer
            // and DMA requests use their respective enable bits.
            let ack = view.bus.regs[0x0b];
            let nmi = view.bus.regs[0] & 0x10 != 0 && ack & 0x10 == 0;
            let irq =
                (view.bus.flags & view.bus.regs[0x0a] & 0x60 | view.bus.regs[0] & 0x80) & !ack != 0;
            if nmi {
                view.bus.flags |= 0x10;
                view.bus.regs[0x0b] |= 0x10;
                cpu.interrupt(&mut view, 0xffea);
                poll.steps = u32::MAX / 2;
            } else if irq {
                cpu.waiting = false;
                if cpu.r.p & cpu::I == 0 {
                    view.bus.flags |= view.bus.regs[0] & !ack & 0x80;
                    cpu.interrupt(&mut view, 0xffee);
                } else {
                    cpu.step(&mut view);
                }
                poll.steps = u32::MAX / 2;
            } else {
                if Poll::pc(cpu) == poll.head {
                    poll.visit_head(cpu, &view);
                }
                poll.steps = poll.steps.saturating_add(1);
                cpu.step(&mut view);
            }
        }
        poll.find(cpu, &view);
    }

    pub fn irq(&self) -> bool {
        self.bus.host_flags & self.bus.regs[1] & !self.bus.regs[2] & 0xa0 != 0
    }

    /// Running can raise the CPU's IRQ only with SIE letting one through,
    /// and not while parked.
    #[inline]
    pub fn may_interrupt(&self) -> bool {
        self.bus.regs[1] & 0xa0 != 0 && !self.parked()
    }

    pub fn read(&self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        let b = &self.bus;
        if addr & 0x40fe00 == 0x002200 {
            return (addr as u16 == 0x2300).then_some(b.host_flags | (b.regs[9] & 0x5f));
        }
        if addr & 0x40f800 == 0x003000 {
            return Some(b.iram[addr as usize & 2047]);
        }
        if let Some(offset) = b.host_bw_address(addr) {
            return Some(b.ram_read(ram, offset));
        }
        b.rom_read(addr, rom, true)
    }

    pub fn read_cpu(&mut self, addr: u32, rom: &[u8], ram: &mut [u8]) -> Option<u8> {
        if self.bus.conversion
            && let Some(offset) = self.bus.host_bw_address(addr)
        {
            let mut view = View {
                bus: &mut self.bus,
                rom,
                ram,
            };
            return Some(view.conversion_read(offset));
        }
        self.read(addr, rom, ram)
    }

    pub fn write(&mut self, addr: u32, value: u8, rom: &[u8], ram: &mut [u8]) {
        // What the loop reads may change: only a turn after this can park it.
        self.poll.period = 0;
        self.poll.steps = u32::MAX / 2;
        if addr & 0x40fe00 == 0x002200 {
            let index = (addr & 0xffff).wrapping_sub(0x2200) as usize;
            if index >= 96 {
                return;
            }
            if index == 0 && self.bus.regs[0] & 0x20 != 0 && value & 0x20 == 0 {
                self.cpu = cpu::Cpu::new();
                self.cpu.r.pc = self.bus.word(3);
                self.bus.regs[0x2a] = 0;
            }
            View {
                bus: &mut self.bus,
                rom,
                ram,
            }
            .io_write(index, value, true);
        } else if addr & 0x40f800 == 0x003000 {
            let offset = addr as usize & 2047;
            if self.bus.regs[0x29] & (1 << (offset >> 8)) != 0 {
                self.bus.iram[offset] = value;
            }
        } else if let Some(offset) = self.bus.host_bw_address(addr) {
            self.bus.ram_write(ram, offset, value, false);
        }
    }
}

impl ChipBus {
    fn word(&self, index: usize) -> u16 {
        u16::from_le_bytes([self.regs[index], self.regs[index + 1]])
    }
    fn long(&self, index: usize) -> u32 {
        u32::from(self.word(index)) | u32::from(self.regs[index + 2]) << 16
    }
    fn set_word(&mut self, index: usize, value: u16) {
        self.regs[index..index + 2].copy_from_slice(&value.to_le_bytes());
    }
    fn set_long(&mut self, index: usize, value: u32) {
        self.regs[index..index + 3].copy_from_slice(&value.to_le_bytes()[..3]);
    }
    fn raise(&mut self, mask: u8) {
        self.flags |= mask;
        self.regs[0x0b] &= !(self.regs[0x0a] & mask);
    }
    fn raise_host(&mut self, mask: u8) {
        self.host_flags |= mask;
        self.regs[2] &= !(self.regs[1] & mask);
    }
    /// Within a line, with no timer and no product pending, the counter only
    /// moves on; the rest is `tick_lines`.
    #[inline]
    fn tick(&mut self, clocks: u32) {
        let width = if self.regs[0x10] & 0x80 != 0 { 2048 } else { 1364 };
        let steps = clocks & !1;
        if self.regs[0x10] & 3 == 0 && self.math_until == 0 && u32::from(self.h) + steps < width {
            self.clocks += u64::from(steps);
            self.h += steps as u16;
        } else {
            self.tick_lines(clocks);
        }
    }
    #[inline(never)]
    fn tick_lines(&mut self, clocks: u32) {
        if self.regs[0x10] & 3 == 0 {
            self.advance(clocks / 2);
        } else {
            self.tick_timer(clocks);
        }
        if self.math_until != 0 && self.clocks >= self.math_until {
            self.result = self.math_result;
            self.overflow = self.math_overflow;
            self.math_until = 0;
        }
    }
    /// The H/V counters `steps` steps of two clocks on, with no timer to
    /// match: as `tick_timer` counts them, a step at a time, but by lines.
    fn advance(&mut self, mut steps: u32) {
        let linear = self.regs[0x10] & 0x80 != 0;
        let width = if linear { 2048 } else { 1364 };
        self.clocks += u64::from(steps) * 2;
        while steps != 0 {
            // The step that reaches the line's end starts the next line.
            let to_end = if self.h + 2 >= width { 1 } else { u32::from(width - self.h).div_ceil(2) };
            if steps < to_end {
                self.h += steps as u16 * 2;
                return;
            }
            steps -= to_end;
            self.h = 0;
            self.v += 1;
            if self.v >= if linear { 512 } else { self.lines } {
                self.v = 0;
            }
        }
    }
    fn tick_timer(&mut self, clocks: u32) {
        for _ in 0..clocks / 2 {
            self.clocks += 2;
            self.h += 2;
            let linear = self.regs[0x10] & 0x80 != 0;
            if self.h >= if linear { 2048 } else { 1364 } {
                self.h = 0;
                self.v += 1;
                if self.v >= if linear { 512 } else { self.lines } {
                    self.v = 0;
                }
            }
            let hit = match self.regs[0x10] & 3 {
                1 => self.h == (self.word(0x12) & 511) * 4,
                2 => self.h == 0 && self.v == self.word(0x14) & 511,
                3 => self.h == (self.word(0x12) & 511) * 4 && self.v == self.word(0x14) & 511,
                _ => false,
            };
            if hit {
                self.raise(0x40);
            }
        }
    }

    fn rom_read(&self, addr: u32, rom: &[u8], host: bool) -> Option<u8> {
        let lo = addr & 0x408000 == 0x008000;
        if !lo && addr & 0xc00000 != 0xc00000 {
            return None;
        }
        if host {
            match addr {
                0xffea..=0xffeb if self.regs[9] & 0x10 != 0 => {
                    return Some(self.regs[0x0c + (addr as usize & 1)]);
                }
                0xffee..=0xffef if self.regs[9] & 0x40 != 0 => {
                    return Some(self.regs[0x0e + (addr as usize & 1)]);
                }
                _ => {}
            }
        }
        let index = if lo {
            ((addr & 0x800000) >> 2) | ((addr & 0x3f0000) >> 1) | (addr & 0x7fff)
        } else {
            addr & 0x3fffff
        };
        Some(self.mapped_rom(index, lo, rom))
    }

    fn mapped_rom(&self, index: u32, lo: bool, rom: &[u8]) -> u8 {
        rom[mirror(self.mapped_index(index, lo) as usize, rom.len())]
    }

    fn mapped_index(&self, index: u32, lo: bool) -> u32 {
        let bank = self.regs[0x20 + (index >> 20) as usize];
        if !lo || bank & 0x80 != 0 {
            (u32::from(bank & 7) << 20) | (index & 0xfffff)
        } else {
            index
        }
    }

    /// The pages `filter` picks (by address), as `View::read` decodes them.
    fn map_pages(&mut self, rom: &[u8], filter: impl Fn(u32) -> bool) {
        for page in 0..2048 {
            let addr = (page as u32) << 13;
            if filter(addr) {
                self.pages[page] = self.page(addr, rom);
            }
        }
    }

    fn page(&self, addr: u32, rom: &[u8]) -> u32 {
        if addr & 0x400000 == 0 && addr & 0xffff < 0x6000 {
            return DECODED;
        }
        if let Some((offset, bitmap)) = self.bw_address(addr) {
            return if bitmap { DECODED } else { BW_RAM | offset };
        }
        let lo = addr & 0x408000 == 0x008000;
        if !lo && addr & 0xc00000 != 0xc00000 {
            return DECODED;
        }
        let index = if lo {
            ((addr & 0x800000) >> 2) | ((addr & 0x3f0000) >> 1) | (addr & 0x7fff)
        } else {
            addr & 0x3fffff
        };
        let index = self.mapped_index(index, lo) as usize;
        let base = mirror(index, rom.len());
        // A page whose mirror is not one run of ROM is decoded each time.
        if rom.is_empty() || mirror(index + 8191, rom.len()) != base + 8191 {
            return DECODED;
        }
        base as u32
    }

    fn dma_rom_read(&self, addr: u32, rom: &[u8]) -> u8 {
        // DMA selects the ROM device directly, including addresses which
        // would select IRAM/IO/BW-RAM when used by the CPU. LoROM source
        // addresses still receive the usual Super MMC translation.
        if addr & 0x408000 == 0x008000 {
            self.rom_read(addr, rom, false).unwrap()
        } else {
            self.mapped_rom(addr & 0x3fffff, addr < 0x400000, rom)
        }
    }

    fn host_bw_address(&self, addr: u32) -> Option<u32> {
        if addr & 0x40e000 == 0x006000 {
            Some(u32::from(self.regs[0x24] & 31) * 8192 + (addr & 8191))
        } else if addr & 0xf00000 == 0x400000 {
            Some(addr & 0x3ffff)
        } else {
            None
        }
    }
    fn ram_read(&self, ram: &[u8], offset: u32) -> u8 {
        if ram.is_empty() {
            0xff
        } else {
            ram[offset as usize % ram.len()]
        }
    }
    fn ram_write(&self, ram: &mut [u8], offset: u32, value: u8, bypass: bool) {
        if ram.is_empty() {
            return;
        }
        if !bypass
            && (self.regs[0x26] | self.regs[0x27]) & 0x80 == 0
            && offset & 0x3ffff < 0x100 << (self.regs[0x28] & 15)
        {
            return;
        }
        let len = ram.len();
        ram[offset as usize % len] = value;
    }
    fn bw_address(&self, addr: u32) -> Option<(u32, bool)> {
        if addr & 0x40e000 == 0x006000 {
            let bitmap = self.regs[0x25] & 0x80 != 0;
            let block = self.regs[0x25] & if bitmap { 127 } else { 31 };
            Some((u32::from(block) * 8192 + (addr & 8191), bitmap))
        } else if addr & 0xe00000 == 0x400000 {
            Some((addr & 0x3ffff, false))
        } else if addr & 0xf00000 == 0x600000 {
            Some((addr & 0xfffff, true))
        } else {
            None
        }
    }
    fn pixel(&self, offset: u32) -> (u32, u32, u8) {
        if self.regs[0x3f] & 0x80 != 0 {
            (offset >> 2, (offset & 3) * 2, 3)
        } else {
            (offset >> 1, (offset & 1) * 4, 15)
        }
    }
    fn advance_bits(&mut self) {
        let count = self.regs[0x58] & 15;
        let bit = self.bit + if count == 0 { 16 } else { count };
        self.set_long(0x59, self.long(0x59).wrapping_add(u32::from(bit >> 3)));
        self.bit = bit & 7;
    }
    fn math_start(&mut self) {
        let a = i32::from(self.word(0x51) as i16);
        let b = self.word(0x53);
        let accumulate = self.regs[0x50] & 2 != 0;
        let product = a * i32::from(b as i16);
        self.math_overflow = self.overflow;
        self.math_result = if accumulate {
            let sum = self.result.wrapping_add(product as u64);
            self.math_overflow = sum >> 40 != 0;
            sum & ((1 << 40) - 1)
        } else if self.regs[0x50] & 1 == 0 {
            u64::from(product as u32)
        } else {
            self.set_word(0x51, 0);
            if b == 0 {
                0
            } else {
                let remainder = a.rem_euclid(i32::from(b));
                u64::from(((a - remainder) / i32::from(b)) as u16) | (remainder as u64) << 16
            }
        };
        self.set_word(0x53, 0);
        self.math_until = self.clocks + if accumulate { 12 } else { 10 };
    }
}

impl View<'_> {
    fn memory_read(&self, addr: u32) -> u8 {
        let b = &self.bus;
        if addr & 0x40f800 == 0 || addr & 0x40f800 == 0x003000 {
            b.iram[addr as usize & 2047]
        } else if let Some((offset, bitmap)) = b.bw_address(addr) {
            if bitmap {
                let (byte, shift, mask) = b.pixel(offset);
                (b.ram_read(self.ram, byte) >> shift) & mask
            } else {
                b.ram_read(self.ram, offset)
            }
        } else {
            b.rom_read(addr, self.rom, false).unwrap_or(0xff)
        }
    }
    fn io_read(&mut self, addr: u16) -> u8 {
        match addr {
            0x2301 => self.bus.flags | (self.bus.regs[0] & 15),
            0x2302 => {
                self.bus.latch_h = self.bus.h >> 2;
                self.bus.latch_v = self.bus.v;
                self.bus.latch_h as u8
            }
            0x2303 => (self.bus.latch_h >> 8) as u8,
            0x2304 => self.bus.latch_v as u8,
            0x2305 => (self.bus.latch_v >> 8) as u8,
            0x2306..=0x230a => (self.bus.result >> ((addr - 0x2306) * 8)) as u8,
            0x230b => u8::from(self.bus.overflow) << 7,
            0x230c | 0x230d => {
                let address = self.bus.long(0x59);
                let mut word = 0;
                for byte in 0..3 {
                    word |= u32::from(self.memory_read((address + byte) & 0xffffff)) << (byte * 8);
                }
                let result = (word >> (u32::from(self.bus.bit) + u32::from(addr & 1) * 8)) as u8;
                if addr == 0x230d && self.bus.regs[0x58] & 0x80 != 0 {
                    self.bus.advance_bits();
                }
                result
            }
            _ => 0xff,
        }
    }
    fn io_write(&mut self, index: usize, value: u8, host: bool) {
        let allowed = if host {
            matches!(index, 0..=8 | 0x20..=0x24 | 0x26 | 0x28..=0x29 | 0x31..=0x37)
        } else {
            matches!(index, 9..=0x15 | 0x25 | 0x27 | 0x2a | 0x30..=0x39
                | 0x3f..=0x54 | 0x58..=0x5b)
        };
        if !allowed {
            return;
        }
        let old = self.bus.regs[index];
        self.bus.regs[index] = value;
        if old != value {
            match index {
                0x20..=0x23 => self.bus.map_pages(self.rom, |_| true),
                0x25 => self.bus.map_pages(self.rom, |addr| addr & 0x40e000 == 0x006000),
                _ => {}
            }
        }
        match index {
            0 => {
                if value & 0x80 != 0 {
                    self.bus.raise(0x80);
                }
                if value & 0x10 != 0 {
                    self.bus.raise(0x10);
                }
            }
            1 => self.bus.regs[2] &= !(value & !old & self.bus.host_flags),
            2 => self.bus.host_flags &= !(value & 0xa0),
            9 => {
                if value & 0x80 != 0 {
                    self.bus.raise_host(0x80);
                }
            }
            0x0a => self.bus.regs[0x0b] &= !(value & !old & self.bus.flags),
            0x0b => self.bus.flags &= !(value & 0xf0),
            0x11 => {
                self.bus.h = 0;
                self.bus.v = 0;
            }
            0x30 => {
                if value & 0x80 == 0 {
                    self.bus.conversion_line = 0;
                }
            }
            0x31 => {
                if value & 0x80 != 0 {
                    self.bus.conversion = false;
                }
            }
            0x36 | 0x37 if self.bus.regs[0x30] & 0x80 != 0 => {
                let control = self.bus.regs[0x30];
                if index == 0x36 && control & 0x30 == 0x30 {
                    self.bus.conversion = true;
                    self.bus.raise_host(0x20);
                } else if control & 0x20 == 0 && index == if control & 4 == 0 { 0x36 } else { 0x37 }
                {
                    self.bus.dma = true;
                }
            }
            0x47 | 0x4f if self.bus.regs[0x30] & 0xb0 == 0xa0 => self.convert_line(),
            0x50 => {
                if value & 2 != 0 {
                    self.bus.result = 0;
                }
            }
            0x54 => self.bus.math_start(),
            0x58 => {
                if value & 0x80 == 0 {
                    self.bus.advance_bits();
                }
            }
            0x5b => self.bus.bit = 0,
            _ => {}
        }
    }
    fn dma_byte(&mut self) {
        let count = self.bus.word(0x38);
        if count == 0 {
            self.bus.dma = false;
            self.bus.set_word(0x38, 0xffff);
            self.bus.raise(0x20);
            return;
        }
        let source = self.bus.long(0x32);
        let target = self.bus.long(0x35);
        let control = self.bus.regs[0x30];
        let dest_bw = control & 4 != 0;
        let source_device = control & 3;
        self.bus
            .tick(if source_device == 0 && !dest_bw { 2 } else { 4 });
        let data = match source_device {
            0 => self.bus.dma_rom_read(source, self.rom),
            1 => self.bus.ram_read(self.ram, source),
            2 => self.bus.iram[source as usize & 2047],
            _ => self.bus.mdr,
        };
        if matches!((source_device, dest_bw), (0, _) | (1, false) | (2, true)) {
            if dest_bw {
                self.bus.ram_write(self.ram, target, data, true);
            } else {
                self.bus.iram[target as usize & 2047] = data;
            }
        }
        self.bus.set_long(0x32, source.wrapping_add(1));
        self.bus.set_long(0x35, target.wrapping_add(1));
        self.bus.set_word(0x38, count - 1);
    }

    fn bpp(&self) -> usize {
        8 >> (self.bus.regs[0x31] & 3).min(2)
    }
    fn plane_address(base: usize, plane: usize) -> usize {
        (base + (plane / 2) * 16 + (plane & 1)) & 2047
    }
    fn convert_line(&mut self) {
        let line = usize::from(self.bus.conversion_line);
        let bytes = self.bpp() * 8;
        let base = (self.bus.long(0x35) as usize & 2047 & !(bytes * 2 - 1))
            + (line / 8) * bytes
            + (line & 7) * 2;
        for plane in 0..self.bpp() {
            let mut out = 0;
            for pixel in 0..8 {
                out |= ((self.bus.regs[0x40 + (line & 1) * 8 + pixel] >> plane) & 1) << (7 - pixel);
            }
            self.bus.iram[Self::plane_address(base, plane)] = out;
        }
        self.bus.conversion_line = (self.bus.conversion_line + 1) & 15;
    }
    fn conversion_read(&mut self, address: u32) -> u8 {
        let bpp = self.bpp();
        let bytes = bpp * 8;
        let source = self.bus.long(0x32);
        let target = self.bus.long(0x35) as usize & 2047;
        if address as usize & (bytes - 1) == 0 && !self.ram.is_empty() {
            let tiles_wide = 1 << ((self.bus.regs[0x31] >> 2) & 7).min(5);
            let tile = (address.wrapping_sub(source) as usize % self.ram.len()) / bytes;
            let first = source as usize
                + tile / tiles_wide * 8 * tiles_wide * bpp
                + tile % tiles_wide * bpp;
            for row in 0..8 {
                let mut packed = 0u64;
                for byte in 0..bpp {
                    packed |= u64::from(
                        self.ram[(first + row * tiles_wide * bpp + byte) % self.ram.len()],
                    ) << (byte * 8);
                }
                for plane in 0..bpp {
                    let mut out = 0;
                    for pixel in 0..8 {
                        out |= (((packed >> (pixel * bpp + plane)) & 1) as u8) << (7 - pixel);
                    }
                    self.bus.iram[Self::plane_address(target + row * 2, plane)] = out;
                }
            }
        }
        self.bus.iram[(target + (address as usize & (bytes - 1))) & 2047]
    }
}

impl cpu::Bus for View<'_> {
    fn read(&mut self, addr: u32) -> u8 {
        let page = self.bus.pages[(addr >> 13) as usize & 2047];
        let value = if page & DECODED == 0 {
            let offset = addr & 8191;
            if page & BW_RAM != 0 {
                self.bus.tick(4);
                self.bus.ram_read(self.ram, (page & !BW_RAM) + offset)
            } else {
                self.bus.tick(2);
                self.rom[(page + offset) as usize]
            }
        } else {
            self.bus.tick(if self.bus.bw_address(addr).is_some() {
                4
            } else {
                2
            });
            if addr & 0x40fe00 == 0x002200 {
                self.io_read(addr as u16)
            } else {
                self.memory_read(addr)
            }
        };
        self.bus.mdr = value;
        value
    }
    fn write(&mut self, addr: u32, value: u8) {
        self.bus.tick(if self.bus.bw_address(addr).is_some() {
            4
        } else {
            2
        });
        self.bus.mdr = value;
        if addr & 0x40fe00 == 0x002200 {
            let index = (addr & 0xffff).wrapping_sub(0x2200) as usize;
            if index < 96 {
                self.io_write(index, value, false);
            }
        } else if addr & 0x40f800 == 0 || addr & 0x40f800 == 0x003000 {
            let offset = addr as usize & 2047;
            if self.bus.regs[0x2a] & (1 << (offset >> 8)) != 0 {
                self.bus.iram[offset] = value;
            }
        } else if let Some((offset, bitmap)) = self.bus.bw_address(addr) {
            if bitmap {
                let (byte, shift, mask) = self.bus.pixel(offset);
                let data =
                    self.bus.ram_read(self.ram, byte) & !(mask << shift) | (value & mask) << shift;
                self.bus.ram_write(self.ram, byte, data, true);
            } else {
                self.bus.ram_write(self.ram, offset, value, false);
            }
        }
    }
    fn idle(&mut self) {
        self.bus.tick(2);
    }
    fn vector(&mut self, addr: u16, hardware: bool) -> u16 {
        if hardware {
            self.bus.word(if addr == 0xffea { 5 } else { 7 })
        } else {
            u16::from(self.read(u32::from(addr)))
                | u16::from(self.read(u32::from(addr.wrapping_add(1)))) << 8
        }
    }
}

#[cfg(test)]
#[path = "sa1_tests.rs"]
mod tests;
