//! The HuC6280's processor: a 65C02 with an MMU that maps its 64 KiB onto 2 MiB in 8 KiB banks, block transfers,
//! a few new instructions and a T flag that makes the next logic instruction work on a byte of zero page in place
//! of A.
//!
//! Every cycle of an instruction is one call on `Bus`, in the chip's order and with its idle cycles: the timing of
//! an instruction is that sequence, so the machine's clocks advance as the chip's do and a register is read at the
//! cycle it is really read. SingleStepTests/huc6280 checks each instruction cycle by cycle (`sst.rs`).

use savestate::state;

const C: u8 = 0x01;
const Z: u8 = 0x02;
const I: u8 = 0x04;
const D: u8 = 0x08;
const B: u8 = 0x10;
const T: u8 = 0x20;
const V: u8 = 0x40;
const N: u8 = 0x80;

/// What the processor sees of the machine. Addresses are physical, 21 bits, after the MMU.
pub trait Bus {
    fn read(&mut self, addr: u32) -> u8;
    fn write(&mut self, addr: u32, value: u8);
    /// Only ST0/ST1/ST2 go through the SuperGrafx VDC selector.
    fn write_vdc(&mut self, addr: u32, value: u8) {
        self.write(addr, value);
    }
    /// A cycle with nothing on the bus.
    fn idle(&mut self);
    /// The interrupts asserted and not disabled: bit 0 is IRQ2, bit 1 IRQ1 (the VDC), bit 2 the timer.
    fn interrupts(&self) -> u8;
    /// CSL and CSH: the clock is the master clock over 12 or over 3.
    fn set_high_speed(&mut self, high: bool);
}

/// The VDC's address, data-low and data-high registers, which ST0, ST1 and ST2 write whatever the MMU maps.
pub const ST0_ADDRESS: u32 = 0x1f_e000;
pub const ST1_ADDRESS: u32 = 0x1f_e002;
pub const ST2_ADDRESS: u32 = 0x1f_e003;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    pub a: u8,
    pub x: u8,
    pub y: u8,
    pub s: u8,
    pub p: u8,
    pub pc: u16,
    pub mpr: [u8; 8],
    pub high_speed: bool,
    /// The I flag as the last instruction found it: an interrupt is decided before the instruction's last cycle,
    /// so CLI lets one more instruction run first, and SEI cannot stop one already decided.
    masked: bool,
}

state!(Cpu { a, x, y, s, p, pc, mpr, high_speed, masked });

fn signed(displacement: u8) -> u16 {
    i16::from(displacement as i8) as u16
}

fn zero_page(address: u8) -> u16 {
    0x2000 | u16::from(address)
}

