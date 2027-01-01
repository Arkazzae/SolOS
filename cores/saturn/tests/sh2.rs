//! The SH-2 where the SH-4 suite does not reach: the multiply-accumulate instructions (the suite has no
//! file for MAC.L or MAC.W) and the edges of the carry instructions, which random data seldom meets, and
//! everything about delayed branches, exceptions, interrupts, SLEEP and the stack that a one-instruction
//! frame cannot show. Expected values are worked out from the manual's definitions, not from the core.
use savestate::State;
use saturn::sh2::{Bus, Sh2, SR_I_SHIFT, SR_MASK, SR_S, SR_T};

/// 128 KiB of big-endian memory, wrapped.
struct Mem(Vec<u8>);

impl Mem {
    fn new() -> Self {
        Mem(vec![0; 1 << 17])
    }
    fn put16(&mut self, a: u32, v: u16) {
        self.write16(a, v);
    }
    fn put32(&mut self, a: u32, v: u32) {
        self.write32(a, v);
    }
    fn get32(&mut self, a: u32) -> u32 {
        self.read32(a)
    }
    fn code(&mut self, at: u32, ops: &[u16]) {
        for (i, &op) in ops.iter().enumerate() {
            self.put16(at + 2 * i as u32, op);
        }
    }
}

impl Bus for Mem {
    fn read8(&mut self, a: u32) -> u8 {
        self.0[a as usize & 0x1ffff]
    }
    fn read16(&mut self, a: u32) -> u16 {
        u16::from_be_bytes([self.read8(a), self.read8(a + 1)])
    }
    fn read32(&mut self, a: u32) -> u32 {
        u32::from_be_bytes([self.read8(a), self.read8(a + 1), self.read8(a + 2), self.read8(a + 3)])
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.0[a as usize & 0x1ffff] = v;
    }
    fn write16(&mut self, a: u32, v: u16) {
        for (i, b) in v.to_be_bytes().into_iter().enumerate() {
            self.write8(a + i as u32, b);
        }
    }
    fn write32(&mut self, a: u32, v: u32) {
        for (i, b) in v.to_be_bytes().into_iter().enumerate() {
            self.write8(a + i as u32, b);
        }
    }
}

const NOP: u16 = 0x0009;

/// A CPU at 0x1000 with the stack at 0x8000, the code in place.
fn machine(code: &[u16]) -> (Sh2, Mem) {
    let mut mem = Mem::new();
    mem.code(0x1000, code);
    let mut cpu = Sh2::new();
    cpu.pc = 0x1000;
    cpu.r[15] = 0x8000;
    cpu.sr = 0; // interrupts unmasked; a test sets what it needs
    (cpu, mem)
}

fn one(code: &[u16], set: impl FnOnce(&mut Sh2, &mut Mem)) -> (Sh2, Mem, u32) {
    let (mut cpu, mut mem) = machine(code);
    set(&mut cpu, &mut mem);
    let cycles = cpu.step(&mut mem);
    (cpu, mem, cycles)
}

#[test]
fn mac_l_accumulates_signed_products_and_saturates_to_48_bits_with_s() {
    // MAC.L @R2+,@R1+ : R1 points at the first operand, R2 at the second.
    let run = |a: u32, b: u32, sr: u32, mach: u32, macl: u32| {
        let (cpu, _, _) = one(&[0x012f], |cpu, mem| {
            cpu.r[1] = 0x2000;
            cpu.r[2] = 0x2100;
            mem.put32(0x2000, a);
            mem.put32(0x2100, b);
            cpu.sr = sr;
            cpu.mach = mach;
            cpu.macl = macl;
        });
        assert_eq!((cpu.r[1], cpu.r[2]), (0x2004, 0x2104), "both pointers advance by four");
        (cpu.mach, cpu.macl)
    };
    // 0x10000000 * 0x10 = 2^32, on top of 0x10.
    assert_eq!(run(0x1000_0000, 0x10, 0, 0, 0x10), (1, 0x10));
    // -3 * 5 = -15 from zero: all ones with the low bits 0xfffffff1.
    assert_eq!(run(0xffff_fffd, 5, 0, 0, 0), (0xffff_ffff, 0xffff_fff1));
    // Without S the sum wraps in 64 bits.
    assert_eq!(run(2, 3, 0, 0x7fff_ffff, 0xffff_ffff), (0x8000_0000, 5));
    // With S it stops at the largest and the smallest 48-bit values.
    assert_eq!(run(0x20, 1, SR_S, 0x7fff, 0xffff_fff0), (0x7fff, 0xffff_ffff));
    assert_eq!(run(0xffff_ffff, 1, SR_S, 0xffff_8000, 0), (0xffff_8000, 0));
    // And does not touch a sum that fits.
    assert_eq!(run(2, 3, SR_S, 0, 5), (0, 11));
}

