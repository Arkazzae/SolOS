//! The behaviour the single-step suite cannot see: exceptions, interrupts, privilege, delay-slot rules and
//! the multiply-accumulate instructions, on a small flat memory with the console's alignment rules.

use dreamcast::cpu::{SR_BL, SR_MD, SR_RB, SR_S, SR_T};
use dreamcast::{Bus, Fault, Sh4};

const BASE: u32 = 0x8C00_0000;

struct Ram(Vec<u8>);

impl Ram {
    fn new() -> Ram {
        Ram(vec![0; 0x10000])
    }

    fn at(&self, addr: u32, size: u32, fault: fn(u32) -> Fault) -> Result<usize, Fault> {
        let off = addr.wrapping_sub(BASE) as usize;
        if addr & (size - 1) != 0 || off + size as usize > self.0.len() { Err(fault(addr)) } else { Ok(off) }
    }

    fn load(&mut self, addr: u32, code: &[u16]) {
        for (i, op) in code.iter().enumerate() {
            let at = (addr - BASE) as usize + i * 2;
            self.0[at..at + 2].copy_from_slice(&op.to_le_bytes());
        }
    }
}

impl Bus for Ram {
    fn fetch(&mut self, a: u32) -> Result<u16, Fault> {
        self.read16(a)
    }
    fn read8(&mut self, a: u32) -> Result<u8, Fault> {
        Ok(self.0[self.at(a, 1, Fault::address_error_read)?])
    }
    fn read16(&mut self, a: u32) -> Result<u16, Fault> {
        let o = self.at(a, 2, Fault::address_error_read)?;
        Ok(u16::from_le_bytes(self.0[o..o + 2].try_into().unwrap()))
    }
    fn read32(&mut self, a: u32) -> Result<u32, Fault> {
        let o = self.at(a, 4, Fault::address_error_read)?;
        Ok(u32::from_le_bytes(self.0[o..o + 4].try_into().unwrap()))
    }
    fn read64(&mut self, a: u32) -> Result<u64, Fault> {
        let o = self.at(a, 8, Fault::address_error_read)?;
        Ok(u64::from_le_bytes(self.0[o..o + 8].try_into().unwrap()))
    }
    fn write8(&mut self, a: u32, v: u8) -> Result<(), Fault> {
        let o = self.at(a, 1, Fault::address_error_write)?;
        self.0[o] = v;
        Ok(())
    }
    fn write16(&mut self, a: u32, v: u16) -> Result<(), Fault> {
        let o = self.at(a, 2, Fault::address_error_write)?;
        self.0[o..o + 2].copy_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn write32(&mut self, a: u32, v: u32) -> Result<(), Fault> {
        let o = self.at(a, 4, Fault::address_error_write)?;
        self.0[o..o + 4].copy_from_slice(&v.to_le_bytes());
        Ok(())
    }
    fn write64(&mut self, a: u32, v: u64) -> Result<(), Fault> {
        let o = self.at(a, 8, Fault::address_error_write)?;
        self.0[o..o + 8].copy_from_slice(&v.to_le_bytes());
        Ok(())
    }
}

const NOP: u16 = 0x0009;

/// A privileged CPU in register bank 0 with interrupts open, at BASE + 0x100.
fn cpu() -> Sh4 {
    let mut cpu = Sh4::new();
    cpu.set_sr(SR_MD);
    cpu.pc = BASE + 0x100;
    cpu.vbr = BASE + 0x1000;
    cpu
}

fn run(cpu: &mut Sh4, ram: &mut Ram, steps: usize) {
    for _ in 0..steps {
        cpu.step(ram);
    }
}

#[test]
fn reset_state_is_privileged_in_bank_one_with_interrupts_blocked() {
    let cpu = Sh4::new();
    assert_eq!(cpu.pc, 0xA000_0000);
    assert_eq!(cpu.sr, SR_MD | SR_RB | SR_BL | 0xF0);
    assert_eq!(cpu.fpscr, 0x0004_0001);
}

#[test]
fn trapa_saves_the_state_and_enters_the_general_handler() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0xC305, NOP]);
    c.r[0] = 11;
    c.r_bank[0] = 22;
    c.r[15] = 0x1234;
    let sr = c.sr;
    run(&mut c, &mut ram, 1);
    assert_eq!(c.pc, BASE + 0x1100);
    assert_eq!(c.spc, BASE + 0x102);
    assert_eq!((c.ssr, c.sgr, c.tra, c.expevt), (sr, 0x1234, 5 << 2, 0x160));
    assert_eq!(c.sr & (SR_MD | SR_RB | SR_BL), SR_MD | SR_RB | SR_BL);
    // The handler runs in register bank 1.
    assert_eq!((c.r[0], c.r_bank[0]), (22, 11));
}

