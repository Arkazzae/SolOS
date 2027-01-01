//! Capcom Cx4: a Hitachi HG51B169 that runs its program from the cartridge
//! ROM through a two-page instruction cache, with 3 KiB of data RAM, a data
//! ROM of maths tables, DMA from ROM and byte reads of the SNES bus.
//! Instruction semantics, the cache and the I/O ports follow bsnes' HG51B
//! and HitachiDSP (1 cycle an instruction, 1 + wait states a ROM byte, at
//! 20 MHz); the chip's real timing is unknown (fullsnes). The data ROM is
//! computed from the formulas fullsnes gives for its six tables.

use crate::cart::mirror;
use savestate::state;
use std::sync::OnceLock;

const CLOCK_HZ: u64 = 20_000_000;

/// The data ROM: 1/x, square root, sine, arc sine, tangent and cosine
/// tables (fullsnes "CX4ROM"), unsigned 24-bit. Each value lies at least
/// 0.0006 from an integer step except tan 45° (exactly 10000h), so the
/// floor below is exact whatever the last bit of the maths library.
fn data_rom() -> &'static [u32; 1024] {
    static TABLE: OnceLock<[u32; 1024]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 1024];
        let step = |v: f64| ((v + 1e-6).floor() as u32).min(0xff_ffff);
        let angle = |n: usize| n as f64 * std::f64::consts::PI / 256.0;
        for n in 0..256 {
            table[n] = if n == 0 { 0xff_ffff } else { 0x80_0000 / n as u32 };
            table[0x100 + n] = step(f64::from(0x10_0000) * (n as f64).sqrt());
        }
        for n in 0..128 {
            table[0x200 + n] = step(f64::from(0x100_0000) * angle(n).sin());
            table[0x280 + n] = step(f64::from(0x80_0000) / std::f64::consts::FRAC_PI_2 * (n as f64 / 128.0).asin());
            table[0x300 + n] = step(f64::from(0x1_0000) * angle(n).tan());
            table[0x380 + n] = step(f64::from(0x100_0000) * angle(n).cos());
        }
        table
    })
}

#[cfg(all(target_arch = "arm", target_os = "linux", target_abi = "eabihf", target_endian = "little"))]
#[path = "cx4_arm.rs"]
mod arm;

#[derive(Clone)]
struct Page {
    words: [u16; 256],
    #[cfg(all(target_arch = "arm", target_os = "linux", target_abi = "eabihf", target_endian = "little"))]
    native: arm::Slot,
}

impl Page {
    fn new() -> Self {
        Self {
            words: [0; 256],
            #[cfg(all(target_arch = "arm", target_os = "linux", target_abi = "eabihf", target_endian = "little"))]
            native: arm::Slot::default(),
        }
    }

    fn changed(&mut self) {
        #[cfg(all(target_arch = "arm", target_os = "linux", target_abi = "eabihf", target_endian = "little"))]
        self.native.invalidate();
    }
}

impl savestate::State for Page {
    fn save(&self, out: &mut Vec<u8>) {
        self.words.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.changed();
        self.words.load(input)
    }
}

#[derive(Clone)]
#[cfg_attr(all(target_arch = "arm", target_os = "linux", target_abi = "eabihf", target_endian = "little"), repr(C))]
pub(crate) struct Cx4 {
    // HG51B registers. pb/p are 15 bits, the rest 24 unless noted.
    pb: u16,
    pc: u8,
    n: bool,
    z: bool,
    c: bool,
    v: bool,
    i: bool,
    a: u32,
    p: u16,
    /// 48-bit product.
    mul: u64,
    mdr: u32,
    rom: u32,
    ram: u32,
    mar: u32,
    dpr: u32,
    gpr: [u32; 16],
    stack: [u32; 8],
    data_ram: [u8; 3072],
    program: [Page; 2],
    // I/O.
    lock: bool,
    halt: bool,
    /// Port 7F51: true masks the IRQ at halt.
    irq_masked: bool,
    /// The CPU's IRQ line, raised at halt; port 7F5E clears `i` but not this.
    irq_line: bool,
    rom_mode: bool,
    vector: [u8; 32],
    wait_rom: u8,
    wait_ram: u8,
    suspend: bool,
    suspend_cycles: u8,
    cache_load: bool,
    cache_page: u8,
    cache_preload: bool,
    cache_lock: [bool; 2],
    cache_address: [u32; 2],
    cache_base: u32,
    cache_pb: u16,
    cache_pc: u8,
    dma: bool,
    dma_source: u32,
    dma_target: u32,
    dma_length: u16,
    bus: bool,
    bus_reading: bool,
    bus_writing: bool,
    bus_pending: u8,
    bus_address: u32,
    /// The master clock reached (a halted chip's moves without dividing) and
    /// the 20 MHz cycles run. Master clock `base` is exactly `base_q` cycles
    /// and `base_r`/master_hz of one: moving it by the few clocks of a CPU
    /// step takes one 32-bit division, where a 64-bit one is a library call
    /// on the console's 32-bit ARM.
    clocks: u64,
    cycles: u64,
    base: u64,
    base_q: u64,
    base_r: u32,
    master_hz: u64,
    /// The ROM offset of each 8 KiB page of the CPU's ROM reads, or
    /// NOT_ROM: the board's fixed wiring, so not saved.
    pages: Box<[u32; 2048]>,
    /// The cycles a run has still to go (not saved): `step` takes from it in
    /// 32 bits, and `run_until` adds what it took to `cycles` at the end.
    left: i32,
    /// The bank or cache page may have moved (not saved): a jump, a return
    /// or the program running off a page. Only then is the page looked up.
    moved: bool,
}

