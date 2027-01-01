//! Super FX GSU: register/prefix ISA, instruction pipeline/cache, delayed
//! ROM and RAM transfers, and the two planar pixel write buffers.
//! Scheduling yields at instruction boundaries; bus arbitration within an
//! instruction and the differences between early chip revisions are pending.

use crate::cart::mirror;
use savestate::state;

const Z: u16 = 2;
const C: u16 = 4;
const S: u16 = 8;
const V: u16 = 16;
const GO: u16 = 32;
const ROM_BUSY: u16 = 64;
const ALT1: u16 = 0x100;
const ALT2: u16 = 0x200;
const B: u16 = 0x1000;
const IRQ: u16 = 0x8000;

#[derive(Clone, Default)]
struct Pixels {
    row: u16,
    mask: u8,
    data: [u8; 8],
}
state!(Pixels { row, mask, data });

#[derive(Clone)]
pub(crate) struct Gsu {
    r: [u16; 16],
    flags: u16,
    source: usize,
    dest: usize,
    pipeline: u8,
    pc_changed: bool,
    r14_changed: bool,
    pbr: u8,
    rombr: u8,
    rambr: u8,
    cbr: u16,
    scbr: u8,
    scmr: u8,
    color: u8,
    por: u8,
    cfgr: u8,
    fast: bool,
    bram: bool,
    latch: u8,
    ramaddr: u16,
    rom_ticks: u32,
    rom_data: u8,
    ram_ticks: u32,
    ram_target: u16,
    ram_data: u8,
    cache: [u8; 512],
    valid: [bool; 32],
    pixels: [Pixels; 2],
    clocks: u64,
    /// The clocks `run_until` has still to run (not saved): `tick` takes
    /// from it, a 32-bit count rather than `clocks` and the target, and
    /// `clocks` is brought up to date when the run returns.
    left: i32,
    /// A cached byte's clocks, `core_ticks` (not saved): set by CLSR's
    /// write and at the start of each run, as a state's load changes it.
    cached_ticks: u32,
    // Immutable board configuration, identified by the cartridge ROM.
    legacy: bool,
    /// Each 8 KiB page of the CPU's reads, by the board's fixed wiring (not
    /// saved): ROM from an index, RAM from an offset, or decoded at each read.
    pages: [u32; 2048],
}

/// What the CPU reads from ROM while the GSU has it: its vectors' bytes.
const VECTORS: [u8; 16] = [0, 1, 0, 1, 4, 1, 0, 1, 0, 1, 8, 1, 0, 1, 12, 1];
/// A page of the CPU's reads that is decoded at each read.
const DECODED: u32 = 1 << 31;
/// A page of RAM, from this offset; others are ROM.
const PAGE_RAM: u32 = 1 << 30;
state!(Gsu {
    r,
    flags,
    source,
    dest,
    pipeline,
    pc_changed,
    r14_changed,
    pbr,
    rombr,
    rambr,
    cbr,
    scbr,
    scmr,
    color,
    por,
    cfgr,
    fast,
    bram,
    latch,
    ramaddr,
    rom_ticks,
    rom_data,
    ram_ticks,
    ram_target,
    ram_data,
    cache,
    valid,
    pixels,
    clocks
});

struct Memory<'a> {
    rom: &'a [u8],
    ram: &'a mut [u8],
}

/// Super FX boards decode 15, 16 or 17 RAM address lines. Cart::parse
/// checks the expansion-RAM size, so mirroring needs only a mask.
#[inline]
fn ram_index(address: usize, len: usize) -> usize {
    debug_assert!(len.is_power_of_two());
    address & (len - 1)
}

/// The instruction an opcode is a form of. A match on it is one indexed
/// jump; a match on the opcode's ranges is a chain of comparisons.
#[derive(Clone, Copy)]
enum Kind {
    Stop,
    Nop,
    Cache,
    Shift,
    Branch,
    To,
    With,
    Store,
    Loop,
    Alt,
    Load,
    Plot,
    Unary,
    Color,
    AddSub,
    Merge,
    Logic,
    Mult,
    Sbk,
    Link,
    Jmp,
    Fmult,
    Imm,
    From,
    IncDec,
    Getc,
    Getb,
}

