//! ARM7TDMI (ARMv4T) and ARM946E-S (ARMv5TE) interpreters.
//! The ARM/Thumb instruction implementations share the GBA core's flag and
//! banking rules. Bus timings are approximate; caches and the MPU are not
//! simulated. CP15 state is retained so the machine can map its TCM windows.

#[path = "cpu/arm.rs"]
mod arm;
#[path = "cpu/thumb.rs"]
mod thumb;

use savestate::state;

pub trait Bus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    /// Aligned block transfers. A bus can map a whole run of plain RAM once.
    fn read_words(&mut self, addr: u32, words: &mut [u32]) {
        for (i, word) in words.iter_mut().enumerate() {
            *word = self.read32(addr.wrapping_add(i as u32 * 4));
        }
    }
    fn write_words(&mut self, addr: u32, words: &[u32]) {
        for (i, &word) in words.iter().enumerate() {
            self.write32(addr.wrapping_add(i as u32 * 4), word);
        }
    }
    /// Instruction fetches have their own TCM routing on ARM9.
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }
    fn fetch32(&mut self, addr: u32) -> u32 {
        self.read32(addr)
    }
    fn write8(&mut self, addr: u32, value: u8);
    fn write16(&mut self, addr: u32, value: u16);
    fn write32(&mut self, addr: u32, value: u32);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Core {
    Arm9,
    Arm7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    Swi(u8),
    Undefined { address: u32, opcode: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub cycles: u32,
    pub trap: Option<Trap>,
}

pub const Q: u32 = 1 << 27;
// CPSR: the condition flags, interrupts off, and the Thumb state.
pub const N: u32 = 1 << 31;
pub const Z: u32 = 1 << 30;
pub const C: u32 = 1 << 29;
pub const V: u32 = 1 << 28;
pub const I: u32 = 1 << 7;
pub const T: u32 = 1 << 5;

// Modes, in CPSR's low five bits.
pub const USER: u32 = 0x10;
pub const FIQ: u32 = 0x11;
pub const IRQ: u32 = 0x12;
pub const SUPERVISOR: u32 = 0x13;
pub const ABORT: u32 = 0x17;
pub const UNDEFINED: u32 = 0x1b;
pub const SYSTEM: u32 = 0x1f;

/// For each condition, the flag combinations (NZCV as a 4-bit number)
/// that pass it, as bits.
const CONDITIONS: [u16; 16] = {
    let mut table = [0u16; 16];
    let mut flags = 0;
    while flags < 16 {
        let (n, z, c, v) = (
            flags & 8 != 0,
            flags & 4 != 0,
            flags & 2 != 0,
            flags & 1 != 0,
        );
        let passes = [
            z,
            !z,
            c,
            !c,
            n,
            !n,
            v,
            !v,
            c && !z,
            !c || z,
            n == v,
            n != v,
            !z && n == v,
            z || n != v,
            true,
            false,
        ];
        let mut cond = 0;
        while cond < 16 {
            if passes[cond] {
                table[cond] |= 1 << flags;
            }
            cond += 1;
        }
        flags += 1;
    }
    table
};

/// Which set of r13 and r14 a mode has: user and system share one, and
/// a mode that is none of the chip's uses theirs.
fn bank(mode: u32) -> usize {
    match mode {
        FIQ => 1,
        IRQ => 2,
        SUPERVISOR => 3,
        ABORT => 4,
        UNDEFINED => 5,
        _ => 0,
    }
}

#[derive(Clone, Debug)]
pub struct Cpu {
    /// r0-r15 as the current mode sees them.
    pub r: [u32; 16],
    pub cpsr: u32,
    /// The saved PSRs of FIQ, IRQ, supervisor, abort and undefined modes.
    spsr: [u32; 5],
    /// r13 and r14 of each bank (user and system, then the modes with
    /// their own); the current mode's are in r.
    banked: [[u32; 2]; 6],
    /// r8-r12 of FIQ mode and of all the others: the set not in r.
    fiq_high: [u32; 5],
    other_high: [u32; 5],
    /// The next opcode fetch follows on from the last one (an S cycle,
    /// rather than N after a branch, a data access or an internal cycle).
    pub seq: bool,
    /// Halted (HALTCNT) until an interrupt is requested and enabled.
    pub halted: bool,
    arm9: bool,
    pub cp15_control: u32,
    pub dtcm_control: u32,
    pub itcm_control: u32,
    cp15: [u32; 128],
    cp15_regions: [u32; 8],
    /// Writes to coprocessor 15 so far (not part of the state): a loop that makes one is not idle.
    pub cp15_writes: u32,
    /// The ARM9's read and write page tables for the A64 recompiler's inline loads and stores
    /// (not part of the state; the dispatcher sets them before it runs a block).
    pub fast: [usize; 2],
}

state!(Cpu {
    r,
    cpsr,
    spsr,
    banked,
    fiq_high,
    other_high,
    seq,
    halted,
    arm9,
    cp15_control,
    dtcm_control,
    itcm_control,
    cp15,
    cp15_regions
});

impl Cpu {
    /// Direct-boot state. The host supplies each core's entry point and stack.
    pub fn new(core: Core, entry: u32, stack: u32) -> Self {
        let arm9 = core == Core::Arm9;
        let mut r = [0; 16];
        r[13] = stack;
        r[15] = entry & !1;
        let mut banked = [[0; 2]; 6];
        banked[bank(IRQ)][0] = stack.wrapping_add(0x100);
        banked[bank(SUPERVISOR)][0] = stack.wrapping_add(0x200);
        Self {
            r,
            cpsr: SYSTEM | if entry & 1 != 0 { T } else { 0 },
            spsr: [0; 5],
            banked,
            fiq_high: [0; 5],
            other_high: [0; 5],
            seq: false,
            halted: false,
            arm9,
            cp15_control: if arm9 { 0x0005_2078 } else { 0 },
            dtcm_control: 0x0080_000a,
            itcm_control: 0x20,
            cp15: [0; 128],
            cp15_regions: [0; 8],
            cp15_writes: 0,
            fast: [0; 2],
        }
    }

    pub fn core(&self) -> Core {
        if self.arm9 { Core::Arm9 } else { Core::Arm7 }
    }

    /// Runs one instruction; r15 is the next instruction address between steps.
    pub fn step(&mut self, bus: &mut impl Bus) -> Step {
        if self.halted {
            return Step {
                cycles: 1,
                trap: None,
            };
        }
        let thumb = self.thumb();
        let address = self.r[15] & if thumb { !1 } else { !3 };
        let opcode = if thumb {
            u32::from(bus.fetch16(address))
        } else {
            bus.fetch32(address)
        };
        self.run_opcode(bus, address, opcode, thumb)
    }

    /// Runs the instruction `opcode` found at `address` (the dynarec hands over what it does not
    /// translate); r15 is the next instruction address afterwards.
    pub fn run_opcode(&mut self, bus: &mut impl Bus, address: u32, opcode: u32, thumb: bool) -> Step {
        self.r[15] = address.wrapping_add(if thumb { 4 } else { 8 });
        let mut exec = Exec {
            cpu: self,
            bus,
            cycles: 1,
            trap: None,
            address,
            opcode,
            jumped: false,
        };
        if thumb {
            exec.execute_thumb(opcode as u16);
        } else if opcode >> 28 == 15 {
            // ARMv5's unconditional space has BLX immediate and prefetch hints.
            if exec.cpu.arm9 && opcode >> 25 & 7 == 5 {
                let offset = ((opcode << 8) as i32 >> 6) as u32 | (opcode >> 23 & 2);
                let target = exec.cpu.r[15].wrapping_add(offset);
                exec.cpu.r[14] = address.wrapping_add(4);
                exec.cpu.set_flag(T, true);
                exec.jump(target);
            } else if exec.cpu.arm9 && opcode & 0x0d70_f000 == 0x0550_f000 {
                // PLD is a cache hint with no architectural memory side effect.
            } else if exec.cpu.arm9 {
                exec.undefined();
            }
        } else if exec.cpu.condition(opcode >> 28) {
            exec.execute_arm(opcode);
        }
        if !exec.jumped {
            exec.cpu.r[15] = address.wrapping_add(if thumb { 2 } else { 4 });
        }
        Step {
            cycles: exec.cycles,
            trap: exec.trap,
        }
    }

    /// Enters IRQ mode between instructions. SUBS pc,lr,#4 resumes this PC.
    pub fn irq(&mut self) {
        let status = self.cpsr;
        let back = self.r[15].wrapping_add(4);
        self.switch_mode(IRQ);
        self.set_spsr(status);
        self.r[14] = back;
        self.cpsr = self.cpsr & !T | I;
        self.r[15] = if self.arm9 && self.cp15_control & (1 << 13) != 0 {
            0xffff_0018
        } else {
            0x18
        };
        self.halted = false;
    }

    /// BIOS IRQ epilogue, useful when the host supplies its own BIOS dispatcher.
    pub fn exception_return(&mut self) {
        let target = self.r[14].wrapping_sub(4);
        self.set_cpsr(self.spsr());
        self.r[15] = target & if self.thumb() { !1 } else { !3 };
    }

    pub fn set_bank_stack(&mut self, mode: u32, sp: u32) {
        if bank(mode) == bank(self.mode()) {
            self.r[13] = sp;
        } else {
            self.banked[bank(mode)][0] = sp;
        }
    }

    pub fn mode(&self) -> u32 {
        self.cpsr & 0x1f
    }

    pub fn thumb(&self) -> bool {
        self.cpsr & T != 0
    }

    pub fn condition(&self, cond: u32) -> bool {
        CONDITIONS[cond as usize] & 1 << (self.cpsr >> 28) != 0
    }

    pub fn flag(&self, flag: u32) -> bool {
        self.cpsr & flag != 0
    }

    pub fn set_flag(&mut self, flag: u32, on: bool) {
        if on {
            self.cpsr |= flag;
        } else {
            self.cpsr &= !flag;
        }
    }

    pub fn set_nz(&mut self, value: u32) {
        self.cpsr = self.cpsr & !(N | Z) | value & N | u32::from(value == 0) << 30;
    }

    /// Adds with a carry in, setting all four flags if asked; a - b is
    /// a + !b + 1, and its carry is "no borrow".
    pub fn add(&mut self, a: u32, b: u32, carry: bool, flags: bool) -> u32 {
        let wide = u64::from(a) + u64::from(b) + u64::from(carry);
        let result = wide as u32;
        if flags {
            self.set_nz(result);
            self.set_flag(C, wide >> 32 != 0);
            self.set_flag(V, (a ^ result) & (b ^ result) & 0x8000_0000 != 0);
        }
        result
    }

    pub fn sub(&mut self, a: u32, b: u32, carry: bool, flags: bool) -> u32 {
        self.add(a, !b, carry, flags)
    }

    /// Changes mode, swapping in its banked registers.
    pub fn switch_mode(&mut self, mode: u32) {
        let (from, to) = (bank(self.mode()), bank(mode));
        if from != to {
            self.banked[from] = [self.r[13], self.r[14]];
            [self.r[13], self.r[14]] = self.banked[to];
            if from == 1 {
                self.fiq_high.copy_from_slice(&self.r[8..13]);
                self.r[8..13].copy_from_slice(&self.other_high);
            } else if to == 1 {
                self.other_high.copy_from_slice(&self.r[8..13]);
                self.r[8..13].copy_from_slice(&self.fiq_high);
            }
        }
        self.cpsr = self.cpsr & !0x1f | mode;
    }

    /// Puts a whole new CPSR in place (from an SPSR, or MSR), mode and all.
    /// MRS and MSR, the ARM word `op` (the condition checked by the caller).
    pub fn psr_op(&mut self, op: u32) {
        if op & 1 << 21 == 0 {
            let value = if op & 1 << 22 != 0 { self.spsr() } else { self.cpsr };
            self.r[(op >> 12 & 15) as usize] = value;
            return;
        }
        let value = if op & 1 << 25 != 0 { (op & 0xff).rotate_right(op >> 7 & 0x1e) } else { self.r[op as usize & 15] };
        // The flags (bits 31-28; the ARM9 has the Q flag too) and control bits (7-0) are all the
        // ARM7TDMI has; user mode may only change the flags.
        let flags = if self.arm9 { 0xf800_0000 } else { 0xf000_0000 };
        let mut mask = 0;
        if op & 1 << 19 != 0 {
            mask |= flags;
        }
        if op & 1 << 16 != 0 {
            mask |= 0xff;
        }
        if op & 1 << 22 != 0 {
            let spsr = self.spsr();
            self.set_spsr(spsr & !mask | value & mask);
        } else {
            if self.mode() == USER {
                mask &= flags;
            }
            // MSR does not switch between ARM and Thumb.
            mask &= !T;
            self.set_cpsr(self.cpsr & !mask | value & mask);
        }
    }

    pub fn set_cpsr(&mut self, value: u32) {
        self.switch_mode(value & 0x1f | 0x10);
        self.cpsr = value | 0x10;
    }

    /// The current mode's SPSR; user and system mode have none, and read
    /// the CPSR.
    pub fn spsr(&self) -> u32 {
        match bank(self.mode()) {
            0 => self.cpsr,
            b => self.spsr[b - 1],
        }
    }

    pub fn set_spsr(&mut self, value: u32) {
        let b = bank(self.mode());
        if b > 0 {
            self.spsr[b - 1] = value;
        }
    }

    /// A register of user mode, whatever the mode (LDM and STM with ^).
    pub fn user_reg(&self, n: usize) -> u32 {
        match n {
            8..=12 if bank(self.mode()) == 1 => self.other_high[n - 8],
            13 | 14 if bank(self.mode()) != 0 => self.banked[0][n - 13],
            _ => self.r[n],
        }
    }

    pub fn set_user_reg(&mut self, n: usize, value: u32) {
        match n {
            8..=12 if bank(self.mode()) == 1 => self.other_high[n - 8] = value,
            13 | 14 if bank(self.mode()) != 0 => self.banked[0][n - 13] = value,
            _ => self.r[n] = value,
        }
    }
}

/// A shift by an amount in the opcode: LSL, LSR, ASR or ROR, where an
/// amount of 0 means no shift for LSL, 32 for LSR and ASR, and RRX (a
/// rotate through carry) for ROR. Gives the result and the carry out.
pub fn shift_by_immediate(kind: u32, amount: u32, value: u32, carry: bool) -> (u32, bool) {
    match (kind, amount) {
        (0, 0) => (value, carry),
        (0, _) => (value << amount, value >> (32 - amount) & 1 != 0),
        (1, 0) => (0, value >> 31 != 0),
        (1, _) => (value >> amount, value >> (amount - 1) & 1 != 0),
        (2, 0) => (((value as i32) >> 31) as u32, value >> 31 != 0),
        (2, _) => (
            ((value as i32) >> amount) as u32,
            value >> (amount - 1) & 1 != 0,
        ),
        (_, 0) => (u32::from(carry) << 31 | value >> 1, value & 1 != 0),
        _ => (value.rotate_right(amount), value >> (amount - 1) & 1 != 0),
    }
}

/// A shift by the bottom byte of a register, where 0 leaves the value and
/// the carry, and amounts of 32 and more shift everything out.
pub fn shift_by_register(kind: u32, amount: u32, value: u32, carry: bool) -> (u32, bool) {
    if amount == 0 {
        return (value, carry);
    }
    match kind {
        0 if amount < 32 => (value << amount, value >> (32 - amount) & 1 != 0),
        0 => (0, amount == 32 && value & 1 != 0),
        1 if amount < 32 => (value >> amount, value >> (amount - 1) & 1 != 0),
        1 => (0, amount == 32 && value >> 31 != 0),
        2 if amount < 32 => (
            ((value as i32) >> amount) as u32,
            value >> (amount - 1) & 1 != 0,
        ),
        2 => (((value as i32) >> 31) as u32, value >> 31 != 0),
        _ => match amount & 31 {
            0 => (value, value >> 31 != 0),
            r => (value.rotate_right(r), value >> (r - 1) & 1 != 0),
        },
    }
}

/// The internal cycles a multiply spends on its multiplier: one for each
/// byte, less the top bytes that are all 0 (or, signed, all 1).
pub fn multiply_cycles(multiplier: u32, signed: bool) -> u32 {
    let ones = if signed { !multiplier } else { multiplier };
    let top = |mask: u32| multiplier & mask == 0 || signed && ones & mask == 0;
    if top(0xffff_ff00) {
        1
    } else if top(0xffff_0000) {
        2
    } else if top(0xff00_0000) {
        3
    } else {
        4
    }
}

struct Exec<'a, B: Bus> {
    cpu: &'a mut Cpu,
    bus: &'a mut B,
    cycles: u32,
    trap: Option<Trap>,
    address: u32,
    opcode: u32,
    jumped: bool,
}