const NOT_ROM: u32 = u32::MAX;

state!(Cx4 {
    pb,
    pc,
    n,
    z,
    c,
    v,
    i,
    a,
    p,
    mul,
    mdr,
    rom,
    ram,
    mar,
    dpr,
    gpr,
    stack,
    program,
    data_ram,
    lock,
    halt,
    irq_masked,
    irq_line,
    rom_mode,
    vector,
    wait_rom,
    wait_ram,
    suspend,
    suspend_cycles,
    cache_load,
    cache_page,
    cache_preload,
    cache_lock,
    cache_address,
    cache_base,
    cache_pb,
    cache_pc,
    dma,
    dma_source,
    dma_target,
    dma_length,
    bus,
    bus_reading,
    bus_writing,
    bus_pending,
    bus_address,
    clocks,
    cycles,
    base,
    base_q,
    base_r
});

/// The instruction a word's top byte (bits 10-15 and the field in 8-9) is:
/// a match on it is one indexed jump.
#[derive(Clone, Copy)]
enum Op {
    Nop,
    Jmp,
    Jz,
    Jc,
    Jn,
    Jv,
    Wait,
    Skip,
    Call,
    Callz,
    Callc,
    Calln,
    Callv,
    Ret,
    IncMar,
    CmpR,
    CmpI,
    CmprR,
    CmprI,
    Sext8,
    Sext16,
    LdA,
    LdMdr,
    LdMar,
    LdP,
    LdiA,
    LdiMdr,
    LdiMar,
    LdiP,
    RdRamA,
    RdRamI,
    RdRomA,
    RdRomI,
    LdPl,
    LdPh,
    AddR,
    AddI,
    SubR,
    SubI,
    SubrR,
    SubrI,
    MulR,
    MulI,
    XnorR,
    XnorI,
    XorR,
    XorI,
    AndR,
    AndI,
    OrR,
    OrI,
    ShrR,
    ShrI,
    AsrR,
    AsrI,
    RorR,
    RorI,
    ShlR,
    ShlI,
    StA,
    StMdr,
    WrRamA,
    WrRamI,
    Swap,
    Clear,
    Halt,
}

const OPS: [Op; 256] = {
    let mut ops = [Op::Nop; 256];
    let mut top = 0;
    while top < 256 {
        let sub = top & 3;
        ops[top] = match top >> 2 {
            0x02 => Op::Jmp,
            0x03 => Op::Jz,
            0x04 => Op::Jc,
            0x05 => Op::Jn,
            0x06 => Op::Jv,
            0x07 => Op::Wait,
            0x09 => Op::Skip,
            0x0a => Op::Call,
            0x0b => Op::Callz,
            0x0c => Op::Callc,
            0x0d => Op::Calln,
            0x0e => Op::Callv,
            0x0f => Op::Ret,
            0x10 => Op::IncMar,
            0x12 => Op::CmpR,
            0x13 => Op::CmpI,
            0x14 => Op::CmprR,
            0x15 => Op::CmprI,
            0x16 if sub == 1 => Op::Sext8,
            0x16 if sub == 2 => Op::Sext16,
            0x18 => [Op::LdA, Op::LdMdr, Op::LdMar, Op::LdP][sub],
            0x19 => [Op::LdiA, Op::LdiMdr, Op::LdiMar, Op::LdiP][sub],
            0x1a if sub < 3 => Op::RdRamA,
            0x1b if sub < 3 => Op::RdRamI,
            0x1c => Op::RdRomA,
            0x1d => Op::RdRomI,
            0x1f if sub == 0 => Op::LdPl,
            0x1f if sub == 1 => Op::LdPh,
            0x20 => Op::AddR,
            0x21 => Op::AddI,
            0x22 => Op::SubR,
            0x23 => Op::SubI,
            0x24 => Op::SubrR,
            0x25 => Op::SubrI,
            0x26 => Op::MulR,
            0x27 => Op::MulI,
            0x28 => Op::XnorR,
            0x29 => Op::XnorI,
            0x2a => Op::XorR,
            0x2b => Op::XorI,
            0x2c => Op::AndR,
            0x2d => Op::AndI,
            0x2e => Op::OrR,
            0x2f => Op::OrI,
            0x30 => Op::ShrR,
            0x31 => Op::ShrI,
            0x32 => Op::AsrR,
            0x33 => Op::AsrI,
            0x34 => Op::RorR,
            0x35 => Op::RorI,
            0x36 => Op::ShlR,
            0x37 => Op::ShlI,
            0x38 if sub == 0 => Op::StA,
            0x38 if sub == 1 => Op::StMdr,
            0x3a if sub < 3 => Op::WrRamA,
            0x3b if sub < 3 => Op::WrRamI,
            0x3c => Op::Swap,
            0x3e => Op::Clear,
            0x3f => Op::Halt,
            _ => Op::Nop,
        };
        top += 1;
    }
    ops
};