const KINDS: [Kind; 256] = {
    let mut kinds = [Kind::Nop; 256];
    let mut op = 0;
    while op < 256 {
        kinds[op] = match op as u8 {
            0 => Kind::Stop,
            1 => Kind::Nop,
            2 => Kind::Cache,
            3 | 4 | 0x96 | 0x97 => Kind::Shift,
            0x05..=0x0f => Kind::Branch,
            0x10..=0x1f => Kind::To,
            0x20..=0x2f => Kind::With,
            0x30..=0x3b => Kind::Store,
            0x3c => Kind::Loop,
            0x3d..=0x3f => Kind::Alt,
            0x40..=0x4b => Kind::Load,
            0x4c => Kind::Plot,
            0x4d | 0x4f | 0x95 | 0x9e | 0xc0 => Kind::Unary,
            0x4e => Kind::Color,
            0x50..=0x6f => Kind::AddSub,
            0x70 => Kind::Merge,
            0x71..=0x7f | 0xc1..=0xcf => Kind::Logic,
            0x80..=0x8f => Kind::Mult,
            0x90 => Kind::Sbk,
            0x91..=0x94 => Kind::Link,
            0x98..=0x9d => Kind::Jmp,
            0x9f => Kind::Fmult,
            0xa0..=0xaf | 0xf0..=0xff => Kind::Imm,
            0xb0..=0xbf => Kind::From,
            0xd0..=0xde | 0xe0..=0xee => Kind::IncDec,
            0xdf => Kind::Getc,
            0xef => Kind::Getb,
        };
        op += 1;
    }
    kinds
};

impl Gsu {
    pub fn new(legacy: bool) -> Self {
        Self {
            r: [0; 16],
            flags: 0,
            source: 0,
            dest: 0,
            pipeline: 1,
            pc_changed: false,
            r14_changed: false,
            pbr: 0,
            rombr: 0,
            rambr: 0,
            cbr: 0,
            scbr: 0,
            scmr: 0,
            color: 0,
            por: 0,
            cfgr: 0,
            fast: false,
            bram: false,
            latch: 0,
            ramaddr: 0,
            rom_ticks: 0,
            rom_data: 0,
            ram_ticks: 0,
            ram_target: 0,
            ram_data: 0,
            cache: [0; 512],
            valid: [false; 32],
            pixels: [Pixels::default(), Pixels::default()],
            clocks: 0,
            left: 0,
            cached_ticks: 2,
            legacy,
            pages: [DECODED; 2048],
        }
    }