#[test]
fn mac_w_saturates_macl_with_s_and_marks_the_overflow_in_mach() {
    // MAC.W @R2+,@R1+ with 16-bit operands.
    let run = |a: u16, b: u16, sr: u32, mach: u32, macl: u32| {
        let (cpu, _, _) = one(&[0x412f], |cpu, mem| {
            cpu.r[1] = 0x2000;
            cpu.r[2] = 0x2100;
            mem.put16(0x2000, a);
            mem.put16(0x2100, b);
            cpu.sr = sr;
            cpu.mach = mach;
            cpu.macl = macl;
        });
        assert_eq!((cpu.r[1], cpu.r[2]), (0x2002, 0x2102), "both pointers advance by two");
        (cpu.mach, cpu.macl)
    };
    // 0x7fff * 0x7fff = 0x3fff0001 on top of 0x7fffffff, in 64 bits.
    assert_eq!(run(0x7fff, 0x7fff, 0, 0, 0x7fff_ffff), (0, 0xbfff_0000));
    // A negative product borrows through MACH.
    assert_eq!(run(0xffff, 1, 0, 0, 0), (0xffff_ffff, 0xffff_ffff));
    // With S the sum stays in MACL, limited, and MACH's bit 0 says it was.
    assert_eq!(run(8, 8, SR_S, 0, 0x7fff_fff0), (1, 0x7fff_ffff));
    assert_eq!(run(0xffff, 1, SR_S, 0, 0x8000_0000), (1, 0x8000_0000));
    assert_eq!(run(2, 3, SR_S, 0, 10), (0, 16));
}

#[test]
fn the_carry_instructions_at_their_edges() {
    // ADDC R2,R1 / SUBC R2,R1 / NEGC R2,R1 : (R1, R2, T) -> (R1, T)
    let run = |op: u16, r1: u32, r2: u32, t: u32| {
        let (cpu, _, _) = one(&[op], |cpu, _| {
            cpu.r[1] = r1;
            cpu.r[2] = r2;
            cpu.sr = t;
        });
        (cpu.r[1], cpu.sr & SR_T)
    };
    let (addc, subc, negc) = (0x312e, 0x312a, 0x612a);
    assert_eq!(run(addc, 5, 0, 0), (5, 0), "adding nothing carries nothing");
    assert_eq!(run(addc, 0xffff_ffff, 0, 1), (0, 1));
    assert_eq!(run(addc, 0xffff_ffff, 1, 0), (0, 1));
    assert_eq!(run(addc, 1, 2, 1), (4, 0));
    assert_eq!(run(subc, 5, 5, 0), (0, 0));
    assert_eq!(run(subc, 0, 0, 1), (0xffff_ffff, 1), "the borrow alone borrows");
    assert_eq!(run(subc, 0, 1, 0), (0xffff_ffff, 1));
    assert_eq!(run(subc, 5, 2, 1), (2, 0));
    assert_eq!(run(negc, 0, 0, 0), (0, 0));
    assert_eq!(run(negc, 0, 0, 1), (0xffff_ffff, 1));
    assert_eq!(run(negc, 0, 1, 0), (0xffff_ffff, 1));
    assert_eq!(run(negc, 0, 0x8000_0000, 1), (0x7fff_ffff, 1));
}