const MASK: u32 = 0xff_ffff;
const SHIFTS: [u32; 4] = [0, 1, 8, 16];

/// The LoROM byte of a ROM address: 00-3F/80-BF:8000-FFFF and C0-FF.
fn rom_index(addr: u32) -> Option<usize> {
    (addr & 0x40_8000 == 0x00_8000 || addr & 0xc0_0000 == 0xc0_0000)
        .then_some(((addr & 0x3f_0000) >> 1 | (addr & 0x7fff)) as usize & 0x1f_ffff)
}

/// 70-77:0000-7FFF, where a board with RAM would have it (Mega Man X2 and
/// X3 have none: reads give 0, not open bus).
fn is_ram(addr: u32) -> bool {
    addr & 0xf8_8000 == 0x70_0000
}

/// Data RAM: 00-3F/80-BF:6000-6BFF, mirrored at 7000-7BFF.
fn data_ram_index(addr: u32) -> Option<usize> {
    (addr & 0x40_e000 == 0x00_6000 && addr & 0x0c00 != 0x0c00).then_some(addr as usize & 0xfff)
}

/// I/O: 00-3F/80-BF:6C00-6FFF and 7C00-7FFF, seen as 7C00-7FFF.
fn io_port(addr: u32) -> Option<u16> {
    (addr & 0x40_ec00 == 0x00_6c00).then_some(0x7c00 | (addr & 0x3ff) as u16)
}

impl Cx4 {
    pub fn new(pal: bool) -> Self {
        Self {
            pb: 0,
            pc: 0,
            n: false,
            z: false,
            c: false,
            v: false,
            i: false,
            a: 0,
            p: 0,
            mul: 0,
            mdr: 0,
            rom: 0,
            ram: 0,
            mar: 0,
            dpr: 0,
            gpr: [0; 16],
            stack: [0; 8],
            program: [Page::new(), Page::new()],
            data_ram: [0; 3072],
            lock: false,
            halt: true,
            irq_masked: false,
            irq_line: false,
            rom_mode: true,
            vector: [0; 32],
            wait_rom: 3,
            wait_ram: 3,
            suspend: false,
            suspend_cycles: 0,
            cache_load: false,
            cache_page: 0,
            cache_preload: false,
            cache_lock: [false; 2],
            cache_address: [0; 2],
            cache_base: 0,
            cache_pb: 0,
            cache_pc: 0,
            dma: false,
            dma_source: 0,
            dma_target: 0,
            dma_length: 0,
            bus: false,
            bus_reading: false,
            bus_writing: false,
            bus_pending: 0,
            bus_address: 0,
            clocks: 0,
            cycles: 0,
            base: 0,
            base_q: 0,
            base_r: 0,
            master_hz: if pal { 21_281_370 } else { 21_477_272 },
            pages: Box::new([NOT_ROM; 2048]),
            left: 0,
            moved: false,
        }
    }

    /// The CPU's ROM pages for a ROM of `rom_bytes`: whole 32 KiB banks
    /// mirror alike, so no 8 KiB page is split.
    pub fn map_pages(&mut self, rom_bytes: usize) {
        for (page, entry) in self.pages.iter_mut().enumerate() {
            *entry = match rom_index((page as u32) << 13) {
                Some(index) if rom_bytes != 0 => mirror(index, rom_bytes) as u32,
                _ => NOT_ROM,
            };
        }
    }

    pub fn valid_state(&self) -> bool {
        self.pb < 0x8000
            && self.p < 0x8000
            && self.cache_pb < 0x8000
            && self.cache_page < 2
            && self.a <= MASK
            && self.mul < 1 << 48
            && [self.mdr, self.rom, self.ram, self.mar, self.dpr, self.cache_base].iter().all(|&r| r <= MASK)
            && self.gpr.iter().all(|&r| r <= MASK)
            && self.wait_rom < 8
            && self.wait_ram < 8
            && self.stack.iter().all(|&s| s < 1 << 23)
            && self.base <= self.clocks
            && u128::from(self.base) * u128::from(CLOCK_HZ)
                == u128::from(self.base_q) * u128::from(self.master_hz) + u128::from(self.base_r)
            && u64::from(self.base_r) < self.master_hz
    }

    pub fn irq(&self) -> bool {
        self.irq_line
    }

    /// Fetching, transferring or waiting on the bus: the CPU then reads the
    /// I/O ports' vectors instead of ROM's.
    fn busy(&self) -> bool {
        self.cache_load || self.dma || self.bus_pending != 0
    }

    fn running(&self) -> bool {
        self.busy() || !self.halt
    }

    /// Halted with nothing under way: running only moves its clock.
    #[inline]
    pub fn idle(&self) -> bool {
        self.halt && !self.busy() && !self.suspend && !self.bus
    }

    /// Running can raise the CPU's IRQ only while it runs with IRQ unmasked.
    pub fn may_interrupt(&self) -> bool {
        self.running() && !self.irq_masked
    }