    /// The CPU's pages for a ROM of `rom_bytes`.
    pub fn map_pages(&mut self, rom_bytes: usize) {
        for page in 0..2048 {
            let addr = (page as u32) << 13;
            // Below $6000 of the low banks: registers, the cache and nothing.
            self.pages[page] = if addr & 0x400000 == 0 && addr & 0xffff < 0x6000 {
                DECODED
            } else if let Some(index) = self.host_ram(addr) {
                PAGE_RAM | index as u32
            } else if let Some(index) = self.host_rom(addr) {
                let base = mirror(index, rom_bytes);
                // A page whose mirror is not one run of ROM is decoded each time.
                if rom_bytes != 0 && mirror(index + 8191, rom_bytes) == base + 8191 { base as u32 } else { DECODED }
            } else {
                DECODED
            };
        }
    }
    pub fn valid_state(&self) -> bool {
        self.source < 16
            && self.dest < 16
            && self.flags & !0x9f7e == 0
            && self.pbr < 128
            && self.rombr < 128
            && self.rambr < 2
            && self.cbr & 15 == 0
            && self.scmr & !0x3f == 0
            && self.por & !31 == 0
            && self.cfgr & !0xa0 == 0
            && self.rom_ticks <= 6
            && self.ram_ticks <= 6
            && self.pixels.iter().all(|p| p.row < 8192)
    }
    pub fn irq(&self) -> bool {
        self.flags & IRQ != 0
    }
    #[inline]
    pub fn clocks(&self) -> u64 {
        self.clocks
    }
    /// Stopped with no ROM or RAM access under way: until the CPU starts it,
    /// running only moves its clock, which `pass` does without the loop.
    #[inline]
    pub fn idle(&self) -> bool {
        self.flags & GO == 0 && self.rom_ticks == 0 && self.ram_ticks == 0
    }
    /// Running can raise the CPU's IRQ only while it runs with IRQ unmasked.
    #[inline]
    pub fn may_interrupt(&self) -> bool {
        self.flags & GO != 0 && self.cfgr & 0x80 == 0
    }
    #[inline]
    pub fn pass(&mut self, target: u64) {
        self.clocks = self.clocks.max(target);
    }
    fn memory_ticks(&self) -> u32 {
        if self.fast { 5 } else { 6 }
    }
    fn core_ticks(&self) -> u32 {
        if self.fast { 1 } else { 2 }
    }
    fn flag(&mut self, bit: u16, set: bool) {
        self.flags = self.flags & !bit | if set { bit } else { 0 };
    }
    fn sz(&mut self, value: u16) {
        self.flag(S, value & 0x8000 != 0);
        self.flag(Z, value == 0);
    }
    fn set(&mut self, n: usize, value: u16) {
        self.r[n] = value;
        if n == 14 {
            self.r14_changed = true;
        }
        if n == 15 {
            self.pc_changed = true;
        }
    }
    #[inline]
    fn result(&mut self, value: u16) {
        self.set(self.dest, value);
    }
    fn reset_prefix(&mut self) {
        self.flags &= !(ALT1 | ALT2 | B);
        self.source = 0;
        self.dest = 0;
    }
    fn start_rom(&mut self) {
        self.flags |= ROM_BUSY;
        self.rom_ticks = self.memory_ticks();
        self.r14_changed = false;
    }
    fn permitted(&self, address: u32) -> bool {
        match address {
            0..=0x5fffff => self.scmr & 0x10 != 0,
            0x700000..=0x71ffff => self.scmr & 8 != 0,
            _ => true,
        }
    }
    fn read_memory(&self, address: u32, memory: &Memory<'_>) -> u8 {
        let index = match address {
            0..=0x3fffff => ((address & 0x3f0000) >> 1) | (address & 0x7fff),
            0x400000..=0x5fffff => address & 0x1fffff,
            0x700000..=0x71ffff => return memory.ram[ram_index(address as usize, memory.ram.len())],
            _ => return 0,
        };
        memory.rom[mirror(index as usize, memory.rom.len())]
    }
    #[inline]
    fn tick(&mut self, ticks: u32, memory: &mut Memory<'_>) {
        self.left = self.left.wrapping_sub(ticks as i32);
        if self.rom_ticks | self.ram_ticks != 0 {
            // A RAM write that only counts down, the commonest case, inline.
            if self.rom_ticks == 0 && self.ram_ticks > ticks && self.scmr & 8 != 0 {
                self.ram_ticks -= ticks;
            } else {
                self.tick_accesses(ticks, memory);
            }
        }
    }
    /// The ROM buffer's read and the RAM buffer's write under way.
    #[inline(never)]
    fn tick_accesses(&mut self, ticks: u32, memory: &mut Memory<'_>) {
        if self.rom_ticks != 0
            && self.permitted(u32::from(self.rombr) << 16 | u32::from(self.r[14]))
        {
            self.rom_ticks = self.rom_ticks.saturating_sub(ticks);
            if self.rom_ticks == 0 {
                self.rom_data =
                    self.read_memory(u32::from(self.rombr) << 16 | u32::from(self.r[14]), memory);
                self.flags &= !ROM_BUSY;
            }
        }
        if self.ram_ticks != 0 && self.scmr & 8 != 0 {
            self.ram_ticks = self.ram_ticks.saturating_sub(ticks);
            if self.ram_ticks == 0 {
                let address = usize::from(self.rambr) * 65536 + usize::from(self.ram_target);
                let len = memory.ram.len();
                memory.ram[ram_index(address, len)] = self.ram_data;
            }
        }
    }
    fn sync_rom(&mut self, memory: &mut Memory<'_>) {
        self.tick(self.rom_ticks, memory);
    }
    fn sync_ram(&mut self, memory: &mut Memory<'_>) {
        if self.ram_ticks != 0 {
            self.tick(self.ram_ticks, memory);
        }
    }
    fn read_ram(&mut self, address: u16, memory: &mut Memory<'_>) -> u8 {
        self.sync_ram(memory);
        let address = usize::from(self.rambr) * 65536 + usize::from(address);
        memory.ram[ram_index(address, memory.ram.len())]
    }
    fn write_ram(&mut self, address: u16, data: u8, memory: &mut Memory<'_>) {
        self.sync_ram(memory);
        self.ram_target = address;
        self.ram_data = data;
        self.ram_ticks = self.memory_ticks();
    }
    fn read_word(&mut self, address: u16, memory: &mut Memory<'_>) -> u16 {
        // A word reads one even/odd pair, in reverse order for odd
        // addresses. No write can start between the two bytes.
        self.sync_ram(memory);
        let address = usize::from(self.rambr) * 65536 + usize::from(address);
        let i = ram_index(address, memory.ram.len());
        u16::from_le_bytes([memory.ram[i], memory.ram[i ^ 1]])
    }
    fn write_word(&mut self, address: u16, value: u16, memory: &mut Memory<'_>) {
        self.write_ram(address, value as u8, memory);
        self.write_ram(address ^ 1, (value >> 8) as u8, memory);
    }