fn ora(a: u8, b: u8) -> u8 {
    a | b
}
fn and(a: u8, b: u8) -> u8 {
    a & b
}
fn eor(a: u8, b: u8) -> u8 {
    a ^ b
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    pub fn new() -> Self {
        Self { a: 0, x: 0, y: 0, s: 0xff, p: I, pc: 0, mpr: [0xff, 0xf8, 0, 0, 0, 0, 0, 0], high_speed: false, masked: true }
    }

    /// The reset line: bank 0 at the top of the address space, interrupts off, the slow clock, and a jump through
    /// the vector.
    pub fn reset<B2: Bus>(&mut self, bus: &mut B2) {
        self.mpr[7] = 0;
        self.p = (self.p | I) & !(D | T);
        self.masked = true;
        self.high_speed = false;
        bus.set_high_speed(false);
        let lo = self.read(bus, 0xfffe);
        let hi = self.read(bus, 0xffff);
        self.pc = u16::from_le_bytes([lo, hi]);
    }

    /// The physical address of a logical one.
    #[inline(always)]
    pub fn physical(&self, address: u16) -> u32 {
        (u32::from(self.mpr[usize::from(address >> 13)]) << 13) | u32::from(address & 0x1fff)
    }

    #[inline(always)]
    fn read<B2: Bus>(&self, bus: &mut B2, address: u16) -> u8 {
        bus.read(self.physical(address))
    }

    #[inline(always)]
    fn write<B2: Bus>(&self, bus: &mut B2, address: u16, value: u8) {
        bus.write(self.physical(address), value);
    }

    #[inline(always)]
    fn fetch<B2: Bus>(&mut self, bus: &mut B2) -> u8 {
        let value = self.read(bus, self.pc);
        self.pc = self.pc.wrapping_add(1);
        value
    }

    fn push<B2: Bus>(&mut self, bus: &mut B2, value: u8) {
        self.write(bus, 0x2100 | u16::from(self.s), value);
        self.s = self.s.wrapping_sub(1);
    }

    fn pull<B2: Bus>(&mut self, bus: &mut B2) -> u8 {
        self.s = self.s.wrapping_add(1);
        self.read(bus, 0x2100 | u16::from(self.s))
    }

    #[inline(always)]
    fn set_nz(&mut self, value: u8) {
        self.p = (self.p & !(N | Z)) | (value & N) | if value == 0 { Z } else { 0 };
    }

    fn set_flag(&mut self, flag: u8, on: bool) {
        if on {
            self.p |= flag;
        } else {
            self.p &= !flag;
        }
    }

    // Addressing. Each of these spends the cycles that come before the access itself.

    fn zp<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let address = self.fetch(bus);
        bus.idle();
        zero_page(address)
    }

    fn zpx<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let address = self.fetch(bus);
        bus.idle();
        zero_page(address.wrapping_add(self.x))
    }

    fn zpy<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let address = self.fetch(bus);
        bus.idle();
        zero_page(address.wrapping_add(self.y))
    }

    fn abs<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        bus.idle();
        u16::from_le_bytes([lo, hi])
    }

    fn abx<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        self.abs(bus).wrapping_add(u16::from(self.x))
    }

    fn aby<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        self.abs(bus).wrapping_add(u16::from(self.y))
    }

    /// The word at a zero-page pointer, wrapping in zero page, and the cycle after it.
    fn pointer<B2: Bus>(&mut self, bus: &mut B2, pointer: u8) -> u16 {
        let lo = self.read(bus, zero_page(pointer));
        let hi = self.read(bus, zero_page(pointer.wrapping_add(1)));
        bus.idle();
        u16::from_le_bytes([lo, hi])
    }

    fn izx<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let pointer = self.fetch(bus);
        bus.idle();
        self.pointer(bus, pointer.wrapping_add(self.x))
    }

    fn izy<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let pointer = self.fetch(bus);
        bus.idle();
        self.pointer(bus, pointer).wrapping_add(u16::from(self.y))
    }

    fn izp<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let pointer = self.fetch(bus);
        bus.idle();
        self.pointer(bus, pointer)
    }

    // Operations.

    /// AND, ORA and EOR. With the T flag they work on the zero-page byte X points at, leaving A alone.
    fn logic<B2: Bus>(&mut self, bus: &mut B2, value: u8, op: fn(u8, u8) -> u8, t: bool) {
        if t {
            let address = zero_page(self.x);
            let first = self.read(bus, address);
            bus.idle();
            let result = op(first, value);
            self.set_nz(result);
            self.write(bus, address, result);
        } else {
            self.a = op(self.a, value);
            self.set_nz(self.a);
        }
    }

    fn add(&mut self, first: u8, value: u8) -> u8 {
        let carry = u16::from(self.p & C);
        if self.p & D != 0 {
            let mut lo = u16::from(first & 0x0f) + u16::from(value & 0x0f) + carry;
            if lo > 9 {
                lo += 6;
            }
            let mut hi = u16::from(first >> 4) + u16::from(value >> 4) + u16::from(lo > 0x0f);
            if hi > 9 {
                hi += 6;
            }
            let result = ((lo & 0x0f) | (hi << 4)) as u8;
            self.set_flag(C, hi > 0x0f);
            self.set_nz(result);
            result
        } else {
            let sum = u16::from(first) + u16::from(value) + carry;
            let result = sum as u8;
            self.set_flag(V, (!(first ^ value) & (first ^ result)) & 0x80 != 0);
            self.set_flag(C, sum > 0xff);
            self.set_nz(result);
            result
        }
    }

    fn adc<B2: Bus>(&mut self, bus: &mut B2, value: u8, t: bool) {
        let decimal = self.p & D != 0;
        if t {
            let address = zero_page(self.x);
            let first = self.read(bus, address);
            bus.idle();
            let result = self.add(first, value);
            if decimal {
                bus.idle();
            }
            self.write(bus, address, result);
        } else {
            self.a = self.add(self.a, value);
            if decimal {
                bus.idle();
            }
        }
    }

    fn sbc<B2: Bus>(&mut self, bus: &mut B2, value: u8) {
        let first = self.a;
        let borrow = i16::from(self.p & C == 0);
        if self.p & D != 0 {
            let mut lo = i16::from(first & 0x0f) - i16::from(value & 0x0f) - borrow;
            let low_borrow = lo < 0;
            if low_borrow {
                lo -= 6;
            }
            let mut hi = i16::from(first >> 4) - i16::from(value >> 4) - i16::from(low_borrow);
            let high_borrow = hi < 0;
            if high_borrow {
                hi -= 6;
            }
            let result = ((lo & 0x0f) | (hi << 4)) as u8;
            self.set_flag(C, !high_borrow);
            self.set_nz(result);
            self.a = result;
            bus.idle();
        } else {
            let difference = i16::from(first) - i16::from(value) - borrow;
            let result = difference as u8;
            self.set_flag(V, ((first ^ value) & (first ^ result)) & 0x80 != 0);
            self.set_flag(C, difference >= 0);
            self.set_nz(result);
            self.a = result;
        }
    }

    fn compare(&mut self, register: u8, value: u8) {
        self.set_flag(C, register >= value);
        self.set_nz(register.wrapping_sub(value));
    }

    fn bit(&mut self, value: u8) {
        self.p = (self.p & !(N | V | Z)) | (value & (N | V)) | if self.a & value == 0 { Z } else { 0 };
    }

    fn asl(&mut self, value: u8) -> u8 {
        self.set_flag(C, value & 0x80 != 0);
        let result = value << 1;
        self.set_nz(result);
        result
    }

    fn lsr(&mut self, value: u8) -> u8 {
        self.set_flag(C, value & 1 != 0);
        let result = value >> 1;
        self.set_nz(result);
        result
    }

    fn rol(&mut self, value: u8) -> u8 {
        let carry = self.p & C;
        self.set_flag(C, value & 0x80 != 0);
        let result = (value << 1) | carry;
        self.set_nz(result);
        result
    }

    fn ror(&mut self, value: u8) -> u8 {
        let carry = (self.p & C) << 7;
        self.set_flag(C, value & 1 != 0);
        let result = (value >> 1) | carry;
        self.set_nz(result);
        result
    }

    fn inc(&mut self, value: u8) -> u8 {
        let result = value.wrapping_add(1);
        self.set_nz(result);
        result
    }

    fn dec(&mut self, value: u8) -> u8 {
        let result = value.wrapping_sub(1);
        self.set_nz(result);
        result
    }

    /// TSB: the bits of A set in memory, the flags from what was there.
    fn tsb(&mut self, value: u8) -> u8 {
        self.p = (self.p & !(N | V | Z)) | (value & (N | V)) | if self.a & value == 0 { Z } else { 0 };
        value | self.a
    }

    /// TRB: the bits of A cleared in memory, the flags from what was there.
    fn trb(&mut self, value: u8) -> u8 {
        self.p = (self.p & !(N | V | Z)) | (value & (N | V)) | if self.a & value == 0 { Z } else { 0 };
        value & !self.a
    }

    /// A read, an idle cycle and a write of the changed value.
    fn modify<B2: Bus>(&mut self, bus: &mut B2, address: u16, op: fn(&mut Self, u8) -> u8) {
        let value = self.read(bus, address);
        bus.idle();
        let result = op(self, value);
        self.write(bus, address, result);
    }

    fn branch<B2: Bus>(&mut self, bus: &mut B2, taken: bool) {
        let displacement = self.fetch(bus);
        if taken {
            bus.idle();
            bus.idle();
            self.pc = self.pc.wrapping_add(signed(displacement));
        }
    }

    /// BBR and BBS: a bit of zero page, compared with what the instruction wants.
    fn bit_branch<B2: Bus>(&mut self, bus: &mut B2, mask: u8, want_set: bool) {
        let address = self.fetch(bus);
        bus.idle();
        let displacement = self.fetch(bus);
        bus.idle();
        let value = self.read(bus, zero_page(address));
        if (value & mask != 0) == want_set {
            bus.idle();
            bus.idle();
            self.pc = self.pc.wrapping_add(signed(displacement));
        }
    }

    /// RMB and SMB.
    fn bit_set<B2: Bus>(&mut self, bus: &mut B2, mask: u8, set: bool) {
        let address = self.zp(bus);
        let value = self.read(bus, address);
        bus.idle();
        bus.idle();
        self.write(bus, address, if set { value | mask } else { value & !mask });
    }

    /// TST: an immediate byte against memory.
    fn tst<B2: Bus>(&mut self, bus: &mut B2, mask: u8, address: u16) {
        let value = self.read(bus, address);
        bus.idle();
        self.p = (self.p & !(N | V | Z)) | (value & (N | V)) | if mask & value == 0 { Z } else { 0 };
    }

    fn tam<B2: Bus>(&mut self, bus: &mut B2) {
        let bits = self.fetch(bus);
        bus.idle();
        bus.idle();
        bus.idle();
        for page in 0..8 {
            if bits & (1 << page) != 0 {
                self.mpr[page] = self.a;
            }
        }
    }

    fn tma<B2: Bus>(&mut self, bus: &mut B2) {
        let bits = self.fetch(bus);
        bus.idle();
        bus.idle();
        // With several bits set the chip ORs the registers it puts on the bus. With none it is undefined.
        if bits != 0 {
            self.a = (0..8).filter(|page| bits & (1 << page) != 0).fold(0, |a, page| a | self.mpr[page]);
        }
    }

    /// ST0, ST1 and ST2: an immediate byte to a VDC register, whatever the MMU has mapped.
    fn store_vdc<B2: Bus>(&mut self, bus: &mut B2, address: u32) {
        let value = self.fetch(bus);
        bus.idle();
        bus.write_vdc(address, value);
    }

    /// TII, TDD, TIN, TIA and TAI: A, X and Y are saved around the copy and hold its addresses and length. The
    /// source and destination each move by `step` or alternate between +0 and +1 for a register pair.
    fn block<B2: Bus>(&mut self, bus: &mut B2, source: Step, destination: Step) {
        bus.idle();
        bus.idle();
        self.push(bus, self.y);
        self.push(bus, self.a);
        self.push(bus, self.x);
        let mut from = self.next_word(bus);
        let mut to = self.next_word(bus);
        let mut length = self.next_word(bus);
        bus.idle();
        bus.idle();
        let mut alternate = false;
        loop {
            let value = self.read(bus, from);
            bus.idle();
            self.write(bus, to, value);
            bus.idle();
            bus.idle();
            bus.idle();
            from = source.apply(from, alternate);
            to = destination.apply(to, alternate);
            alternate = !alternate;
            length = length.wrapping_sub(1);
            if length == 0 {
                break;
            }
        }
        self.x = self.pull(bus);
        self.a = self.pull(bus);
        self.y = self.pull(bus);
    }

    fn next_word<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        u16::from_le_bytes([lo, hi])
    }

    /// The interrupt or BRK sequence after its first two cycles: the return address and flags go on the stack and
    /// the vector is taken.
    fn enter<B2: Bus>(&mut self, bus: &mut B2, vector: u16, flags: u8) {
        let [lo, hi] = self.pc.to_le_bytes();
        self.push(bus, hi);
        self.push(bus, lo);
        self.push(bus, flags);
        self.p = (self.p | I) & !(D | T);
        let lo = self.read(bus, vector);
        let hi = self.read(bus, vector.wrapping_add(1));
        bus.idle();
        self.pc = u16::from_le_bytes([lo, hi]);
    }

    fn interrupt<B2: Bus>(&mut self, bus: &mut B2, pending: u8) {
        bus.idle();
        bus.idle();
        let vector = match pending {
            n if n & 4 != 0 => 0xfffa,
            n if n & 2 != 0 => 0xfff8,
            _ => 0xfff6,
        };
        self.enter(bus, vector, self.p & !(B | T));
    }

    /// Runs one instruction, or takes an interrupt.
    pub fn step<B2: Bus>(&mut self, bus: &mut B2) {
        let pending = bus.interrupts();
        if pending != 0 && !self.masked {
            self.interrupt(bus, pending);
            self.masked = true;
            return;
        }
        self.masked = self.p & I != 0;
        let opcode = self.fetch(bus);
        // The flag lasts for one instruction, the one after SET, whatever that instruction is.
        let t = self.p & T != 0;
        self.p &= !T;
        self.execute(bus, opcode, t);
    }

    /// One instruction, its opcode already fetched, with no look at the interrupt lines (for the test suite).
    pub fn step_no_interrupts<B2: Bus>(&mut self, bus: &mut B2) {
        let opcode = self.fetch(bus);
        let t = self.p & T != 0;
        self.p &= !T;
        self.execute(bus, opcode, t);
    }

    #[inline(always)]
    fn execute<B2: Bus>(&mut self, bus: &mut B2, opcode: u8, t: bool) {
        macro_rules! read {
            ($mode:ident) => {{
                let address = self.$mode(bus);
                self.read(bus, address)
            }};
        }
        macro_rules! store {
            ($mode:ident, $value:expr) => {{
                let address = self.$mode(bus);
                let value = $value;
                self.write(bus, address, value);
            }};
        }
        macro_rules! modify {
            ($mode:ident, $op:ident) => {{
                let address = self.$mode(bus);
                self.modify(bus, address, Self::$op);
            }};
        }
        macro_rules! accumulator {
            ($op:ident) => {{
                bus.idle();
                self.a = self.$op(self.a);
            }};
        }
        macro_rules! transfer {
            ($to:ident, $value:expr) => {{
                bus.idle();
                self.$to = $value;
                self.set_nz(self.$to);
            }};
        }
        macro_rules! flag {
            ($flag:expr, $on:expr) => {{
                bus.idle();
                self.set_flag($flag, $on);
            }};
        }
        macro_rules! push {
            ($value:expr) => {{
                bus.idle();
                let value = $value;
                self.push(bus, value);
            }};
        }
        macro_rules! pull {
            () => {{
                bus.idle();
                bus.idle();
                self.pull(bus)
            }};
        }
        match opcode {
            0x00 => {
                let padding = self.pc;
                let _ = self.read(bus, padding);
                self.pc = self.pc.wrapping_add(1);
                self.enter(bus, 0xfff6, (self.p & !T) | B);
            }
            0x01 => { let v = read!(izx); self.logic(bus, v, ora, t) }
            0x02 => { bus.idle(); bus.idle(); std::mem::swap(&mut self.x, &mut self.y) }
            0x03 => self.store_vdc(bus, ST0_ADDRESS),
            0x04 => modify!(zp, tsb),
            0x05 => { let v = read!(zp); self.logic(bus, v, ora, t) }
            0x06 => modify!(zp, asl),
            0x07 => self.bit_set(bus, 1 << 0, false),
            0x08 => push!(self.p | B),
            0x09 => { let v = self.fetch(bus); self.logic(bus, v, ora, t) }
            0x0a => accumulator!(asl),
            0x0c => modify!(abs, tsb),
            0x0d => { let v = read!(abs); self.logic(bus, v, ora, t) }
            0x0e => modify!(abs, asl),
            0x0f => self.bit_branch(bus, 1 << 0, false),

            0x10 => self.branch(bus, self.p & N == 0),
            0x11 => { let v = read!(izy); self.logic(bus, v, ora, t) }
            0x12 => { let v = read!(izp); self.logic(bus, v, ora, t) }
            0x13 => self.store_vdc(bus, ST1_ADDRESS),
            0x14 => modify!(zp, trb),
            0x15 => { let v = read!(zpx); self.logic(bus, v, ora, t) }
            0x16 => modify!(zpx, asl),
            0x17 => self.bit_set(bus, 1 << 1, false),
            0x18 => flag!(C, false),
            0x19 => { let v = read!(aby); self.logic(bus, v, ora, t) }
            0x1a => accumulator!(inc),
            0x1c => modify!(abs, trb),
            0x1d => { let v = read!(abx); self.logic(bus, v, ora, t) }
            0x1e => modify!(abx, asl),
            0x1f => self.bit_branch(bus, 1 << 1, false),

            0x20 => {
                let lo = self.fetch(bus);
                bus.idle();
                let [return_lo, return_hi] = self.pc.to_le_bytes();
                self.push(bus, return_hi);
                self.push(bus, return_lo);
                let hi = self.fetch(bus);
                bus.idle();
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x21 => { let v = read!(izx); self.logic(bus, v, and, t) }
            0x22 => { bus.idle(); bus.idle(); std::mem::swap(&mut self.a, &mut self.x) }
            0x23 => self.store_vdc(bus, ST2_ADDRESS),
            0x24 => { let v = read!(zp); self.bit(v) }
            0x25 => { let v = read!(zp); self.logic(bus, v, and, t) }
            0x26 => modify!(zp, rol),
            0x27 => self.bit_set(bus, 1 << 2, false),
            0x28 => { self.p = pull!() & !B; }
            0x29 => { let v = self.fetch(bus); self.logic(bus, v, and, t) }
            0x2a => accumulator!(rol),
            0x2c => { let v = read!(abs); self.bit(v) }
            0x2d => { let v = read!(abs); self.logic(bus, v, and, t) }
            0x2e => modify!(abs, rol),
            0x2f => self.bit_branch(bus, 1 << 2, false),

            0x30 => self.branch(bus, self.p & N != 0),
            0x31 => { let v = read!(izy); self.logic(bus, v, and, t) }
            0x32 => { let v = read!(izp); self.logic(bus, v, and, t) }
            0x34 => { let v = read!(zpx); self.bit(v) }
            0x35 => { let v = read!(zpx); self.logic(bus, v, and, t) }
            0x36 => modify!(zpx, rol),
            0x37 => self.bit_set(bus, 1 << 3, false),
            0x38 => flag!(C, true),
            0x39 => { let v = read!(aby); self.logic(bus, v, and, t) }
            0x3a => accumulator!(dec),
            0x3c => { let v = read!(abx); self.bit(v) }
            0x3d => { let v = read!(abx); self.logic(bus, v, and, t) }
            0x3e => modify!(abx, rol),
            0x3f => self.bit_branch(bus, 1 << 3, false),

            0x40 => {
                bus.idle();
                bus.idle();
                self.p = self.pull(bus) & !B;
                let lo = self.pull(bus);
                let hi = self.pull(bus);
                bus.idle();
                self.pc = u16::from_le_bytes([lo, hi]);
                // The flags it restored count at once.
                self.masked = self.p & I != 0;
            }
            0x41 => { let v = read!(izx); self.logic(bus, v, eor, t) }
            0x42 => { bus.idle(); bus.idle(); std::mem::swap(&mut self.a, &mut self.y) }
            0x43 => self.tma(bus),
            0x44 => {
                let displacement = self.fetch(bus);
                bus.idle();
                let [lo, hi] = self.pc.wrapping_sub(1).to_le_bytes();
                self.push(bus, hi);
                self.push(bus, lo);
                bus.idle();
                bus.idle();
                bus.idle();
                self.pc = self.pc.wrapping_add(signed(displacement));
            }
            0x45 => { let v = read!(zp); self.logic(bus, v, eor, t) }
            0x46 => modify!(zp, lsr),
            0x47 => self.bit_set(bus, 1 << 4, false),
            0x48 => push!(self.a),
            0x49 => { let v = self.fetch(bus); self.logic(bus, v, eor, t) }
            0x4a => accumulator!(lsr),
            0x4c => {
                let lo = self.fetch(bus);
                let hi = self.fetch(bus);
                bus.idle();
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x4d => { let v = read!(abs); self.logic(bus, v, eor, t) }
            0x4e => modify!(abs, lsr),
            0x4f => self.bit_branch(bus, 1 << 4, false),

            0x50 => self.branch(bus, self.p & V == 0),
            0x51 => { let v = read!(izy); self.logic(bus, v, eor, t) }
            0x52 => { let v = read!(izp); self.logic(bus, v, eor, t) }
            0x53 => self.tam(bus),
            0x54 => { bus.idle(); bus.idle(); self.high_speed = false; bus.set_high_speed(false) }
            0x55 => { let v = read!(zpx); self.logic(bus, v, eor, t) }
            0x56 => modify!(zpx, lsr),
            0x57 => self.bit_set(bus, 1 << 5, false),
            0x58 => flag!(I, false),
            0x59 => { let v = read!(aby); self.logic(bus, v, eor, t) }
            0x5a => push!(self.y),
            0x5d => { let v = read!(abx); self.logic(bus, v, eor, t) }
            0x5e => modify!(abx, lsr),
            0x5f => self.bit_branch(bus, 1 << 5, false),

            0x60 => {
                bus.idle();
                bus.idle();
                let lo = self.pull(bus);
                let hi = self.pull(bus);
                bus.idle();
                bus.idle();
                self.pc = u16::from_le_bytes([lo, hi]).wrapping_add(1);
            }
            0x61 => { let v = read!(izx); self.adc(bus, v, t) }
            0x62 => { bus.idle(); self.a = 0 }
            0x64 => store!(zp, 0),
            0x65 => { let v = read!(zp); self.adc(bus, v, t) }
            0x66 => modify!(zp, ror),
            0x67 => self.bit_set(bus, 1 << 6, false),
            0x68 => { let v = pull!(); self.a = v; self.set_nz(v) }
            0x69 => { let v = self.fetch(bus); self.adc(bus, v, t) }
            0x6a => accumulator!(ror),
            0x6c => {
                let pointer = self.abs(bus);
                self.jump_through(bus, pointer);
            }
            0x6d => { let v = read!(abs); self.adc(bus, v, t) }
            0x6e => modify!(abs, ror),
            0x6f => self.bit_branch(bus, 1 << 6, false),

            0x70 => self.branch(bus, self.p & V != 0),
            0x71 => { let v = read!(izy); self.adc(bus, v, t) }
            0x72 => { let v = read!(izp); self.adc(bus, v, t) }
            0x73 => self.block(bus, Step::Up, Step::Up),
            0x74 => store!(zpx, 0),
            0x75 => { let v = read!(zpx); self.adc(bus, v, t) }
            0x76 => modify!(zpx, ror),
            0x77 => self.bit_set(bus, 1 << 7, false),
            0x78 => flag!(I, true),
            0x79 => { let v = read!(aby); self.adc(bus, v, t) }
            0x7a => { let v = pull!(); self.y = v; self.set_nz(v) }
            0x7c => {
                let pointer = self.abx(bus);
                self.jump_through(bus, pointer);
            }
            0x7d => { let v = read!(abx); self.adc(bus, v, t) }
            0x7e => modify!(abx, ror),
            0x7f => self.bit_branch(bus, 1 << 7, false),

            0x80 => {
                let displacement = self.fetch(bus);
                bus.idle();
                bus.idle();
                self.pc = self.pc.wrapping_add(signed(displacement));
            }
            0x81 => store!(izx, self.a),
            0x82 => { bus.idle(); self.x = 0 }
            0x83 => { let mask = self.fetch(bus); let a = self.tst_zp(bus); self.tst(bus, mask, a) }
            0x84 => store!(zp, self.y),
            0x85 => store!(zp, self.a),
            0x86 => store!(zp, self.x),
            0x87 => self.bit_set(bus, 1 << 0, true),
            0x88 => transfer!(y, self.y.wrapping_sub(1)),
            0x89 => { let v = self.fetch(bus); self.bit(v) }
            0x8a => transfer!(a, self.x),
            0x8c => store!(abs, self.y),
            0x8d => store!(abs, self.a),
            0x8e => store!(abs, self.x),
            0x8f => self.bit_branch(bus, 1 << 0, true),

            0x90 => self.branch(bus, self.p & C == 0),
            0x91 => store!(izy, self.a),
            0x92 => store!(izp, self.a),
            0x93 => { let mask = self.fetch(bus); let a = self.tst_abs(bus); self.tst(bus, mask, a) }
            0x94 => store!(zpx, self.y),
            0x95 => store!(zpx, self.a),
            0x96 => store!(zpy, self.x),
            0x97 => self.bit_set(bus, 1 << 1, true),
            0x98 => transfer!(a, self.y),
            0x99 => store!(aby, self.a),
            0x9a => { bus.idle(); self.s = self.x }
            0x9c => store!(abs, 0),
            0x9d => store!(abx, self.a),
            0x9e => store!(abx, 0),
            0x9f => self.bit_branch(bus, 1 << 1, true),

            0xa0 => { let v = self.fetch(bus); self.y = v; self.set_nz(v) }
            0xa1 => { let v = read!(izx); self.a = v; self.set_nz(v) }
            0xa2 => { let v = self.fetch(bus); self.x = v; self.set_nz(v) }
            0xa3 => {
                let mask = self.fetch(bus);
                let a = self.tst_zp(bus);
                let a = zero_page((a as u8).wrapping_add(self.x));
                self.tst(bus, mask, a)
            }
            0xa4 => { let v = read!(zp); self.y = v; self.set_nz(v) }
            0xa5 => { let v = read!(zp); self.a = v; self.set_nz(v) }
            0xa6 => { let v = read!(zp); self.x = v; self.set_nz(v) }
            0xa7 => self.bit_set(bus, 1 << 2, true),
            0xa8 => transfer!(y, self.a),
            0xa9 => { let v = self.fetch(bus); self.a = v; self.set_nz(v) }
            0xaa => transfer!(x, self.a),
            0xac => { let v = read!(abs); self.y = v; self.set_nz(v) }
            0xad => { let v = read!(abs); self.a = v; self.set_nz(v) }
            0xae => { let v = read!(abs); self.x = v; self.set_nz(v) }
            0xaf => self.bit_branch(bus, 1 << 2, true),

            0xb0 => self.branch(bus, self.p & C != 0),
            0xb1 => { let v = read!(izy); self.a = v; self.set_nz(v) }
            0xb2 => { let v = read!(izp); self.a = v; self.set_nz(v) }
            0xb3 => {
                let mask = self.fetch(bus);
                let a = self.tst_abs(bus).wrapping_add(u16::from(self.x));
                self.tst(bus, mask, a)
            }
            0xb4 => { let v = read!(zpx); self.y = v; self.set_nz(v) }
            0xb5 => { let v = read!(zpx); self.a = v; self.set_nz(v) }
            0xb6 => { let v = read!(zpy); self.x = v; self.set_nz(v) }
            0xb7 => self.bit_set(bus, 1 << 3, true),
            0xb8 => flag!(V, false),
            0xb9 => { let v = read!(aby); self.a = v; self.set_nz(v) }
            0xba => transfer!(x, self.s),
            0xbc => { let v = read!(abx); self.y = v; self.set_nz(v) }
            0xbd => { let v = read!(abx); self.a = v; self.set_nz(v) }
            0xbe => { let v = read!(aby); self.x = v; self.set_nz(v) }
            0xbf => self.bit_branch(bus, 1 << 3, true),

            0xc0 => { let v = self.fetch(bus); self.compare(self.y, v) }
            0xc1 => { let v = read!(izx); self.compare(self.a, v) }
            0xc2 => { bus.idle(); self.y = 0 }
            0xc3 => self.block(bus, Step::Down, Step::Down),
            0xc4 => { let v = read!(zp); self.compare(self.y, v) }
            0xc5 => { let v = read!(zp); self.compare(self.a, v) }
            0xc6 => modify!(zp, dec),
            0xc7 => self.bit_set(bus, 1 << 4, true),
            0xc8 => transfer!(y, self.y.wrapping_add(1)),
            0xc9 => { let v = self.fetch(bus); self.compare(self.a, v) }
            0xca => transfer!(x, self.x.wrapping_sub(1)),
            0xcc => { let v = read!(abs); self.compare(self.y, v) }
            0xcd => { let v = read!(abs); self.compare(self.a, v) }
            0xce => modify!(abs, dec),
            0xcf => self.bit_branch(bus, 1 << 4, true),

            0xd0 => self.branch(bus, self.p & Z == 0),
            0xd1 => { let v = read!(izy); self.compare(self.a, v) }
            0xd2 => { let v = read!(izp); self.compare(self.a, v) }
            0xd3 => self.block(bus, Step::Up, Step::Fixed),
            0xd4 => { bus.idle(); bus.idle(); self.high_speed = true; bus.set_high_speed(true) }
            0xd5 => { let v = read!(zpx); self.compare(self.a, v) }
            0xd6 => modify!(zpx, dec),
            0xd7 => self.bit_set(bus, 1 << 5, true),
            0xd8 => flag!(D, false),
            0xd9 => { let v = read!(aby); self.compare(self.a, v) }
            0xda => push!(self.x),
            0xdd => { let v = read!(abx); self.compare(self.a, v) }
            0xde => modify!(abx, dec),
            0xdf => self.bit_branch(bus, 1 << 5, true),

            0xe0 => { let v = self.fetch(bus); self.compare(self.x, v) }
            0xe1 => { let v = read!(izx); self.sbc(bus, v) }
            0xe3 => self.block(bus, Step::Up, Step::Alternate),
            0xe4 => { let v = read!(zp); self.compare(self.x, v) }
            0xe5 => { let v = read!(zp); self.sbc(bus, v) }
            0xe6 => modify!(zp, inc),
            0xe7 => self.bit_set(bus, 1 << 6, true),
            0xe8 => transfer!(x, self.x.wrapping_add(1)),
            0xe9 => { let v = self.fetch(bus); self.sbc(bus, v) }
            0xec => { let v = read!(abs); self.compare(self.x, v) }
            0xed => { let v = read!(abs); self.sbc(bus, v) }
            0xee => modify!(abs, inc),
            0xef => self.bit_branch(bus, 1 << 6, true),

            0xf0 => self.branch(bus, self.p & Z != 0),
            0xf1 => { let v = read!(izy); self.sbc(bus, v) }
            0xf2 => { let v = read!(izp); self.sbc(bus, v) }
            0xf3 => self.block(bus, Step::Alternate, Step::Up),
            0xf4 => { bus.idle(); self.p |= T }
            0xf5 => { let v = read!(zpx); self.sbc(bus, v) }
            0xf6 => modify!(zpx, inc),
            0xf7 => self.bit_set(bus, 1 << 7, true),
            0xf8 => flag!(D, true),
            0xf9 => { let v = read!(aby); self.sbc(bus, v) }
            0xfa => { let v = pull!(); self.x = v; self.set_nz(v) }
            0xfd => { let v = read!(abx); self.sbc(bus, v) }
            0xfe => modify!(abx, inc),
            0xff => self.bit_branch(bus, 1 << 7, true),

            // The opcodes without an instruction do nothing, in two cycles.
            _ => bus.idle(),
        }
    }

    /// The zero-page operand of TST, and the two cycles before the access. The caller adds X for the indexed form.
    fn tst_zp<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let address = self.fetch(bus);
        bus.idle();
        bus.idle();
        zero_page(address)
    }

    /// The absolute operand of TST, and the two cycles before the access.
    fn tst_abs<B2: Bus>(&mut self, bus: &mut B2) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        bus.idle();
        bus.idle();
        u16::from_le_bytes([lo, hi])
    }

    fn jump_through<B2: Bus>(&mut self, bus: &mut B2, pointer: u16) {
        let lo = self.read(bus, pointer);
        let hi = self.read(bus, pointer.wrapping_add(1));
        bus.idle();
        self.pc = u16::from_le_bytes([lo, hi]);
    }
}

/// How an address moves in a block transfer.
#[derive(Clone, Copy)]
enum Step {
    Up,
    Down,
    Fixed,
    /// Between the address and the next one, for the VDC's or VCE's pair of data registers.
    Alternate,
}

impl Step {
    fn apply(self, address: u16, alternate: bool) -> u16 {
        match self {
            Step::Up => address.wrapping_add(1),
            Step::Down => address.wrapping_sub(1),
            Step::Fixed => address,
            Step::Alternate => {
                if alternate {
                    address.wrapping_sub(1)
                } else {
                    address.wrapping_add(1)
                }
            }
        }
    }
}
