//! The SCU's DSP: a small signal processor for the matrix and vector work 3D games hand it, with 256 words of program
//! RAM, four banks of 64 words of data RAM, a 32x32 multiplier and a 48-bit ALU, running at half the CPU clock.
//!
//! The host (the SH-2) reaches it through four ports (PPAF: control and flags, PPD: program upload, PDA/PDD: data
//! RAM address and data). The instruction set and the odd corners of it (the multiplier updated at the end of the
//! instruction, CT counters stepped once per instruction however many buses use them, the delayed PC load, DMA
//! address steps that differ from the SCU's own) follow the behaviour Sega's simulator showed, as the
//! BSD-licensed `scudsp` of MAME records it (copyright Angelo Salese and Mariusz Wojcieszek); this is an
//! independent implementation of the same instruction set.
//!
//! A DSP DMA is carried out at the instruction that starts it.
use savestate::state;

/// Flags as PPAF shows them.
const F_LE: u32 = 1 << 15;
const F_EX: u32 = 1 << 16;
const F_EP: u32 = 1 << 17;
const F_END: u32 = 1 << 18;
const F_V: u32 = 1 << 19;
const F_C: u32 = 1 << 20;
const F_Z: u32 = 1 << 21;
const F_S: u32 = 1 << 22;
const F_T0: u32 = 1 << 23;
/// The bits of PPAF the host reads back.
const FLAG_MASK: u32 = 0x06ff_8000;

/// What the DSP's DMA reaches: halfword accesses on the SCU's buses.
pub trait DspBus {
    fn read16(&mut self, addr: u32) -> u32;
    fn write16(&mut self, addr: u32, value: u32);
}

#[derive(Clone)]
pub struct Dsp {
    pub prog: [u32; 256],
    pub data: [[u32; 64]; 4],
    pc: u8,
    /// An instruction that runs once more at this address before the PC takes over (the delay slot of a jump).
    delay: Option<u8>,
    top: u8,
    lop: u16,
    ct: [u8; 4],
    rx: i32,
    ry: i32,
    mul: i64,
    alu: i64,
    ph: i16,
    pl: u32,
    ach: i16,
    acl: u32,
    ra0: u32,
    wa0: u32,
    /// The host's data RAM pointer (PDA).
    ra: u8,
    flags: u32,
    /// The program ended with an interrupt request that the SCU has not yet taken.
    end_irq: bool,
    /// RX or RY changed in this instruction: the product is taken at its end.
    mul_dirty: bool,
    /// The host asked for one instruction to be stepped.
    pending_step: bool,
}

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

state!(Dsp {
    prog, data, pc, delay, top, lop, ct, rx, ry, mul, alu, ph, pl, ach, acl, ra0, wa0, ra, flags, end_irq, mul_dirty,
    pending_step
});

fn sext(v: u32, bits: u32) -> u32 {
    ((v << (32 - bits)) as i32 >> (32 - bits)) as u32
}

impl Dsp {
    pub fn new() -> Self {
        Self {
            prog: [0; 256],
            data: [[0; 64]; 4],
            pc: 0,
            delay: None,
            top: 0,
            lop: 0,
            ct: [0; 4],
            rx: 0,
            ry: 0,
            mul: 0,
            alu: 0,
            ph: 0,
            pl: 0,
            ach: 0,
            acl: 0,
            ra0: 0,
            wa0: 0,
            ra: 0,
            flags: 0,
            end_irq: false,
            mul_dirty: false,
            pending_step: false,
        }
    }

    // ---- host ports -----------------------------------------------------------------------------------------

    pub fn step_pending(&self) -> bool {
        self.pending_step
    }

    pub fn executing(&self) -> bool {
        self.flags & F_EX != 0
    }

    /// PPAF read: the PC and the flags; reading acknowledges the overflow and end flags.
    pub fn read_ppaf(&mut self) -> u32 {
        let v = u32::from(self.pc.wrapping_add(1)) | (self.flags & FLAG_MASK);
        self.flags &= !(F_V | F_END);
        v
    }