    /// The byte at `pc`: from the code cache when it holds it, else
    /// `fetch_code` fills the cache's line or reads memory.
    #[inline]
    fn opcode(&mut self, pc: u16, memory: &mut Memory<'_>) -> u8 {
        let offset = usize::from(pc.wrapping_sub(self.cbr));
        if offset < 512 && self.valid[offset / 16] {
            self.tick(self.cached_ticks, memory);
            return self.cache[offset];
        }
        self.fetch_code(pc, memory)
    }
    #[inline(never)]
    fn fetch_code(&mut self, pc: u16, memory: &mut Memory<'_>) -> u8 {
        let offset = usize::from(pc.wrapping_sub(self.cbr));
        if offset < 512 {
            if self.valid[offset / 16] {
                self.tick(self.core_ticks(), memory);
            } else {
                let first = offset & !15;
                let address = (u32::from(self.pbr) << 16)
                    | u32::from(self.cbr.wrapping_add(first as u16) & !15);
                for i in 0..16 {
                    self.tick(self.memory_ticks(), memory);
                    self.cache[first + i] = self.read_memory(address + i as u32, memory);
                }
                self.valid[offset / 16] = true;
            }
            self.cache[offset]
        } else {
            if self.pbr <= 0x5f {
                self.sync_rom(memory);
            } else {
                self.sync_ram(memory);
            }
            self.tick(self.memory_ticks(), memory);
            self.read_memory(u32::from(self.pbr) << 16 | u32::from(pc), memory)
        }
    }
    #[inline]
    fn pipe(&mut self, memory: &mut Memory<'_>) -> u8 {
        let result = self.pipeline;
        self.r[15] = self.r[15].wrapping_add(1);
        self.pipeline = self.opcode(self.r[15], memory);
        self.pc_changed = false;
        result
    }
    fn can_step(&self) -> bool {
        // With the ROM and RAM buses its own, nothing holds the GSU.
        if self.scmr & 0x18 == 0x18 {
            return true;
        }
        let operands = match self.pipeline {
            0x05..=0x0f | 0xa0..=0xaf => 1,
            0xf0..=0xff => 2,
            _ => 0,
        };
        for byte in 0..=operands {
            let pc = self.r[15].wrapping_add(byte);
            let offset = usize::from(pc.wrapping_sub(self.cbr));
            if (offset >= 512 || !self.valid[offset / 16])
                && !self.permitted(u32::from(self.pbr) << 16 | u32::from(pc))
            {
                return false;
            }
        }
        let ram_op = matches!(self.pipeline, 0x30..=0x3b | 0x40..=0x4c | 0x90)
            || matches!(self.pipeline, 0xa0..=0xaf | 0xf0..=0xff)
                && self.flags & (ALT1 | ALT2) != 0;
        if (ram_op || self.ram_ticks != 0) && self.scmr & 8 == 0 {
            return false;
        }
        self.rom_ticks == 0 || self.permitted(u32::from(self.rombr) << 16 | u32::from(self.r[14]))
    }
    pub fn run_until(&mut self, target: u64, rom: &[u8], ram: &mut [u8]) {
        let mut memory = Memory { rom, ram };
        self.cached_ticks = self.core_ticks();
        while self.clocks < target {
            let span = (target - self.clocks).min(1 << 30) as i32;
            self.left = span;
            self.run(&mut memory);
            // Less than nothing left: the last instruction ran past the target.
            self.clocks += (span - self.left) as u64;
        }
    }

    /// Runs `left` clocks. With the ROM and RAM buses its own (SCMR does
    /// not change in a run) nothing holds the GSU, and only STOP ends it.
    #[inline(always)]
    fn run(&mut self, memory: &mut Memory<'_>) {
        let free = self.scmr & 0x18 == 0x18;
        while self.left > 0 {
            if self.flags & GO == 0 || !free && !self.can_step() {
                self.tick(self.left as u32, memory);
                continue;
            }
            let op = self.pipeline;
            self.pipeline = self.opcode(self.r[15], memory);
            self.pc_changed = false;
            self.run_instruction(op, memory);
            if self.r14_changed {
                self.start_rom();
            }
            if !self.pc_changed {
                self.r[15] = self.r[15].wrapping_add(1);
            }
        }
    }