#[test]
fn rte_runs_its_slot_in_the_old_bank_then_restores_sr_and_pc() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0xC305]);
    ram.load(BASE + 0x1100, &[0x002B, 0x7001]); // RTE; ADD #1,R0 in its slot
    c.r[0] = 5;
    c.r_bank[0] = 100;
    run(&mut c, &mut ram, 1);
    run(&mut c, &mut ram, 2);
    assert_eq!(c.pc, BASE + 0x102);
    assert_eq!(c.sr & (SR_RB | SR_BL), 0);
    // The slot added to bank 1's R0 before the bank switched back.
    assert_eq!((c.r[0], c.r_bank[0]), (5, 101));
}

#[test]
fn a_misaligned_load_is_an_address_error_that_changes_nothing() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0x6012]); // MOV.L @R1,R0
    c.r[1] = BASE + 0x2001;
    c.r[0] = 7;
    run(&mut c, &mut ram, 1);
    // The handler runs in bank 1, so the program's R0 is the other bank's, untouched.
    assert_eq!((c.expevt, c.tea, c.spc, c.r_bank[0]), (0x0E0, BASE + 0x2001, BASE + 0x100, 7));
    assert_eq!(c.pc, BASE + 0x1100);
}

#[test]
fn an_exception_in_a_delay_slot_returns_to_the_branch() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0xA010, 0x6012]); // BRA; MOV.L @R1,R0 faults
    c.r[1] = BASE + 0x2002;
    run(&mut c, &mut ram, 2);
    assert_eq!((c.expevt, c.spc), (0x0E0, BASE + 0x100));
}

#[test]
fn a_branch_in_a_delay_slot_is_a_slot_illegal_instruction() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0xA010, 0xA010]);
    run(&mut c, &mut ram, 2);
    assert_eq!((c.expevt, c.spc, c.pc), (0x1A0, BASE + 0x100, BASE + 0x1100));
}

#[test]
fn a_not_taken_bt_s_still_runs_its_slot() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0x8D10, 0x7001, NOP]); // BT/S, T clear; ADD #1,R0
    run(&mut c, &mut ram, 2);
    assert_eq!((c.r[0], c.pc), (1, BASE + 0x104));
    let mut c = cpu();
    c.sr |= SR_T;
    c.pc = BASE + 0x100;
    run(&mut c, &mut ram, 2);
    assert_eq!((c.r[0], c.pc), (1, BASE + 0x100 + 4 + 0x20));
}

#[test]
fn user_mode_has_no_privileged_instructions_or_bank_one() {
    let mut ram = Ram::new();
    let mut c = cpu();
    c.set_sr(0);
    ram.load(c.pc, &[0x400E]); // LDC R0,SR
    run(&mut c, &mut ram, 1);
    assert_eq!((c.expevt, c.spc), (0x180, BASE + 0x100));
    assert_eq!(c.sr & (SR_MD | SR_RB | SR_BL), SR_MD | SR_RB | SR_BL);
    // A user-mode SR with RB set still reaches bank 0.
    let mut c = cpu();
    c.set_sr(SR_RB);
    assert_eq!(c.sr & SR_RB, 0);
}

#[test]
fn writing_sr_swaps_the_banks_when_rb_changes() {
    let mut c = cpu();
    c.r[0] = 1;
    c.r_bank[0] = 2;
    c.set_sr(SR_MD | SR_RB);
    assert_eq!((c.r[0], c.r_bank[0]), (2, 1));
    c.set_sr(SR_MD | SR_RB | 0xF0);
    assert_eq!((c.r[0], c.r_bank[0]), (2, 1));
    c.set_sr(SR_MD);
    assert_eq!((c.r[0], c.r_bank[0]), (1, 2));
}