#[test]
fn delayed_branches_run_their_slot_then_jump() {
    // BRA +8 words from the branch's address + 4, the slot adds one to R3.
    let (cpu, _, cycles) = one(&[0xa008, 0x7301], |_, _| {});
    assert_eq!((cpu.pc, cpu.r[3]), (0x1014, 1));
    assert_eq!(cycles, 3, "the branch's two and the slot's one");
    // BSR: PR is the address after the slot.
    let (cpu, _, _) = one(&[0xb008, NOP], |_, _| {});
    assert_eq!((cpu.pc, cpu.pr), (0x1014, 0x1004));
    // JSR @R4 jumps to R4 as it was before the slot (MOV #0,R4) changed it.
    let (cpu, _, _) = one(&[0x440b, 0xe400], |cpu, _| cpu.r[4] = 0x3000);
    assert_eq!((cpu.pc, cpu.pr, cpu.r[4]), (0x3000, 0x1004, 0));
    // RTS, JMP, BRAF.
    let (cpu, _, _) = one(&[0x000b, NOP], |cpu, _| cpu.pr = 0x4000);
    assert_eq!(cpu.pc, 0x4000);
    let (cpu, _, _) = one(&[0x452b, NOP], |cpu, _| cpu.r[5] = 0x5000);
    assert_eq!(cpu.pc, 0x5000);
    let (cpu, _, _) = one(&[0x0523, NOP], |cpu, _| cpu.r[5] = 0x100);
    assert_eq!(cpu.pc, 0x1000 + 4 + 0x100);
    let (cpu, _, _) = one(&[0x0503, NOP], |cpu, _| cpu.r[5] = 0x100);
    assert_eq!((cpu.pc, cpu.pr), (0x1104, 0x1004), "BSRF");
}

#[test]
fn conditional_branches_taken_and_not() {
    // BT +5: taken to 0x1000 + 4 + 10 in three cycles, else on to the next in one.
    let (cpu, _, cycles) = one(&[0x8905], |cpu, _| cpu.sr = SR_T);
    assert_eq!((cpu.pc, cycles), (0x100e, 3));
    let (cpu, _, cycles) = one(&[0x8905], |_, _| {});
    assert_eq!((cpu.pc, cycles), (0x1002, 1));
    // BF/S +3 with a slot: taken, the slot runs; not taken, it is the next instruction, run on its own.
    let (cpu, _, _) = one(&[0x8f03, 0x7301], |_, _| {});
    assert_eq!((cpu.pc, cpu.r[3]), (0x100a, 1));
    let (cpu, _, cycles) = one(&[0x8f03, 0x7301], |cpu, _| cpu.sr = SR_T);
    assert_eq!((cpu.pc, cpu.r[3], cycles), (0x1002, 0, 1));
}

#[test]
fn rte_pops_the_pc_then_the_sr_and_runs_its_slot() {
    let (cpu, _, cycles) = one(&[0x002b, 0x7301], |cpu, mem| {
        cpu.r[15] = 0x7ff8;
        mem.put32(0x7ff8, 0x6000);
        mem.put32(0x7ffc, 0xffff_ffff);
    });
    assert_eq!((cpu.pc, cpu.r[15], cpu.sr, cpu.r[3]), (0x6000, 0x8000, SR_MASK, 1));
    assert_eq!(cycles, 5);
}

#[test]
fn a_trap_stacks_the_sr_and_the_next_pc_and_takes_its_vector() {
    let (cpu, mut mem, cycles) = one(&[0xc320], |cpu, mem| {
        cpu.vbr = 0x400;
        cpu.sr = 0x93;
        mem.put32(0x400 + 0x20 * 4, 0x5000);
    });
    assert_eq!((cpu.pc, cpu.r[15], cycles), (0x5000, 0x7ff8, 8));
    assert_eq!(mem.get32(0x7ff8), 0x1002);
    assert_eq!(mem.get32(0x7ffc), 0x93);
}

#[test]
fn an_illegal_instruction_and_an_illegal_slot_take_their_vectors() {
    // 0xf000 is the SH-4's floating point: illegal here.
    let (cpu, mut mem, _) = one(&[0xf000], |_, mem| mem.put32(4 * 4, 0x5000));
    assert_eq!((cpu.pc, cpu.r[15], mem.get32(0x7ff8)), (0x5000, 0x7ff8, 0x1000));
    // A branch in a delay slot.
    let (cpu, _, _) = one(&[0xa008, 0xa008], |_, mem| mem.put32(6 * 4, 0x6000));
    assert_eq!((cpu.pc, cpu.r[15]), (0x6000, 0x7ff8));
}