    /// One instruction or prefix, by its kind in one indexed jump.
    #[inline(always)]
    fn run_instruction(&mut self, op: u8, memory: &mut Memory<'_>) {
        let n = usize::from(op & 15);
        match KINDS[usize::from(op)] {
            // Prefixes only set up the next instruction.
            Kind::Alt => {
                self.flags = self.flags & !B | if op & 1 != 0 { ALT1 } else { 0 } | if op & 2 != 0 { ALT2 } else { 0 };
                return;
            }
            Kind::With => {
                (self.source, self.dest) = (n, n);
                self.flags |= B;
                return;
            }
            Kind::Nop => {}
            Kind::Branch => {
                let s = self.flags & S != 0;
                let v = self.flags & V != 0;
                let z = self.flags & Z != 0;
                let c = self.flags & C != 0;
                let take = match op {
                    5 => true,
                    6 => s == v,
                    7 => s != v,
                    8 => !z,
                    9 => z,
                    10 => !s,
                    11 => s,
                    12 => !c,
                    13 => c,
                    14 => !v,
                    _ => v,
                };
                let offset = self.pipe(memory) as i8;
                if take {
                    self.set(15, self.r[15].wrapping_add_signed(i16::from(offset)));
                }
                return; // branches preserve WITH/ALT and have a delay slot
            }
            Kind::Loop => {
                self.set(12, self.r[12].wrapping_sub(1));
                self.sz(self.r[12]);
                if self.r[12] != 0 {
                    self.set(15, self.r[13]);
                }
            }
            Kind::AddSub => {
                let a = self.r[self.source];
                let alt1 = self.flags & ALT1 != 0;
                let alt2 = self.flags & ALT2 != 0;
                let b = if alt2 && !(op >= 0x60 && alt1) {
                    n as u16
                } else {
                    self.r[n]
                };
                let result = if op < 0x60 {
                    let sum = u32::from(a) + u32::from(b) + u32::from(alt1 && self.flags & C != 0);
                    self.flag(C, sum > 0xffff);
                    self.flag(V, (!(a ^ b) & (b ^ sum as u16)) & 0x8000 != 0);
                    sum as u16
                } else {
                    let difference = i32::from(a)
                        - i32::from(b)
                        - i32::from(!alt2 && alt1 && self.flags & C == 0);
                    self.flag(C, difference >= 0);
                    self.flag(V, ((a ^ b) & (a ^ difference as u16)) & 0x8000 != 0);
                    difference as u16
                };
                self.sz(result);
                if !(op >= 0x60 && alt1 && alt2) {
                    self.result(result);
                }
            }
            Kind::IncDec => {
                self.set(
                    n,
                    self.r[n].wrapping_add(if op < 0xe0 { 1 } else { 0xffff }),
                );
                self.sz(self.r[n]);
            }
            Kind::To => {
                let a = self.r[self.source];
                if self.flags & B == 0 {
                    self.dest = n;
                    return;
                }
                self.set(n, a);
            }
            Kind::Store => {
                let a = self.r[self.source];
                let alt1 = self.flags & ALT1 != 0;
                self.ramaddr = self.r[n];
                if alt1 {
                    self.write_ram(self.ramaddr, a as u8, memory);
                } else {
                    self.write_word(self.ramaddr, a, memory);
                }
            }
            Kind::Load => {
                let alt1 = self.flags & ALT1 != 0;
                self.ramaddr = self.r[n];
                let value = if alt1 {
                    u16::from(self.read_ram(self.ramaddr, memory))
                } else {
                    self.read_word(self.ramaddr, memory)
                };
                self.result(value);
            }
            Kind::Logic => {
                let a = self.r[self.source];
                let alt1 = self.flags & ALT1 != 0;
                let alt2 = self.flags & ALT2 != 0;
                let b = if alt2 { n as u16 } else { self.r[n] };
                let result = if op < 0x80 {
                    a & if alt1 { !b } else { b }
                } else if alt1 {
                    a ^ b
                } else {
                    a | b
                };
                self.result(result);
                self.sz(result);
            }
            Kind::Imm => {
                let alt1 = self.flags & ALT1 != 0;
                let alt2 = self.flags & ALT2 != 0;
                let lo = self.pipe(memory);
                let immediate = if op < 0xb0 {
                    u16::from(lo) * if alt1 || alt2 { 2 } else { 1 }
                } else {
                    u16::from(lo) | u16::from(self.pipe(memory)) << 8
                };
                if alt1 {
                    self.ramaddr = immediate;
                    let result = self.read_word(immediate, memory);
                    self.set(n, result);
                } else if alt2 {
                    self.ramaddr = immediate;
                    self.write_word(immediate, self.r[n], memory);
                } else {
                    self.set(
                        n,
                        if op < 0xb0 {
                            (lo as i8 as i16) as u16
                        } else {
                            immediate
                        },
                    );
                }
            }
            Kind::From => {
                if self.flags & B == 0 {
                    self.source = n;
                    return;
                }
                let result = self.r[n];
                self.result(result);
                self.sz(result);
                self.flag(V, result & 128 != 0);
            }
            Kind::Stop
            | Kind::Cache
            | Kind::Shift
            | Kind::Plot
            | Kind::Unary
            | Kind::Color
            | Kind::Merge
            | Kind::Mult
            | Kind::Sbk
            | Kind::Link
            | Kind::Jmp
            | Kind::Fmult
            | Kind::Getc
            | Kind::Getb => self.execute(op, memory),
        }
        self.reset_prefix();
    }