    pub fn write_ppaf(&mut self, v: u32) {
        // EX, EP and the Z/S bits are plain; the PC loads when LE is set.
        self.flags = (self.flags & !0x0063_0000) | (v & 0x0063_0000);
        if v & F_LE != 0 {
            self.pc = v as u8;
        }
        if v & F_EP != 0 {
            self.pending_step = true;
        }
    }

    pub fn read_ppd(&mut self) -> u32 {
        0
    }

    pub fn write_ppd(&mut self, v: u32) {
        self.prog[usize::from(self.pc)] = v;
        self.pc = self.pc.wrapping_add(1);
    }

    pub fn read_pda(&mut self) -> u32 {
        0
    }

    pub fn write_pda(&mut self, v: u32) {
        self.ra = v as u8;
    }

    pub fn read_pdd(&mut self) -> u32 {
        let v = self.data[usize::from(self.ra >> 6)][usize::from(self.ra & 63)];
        self.ra = self.ra.wrapping_add(1);
        v
    }

    pub fn write_pdd(&mut self, v: u32) {
        self.data[usize::from(self.ra >> 6)][usize::from(self.ra & 63)] = v;
        self.ra = self.ra.wrapping_add(1);
    }

    /// DSTA's DSP part: DMA state, never busy here.
    pub fn dma_status(&self) -> u32 {
        0
    }

    /// Whether the program has ended with an interrupt request since the last call.
    pub fn take_end(&mut self) -> bool {
        std::mem::take(&mut self.end_irq)
    }

    // ---- execution ------------------------------------------------------------------------------------------

    fn mem_read(&mut self, bank: usize, step: bool) -> u32 {
        let v = self.data[bank][usize::from(self.ct[bank])];
        if step {
            self.ct[bank] = (self.ct[bank] + 1) & 63;
        }
        v
    }

    fn mem_write(&mut self, bank: usize, v: u32) {
        self.data[bank][usize::from(self.ct[bank])] = v;
        self.ct[bank] = (self.ct[bank] + 1) & 63;
    }

    /// A source of the X, Y and D1 buses: M0-M3 read, MC0-MC3 read and step CT (here deferred to the end of the
    /// instruction through `stepped`), ALL and ALH for the D1 bus.
    fn source(&mut self, code: u32, stepped: &mut [bool; 4], immediate_step: bool) -> u32 {
        match code {
            0..=3 => self.mem_read(code as usize, false),
            4..=7 => {
                let bank = (code & 3) as usize;
                if immediate_step {
                    self.mem_read(bank, true)
                } else {
                    stepped[bank] = true;
                    self.mem_read(bank, false)
                }
            }
            9 => self.alu as u32,
            10 => (self.alu >> 16) as u32,
            _ => 0,
        }
    }

    /// A destination of the D1 bus and of MVI.
    fn dest(&mut self, code: u32, v: u32) {
        match code {
            0..=3 => self.mem_write(code as usize, v),
            4 => {
                self.rx = v as i32;
                self.mul_dirty = true;
            }
            5 => {
                self.pl = v;
                self.ph = if (v as i32) < 0 { -1 } else { 0 };
            }
            6 => self.ra0 = v,
            7 => self.wa0 = v,
            10 => self.lop = (v & 0xfff) as u16,
            11 => self.top = v as u8,
            12..=15 => self.ct[(code & 3) as usize] = (v & 63) as u8,
            _ => {}
        }
    }

    fn set_flag(&mut self, flag: u32, on: bool) {
        if on {
            self.flags |= flag;
        } else {
            self.flags &= !flag;
        }
    }

    fn condition(&self, cond: u32) -> bool {
        let f = |bit: u32| self.flags & bit != 0;
        let hit = match cond & 0xf {
            1 => f(F_Z),
            2 => f(F_S),
            3 => f(F_Z) || f(F_S),
            4 => f(F_C),
            8 => f(F_T0),
            _ => false,
        };
        if cond & 0x20 != 0 { hit } else { !hit }
    }