    /// The first cycle at or after master clock `target` (not before `base`,
    /// which moves there).
    fn cycle_at(&mut self, target: u64) -> u64 {
        let hz = self.master_hz;
        let d = target - self.base;
        if d <= 200 {
            // d × 20 MHz plus the remainder stays below 2^32.
            let x = d as u32 * CLOCK_HZ as u32 + self.base_r;
            self.base_q += u64::from(x / hz as u32);
            self.base_r = x % hz as u32;
        } else {
            let x = d % hz * CLOCK_HZ + u64::from(self.base_r);
            self.base_q += d / hz * CLOCK_HZ + x / hz;
            self.base_r = (x % hz) as u32;
        }
        self.base = target;
        self.base_q + u64::from(self.base_r != 0)
    }

    #[inline]
    pub fn pass(&mut self, target: u64) {
        self.clocks = self.clocks.max(target);
    }

    pub fn run_until(&mut self, target: u64, rom: &[u8]) {
        if target <= self.clocks {
            return;
        }
        // Halted time first, then cycles up to the target's.
        if self.base != self.clocks {
            let start = self.cycle_at(self.clocks);
            self.cycles = self.cycles.max(start);
        }
        let end = self.cycle_at(target);
        while self.cycles < end {
            let span = (end - self.cycles).min(1 << 30) as i32;
            self.left = span;
            self.run_span(rom);
            // Less than nothing left: the last instruction ran past the end.
            self.cycles += (span - self.left) as u64;
        }
        self.clocks = target;
    }

    /// Runs `left` cycles.
    fn run_span(&mut self, rom: &[u8]) {
        while self.left > 0 {
            if !self.stopped() {
                self.run_program(0, rom);
                continue;
            }
            // Halted, locked or suspended for good: only the clock moves.
            if self.idle() || !self.bus && (self.lock || self.suspend && self.suspend_cycles == 0) {
                self.left = 0;
                break;
            }
            self.main(rom);
        }
    }

    fn main(&mut self, rom: &[u8]) {
        if self.lock {
            self.step(1, rom);
        } else if self.suspend {
            if self.suspend_cycles == 0 {
                self.step(1, rom);
            } else {
                let cycles = u32::from(self.suspend_cycles);
                self.step(cycles, rom);
                self.suspend_cycles = 0;
                self.suspend = false;
            }
        } else if self.cache_load {
            self.cache(rom);
        } else if self.dma {
            self.run_dma(rom);
        } else if self.halt {
            self.step(1, rom);
        } else {
            self.run_program(self.left - 1, rom);
        }
    }

    /// Moves the clock by HG51B cycles and completes a bus access due by then.
    fn step(&mut self, cycles: u32, rom: &[u8]) {
        if self.bus {
            if u32::from(self.bus_pending) > cycles {
                self.bus_pending -= cycles as u8;
            } else {
                self.bus = false;
                self.bus_pending = 0;
                if self.bus_reading {
                    self.bus_reading = false;
                    self.mdr = u32::from(self.read(self.bus_address, rom));
                }
                if self.bus_writing {
                    self.bus_writing = false;
                    self.write(self.bus_address, self.mdr as u8);
                }
            }
        }
        self.left = self.left.wrapping_sub(cycles as i32);
    }

    fn wait(&self, addr: u32) -> u32 {
        if rom_index(addr).is_some() {
            1 + u32::from(self.wait_rom)
        } else if is_ram(addr) {
            1 + u32::from(self.wait_ram)
        } else {
            0
        }
    }

    /// The chip's own view of the cartridge.
    fn read(&self, addr: u32, rom: &[u8]) -> u8 {
        if let Some(index) = rom_index(addr) {
            rom.get(mirror(index, rom.len())).copied().unwrap_or(0)
        } else if is_ram(addr) {
            0
        } else if let Some(index) = data_ram_index(addr) {
            self.data_ram.get(index).copied().unwrap_or(0)
        } else if let Some(port) = io_port(addr) {
            self.read_io(port)
        } else {
            0
        }
    }

    fn write(&mut self, addr: u32, value: u8) {
        if rom_index(addr).is_some() || is_ram(addr) {
        } else if let Some(index) = data_ram_index(addr) {
            if index < 0xc00 {
                self.data_ram[index] = value;
            }
        } else if let Some(port) = io_port(addr) {
            self.write_io(port, value);
        }
    }

    /// The page at `pb` in one of the two cache pages, loading it into the
    /// page not locked when neither holds it. False when both are locked.
    fn cache(&mut self, rom: &[u8]) -> bool {
        let address = (self.cache_base + u32::from(self.pb) * 512) & MASK;
        if !self.cache_preload {
            if self.cache_address[usize::from(self.cache_page)] == address {
                self.cache_load = false;
                return true;
            }
            self.cache_page ^= 1;
            if self.cache_address[usize::from(self.cache_page)] == address {
                self.cache_load = false;
                return true;
            }
            if self.cache_lock[usize::from(self.cache_page)] {
                self.cache_page ^= 1;
            }
            if self.cache_lock[usize::from(self.cache_page)] {
                self.cache_load = false;
                return false;
            }
        }
        self.cache_preload = false;
        let page = usize::from(self.cache_page);
        self.cache_address[page] = address;
        self.program[page].changed();
        let mut addr = address;
        for word in 0..256 {
            let mut value = 0;
            for byte in 0..2 {
                self.step(self.wait(addr), rom);
                value |= u16::from(self.read(addr, rom)) << (8 * byte);
                addr = (addr + 1) & MASK;
            }
            self.program[page].words[word] = value;
        }
        self.cache_load = false;
        true
    }