impl<B: Bus> Exec<'_, B> {
    fn idle(&mut self, cycles: u32) {
        self.cycles += cycles;
    }
    fn loop_branch(&mut self) {}
    fn jump(&mut self, target: u32) {
        self.cpu.r[15] = target & if self.cpu.thumb() { !1 } else { !3 };
        self.jumped = true;
        self.cycles += 2;
    }
    fn set_reg(&mut self, n: usize, value: u32) {
        if n == 15 {
            self.jump(value);
        } else {
            self.cpu.r[n] = value;
        }
    }
    /// ARMv5 loads into PC also exchange instruction sets.
    fn load_reg(&mut self, n: usize, value: u32) {
        if n == 15 && self.cpu.arm9 {
            self.cpu.set_flag(T, value & 1 != 0);
        }
        self.set_reg(n, value);
    }
    fn undefined(&mut self) {
        self.trap = Some(Trap::Undefined {
            address: self.address,
            opcode: self.opcode,
        });
    }
    fn swi(&mut self, number: u32) {
        self.trap = Some(Trap::Swi(number as u8));
    }
    fn read8(&mut self, addr: u32, _seq: bool) -> u8 {
        self.cycles += 1;
        self.bus.read8(addr)
    }
    fn read16(&mut self, addr: u32, _seq: bool) -> u16 {
        self.cycles += 1;
        self.bus.read16(addr & !1)
    }
    fn read32(&mut self, addr: u32, _seq: bool) -> u32 {
        self.cycles += 1;
        self.bus.read32(addr & !3)
    }
    fn read32_rotated(&mut self, addr: u32, seq: bool) -> u32 {
        self.read32(addr, seq).rotate_right((addr & 3) * 8)
    }
    fn read16_rotated(&mut self, addr: u32, seq: bool) -> u32 {
        let value = self.read16(addr, seq);
        if self.cpu.arm9 {
            u32::from(value)
        } else {
            u32::from(value).rotate_right((addr & 1) * 8)
        }
    }
    fn read16_signed(&mut self, addr: u32, seq: bool) -> u32 {
        if !self.cpu.arm9 && addr & 1 != 0 {
            self.read8(addr, seq) as i8 as u32
        } else {
            self.read16(addr, seq) as i16 as u32
        }
    }
    fn write8(&mut self, addr: u32, value: u8, _seq: bool) {
        self.cycles += 1;
        self.bus.write8(addr, value);
    }
    fn write16(&mut self, addr: u32, value: u16, _seq: bool) {
        self.cycles += 1;
        self.bus.write16(addr & !1, value);
    }
    fn write32(&mut self, addr: u32, value: u32, _seq: bool) {
        self.cycles += 1;
        self.bus.write32(addr & !3, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram([u8; 4096]);
    impl Default for Ram {
        fn default() -> Self {
            Self([0; 4096])
        }
    }
    impl Bus for Ram {
        fn read8(&mut self, addr: u32) -> u8 {
            self.0[addr as usize & 4095]
        }
        fn read16(&mut self, addr: u32) -> u16 {
            u16::from_le_bytes([self.read8(addr), self.read8(addr.wrapping_add(1))])
        }
        fn read32(&mut self, addr: u32) -> u32 {
            u32::from(self.read16(addr)) | u32::from(self.read16(addr.wrapping_add(2))) << 16
        }
        fn write8(&mut self, addr: u32, value: u8) {
            self.0[addr as usize & 4095] = value;
        }
        fn write16(&mut self, addr: u32, value: u16) {
            for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
                self.write8(addr.wrapping_add(i as u32), byte);
            }
        }
        fn write32(&mut self, addr: u32, value: u32) {
            for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
                self.write8(addr.wrapping_add(i as u32), byte);
            }
        }
    }
    fn arm(ops: &[u32], core: Core) -> (Cpu, Ram) {
        let mut ram = Ram::default();
        for (i, &op) in ops.iter().enumerate() {
            ram.write32(i as u32 * 4, op);
        }
        (Cpu::new(core, 0, 0x800), ram)
    }
    fn run(cpu: &mut Cpu, ram: &mut Ram, instructions: usize) {
        for _ in 0..instructions {
            assert_eq!(cpu.step(ram).trap, None);
        }
    }

    #[test]
    fn arm_program_runs_conditional_sum_loop_and_memory() {
        // mov r0,#5; mov r1,#0; add r1,r1,r0; subs r0,r0,#1;
        // bne 8; str r1,[r2]; ldr r3,[r2].
        let (mut cpu, mut ram) = arm(
            &[
                0xe3a0_0005,
                0xe3a0_1000,
                0xe081_1000,
                0xe250_0001,
                0x1aff_fffc,
                0xe582_1000,
                0xe592_3000,
            ],
            Core::Arm7,
        );
        cpu.r[2] = 0x100;
        run(&mut cpu, &mut ram, 19);
        assert_eq!(cpu.r[0], 0);
        assert_eq!(cpu.r[1], 15);
        assert_eq!(cpu.r[3], 15);
        assert_eq!(ram.read32(0x100), 15);
        assert!(cpu.flag(Z) && cpu.flag(C));
        assert_eq!(cpu.r[15], 28);
    }

    #[test]
    fn arm_blx_calls_thumb_and_bx_returns_to_arm() {
        let (mut cpu, mut ram) = arm(&[0xe12f_ff30, 0xe3a0_202a], Core::Arm9);
        cpu.r[0] = 0x101;
        ram.write16(0x100, 0x3107); // add r1,#7
        ram.write16(0x102, 0x4770); // bx lr
        run(&mut cpu, &mut ram, 1);
        assert!(cpu.thumb());
        assert_eq!(cpu.r[14], 4);
        run(&mut cpu, &mut ram, 3);
        assert!(!cpu.thumb());
        assert_eq!(cpu.r[1], 7);
        assert_eq!(cpu.r[2], 42);
    }

    #[test]
    fn thumb_blx_register_sets_thumb_return_address() {
        let (mut cpu, mut ram) = arm(&[], Core::Arm9);
        cpu.cpsr |= T;
        cpu.r[0] = 0x100;
        ram.write16(0, 0x4780); // blx r0
        ram.write16(2, 0x2106); // mov r1,#6
        ram.write32(0x100, 0xe12f_ff1e); // bx lr
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.r[14], 3);
        assert!(!cpu.thumb());
        run(&mut cpu, &mut ram, 2);
        assert!(cpu.thumb());
        assert_eq!(cpu.r[1], 6);
    }

    #[test]
    fn arm_blx_immediate_and_thumb_bl_halves_use_instruction_pc() {
        let (mut cpu, mut ram) = arm(&[0xfa00_0000], Core::Arm9);
        ram.write16(8, 0xf000); // bl prefix
        ram.write16(10, 0xf802); // bl suffix to address 16
        run(&mut cpu, &mut ram, 1);
        assert!(cpu.thumb());
        assert_eq!(cpu.r[15], 8);
        assert_eq!(cpu.r[14], 4);
        run(&mut cpu, &mut ram, 2);
        assert_eq!(cpu.r[15], 16);
        assert_eq!(cpu.r[14], 13);
    }

    #[test]
    fn arm9_load_to_pc_exchanges_state_but_arm7_does_not() {
        for core in [Core::Arm9, Core::Arm7] {
            let (mut cpu, mut ram) = arm(&[0xe592_f000], core); // ldr pc,[r2]
            cpu.r[2] = 0x80;
            ram.write32(0x80, 0x101);
            run(&mut cpu, &mut ram, 1);
            assert_eq!(cpu.r[15], 0x100);
            assert_eq!(cpu.thumb(), core == Core::Arm9);
        }
    }

    #[test]
    fn arm9_thumb_pop_can_return_to_arm() {
        for core in [Core::Arm9, Core::Arm7] {
            let (mut cpu, mut ram) = arm(&[], core);
            cpu.cpsr |= T;
            ram.write16(0, 0xbd00); // pop {pc}
            ram.write32(0x800, 0x100);
            run(&mut cpu, &mut ram, 1);
            assert_eq!(cpu.r[15], 0x100);
            assert_eq!(cpu.thumb(), core == Core::Arm7);
            assert_eq!(cpu.r[13], 0x804);
        }
    }

    #[test]
    fn irq_banks_registers_and_subs_pc_lr_returns_with_flags() {
        let (mut cpu, mut ram) = arm(&[], Core::Arm9);
        cpu.cp15_control &= !(1 << 13);
        cpu.r[15] = 0x102;
        cpu.cpsr = SYSTEM | T | C;
        let status = cpu.cpsr;
        cpu.set_bank_stack(IRQ, 0x900);
        cpu.irq();
        assert_eq!(cpu.mode(), IRQ);
        assert_eq!(cpu.r[15], 0x18);
        assert_eq!(cpu.r[14], 0x106);
        assert_eq!(cpu.r[13], 0x900);
        assert_eq!(cpu.spsr(), status);
        ram.write32(0x18, 0xe25e_f004); // subs pc,lr,#4
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.cpsr, status);
        assert_eq!(cpu.r[15], 0x102);
        assert_eq!(cpu.r[13], 0x800);
    }

    #[test]
    fn fiq_high_registers_and_user_bank_are_independent() {
        let (mut cpu, _) = arm(&[], Core::Arm7);
        cpu.r[8] = 0x1234;
        cpu.switch_mode(FIQ);
        assert_eq!(cpu.r[8], 0);
        cpu.r[8] = 0x5678;
        assert_eq!(cpu.user_reg(8), 0x1234);
        cpu.set_user_reg(13, 0x4321);
        cpu.switch_mode(SYSTEM);
        assert_eq!(cpu.r[8], 0x1234);
        assert_eq!(cpu.r[13], 0x4321);
        cpu.switch_mode(FIQ);
        assert_eq!(cpu.r[8], 0x5678);
    }

    #[test]
    fn arm_unaligned_ldr_rotates_aligned_word() {
        let (mut cpu, mut ram) = arm(&[0xe591_0001], Core::Arm9);
        cpu.r[1] = 0x100;
        ram.write32(0x100, 0x1122_3344);
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.r[0], 0x4411_2233);
    }

    #[test]
    fn doubleword_load_store_transfers_both_registers() {
        let (mut cpu, mut ram) = arm(&[0xe1c2_00d0, 0xe1c3_00f0], Core::Arm9);
        cpu.r[2] = 0x100;
        cpu.r[3] = 0x108;
        ram.write32(0x100, 0x1234_5678);
        ram.write32(0x104, 0x9abc_def0);
        run(&mut cpu, &mut ram, 2);
        assert_eq!(cpu.r[0], 0x1234_5678);
        assert_eq!(cpu.r[1], 0x9abc_def0);
        assert_eq!(ram.read32(0x108), 0x1234_5678);
        assert_eq!(ram.read32(0x10c), 0x9abc_def0);
    }

    #[test]
    fn signed_dsp_halfword_selection_and_accumulation() {
        for (opcode, expected) in [
            (0xe100_3281, 1u32),               // smlabb
            (0xe100_32c1, (-32764i32) as u32), // smlabt
            (0xe100_32a1, (-65531i32) as u32), // smlatb
        ] {
            let (mut cpu, mut ram) = arm(&[opcode], Core::Arm9);
            cpu.r[1] = 0x8001_ffff;
            cpu.r[2] = 0x7fff_0002;
            cpu.r[3] = 3;
            run(&mut cpu, &mut ram, 1);
            assert_eq!(cpu.r[0], expected, "{opcode:08x}");
        }
    }

    #[test]
    fn signed_word_halfword_multiply_extracts_high_32_bits() {
        let (mut cpu, mut ram) = arm(&[0xe120_3281, 0xe120_02a1], Core::Arm9);
        cpu.r[1] = 0x0001_0000;
        cpu.r[2] = 0x0000_fffe;
        cpu.r[3] = 3;
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.r[0], 1);
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.r[0], (-2i32) as u32);
    }

    #[test]
    fn saturating_arithmetic_has_sticky_q_and_preserves_nzcv() {
        let (mut cpu, mut ram) = arm(&[0xe102_0051, 0xe122_0051], Core::Arm9);
        cpu.cpsr |= C | Z;
        cpu.r[1] = 0x7fff_ffff;
        cpu.r[2] = 1;
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.r[0], 0x7fff_ffff);
        assert_eq!(cpu.cpsr & (N | Z | C | V | Q), Z | C | Q);
        cpu.r[1] = 0;
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.r[0], u32::MAX);
        assert!(cpu.flag(Q));
    }

    #[test]
    fn doubled_saturation_sets_q_even_if_final_sum_does_not_overflow() {
        let (mut cpu, mut ram) = arm(&[0xe142_0051], Core::Arm9); // qdadd r0,r1,r2
        cpu.r[1] = (-0x7fff_ffffi32) as u32;
        cpu.r[2] = 0x7fff_ffff;
        run(&mut cpu, &mut ram, 1);
        assert_eq!(cpu.r[0], 0);
        assert!(cpu.flag(Q));
    }

    #[test]
    fn cp15_identification_control_and_wait_for_interrupt() {
        let (mut cpu, mut ram) = arm(
            &[
                0xee10_0f10, // mrc p15,0,r0,c0,c0,0
                0xee01_1f10, // mcr p15,0,r1,c1,c0,0
                0xee11_2f10, // mrc p15,0,r2,c1,c0,0
                0xee07_0f90, // mcr p15,0,r0,c7,c0,4
            ],
            Core::Arm9,
        );
        cpu.r[1] = 0x0001_2078;
        run(&mut cpu, &mut ram, 4);
        assert_eq!(cpu.r[0], 0x4105_9461);
        assert_eq!(cpu.r[2], cpu.r[1]);
        assert!(cpu.halted);
        assert_eq!(cpu.r[15], 16);
        cpu.step(&mut ram);
        assert_eq!(cpu.r[15], 16);
    }

    #[test]
    fn arm9_extensions_are_undefined_on_arm7() {
        for opcode in [
            0xe16f_0f11,
            0xe12f_ff30,
            0xe102_0051,
            0xe100_3281,
            0xee10_0f10,
        ] {
            let (mut cpu, mut ram) = arm(&[opcode], Core::Arm7);
            assert_eq!(
                cpu.step(&mut ram).trap,
                Some(Trap::Undefined { address: 0, opcode })
            );
            assert_eq!(cpu.r[15], 4);
        }
    }

    #[test]
    fn software_interrupts_return_sdk_swi_numbers_and_advance() {
        let (mut cpu, mut ram) = arm(&[0xef03_0000], Core::Arm9);
        assert_eq!(cpu.step(&mut ram).trap, Some(Trap::Swi(3)));
        assert_eq!(cpu.r[15], 4);
        cpu.cpsr |= T;
        ram.write16(4, 0xdf05);
        assert_eq!(cpu.step(&mut ram).trap, Some(Trap::Swi(5)));
        assert_eq!(cpu.r[15], 6);
    }

    #[test]
    fn shift_boundary_counts_follow_arm_carry_rules() {
        assert_eq!(shift_by_immediate(3, 0, 3, true), (0x8000_0001, true));
        assert_eq!(shift_by_register(0, 32, 1, false), (0, true));
        assert_eq!(shift_by_register(0, 33, 1, true), (0, false));
        assert_eq!(
            shift_by_register(2, 255, 0x8000_0000, false),
            (u32::MAX, true)
        );
        assert_eq!(
            shift_by_register(3, 32, 0x8000_0001, false),
            (0x8000_0001, true)
        );
    }

    #[test]
    fn signed_long_multiply_and_dsp_long_accumulate_keep_all_64_bits() {
        let (mut cpu, mut ram) = arm(&[0xe0c3_2190], Core::Arm9); // smull r2,r3,r0,r1
        cpu.r[0] = (-2i32) as u32;
        cpu.r[1] = 3;
        run(&mut cpu, &mut ram, 1);
        assert_eq!((cpu.r[3], cpu.r[2]), (u32::MAX, 0xffff_fffa));

        let (mut cpu, mut ram) = arm(&[0xe143_0281], Core::Arm9); // smlalbb r0,r3,r1,r2
        cpu.r[0] = 1;
        cpu.r[3] = 0;
        cpu.r[1] = 0xffff;
        cpu.r[2] = 2;
        run(&mut cpu, &mut ram, 1);
        assert_eq!((cpu.r[3], cpu.r[0]), (u32::MAX, u32::MAX));
    }

    #[test]
    fn block_load_to_pc_uses_arm9_interworking_and_writeback() {
        let (mut cpu, mut ram) = arm(&[0xe8b2_8003], Core::Arm9); // ldmia r2!,{r0,r1,pc}
        cpu.r[2] = 0x100;
        ram.write32(0x100, 42);
        ram.write32(0x104, 84);
        ram.write32(0x108, 0x201);
        run(&mut cpu, &mut ram, 1);
        assert_eq!((cpu.r[0], cpu.r[1], cpu.r[2]), (42, 84, 0x10c));
        assert_eq!(cpu.r[15], 0x200);
        assert!(cpu.thumb());
    }

    #[test]
    fn save_state_restores_banked_modes_and_cp15_tcm_configuration() {
        use savestate::State;
        let (mut cpu, _) = arm(&[], Core::Arm9);
        cpu.r[8] = 123;
        cpu.switch_mode(FIQ);
        cpu.r[8] = 456;
        cpu.dtcm_control = 0x027e_000a;
        cpu.cp15_regions[4] = 0x0200_002d;
        let mut bytes = Vec::new();
        cpu.save(&mut bytes);
        let (mut restored, _) = arm(&[], Core::Arm7);
        let mut input = bytes.as_slice();
        restored.load(&mut input).unwrap();
        assert!(input.is_empty());
        assert_eq!(restored.core(), Core::Arm9);
        assert_eq!(restored.dtcm_control, 0x027e_000a);
        assert_eq!(restored.cp15_regions[4], 0x0200_002d);
        assert_eq!(restored.r[8], 456);
        restored.switch_mode(SYSTEM);
        assert_eq!(restored.r[8], 123);
    }
}