    /// The other instructions, out of the common ones' way: each ends with
    /// `run_instruction`'s `reset_prefix`.
    #[inline(never)]
    fn execute(&mut self, op: u8, memory: &mut Memory<'_>) {
        let n = usize::from(op & 15);
        let a = self.r[self.source];
        let alt1 = self.flags & ALT1 != 0;
        let alt2 = self.flags & ALT2 != 0;
        match KINDS[usize::from(op)] {
            Kind::Stop => {
                if self.cfgr & 0x80 == 0 {
                    self.flags |= IRQ;
                }
                self.flags &= !GO;
                self.pipeline = 1;
            }
            Kind::Alt
            | Kind::With
            | Kind::Nop
            | Kind::Branch
            | Kind::Loop
            | Kind::AddSub
            | Kind::IncDec
            | Kind::To
            | Kind::Store
            | Kind::Load
            | Kind::Logic
            | Kind::Imm
            | Kind::From => unreachable!("run_instruction runs these"),
            Kind::Cache => {
                let base = self.r[15] & !15;
                if base != self.cbr {
                    self.cbr = base;
                    self.valid.fill(false);
                }
            }
            Kind::Shift => {
                let carry = self.flags & C != 0;
                let result = match op {
                    3 => a >> 1,
                    4 => a.wrapping_shl(1) | u16::from(carry),
                    0x96 => ((a as i16 >> 1) + i16::from(alt1 && a == 0xffff)) as u16,
                    _ => a >> 1 | u16::from(carry) << 15,
                };
                self.flag(C, a & if op == 4 { 0x8000 } else { 1 } != 0);
                self.result(result);
                self.sz(result);
            }
            Kind::Plot => {
                if alt1 {
                    let result = self.rpix(self.r[1] as u8, self.r[2] as u8, memory);
                    self.result(u16::from(result));
                    self.sz(u16::from(result));
                } else {
                    self.plot(self.r[1] as u8, self.r[2] as u8, memory);
                    self.set(1, self.r[1].wrapping_add(1));
                }
            }
            Kind::Unary => {
                let result = match op {
                    0x4d => a.rotate_left(8),
                    0x4f => !a,
                    0x95 => (a as i8 as i16) as u16,
                    0x9e => a & 255,
                    _ => a >> 8,
                };
                self.result(result);
                self.sz(result);
                if matches!(op, 0x9e | 0xc0) {
                    self.flag(S, result & 128 != 0);
                }
            }
            Kind::Color => {
                if alt1 {
                    self.por = a as u8 & 31;
                } else {
                    self.color = self.convert_color(a as u8);
                }
            }
            Kind::Merge => {
                let result = (self.r[7] & 0xff00) | (self.r[8] >> 8);
                self.result(result);
                for (flag, mask) in [(V, 0xc0c0), (S, 0x8080), (C, 0xe0e0), (Z, 0xf0f0)] {
                    self.flag(flag, result & mask != 0);
                }
            }
            Kind::Mult => {
                let b = if alt2 { n as u16 } else { self.r[n] };
                let result = if alt1 {
                    u16::from(a as u8) * u16::from(b as u8)
                } else {
                    (i16::from(a as i8) * i16::from(b as i8)) as u16
                };
                self.result(result);
                self.sz(result);
                if self.cfgr & 0x20 == 0 {
                    self.tick(self.core_ticks(), memory);
                }
            }
            Kind::Sbk => self.write_word(self.ramaddr, a, memory),
            Kind::Link => self.set(11, self.r[15].wrapping_add(n as u16)),
            Kind::Jmp => {
                if alt1 {
                    self.pbr = self.r[n] as u8 & 127;
                    self.set(15, a);
                    self.cbr = self.r[15] & !15;
                    self.valid.fill(false);
                } else {
                    self.set(15, self.r[n]);
                }
            }
            Kind::Fmult => {
                let product = i32::from(a as i16) * i32::from(self.r[6] as i16);
                if alt1 {
                    self.set(4, product as u16);
                }
                self.result((product >> 16) as u16);
                self.sz((product >> 16) as u16);
                self.flag(C, product & 0x8000 != 0);
                self.tick(
                    if self.cfgr & 0x20 != 0 { 3 } else { 7 } * self.core_ticks(),
                    memory,
                );
            }
            Kind::Getc => {
                if !alt2 {
                    self.sync_rom(memory);
                    self.color = self.convert_color(self.rom_data);
                } else if alt1 {
                    self.sync_rom(memory);
                    self.rombr = a as u8 & 127;
                } else {
                    self.sync_ram(memory);
                    self.rambr = a as u8 & 1;
                }
            }
            Kind::Getb => {
                self.sync_rom(memory);
                let byte = u16::from(self.rom_data);
                self.result(match (alt2, alt1) {
                    (false, false) => byte,
                    (false, true) => byte << 8 | (a & 255),
                    (true, false) => a & 0xff00 | byte,
                    (true, true) => (byte as i8 as i16) as u16,
                });
            }
        }
    }