    fn run_dma(&mut self, rom: &[u8]) {
        for offset in 0..u32::from(self.dma_length) {
            let source = (self.dma_source + offset) & MASK;
            let target = (self.dma_target + offset) & MASK;
            if rom_index(source).is_some() && rom_index(target).is_some() || is_ram(source) && is_ram(target) {
                self.lock = true;
                return;
            }
            self.step(self.wait(source), rom);
            let value = self.read(source, rom);
            self.step(self.wait(target), rom);
            self.write(target, value);
        }
        self.dma = false;
    }

    fn do_halt(&mut self) {
        self.halt = true;
        if !self.irq_masked {
            self.i = true;
            self.irq_line = true;
        }
    }

    /// The next word: past the end of page 0 the program goes on in page 1
    /// at bank `p`; past the end of page 1 it halts.
    fn advance(&mut self, rom: &[u8]) {
        self.pc = self.pc.wrapping_add(1);
        if self.pc == 0 {
            self.moved = true;
            if self.cache_page == 1 {
                return self.do_halt();
            }
            self.cache_page = 1;
            if self.cache_lock[1] {
                return self.do_halt();
            }
            self.pb = self.p;
            if !self.cache(rom) {
                self.do_halt();
            }
        }
    }

    /// Halted, locked, suspended, fetching or transferring: not running the
    /// program.
    #[inline]
    fn stopped(&self) -> bool {
        self.halt || self.lock || self.suspend || self.cache_load || self.dma
    }

    /// The program, instruction after instruction, until no more than
    /// `stop` cycles are left or until it stops. The cache page is looked up
    /// again only after a jump, a return or running off a page (`moved`):
    /// nothing else moves it while the S-CPU waits for this run.
    fn run_program(&mut self, stop: i32, rom: &[u8]) {
        self.moved = true;
        while self.left > stop {
            if self.moved {
                self.moved = false;
                let page = usize::from(self.cache_page);
                let address = (self.cache_base + u32::from(self.pb) * 512) & MASK;
                if (self.cache_preload || self.cache_address[page] != address) && !self.cache(rom) {
                    return self.do_halt();
                }
            }
            // The page is 0 or 1 (valid_state).
            #[cfg(all(target_arch = "arm", target_os = "linux", target_abi = "eabihf", target_endian = "little"))]
            if !self.bus && self.left > stop {
                arm::run(self, stop);
                if self.left <= stop {
                    return;
                }
                // Native code stopped before an interpreted instruction.
            }
            let op = self.program[usize::from(self.cache_page & 1)].words[usize::from(self.pc)];
            // Read before `advance`, whose page load can complete the access.
            let bus = self.bus;
            self.advance(rom);
            if !bus {
                // No bus access to complete in the instruction's cycle (none
                // starts but by a register access in the instruction).
                self.left -= 1;
                self.instruction(op, rom);
                if self.halt {
                    return;
                }
            } else {
                self.step(1, rom);
                self.instruction(op, rom);
                // Only a bus access under way can end in a write to its own
                // ports, which could stop it otherwise than by halting.
                if self.halt || self.stopped() {
                    return;
                }
            }
        }
    }

    #[inline(never)]
    fn read_register(&mut self, reg: u16) -> u32 {
        match reg & 0x7f {
            0x01 => (self.mul >> 24) as u32 & MASK,
            0x02 => self.mul as u32 & MASK,
            0x03 => self.mdr,
            0x08 => self.rom,
            0x0c => self.ram,
            0x13 => self.mar,
            0x1c => self.dpr,
            0x20 => u32::from(self.pc),
            0x28 => u32::from(self.p),
            // A read of the bus at MAR, its byte in MDR after the wait.
            r @ (0x2e | 0x2f) => {
                self.bus = true;
                self.bus_reading = true;
                self.bus_pending = if r == 0x2e { self.wait_rom } else { self.wait_ram };
                self.bus_address = self.mar;
                0
            }
            0x50 => 0x00_0000,
            0x51 => 0xff_ffff,
            0x52 => 0x00_ff00,
            0x53 => 0xff_0000,
            0x54 => 0x00_ffff,
            0x55 => 0xff_ff00,
            0x56 => 0x80_0000,
            0x57 => 0x7f_ffff,
            0x58 => 0x00_8000,
            0x59 => 0x00_7fff,
            0x5a => 0xff_7fff,
            0x5b => 0xff_ff7f,
            0x5c => 0x01_0000,
            0x5d => 0xfe_ffff,
            0x5e => 0x00_0100,
            0x5f => 0x00_feff,
            r @ 0x60..=0x7f => self.gpr[usize::from(r & 15)],
            _ => 0,
        }
    }