    /// Runs one instruction. A DMA goes through `bus`.
    pub fn step(&mut self, bus: &mut impl DspBus) {
        self.mul_dirty = false;
        let op = match self.delay.take() {
            Some(at) => self.prog[usize::from(at)],
            None => {
                let op = self.prog[usize::from(self.pc)];
                self.pc = self.pc.wrapping_add(1);
                op
            }
        };
        match op >> 30 {
            0 => self.operation(op),
            2 => self.mvi(op),
            3 => match (op >> 28) & 3 {
                0 => self.dma(op, bus),
                1 => self.jump(op),
                2 => self.lop_op(op),
                _ => self.end(op),
            },
            _ => {} // 01 is not an instruction; it does nothing
        }
        if self.mul_dirty {
            self.mul = i64::from(self.rx) * i64::from(self.ry);
        }
    }

    fn operation(&mut self, op: u32) {
        let (acl, pl) = (self.acl, self.pl);
        let mut stepped = [false; 4];
        // The ALU works on the values from before this instruction's moves.
        let (mut z, mut s, mut c, mut v) = (None, None, None, None);
        let low = |alu: i64, r: u32| (alu & !0xffff_ffff) | i64::from(r);
        match (op >> 26) & 15 {
            0x0 => self.alu = (i64::from(self.ach) << 32) | i64::from(acl),
            0x1 => {
                let r = acl & pl;
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(false));
            }
            0x2 => {
                let r = acl | pl;
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(false));
            }
            0x3 => {
                let r = acl ^ pl;
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(false));
            }
            0x4 => {
                let (r, carry) = acl.overflowing_add(pl);
                self.alu = low(self.alu, r);
                let over = (r ^ acl) & (r ^ pl) & 0x8000_0000 != 0;
                (z, s, c, v) = (Some(r == 0), Some(r >> 31 != 0), Some(carry), Some(over));
            }
            0x5 => {
                let (r, borrow) = acl.overflowing_sub(pl);
                self.alu = low(self.alu, r);
                let over = (acl ^ pl) & (acl ^ r) & 0x8000_0000 != 0;
                (z, s, c, v) = (Some(r == 0), Some(r >> 31 != 0), Some(borrow), Some(over));
            }
            0x6 => {
                let p = (i64::from(self.ph) << 32) | i64::from(pl);
                let a = (i64::from(self.ach) << 32) | i64::from(acl);
                let sum = p.wrapping_add(a);
                // A 48-bit result.
                self.alu = (sum << 16) >> 16;
                let r48 = sum & 0xffff_ffff_ffff;
                let over = (sum ^ p) & (sum ^ a) & (1 << 47) != 0;
                (z, s, c, v) = (Some(r48 == 0), Some(sum & (1 << 47) != 0), Some(sum & (1 << 48) != 0), Some(over));
            }
            0x8 => {
                let r = (acl >> 1) | (acl & 0x8000_0000);
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(acl & 1 != 0));
            }
            0x9 => {
                let r = acl.rotate_right(1);
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(acl & 1 != 0));
            }
            0xa => {
                let r = acl << 1;
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(acl >> 31 != 0));
            }
            0xb => {
                let r = acl.rotate_left(1);
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(acl >> 31 != 0));
            }
            0xf => {
                let r = acl.rotate_left(8);
                self.alu = low(self.alu, r);
                (z, s, c) = (Some(r == 0), Some(r >> 31 != 0), Some(acl & 0x0100_0000 != 0));
            }
            _ => {}
        }
        for (flag, val) in [(F_Z, z), (F_S, s), (F_C, c), (F_V, v)] {
            if let Some(on) = val {
                if flag == F_V {
                    // The overflow flag sticks until the host reads it.
                    if on {
                        self.flags |= F_V;
                    }
                } else {
                    self.set_flag(flag, on);
                }
            }
        }

        // X bus
        if op & 0x0200_0000 != 0 {
            self.rx = self.source((op >> 20) & 7, &mut stepped, false) as i32;
            self.mul_dirty = true;
        }
        match (op >> 23) & 3 {
            2 => {
                self.ph = (self.mul >> 32) as i16;
                self.pl = self.mul as u32;
            }
            3 => {
                self.pl = self.source((op >> 20) & 7, &mut stepped, false);
                self.ph = if (self.pl as i32) < 0 { -1 } else { 0 };
            }
            _ => {}
        }
        // Y bus
        if op & 0x0008_0000 != 0 {
            self.ry = self.source((op >> 14) & 7, &mut stepped, false) as i32;
            self.mul_dirty = true;
        }
        match (op >> 17) & 3 {
            1 => {
                self.ach = 0;
                self.acl = 0;
            }
            2 => {
                self.ach = (self.alu >> 32) as i16;
                self.acl = self.alu as u32;
            }
            3 => {
                self.acl = self.source((op >> 14) & 7, &mut stepped, false);
                self.ach = if (self.acl as i32) < 0 { -1 } else { 0 };
            }
            _ => {}
        }
        for (bank, step) in stepped.iter().enumerate() {
            if *step {
                self.ct[bank] = (self.ct[bank] + 1) & 63;
            }
        }
        // D1 bus
        match (op >> 12) & 3 {
            1 => self.dest((op >> 8) & 15, op as u8 as i8 as i32 as u32),
            3 => {
                let value = self.source(op & 15, &mut stepped, true);
                self.dest((op >> 8) & 15, value);
            }
            _ => {}
        }
    }

    fn mvi(&mut self, op: u32) {
        let dest = (op >> 26) & 15;
        let value = if op & 0x0200_0000 != 0 {
            if !self.condition((op >> 19) & 0x7f) {
                return;
            }
            sext(op & 0x7_ffff, 19)
        } else {
            sext(op & 0x1ff_ffff, 25)
        };
        if dest == 12 {
            // A load of the PC: the next instruction still runs, then the jump happens.
            self.delay = Some(self.pc);
            self.top = self.pc;
            self.pc = value as u8;
        } else {
            self.dest(dest, value);
        }
    }

    fn jump(&mut self, op: u32) {
        if op & 0x03f8_0000 == 0 || self.condition((op >> 19) & 0x7f) {
            self.delay = Some(self.pc);
            self.pc = op as u8;
        }
    }

    fn lop_op(&mut self, op: u32) {
        if self.lop != 0 {
            self.lop -= 1;
            self.delay = Some(self.pc);
            if op & 0x0800_0000 != 0 {
                self.pc = self.pc.wrapping_sub(1); // LPS: repeat the instruction after it
            } else {
                self.pc = self.top; // BTM: back to the top of the loop
            }
        }
    }

    fn end(&mut self, op: u32) {
        if op & 0x0800_0000 != 0 {
            self.flags |= F_END;
            self.end_irq = true;
        }
        self.flags &= !F_EX;
    }

    fn dma(&mut self, op: u32, bus: &mut impl DspBus) {
        let hold = op & 0x4000 != 0;
        let add_code = (op >> 15) & 7;
        let to_bus = op & 0x1000 != 0;
        let bank = ((op >> 8) & 3) as usize;
        let (size, mut add) = if op & 0x2000 != 0 {
            let mut st = [false; 4];
            let size = self.source(op & 15, &mut st, true);
            for (b, s) in st.iter().enumerate() {
                if *s {
                    self.ct[b] = (self.ct[b] + 1) & 63;
                }
            }
            (size, if add_code == 0 { 0 } else { 4 })
        } else {
            let add = [0, 4, 4, 16, 16, 64, 128, 256][add_code as usize];
            (op & 0xff, add)
        };
        let mut addr = if to_bus { self.wa0 << 2 } else { self.ra0 << 2 } & 0x27ff_ffff;
        if !to_bus {
            let top = addr & 0x0700_0000;
            if top == 0x0600_0000 {
                add = (1 << (add_code & 2)) & !1;
            }
            if top == 0x0500_0000 || addr & 0x00e0_0000 >= 0x00a0_0000 {
                add = 4;
            }
        }
        for _ in 0..size {
            if to_bus {
                let v = self.mem_read(bank, true);
                bus.write16(addr, v >> 16);
                bus.write16(addr + 2, v & 0xffff);
            } else {
                let v = bus.read16(addr) << 16 | bus.read16(addr + 2);
                self.mem_write(bank, v);
            }
            addr = addr.wrapping_add(add);
            if !hold {
                if to_bus {
                    self.wa0 = self.wa0.wrapping_add(add >> 2);
                } else {
                    self.ra0 = self.ra0.wrapping_add(add >> 2);
                }
            }
        }
    }

    /// Runs up to `n` instructions while the program executes (a stepped instruction counts too).
    pub fn run(&mut self, n: u32, bus: &mut impl DspBus) {
        if self.pending_step {
            self.pending_step = false;
            self.step(bus);
            self.flags &= !F_EP;
        }
        for _ in 0..n {
            if self.flags & F_EX == 0 {
                break;
            }
            self.step(bus);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flat memory for the DMA tests.
    struct Mem(Vec<u8>);

    impl DspBus for Mem {
        fn read16(&mut self, addr: u32) -> u32 {
            let a = (addr & 0xffff) as usize;
            u32::from(u16::from_be_bytes([self.0[a], self.0[a + 1]]))
        }
        fn write16(&mut self, addr: u32, value: u32) {
            let a = (addr & 0xffff) as usize;
            self.0[a..a + 2].copy_from_slice(&(value as u16).to_be_bytes());
        }
    }

    fn run(prog: &[u32]) -> (Dsp, Mem) {
        let mut d = Dsp::new();
        let mut mem = Mem(vec![0; 0x10000]);
        d.prog[..prog.len()].copy_from_slice(prog);
        d.flags |= F_EX;
        d.run(1000, &mut mem);
        (d, mem)
    }

    const END: u32 = 0xf000_0000;
    const ENDI: u32 = 0xf800_0000;

    #[test]
    fn multiply_add_and_store() {
        let mut d = Dsp::new();
        d.data[0][0] = 7;
        d.prog[..7].copy_from_slice(&[
            0x9000_0003, // MVI #3,RX
            0x0008_0000, // MOV M0,Y        (the product 3 * 7 is taken at the end of this instruction)
            0x0100_0000, // MOV MUL,P
            0x0002_0000, // CLR A
            0x1004_0000, // ADD, MOV ALU,A
            0x0000_3009, // MOV ALL,MC0
            END,
        ]);
        d.flags |= F_EX;
        d.run(100, &mut Mem(vec![]));
        assert_eq!(d.data[0][0], 21);
        assert_eq!(d.ct[0], 1);
        assert!(!d.executing());
    }

    #[test]
    fn lps_repeats_the_next_instruction_lop_plus_one_times() {
        let (d, _) = run(&[
            0x9400_0001, // MVI #1,PL
            0xa800_0003, // MVI #3,LOP
            0xe800_0000, // LPS
            0x1004_0000, // ADD, MOV ALU,A
            0x0000_3009, // MOV ALL,MC0
            END,
        ]);
        assert_eq!(d.data[0][0], 4);
    }

    #[test]
    fn a_jump_runs_the_instruction_after_it_first() {
        let (d, _) = run(&[
            0xd000_0003, // JMP 3
            0x9400_0005, // MVI #5,PL  (the delay slot)
            0x9400_0009, // MVI #9,PL  (skipped)
            END,
        ]);
        assert_eq!(d.pl, 5);
    }

    #[test]
    fn conditional_jumps_follow_the_flags() {
        // SUB leaves Z when the operands are equal: JMP Z skips the load that follows, JMP NZ does not.
        let prog = |jump: u32| {
            [
                0x9400_0004, // MVI #4,PL
                0x0002_0000, // CLR A
                0x1004_0000, // ADD, MOV ALU,A : A = 4
                0x1400_0000, // SUB : 4 - 4 = 0, Z
                jump,
                0x0000_0000, // NOP (the delay slot)
                0x9400_0063, // MVI #99,PL
                END,
            ]
        };
        let (d, _) = run(&prog(0xd108_0007)); // JMP Z,7
        assert_eq!(d.pl, 4);
        assert_ne!(d.flags & F_Z, 0);
        let (d, _) = run(&prog(0xd008_0007)); // JMP NZ,7: not taken
        assert_eq!(d.pl, 99);
    }

    #[test]
    fn mvi_into_pc_is_delayed_and_a_condition_can_skip_it() {
        let (d, _) = run(&[
            0x9400_0001, // MVI #1,PL
            0xb000_0004, // MVI #4,PC
            0x9400_0002, // MVI #2,PL (the delay slot)
            0x9400_0003, // MVI #3,PL (skipped)
            END,
        ]);
        assert_eq!(d.pl, 2);
    }

    #[test]
    fn dma_reads_words_from_the_bus_into_data_ram() {
        let mut d = Dsp::new();
        let mut mem = Mem(vec![0; 0x10000]);
        for i in 0..4u32 {
            mem.write16(0x100 + 4 * i, 0x1111 * (i + 1));
            mem.write16(0x102 + 4 * i, 0x2222 * (i + 1));
        }
        d.prog[..3].copy_from_slice(&[
            0x9800_0040, // MVI #0x40,RA0 (word address of byte 0x100)
            0xc000_8004, // DMA D0,M0 : 4 words, add 4
            END,
        ]);
        d.flags |= F_EX;
        d.run(100, &mut mem);
        assert_eq!(d.data[0][0], 0x1111_2222);
        assert_eq!(d.data[0][3], 0x4444_8888);
        assert_eq!(d.ra0, 0x40 + 4);
        assert_eq!(d.ct[0], 4);
    }

    #[test]
    fn dma_writes_data_ram_out_to_the_bus() {
        let mut d = Dsp::new();
        let mut mem = Mem(vec![0; 0x10000]);
        d.data[2][..2].copy_from_slice(&[0xaaaa_bbbb, 0xcccc_dddd]);
        d.prog[..3].copy_from_slice(&[
            0x9c00_0080, // MVI #0x80,WA0 (byte 0x200)
            0xc000_9202, // DMA M2,D0 : 2 words, add 4
            END,
        ]);
        d.flags |= F_EX;
        d.run(100, &mut mem);
        assert_eq!(mem.read16(0x200), 0xaaaa);
        assert_eq!(mem.read16(0x202), 0xbbbb);
        assert_eq!(mem.read16(0x204), 0xcccc);
        assert_eq!(mem.read16(0x206), 0xdddd);
    }

    #[test]
    fn the_host_loads_the_program_and_reads_the_end_flag() {
        let mut d = Dsp::new();
        d.write_ppaf(F_LE);
        for w in [0x9400_0007, ENDI] {
            d.write_ppd(w);
        }
        d.write_ppaf(F_LE); // PC back to 0
        d.write_ppaf(F_EX);
        d.run(10, &mut Mem(vec![]));
        assert_eq!(d.pl, 7);
        assert!(d.take_end());
        assert!(!d.take_end());
        let first = d.read_ppaf();
        assert_ne!(first & F_END, 0);
        assert_eq!(d.read_ppaf() & F_END, 0, "reading clears it");
    }

    #[test]
    fn data_ram_is_reached_by_pda_and_pdd_with_auto_increment() {
        let mut d = Dsp::new();
        d.write_pda(0x40 | 2);
        d.write_pdd(0xaaaa);
        d.write_pdd(0xbbbb);
        assert_eq!(d.data[1][2], 0xaaaa);
        assert_eq!(d.data[1][3], 0xbbbb);
        d.write_pda(0x40 | 2);
        assert_eq!(d.read_pdd(), 0xaaaa);
        assert_eq!(d.read_pdd(), 0xbbbb);
    }

    #[test]
    fn single_step_runs_one_instruction() {
        let mut d = Dsp::new();
        d.prog[..3].copy_from_slice(&[0x9400_0001, 0x9400_0002, END]);
        d.write_ppaf(F_EP);
        d.run(0, &mut Mem(vec![]));
        assert_eq!(d.pl, 1);
        d.write_ppaf(F_EP);
        d.run(0, &mut Mem(vec![]));
        assert_eq!(d.pl, 2);
    }
}