    fn convert_color(&self, value: u8) -> u8 {
        if self.por & 4 != 0 {
            self.color & 0xf0 | value >> 4
        } else if self.por & 8 != 0 {
            self.color & 0xf0 | value & 15
        } else {
            value
        }
    }
    fn bpp(&self) -> usize {
        [2, 4, 4, 8][usize::from(self.scmr & 3)]
    }
    fn pixel_address(&self, x: u8, y: u8) -> usize {
        let x = usize::from(x);
        let y = usize::from(y);
        let height = if self.por & 16 != 0 {
            3
        } else {
            ((self.scmr >> 4) & 2) | ((self.scmr >> 2) & 1)
        };
        let tile = match height {
            0 => (x / 8) * 16 + y / 8,
            1 => (x / 8) * 20 + y / 8,
            2 => (x / 8) * 24 + y / 8,
            _ => (y / 128) * 512 + (x / 128) * 256 + ((y / 8) & 15) * 16 + ((x / 8) & 15),
        };
        tile * self.bpp() * 8 + usize::from(self.scbr) * 1024 + (y & 7) * 2
    }
    fn flush_pixels(&mut self, n: usize, memory: &mut Memory<'_>) {
        let mask = self.pixels[n].mask;
        if mask == 0 {
            return;
        }
        let row = self.pixels[n].row;
        let base = self.pixel_address((row << 3) as u8, (row >> 5) as u8);
        for plane in 0..self.bpp() {
            let address = ram_index(base + (plane / 2) * 16 + (plane & 1), memory.ram.len());
            let mut data = 0;
            for bit in 0..8 {
                data |= ((self.pixels[n].data[bit] >> plane) & 1) << bit;
            }
            if mask != 255 {
                self.tick(self.memory_ticks(), memory);
                data = data & mask | memory.ram[address] & !mask;
            }
            self.tick(self.memory_ticks(), memory);
            memory.ram[address] = data;
        }
        self.pixels[n].mask = 0;
    }
    fn plot(&mut self, x: u8, y: u8, memory: &mut Memory<'_>) {
        if self.por & 1 == 0 {
            let mask = if self.scmr & 3 == 3 && self.por & 8 == 0 {
                255
            } else {
                15
            };
            if self.color & mask == 0 {
                return;
            }
        }
        let mut color = self.color;
        if self.por & 2 != 0 && self.scmr & 3 != 3 {
            if (x ^ y) & 1 != 0 {
                color >>= 4;
            }
            color &= 15;
        }
        let row = u16::from(y) * 32 + u16::from(x >> 3);
        if row != self.pixels[0].row {
            self.flush_pixels(1, memory);
            self.pixels[1] = self.pixels[0].clone();
            self.pixels[0].mask = 0;
            self.pixels[0].row = row;
        }
        let bit = usize::from((x & 7) ^ 7);
        self.pixels[0].data[bit] = color;
        self.pixels[0].mask |= 1 << bit;
        if self.pixels[0].mask == 255 {
            self.flush_pixels(1, memory);
            self.pixels[1] = self.pixels[0].clone();
            self.pixels[0].mask = 0;
        }
    }
    fn rpix(&mut self, x: u8, y: u8, memory: &mut Memory<'_>) -> u8 {
        self.flush_pixels(1, memory);
        self.flush_pixels(0, memory);
        let base = self.pixel_address(x, y);
        let mut result = 0;
        for plane in 0..self.bpp() {
            self.tick(self.memory_ticks(), memory);
            let address = ram_index(base + (plane / 2) * 16 + (plane & 1), memory.ram.len());
            result |= ((memory.ram[address] >> (7 - (x & 7))) & 1) << plane;
        }
        result
    }