    #[inline(never)]
    fn write_register(&mut self, reg: u16, value: u32) {
        let value = value & MASK;
        match reg & 0x7f {
            0x01 => self.mul = self.mul & 0xff_ffff | u64::from(value) << 24,
            0x02 => self.mul = self.mul & !0xff_ffff | u64::from(value),
            0x03 => self.mdr = value,
            0x08 => self.rom = value,
            0x0c => self.ram = value,
            0x13 => self.mar = value,
            0x1c => self.dpr = value,
            0x20 => self.pc = value as u8,
            0x28 => self.p = value as u16 & 0x7fff,
            r @ (0x2e | 0x2f) => {
                self.bus = true;
                self.bus_writing = true;
                self.bus_pending = if r == 0x2e { self.wait_rom } else { self.wait_ram };
                self.bus_address = self.mar;
            }
            r @ 0x60..=0x7f => self.gpr[usize::from(r & 15)] = value,
            _ => {}
        }
    }

    fn flags_nz(&mut self, value: u32) -> u32 {
        let value = value & MASK;
        self.n = value & 0x80_0000 != 0;
        self.z = value == 0;
        value
    }

    fn add(&mut self, x: u32, y: u32) -> u32 {
        let r = x + y;
        self.c = r > MASK;
        self.v = !(x ^ y) & (x ^ r) & 0x80_0000 != 0;
        self.flags_nz(r)
    }

    /// Carry set when nothing is borrowed.
    fn sub(&mut self, x: u32, y: u32) -> u32 {
        let r = x.wrapping_sub(y);
        self.c = x >= y;
        self.v = !(x ^ y) & (x ^ r) & 0x80_0000 != 0;
        self.flags_nz(r)
    }

    fn push(&mut self) {
        self.stack.copy_within(0..7, 1);
        self.stack[0] = u32::from(self.pb) << 8 | u32::from(self.pc);
    }

    fn pull(&mut self) {
        let top = self.stack[0];
        self.stack.copy_within(1..8, 0);
        self.stack[7] = 0;
        self.pb = (top >> 8) as u16 & 0x7fff;
        self.pc = top as u8;
        self.moved = true;
    }

    fn jump(&mut self, op: u16, call: bool, take: bool, rom: &[u8]) {
        if !take {
            return;
        }
        if call {
            self.push();
        }
        if op & 0x200 != 0 {
            self.pb = self.p;
            self.moved = true;
        }
        self.pc = op as u8;
        self.step(2, rom);
    }

    fn data_ram_address(address: u32) -> usize {
        let address = address as usize & 0xfff;
        if address >= 0xc00 { address - 0x400 } else { address }
    }

    /// A register operand: the general registers inline, the rest (with the
    /// bus reads of 2E/2F) out of line.
    #[inline(always)]
    fn reg(&mut self, reg: u16) -> u32 {
        if reg >= 0x60 { self.gpr[usize::from(reg & 15)] } else { self.read_register(reg) }
    }

    #[inline(always)]
    fn set_reg(&mut self, reg: u16, value: u32) {
        if reg >= 0x60 {
            self.gpr[usize::from(reg & 15)] = value & MASK;
        } else {
            self.write_register(reg, value);
        }
    }

    /// A, shifted left by the instruction's bits 8-9 (0, 1, 8 or 16).
    #[inline(always)]
    fn shifted(&self, op: u16) -> u32 {
        (self.a << SHIFTS[usize::from(op >> 8 & 3)]) & MASK
    }