#[test]
fn a_misaligned_access_is_an_address_error_that_changes_nothing() {
    // MOV.L @R1,R0 and MOV.L @R1+,R0 on an odd address.
    for op in [0x6012, 0x6016] {
        let (cpu, _, _) = one(&[op], |cpu, mem| {
            cpu.r[1] = 0x2001;
            cpu.r[0] = 7;
            mem.put32(9 * 4, 0x7000);
        });
        assert_eq!((cpu.pc, cpu.r[0], cpu.r[1]), (0x7000, 7, 0x2001), "{op:#x}");
    }
    // An instruction fetched from an odd address.
    let (mut cpu, mut mem) = machine(&[NOP]);
    mem.put32(9 * 4, 0x7000);
    cpu.pc = 0x1001;
    cpu.step(&mut mem);
    assert_eq!(cpu.pc, 0x7000);
}

#[test]
fn interrupts_by_level_the_nmi_and_what_blocks_them() {
    let setup = |sr: u32| {
        let (mut cpu, mut mem) = machine(&[NOP, NOP, NOP]);
        cpu.sr = sr;
        mem.put32(0x40 * 4, 0x9000);
        (cpu, mem)
    };
    // Level 5 against a mask of 4 is taken: SR keeps its bits but the mask becomes 5.
    let (mut cpu, mut mem) = setup(4 << SR_I_SHIFT | SR_T);
    assert_eq!(cpu.interrupt(&mut mem, 5, 0x40), Some(8));
    assert_eq!((cpu.pc, cpu.mask(), cpu.r[15]), (0x9000, 5, 0x7ff8));
    assert_eq!((mem.get32(0x7ff8), mem.get32(0x7ffc)), (0x1000, 4 << SR_I_SHIFT | SR_T));
    // The same level, or a lower one, is masked.
    let (mut cpu, mut mem) = setup(5 << SR_I_SHIFT);
    assert_eq!(cpu.interrupt(&mut mem, 5, 0x40), None);
    assert_eq!(cpu.interrupt(&mut mem, 4, 0x40), None);
    assert_eq!(cpu.pc, 0x1000);
    // The NMI is never masked and raises the mask to 15.
    let (mut cpu, mut mem) = setup(15 << SR_I_SHIFT);
    assert!(cpu.interrupt(&mut mem, 16, 0x40).is_some());
    assert_eq!(cpu.mask(), 15);
    // After a delayed branch and its slot an interrupt is taken, stacking the branch target (a loop of a
    // single `bra .` must stay interruptible); after loading SR the next instruction runs first.
    let (mut cpu, mut mem) = machine(&[0xa008, NOP]);
    mem.put32(0x40 * 4, 0x9000);
    cpu.step(&mut mem);
    assert!(cpu.interrupt(&mut mem, 5, 0x40).is_some());
    assert_eq!(mem.get32(cpu.r[15]), 0x1014);
    let (mut cpu, mut mem) = machine(&[0x410e, NOP]);
    mem.put32(0x40 * 4, 0x9000);
    cpu.step(&mut mem);
    assert_eq!(cpu.interrupt(&mut mem, 5, 0x40), None);
    cpu.step(&mut mem);
    assert!(cpu.interrupt(&mut mem, 5, 0x40).is_some());
}

#[test]
fn sleep_waits_for_an_interrupt_it_does_not_mask() {
    let (mut cpu, mut mem) = machine(&[0x001b, NOP]);
    mem.put32(0x40 * 4, 0x9000);
    cpu.sr = 3 << SR_I_SHIFT;
    cpu.step(&mut mem);
    assert!(cpu.sleeping);
    assert_eq!((cpu.step(&mut mem), cpu.pc), (1, 0x1002), "asleep, nothing runs");
    assert_eq!(cpu.interrupt(&mut mem, 3, 0x40), None, "masked: it sleeps on");
    assert!(cpu.sleeping);
    assert!(cpu.interrupt(&mut mem, 4, 0x40).is_some());
    assert!(!cpu.sleeping);
    assert_eq!(cpu.pc, 0x9000);
    assert_eq!(mem.get32(0x7ff8), 0x1002, "it comes back to after the SLEEP");
}