#[test]
fn the_fpu_disable_bit_stops_floating_point_instructions() {
    let mut ram = Ram::new();
    let mut c = cpu();
    c.set_sr(SR_MD | dreamcast::cpu::SR_FD);
    ram.load(c.pc, &[0xF000]); // FADD FR0,FR0
    run(&mut c, &mut ram, 1);
    assert_eq!((c.expevt, c.spc), (0x800, BASE + 0x100));
}

#[test]
fn interrupts_wait_for_the_mask_the_block_bit_and_the_delay_slot() {
    let mut ram = Ram::new();
    let mut c = cpu();
    c.set_sr(SR_MD | 0x50);
    assert!(!c.accepts_interrupt(5) && c.accepts_interrupt(6));
    c.set_sr(SR_MD | SR_BL);
    assert!(!c.accepts_interrupt(15));
    c.set_sr(SR_MD);
    ram.load(c.pc, &[0xA010, NOP]);
    run(&mut c, &mut ram, 1);
    assert!(!c.accepts_interrupt(15), "between a branch and its slot");
    run(&mut c, &mut ram, 1);
    assert!(c.accepts_interrupt(1));
    c.raise_interrupt(&mut ram, 0x600);
    assert_eq!((c.intevt, c.pc, c.spc), (0x600, BASE + 0x1600, BASE + 0x124));
    assert_ne!(c.sr & SR_BL, 0);
}

#[test]
fn sleep_waits_on_itself_and_an_interrupt_returns_after_it() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0x001B, NOP]);
    run(&mut c, &mut ram, 5);
    assert!(c.sleeping);
    assert_eq!(c.pc, BASE + 0x100);
    c.raise_interrupt(&mut ram, 0x400);
    assert_eq!(c.spc, BASE + 0x102);
    assert!(!c.sleeping);
}

#[test]
fn mac_l_accumulates_in_64_bits_or_saturates_to_48() {
    let mut ram = Ram::new();
    ram.0[0x2000..0x2004].copy_from_slice(&0x4000_0000u32.to_le_bytes());
    ram.0[0x2004..0x2008].copy_from_slice(&0x4000_0000u32.to_le_bytes());
    let mut c = cpu();
    ram.load(c.pc, &[0x001F]); // MAC.L @R1+,@R0+: R0 is read first
    c.r[0] = BASE + 0x2000;
    c.r[1] = BASE + 0x2004;
    run(&mut c, &mut ram, 1);
    assert_eq!(((c.mach as u64) << 32) | c.macl as u64, 1 << 60);
    assert_eq!((c.r[0], c.r[1]), (BASE + 0x2004, BASE + 0x2008));
    // With S set, the same product saturates at 2^47 - 1.
    let mut c = cpu();
    c.sr |= SR_S;
    c.r[0] = BASE + 0x2000;
    c.r[1] = BASE + 0x2004;
    run(&mut c, &mut ram, 1);
    assert_eq!(((c.mach as u64) << 32) | c.macl as u64, (1 << 47) - 1);
}

#[test]
fn mac_w_saturates_to_32_bits_and_flags_it_in_mach() {
    let mut ram = Ram::new();
    let mut c = cpu();
    c.sr |= SR_S;
    ram.load(c.pc, &[0x411F]); // MAC.W @R1+,@R1+: the two halfwords at R1
    ram.0[0x2000..0x2004].copy_from_slice(&[0xFF, 0x7F, 0xFF, 0x7F]);
    c.r[1] = BASE + 0x2000;
    c.macl = 0x7FFF_FFF0;
    run(&mut c, &mut ram, 1);
    assert_eq!((c.macl, c.mach & 1), (0x7FFF_FFFF, 1));
}

#[test]
fn shad_and_shld_shift_by_the_signed_count() {
    let mut ram = Ram::new();
    let mut c = cpu();
    ram.load(c.pc, &[0x414C]); // SHAD R4,R1
    c.r[1] = 0x8000_0000;
    c.r[4] = 0xFFFF_FFE0; // -32 shifts every bit out and leaves the sign
    run(&mut c, &mut ram, 1);
    assert_eq!(c.r[1], 0xFFFF_FFFF);
    let mut c = cpu();
    ram.load(c.pc, &[0x435D]); // SHLD R5,R3
    c.r[3] = 0x8000_0000;
    c.r[5] = 0xFFFF_FFFC; // -4
    run(&mut c, &mut ram, 1);
    assert_eq!(c.r[3], 0x0800_0000);
}