    #[inline(always)]
    fn instruction(&mut self, op: u16, rom: &[u8]) {
        let reg = op & 0x7f;
        let imm = u32::from(op & 0xff);
        let byte = usize::from(op >> 8 & 3);
        match OPS[usize::from(op >> 8)] {
            // NOP and the opcodes nothing uses.
            Op::Nop => {}
            Op::Jmp => self.jump(op, false, true, rom),
            Op::Jz => self.jump(op, false, self.z, rom),
            Op::Jc => self.jump(op, false, self.c, rom),
            Op::Jn => self.jump(op, false, self.n, rom),
            Op::Jv => self.jump(op, false, self.v, rom),
            Op::Wait => {
                if self.bus {
                    let cycles = u32::from(self.bus_pending);
                    self.step(cycles, rom);
                }
            }
            Op::Skip => {
                let flag = [self.v, self.c, self.z, self.n][byte];
                if flag == (op & 1 != 0) {
                    self.advance(rom);
                    self.step(1, rom);
                }
            }
            Op::Call => self.jump(op, true, true, rom),
            Op::Callz => self.jump(op, true, self.z, rom),
            Op::Callc => self.jump(op, true, self.c, rom),
            Op::Calln => self.jump(op, true, self.n, rom),
            Op::Callv => self.jump(op, true, self.v, rom),
            Op::Ret => {
                self.pull();
                self.step(2, rom);
            }
            Op::IncMar => self.mar = (self.mar + 1) & MASK,
            Op::CmpR => {
                let value = self.reg(reg);
                self.sub(value, self.shifted(op));
            }
            Op::CmpI => {
                self.sub(imm, self.shifted(op));
            }
            Op::CmprR => {
                let value = self.reg(reg);
                self.sub(self.shifted(op), value);
            }
            Op::CmprI => {
                self.sub(self.shifted(op), imm);
            }
            Op::Sext8 => self.a = self.flags_nz(self.a as u8 as i8 as i32 as u32),
            Op::Sext16 => self.a = self.flags_nz(self.a as u16 as i16 as i32 as u32),
            Op::LdA => self.a = self.reg(reg),
            Op::LdMdr => self.mdr = self.reg(reg),
            Op::LdMar => self.mar = self.reg(reg),
            Op::LdP => self.p = self.gpr[usize::from(op & 15)] as u16 & 0x7fff,
            Op::LdiA => self.a = imm,
            Op::LdiMdr => self.mdr = imm,
            Op::LdiMar => self.mar = imm,
            Op::LdiP => self.p = imm as u16,
            Op::RdRamA => {
                let value = self.data_ram[Self::data_ram_address(self.a)];
                self.ram = self.ram & !(0xff << (8 * byte)) | u32::from(value) << (8 * byte);
            }
            Op::RdRamI => {
                let value = self.data_ram[Self::data_ram_address(self.dpr + imm)];
                self.ram = self.ram & !(0xff << (8 * byte)) | u32::from(value) << (8 * byte);
            }
            Op::RdRomA => self.rom = data_rom()[self.a as usize & 0x3ff],
            Op::RdRomI => self.rom = data_rom()[usize::from(op & 0x3ff)],
            Op::LdPl => self.p = self.p & 0x7f00 | imm as u16,
            Op::LdPh => self.p = self.p & 0xff | (imm as u16 & 0x7f) << 8,
            Op::AddR => {
                let value = self.reg(reg);
                self.a = self.add(self.shifted(op), value);
            }
            Op::AddI => self.a = self.add(self.shifted(op), imm),
            Op::SubR => {
                let value = self.reg(reg);
                self.a = self.sub(value, self.shifted(op));
            }
            Op::SubI => self.a = self.sub(imm, self.shifted(op)),
            Op::SubrR => {
                let value = self.reg(reg);
                self.a = self.sub(self.shifted(op), value);
            }
            Op::SubrI => self.a = self.sub(self.shifted(op), imm),
            Op::MulR | Op::MulI => {
                let value = if op >> 10 == 0x26 { self.reg(reg) } else { imm };
                let signed = |x: u32| i64::from((x << 8) as i32 >> 8);
                self.mul = (signed(self.a) * signed(value)) as u64 & 0xffff_ffff_ffff;
            }
            Op::XnorR => {
                let value = self.reg(reg);
                self.a = self.flags_nz(!self.shifted(op) ^ value);
            }
            Op::XnorI => self.a = self.flags_nz(!self.shifted(op) ^ imm),
            Op::XorR => {
                let value = self.reg(reg);
                self.a = self.flags_nz(self.shifted(op) ^ value);
            }
            Op::XorI => self.a = self.flags_nz(self.shifted(op) ^ imm),
            Op::AndR => {
                let value = self.reg(reg);
                self.a = self.flags_nz(self.shifted(op) & value);
            }
            Op::AndI => self.a = self.flags_nz(self.shifted(op) & imm),
            Op::OrR => {
                let value = self.reg(reg);
                self.a = self.flags_nz(self.shifted(op) | value);
            }
            Op::OrI => self.a = self.flags_nz(self.shifted(op) | imm),
            Op::ShrR | Op::ShrI | Op::AsrR | Op::AsrI | Op::RorR | Op::RorI | Op::ShlR | Op::ShlI => {
                let count = if op >> 10 & 1 == 0 { self.reg(reg) } else { imm } & 31;
                let count = if count > 24 { 0 } else { count };
                let a = self.a;
                self.a = self.flags_nz(match op >> 11 & 3 {
                    0 => a >> count,
                    1 => (((a << 8) as i32 >> 8) >> count) as u32,
                    2 => a >> count | a << (24 - count),
                    _ => a << count,
                });
            }
            Op::StA => self.set_reg(reg, self.a),
            Op::StMdr => self.set_reg(reg, self.mdr),
            Op::WrRamA => {
                self.data_ram[Self::data_ram_address(self.a)] = (self.ram >> (8 * byte)) as u8;
            }
            Op::WrRamI => {
                self.data_ram[Self::data_ram_address(self.dpr + imm)] = (self.ram >> (8 * byte)) as u8;
            }
            Op::Swap => std::mem::swap(&mut self.a, &mut self.gpr[usize::from(op & 15)]),
            Op::Clear => {
                self.a = 0;
                self.p = 0;
                self.ram = 0;
                self.dpr = 0;
            }
            Op::Halt => self.do_halt(),
        }
    }

    fn read_io(&self, port: u16) -> u8 {
        match port {
            0x7f40 => self.dma_source as u8,
            0x7f41 => (self.dma_source >> 8) as u8,
            0x7f42 => (self.dma_source >> 16) as u8,
            0x7f43 => self.dma_length as u8,
            0x7f44 => (self.dma_length >> 8) as u8,
            0x7f45 => self.dma_target as u8,
            0x7f46 => (self.dma_target >> 8) as u8,
            0x7f47 => (self.dma_target >> 16) as u8,
            0x7f48 => self.cache_page,
            0x7f49 => self.cache_base as u8,
            0x7f4a => (self.cache_base >> 8) as u8,
            0x7f4b => (self.cache_base >> 16) as u8,
            0x7f4c => u8::from(self.cache_lock[0]) | u8::from(self.cache_lock[1]) << 1,
            0x7f4d => self.cache_pb as u8,
            0x7f4e => (self.cache_pb >> 8) as u8,
            0x7f4f => self.cache_pc,
            0x7f50 => self.wait_ram | self.wait_rom << 4,
            0x7f51 => u8::from(self.irq_masked),
            0x7f52 => u8::from(self.rom_mode),
            0x7f53..=0x7f57 | 0x7f59 | 0x7f5b..=0x7f5f => {
                u8::from(self.suspend) | u8::from(self.i) << 1 | u8::from(self.running()) << 6 | u8::from(self.busy()) << 7
            }
            0x7f60..=0x7f7f => self.vector[usize::from(port & 0x1f)],
            0x7f80..=0x7faf | 0x7fc0..=0x7fef => {
                let offset = port & 0x3f;
                (self.gpr[usize::from(offset / 3)] >> (8 * (offset % 3))) as u8
            }
            _ => 0,
        }
    }