    fn io_address(addr: u32) -> Option<u16> {
        if addr & 0x400000 != 0 || !(0x3000..=0x34ff).contains(&(addr & 0xffff)) {
            return None;
        }
        let address = addr as u16;
        if (0x3100..=0x32ff).contains(&address) {
            return Some(address);
        }
        let address = 0x3000 | (address & 63);
        Some(if address & 0x30 == 0x20 {
            address | 0x10
        } else {
            address
        })
    }
    fn io_read(&self, addr: u16) -> u8 {
        match addr {
            0x3000..=0x301f => (self.r[usize::from(addr & 31) / 2] >> ((addr & 1) * 8)) as u8,
            0x3030 => self.flags as u8,
            0x3031 => (self.flags >> 8) as u8,
            0x3034 => self.pbr,
            0x3036 => self.rombr,
            0x303b => 4,
            0x303c => self.rambr,
            0x303e => self.cbr as u8,
            0x303f => (self.cbr >> 8) as u8,
            0x3100..=0x32ff => {
                self.cache[(usize::from(addr - 0x3100) + usize::from(self.cbr)) & 511]
            }
            _ => 0,
        }
    }
    fn host_ram(&self, addr: u32) -> Option<usize> {
        let bank = (addr >> 16) & 127;
        if addr & 0x40e000 == 0x006000 {
            Some(addr as usize & 8191)
        } else if (0x70..=0x71).contains(&bank) || self.legacy && (0x60..=0x7d).contains(&bank) {
            Some(addr as usize & 0x1ffff)
        } else {
            None
        }
    }
    fn host_rom(&self, addr: u32) -> Option<usize> {
        let bank = addr >> 16 & 127;
        if bank < if self.legacy { 32 } else { 64 } && addr & 0xffff >= 0x8000 {
            Some((bank as usize * 32768) | (addr as usize & 32767))
        } else if !self.legacy && (0x40..=0x5f).contains(&bank) {
            Some(addr as usize & 0x1fffff)
        } else {
            None
        }
    }
    pub fn read(&self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        if let Some(io) = Self::io_address(addr) {
            return Some(self.io_read(io));
        }
        if let Some(index) = self.host_ram(addr) {
            return Some(ram[ram_index(index, ram.len())]);
        }
        self.host_rom(addr)
            .map(|index| rom[mirror(index, rom.len())])
    }
    /// A CPU read: ROM and RAM pages by the page table, inline at the bus's
    /// read (the CPU runs its code from ROM), the rest decoded out of line.
    #[inline]
    pub fn read_cpu(&mut self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        let page = self.pages[(addr >> 13) as usize & 2047];
        if page & DECODED != 0 {
            return self.read_decoded(addr, rom, ram);
        }
        let offset = addr & 8191;
        let running = self.flags & GO != 0;
        if page & PAGE_RAM != 0 {
            if running && self.scmr & 8 != 0 {
                None
            } else {
                Some(ram[ram_index(((page & !PAGE_RAM) + offset) as usize, ram.len())])
            }
        } else if running && self.scmr & 0x10 != 0 {
            Some(VECTORS[addr as usize & 15])
        } else {
            Some(rom[(page + offset) as usize])
        }
    }
    #[inline(never)]
    fn read_decoded(&mut self, addr: u32, rom: &[u8], ram: &[u8]) -> Option<u8> {
        if let Some(io) = Self::io_address(addr) {
            let data = self.io_read(io);
            if io == 0x3031 {
                self.flags &= !IRQ;
            }
            return Some(data);
        }
        if self.flags & GO != 0 {
            if self.host_ram(addr).is_some() && self.scmr & 8 != 0 {
                return None;
            }
            if self.host_rom(addr).is_some() && self.scmr & 0x10 != 0 {
                return Some(VECTORS[addr as usize & 15]);
            }
        }
        self.read(addr, rom, ram)
    }
    pub fn write(&mut self, addr: u32, data: u8, ram: &mut [u8]) {
        if let Some(io) = Self::io_address(addr) {
            match io {
                0x3000..=0x301f => {
                    let n = usize::from(io & 31) / 2;
                    if io & 1 == 0 {
                        self.latch = data;
                        self.r[n] = (self.r[n] & 0xff00) | u16::from(data);
                    } else {
                        self.r[n] = u16::from(self.latch) | u16::from(data) << 8;
                    }
                    if n == 14 {
                        self.start_rom();
                    }
                    if io == 0x301f {
                        self.flags |= GO;
                    }
                }
                0x3030 => {
                    let old = self.flags;
                    self.flags = (self.flags & 0xff00) | u16::from(data & 0x7e);
                    if old & GO != 0 && self.flags & GO == 0 {
                        self.cbr = 0;
                        self.valid.fill(false);
                    }
                }
                0x3031 => self.flags = (self.flags & 255) | (u16::from(data) << 8 & 0x9f00),
                0x3033 => self.bram = data & 1 != 0,
                0x3034 => {
                    self.pbr = data & 127;
                    self.valid.fill(false);
                }
                0x3037 => self.cfgr = data & 0xa0,
                0x3038 => self.scbr = data,
                0x3039 => {
                    self.fast = data & 1 != 0;
                    self.cached_ticks = self.core_ticks();
                }
                0x303a => self.scmr = data & 0x3f,
                0x3100..=0x32ff => {
                    let offset = (usize::from(io - 0x3100) + usize::from(self.cbr)) & 511;
                    self.cache[offset] = data;
                    if offset & 15 == 15 {
                        self.valid[offset / 16] = true;
                    }
                }
                _ => {}
            }
        } else if let Some(index) = self.host_ram(addr) {
            let len = ram.len();
            ram[ram_index(index, len)] = data;
        }
    }
}

#[cfg(test)]
#[path = "gsu_tests.rs"]
mod tests;