#[test]
fn tas_reads_sets_t_and_writes_the_byte_back_with_bit_7() {
    for (before, t, after) in [(0u8, SR_T, 0x80u8), (0x7f, 0, 0xff), (0x80, 0, 0x80)] {
        let (cpu, mut mem, cycles) = one(&[0x411b], |cpu, mem| {
            cpu.r[1] = 0x2000;
            mem.write8(0x2000, before);
        });
        assert_eq!((cpu.sr & SR_T, mem.read8(0x2000), cycles), (t, after, 4));
    }
}

#[test]
fn registers_that_are_both_address_and_data() {
    // MOV.L R15,@-R15 stores R15 as it was.
    let (cpu, mut mem, _) = one(&[0x2ff6], |_, _| {});
    assert_eq!((cpu.r[15], mem.get32(0x7ffc)), (0x7ffc, 0x8000));
    // MOV.L @R1+,R1: the loaded value wins over the increment.
    let (cpu, _, _) = one(&[0x6116], |cpu, mem| {
        cpu.r[1] = 0x2000;
        mem.put32(0x2000, 0x1234_5678);
    });
    assert_eq!(cpu.r[1], 0x1234_5678);
}

#[test]
fn pc_relative_loads_align_the_base_down() {
    // The instruction at 0x1002: its base is (0x1006 & !3) = 0x1004 for the long forms.
    let setup = |cpu: &mut Sh2, mem: &mut Mem| {
        cpu.pc = 0x1002;
        mem.put32(0x1008, 0x1234_5678);
        mem.put16(0x1008, 0x8001);
    };
    let (cpu, _, _) = one(&[NOP, 0xd001], setup);
    assert_eq!(cpu.r[0], 0x8001_5678, "MOV.L @(1,PC),R0 reads 0x1008 (the word was put over its top half)");
    let (cpu, _, _) = one(&[NOP, 0x9001], setup);
    assert_eq!(cpu.r[0], 0xffff_8001, "MOV.W @(1,PC),R0 reads 0x1006 + 2, sign-extended");
    let (cpu, _, _) = one(&[NOP, 0xc701], setup);
    assert_eq!(cpu.r[0], 0x1008, "MOVA @(1,PC),R0");
}

#[test]
fn loads_into_sr_keep_only_its_bits() {
    let (cpu, _, _) = one(&[0x410e], |cpu, _| cpu.r[1] = 0xffff_ffff);
    assert_eq!(cpu.sr, SR_MASK);
}

#[test]
fn reset_takes_the_pc_and_the_stack_from_the_first_vectors() {
    let mut mem = Mem::new();
    mem.put32(0, 0x1000);
    mem.put32(4, 0x8000);
    let mut cpu = Sh2::new();
    cpu.r[3] = 9;
    cpu.reset(&mut mem);
    assert_eq!((cpu.pc, cpu.r[15], cpu.r[3], cpu.sr), (0x1000, 0x8000, 0, 0xf0));
}

#[test]
fn the_state_round_trips() {
    let mut cpu = Sh2::new();
    cpu.r = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    (cpu.pc, cpu.pr, cpu.sr, cpu.gbr, cpu.vbr, cpu.mach, cpu.macl) = (0x1000, 0x2000, 0x93, 0x3000, 0x4000, 5, 6);
    cpu.sleeping = true;
    let mut bytes = Vec::new();
    cpu.save(&mut bytes);
    let mut back = Sh2::new();
    let mut input = &bytes[..];
    back.load(&mut input).unwrap();
    assert!(input.is_empty());
    assert_eq!((back.r, back.pc, back.pr, back.sr, back.gbr, back.vbr), (cpu.r, 0x1000, 0x2000, 0x93, 0x3000, 0x4000));
    assert_eq!((back.mach, back.macl, back.sleeping), (5, 6, true));
}