    fn write_io(&mut self, port: u16, value: u8) {
        let byte = |old: u32, shift: u32| old & !(0xff << shift) | u32::from(value) << shift;
        match port {
            0x7f40 => self.dma_source = byte(self.dma_source, 0),
            0x7f41 => self.dma_source = byte(self.dma_source, 8),
            0x7f42 => self.dma_source = byte(self.dma_source, 16),
            0x7f43 => self.dma_length = self.dma_length & 0xff00 | u16::from(value),
            0x7f44 => self.dma_length = self.dma_length & 0xff | u16::from(value) << 8,
            0x7f45 => self.dma_target = byte(self.dma_target, 0),
            0x7f46 => self.dma_target = byte(self.dma_target, 8),
            0x7f47 => {
                self.dma_target = byte(self.dma_target, 16);
                if self.halt {
                    self.dma = true;
                }
            }
            0x7f48 => {
                self.cache_page = value & 1;
                if self.halt {
                    self.pb = self.cache_pb;
                    self.cache_preload = true;
                    self.cache_load = true;
                }
            }
            0x7f49 => self.cache_base = byte(self.cache_base, 0),
            0x7f4a => self.cache_base = byte(self.cache_base, 8),
            0x7f4b => self.cache_base = byte(self.cache_base, 16),
            0x7f4c => self.cache_lock = [value & 1 != 0, value & 2 != 0],
            0x7f4d => self.cache_pb = self.cache_pb & 0xff00 | u16::from(value),
            0x7f4e => self.cache_pb = (self.cache_pb & 0xff | u16::from(value) << 8) & 0x7fff,
            0x7f4f => {
                self.cache_pc = value;
                if self.halt {
                    self.halt = false;
                    self.pb = self.cache_pb;
                    self.pc = value;
                }
            }
            0x7f50 => {
                self.wait_ram = value & 7;
                self.wait_rom = value >> 4 & 7;
            }
            0x7f51 => {
                self.irq_masked = value & 1 != 0;
                if self.irq_masked {
                    self.i = false;
                    self.irq_line = false;
                }
            }
            0x7f52 => self.rom_mode = value & 1 != 0,
            0x7f53 => {
                self.lock = false;
                self.halt = true;
            }
            0x7f55..=0x7f5c => {
                self.suspend = true;
                self.suspend_cycles = ((port - 0x7f55) * 32) as u8;
            }
            0x7f5d => self.suspend = false,
            // Clears the flag, not the CPU's IRQ line.
            0x7f5e => self.i = false,
            0x7f60..=0x7f7f => self.vector[usize::from(port & 0x1f)] = value,
            0x7f80..=0x7faf | 0x7fc0..=0x7fef => {
                let offset = port & 0x3f;
                let r = usize::from(offset / 3);
                self.gpr[r] = byte(self.gpr[r], 8 * u32::from(offset % 3));
            }
            _ => {}
        }
    }

    /// A CPU read: ROM (while the chip is busy, only the vectors, from the
    /// I/O ports' copy at 7F60; other ROM reads are open bus), data RAM and
    /// the I/O ports. Reading changes nothing.
    #[inline]
    pub fn read_cpu(&self, addr: u32, rom: &[u8]) -> Option<u8> {
        let page = self.pages[(addr as usize >> 13) & 2047];
        if page != NOT_ROM && !self.busy() {
            return rom.get(page as usize + (addr as usize & 0x1fff)).copied();
        }
        self.read_cpu_decoded(addr, rom)
    }

    fn read_cpu_decoded(&self, addr: u32, rom: &[u8]) -> Option<u8> {
        if let Some(index) = rom_index(addr) {
            if !self.busy() {
                return rom.get(mirror(index, rom.len())).copied();
            }
            return (index & 0x7fffc0 == 0x7fc0).then(|| self.read_io(0x7f40 | (index & 0x3f) as u16));
        }
        if is_ram(addr) {
            return Some(0);
        }
        if let Some(index) = data_ram_index(addr) {
            return (index < 0xc00).then(|| self.data_ram[index]);
        }
        io_port(addr).map(|port| self.read_io(port))
    }

    pub fn write_cpu(&mut self, addr: u32, value: u8) {
        if data_ram_index(addr).is_some() || io_port(addr).is_some() {
            self.write(addr, value);
        }
    }
}

#[cfg(test)]
#[path = "cx4_tests.rs"]
mod tests;
