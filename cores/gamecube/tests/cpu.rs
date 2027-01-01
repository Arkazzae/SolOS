use gamecube::cpu::{XER_CA, XER_OV, XER_SO};
use gamecube::{Cpu, CpuError, Memory, MemoryError};

fn d(op: u32, rt: u32, ra: u32, immediate: i16) -> u32 {
    op << 26 | rt << 21 | ra << 16 | immediate as u16 as u32
}

fn x(xo: u32, rt: u32, ra: u32, rb: u32, rc: bool) -> u32 {
    31 << 26 | rt << 21 | ra << 16 | rb << 11 | xo << 1 | u32::from(rc)
}

fn step(cpu: &mut Cpu, memory: &mut Memory, instruction: u32) {
    memory.write_u32(cpu.pc, instruction).unwrap();
    cpu.step(memory).unwrap();
}

#[test]
fn r0_is_a_register_except_in_address_and_addi_base_fields() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[0] = 7;
    step(&mut cpu, &mut mem, d(14, 1, 0, -1)); // li r1,-1
    assert_eq!(cpu.gpr[1], u32::MAX);
    step(&mut cpu, &mut mem, d(12, 2, 0, 3)); // addic r2,r0,3
    assert_eq!(cpu.gpr[2], 10);
    step(&mut cpu, &mut mem, d(24, 0, 3, 8)); // ori r3,r0,8
    assert_eq!(cpu.gpr[3], 15);
    step(&mut cpu, &mut mem, x(266, 0, 2, 3, false)); // add r0,r2,r3
    assert_eq!(cpu.gpr[0], 25);
}

#[test]
fn carry_chain_records_result_and_sticky_overflow() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = u32::MAX;
    cpu.gpr[2] = 1;
    step(&mut cpu, &mut mem, x(10, 3, 1, 2, true)); // addc.
    assert_eq!(cpu.gpr[3], 0);
    assert_eq!(cpu.xer, XER_CA);
    assert_eq!(cpu.cr >> 28, 2);
    step(&mut cpu, &mut mem, x(138, 4, 2, 2, false)); // adde
    assert_eq!(cpu.gpr[4], 3);
    assert_eq!(cpu.xer, 0);
    cpu.gpr[1] = i32::MAX as u32;
    step(&mut cpu, &mut mem, x(266 + 512, 3, 1, 2, true)); // addo.
    assert_eq!(cpu.gpr[3], 0x8000_0000);
    assert_eq!(cpu.xer, XER_OV | XER_SO);
    assert_eq!(cpu.cr >> 28, 9);
    step(&mut cpu, &mut mem, x(266 + 512, 3, 2, 2, true));
    assert_eq!(cpu.xer, XER_SO);
    assert_eq!(cpu.cr >> 28, 5);
    cpu.xer |= XER_OV;
    step(&mut cpu, &mut mem, x(266, 3, 2, 2, false));
    assert_eq!(cpu.xer, XER_OV | XER_SO); // OE=0 preserves OV.
}

#[test]
fn subtraction_has_powerpc_no_borrow_carry() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 9;
    cpu.gpr[2] = 4;
    step(&mut cpu, &mut mem, x(8, 3, 1, 2, false)); // subfc r3,r1,r2
    assert_eq!(cpu.gpr[3], (-5i32) as u32);
    assert_eq!(cpu.xer & XER_CA, 0);
    step(&mut cpu, &mut mem, x(136, 3, 2, 1, false)); // subfe r3,r2,r1
    assert_eq!(cpu.gpr[3], 4); // 9-4-(1-CA)
    assert_eq!(cpu.xer & XER_CA, XER_CA);
    step(&mut cpu, &mut mem, d(8, 3, 1, 9)); // subfic r3,r1,9
    assert_eq!(cpu.gpr[3], 0);
    assert_eq!(cpu.xer & XER_CA, XER_CA);
}

#[test]
fn unary_extended_arithmetic_uses_signed_overflow_and_unsigned_carry() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0;
    cpu.xer = XER_CA;
    step(&mut cpu, &mut mem, x(232, 2, 1, 0, false)); // subfme
    assert_eq!(cpu.gpr[2], u32::MAX);
    assert_eq!(cpu.xer & XER_CA, XER_CA);
    cpu.gpr[1] = i32::MIN as u32;
    step(&mut cpu, &mut mem, x(104 + 512, 2, 1, 0, true)); // nego.
    assert_eq!(cpu.gpr[2], i32::MIN as u32);
    assert_eq!(cpu.xer & (XER_OV | XER_SO), XER_OV | XER_SO);
}

#[test]
fn rotate_masks_number_bits_from_msb_and_can_wrap() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x1234_5678;
    // rlwinm r2,r1,8,0,7
    step(
        &mut cpu,
        &mut mem,
        21 << 26 | 1 << 21 | 2 << 16 | 8 << 11 | 7 << 1,
    );
    assert_eq!(cpu.gpr[2], 0x3400_0000);
    // rlwinm r2,r1,0,28,3: keep low and high nibbles.
    step(
        &mut cpu,
        &mut mem,
        21 << 26 | 1 << 21 | 2 << 16 | 28 << 6 | 3 << 1,
    );
    assert_eq!(cpu.gpr[2], 0x1000_0008);
    cpu.gpr[2] = u32::MAX;
    // rlwimi r2,r1,0,8,23: preserve outside mask.
    step(
        &mut cpu,
        &mut mem,
        20 << 26 | 1 << 21 | 2 << 16 | 8 << 6 | 23 << 1,
    );
    assert_eq!(cpu.gpr[2], 0xff34_56ff);
}

#[test]
fn shifts_use_low_six_bits_and_arithmetic_shift_updates_carry() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x8000_0001;
    for (amount, expected) in [
        (0, 0x8000_0001),
        (31, 0x8000_0000),
        (32, 0),
        (63, 0),
        (64, 0x8000_0001),
    ] {
        cpu.gpr[3] = amount;
        step(&mut cpu, &mut mem, x(24, 1, 2, 3, false));
        assert_eq!(cpu.gpr[2], expected, "shift {amount}");
    }
    cpu.gpr[3] = 32;
    step(&mut cpu, &mut mem, x(792, 1, 2, 3, false));
    assert_eq!(cpu.gpr[2], u32::MAX);
    assert_eq!(cpu.xer & XER_CA, XER_CA);
    step(&mut cpu, &mut mem, x(824, 1, 2, 0, false)); // srawi shift0 clears CA
    assert_eq!(cpu.gpr[2], 0x8000_0001);
    assert_eq!(cpu.xer & XER_CA, 0);
}

#[test]
fn branches_decrement_ctr_and_link_even_when_not_taken() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.pc = 0x100;
    cpu.ctr = 2;
    step(&mut cpu, &mut mem, 16 << 26 | 16 << 21 | 0xfffc); // bdnz -4
    assert_eq!(cpu.pc, 0xfc);
    assert_eq!(cpu.ctr, 1);
    step(&mut cpu, &mut mem, 16 << 26 | 16 << 21 | 0xfffc | 1);
    assert_eq!(cpu.pc, 0x100);
    assert_eq!(cpu.ctr, 0);
    assert_eq!(cpu.lr, 0x100);
    // bl absolute negative displacement sign extension.
    step(&mut cpu, &mut mem, 0x4bff_fffb);
    assert_eq!(cpu.pc, 0xffff_fff8);
    assert_eq!(cpu.lr, 0x104);
}

#[test]
fn branch_to_link_uses_old_target_before_lk_write() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.pc = 0x100;
    cpu.lr = 0x203;
    step(&mut cpu, &mut mem, 0x4e80_0021); // bclrl 20,0
    assert_eq!(cpu.pc, 0x200);
    assert_eq!(cpu.lr, 0x104);
    cpu.ctr = 0x307;
    step(&mut cpu, &mut mem, 0x4e80_0421); // bcctrl 20,0
    assert_eq!(cpu.pc, 0x304);
    assert_eq!(cpu.lr, 0x204);
    assert_eq!(cpu.ctr, 0x307);
}

#[test]
fn invalid_bcctr_does_not_decrement_or_link() {
    let mut cpu = Cpu {
        pc: 0x100,
        ctr: 2,
        lr: 0x200,
        ..Cpu::default()
    };
    let mut mem = Memory::new();
    let instruction = 19 << 26 | 16 << 21 | 528 << 1 | 1;
    mem.write_u32(cpu.pc, instruction).unwrap();
    let before = cpu.clone();
    assert_eq!(
        cpu.step(&mut mem),
        Err(CpuError::InvalidInstruction {
            pc: 0x100,
            instruction
        })
    );
    assert_eq!(cpu, before);
}

#[test]
fn register_branches_reject_reserved_fields_before_changing_state() {
    let mut cpu = Cpu {
        pc: 0x100,
        ctr: 2,
        lr: 0x200,
        ..Cpu::default()
    };
    let mut mem = Memory::new();
    for opcode in [16, 528] {
        for reserved in [1, 2, 4, 8, 16] {
            let instruction = 19 << 26 | 20 << 21 | reserved << 11 | opcode << 1 | 1;
            mem.write_u32(cpu.pc, instruction).unwrap();
            let before = cpu.clone();
            assert_eq!(
                cpu.step(&mut mem),
                Err(CpuError::InvalidInstruction {
                    pc: 0x100,
                    instruction
                })
            );
            assert_eq!(cpu, before);
        }
    }
}

#[test]
fn compare_fields_include_so_and_cr_logic_uses_msb_bit_numbers() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = u32::MAX;
    cpu.xer = XER_SO;
    step(&mut cpu, &mut mem, d(11, 12, 1, 0)); // cmpwi cr3,r1,0
    assert_eq!((cpu.cr >> 16) & 15, 9);
    step(&mut cpu, &mut mem, d(10, 16, 1, 0)); // cmplwi cr4,r1,0
    assert_eq!((cpu.cr >> 12) & 15, 5);
    // cror 0,12,12: cr3.LT -> cr0.LT.
    step(
        &mut cpu,
        &mut mem,
        19 << 26 | 12 << 16 | 12 << 11 | 449 << 1,
    );
    assert_eq!(cpu.cr >> 31, 1);
    // mcrf cr7,cr3
    step(&mut cpu, &mut mem, 19 << 26 | 7 << 23 | 3 << 18);
    assert_eq!(cpu.cr & 15, 9);
}

#[test]
fn mtcrf_selects_fields_and_mcrxr_clears_top_xer_bits() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.cr = 0xffff_ffff;
    cpu.gpr[1] = 0x1234_5678;
    step(
        &mut cpu,
        &mut mem,
        31 << 26 | 1 << 21 | 0x81 << 12 | 144 << 1,
    );
    assert_eq!(cpu.cr, 0x1fff_fff8);
    cpu.xer = XER_SO | XER_OV | XER_CA | 0xab00 | 17;
    step(&mut cpu, &mut mem, 31 << 26 | 2 << 23 | 512 << 1);
    assert_eq!((cpu.cr >> 20) & 15, 0xe);
    assert_eq!(cpu.xer, 0xab11);
}

#[test]
fn scalar_loads_and_stores_are_big_endian_and_allow_unaligned_addresses() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x301;
    cpu.gpr[2] = 0x89ab_cdef;
    step(&mut cpu, &mut mem, d(36, 2, 1, 0)); // stw
    assert_eq!(mem.read_bytes(0x301, 4).unwrap(), &[0x89, 0xab, 0xcd, 0xef]);
    step(&mut cpu, &mut mem, d(32, 3, 1, 0));
    assert_eq!(cpu.gpr[3], 0x89ab_cdef);
    step(&mut cpu, &mut mem, d(42, 4, 1, 0)); // lha
    assert_eq!(cpu.gpr[4], 0xffff_89ab);
    cpu.gpr[5] = 2;
    step(&mut cpu, &mut mem, x(790, 6, 1, 5, false)); // lhbrx
    assert_eq!(cpu.gpr[6], 0xefcd);
}

#[test]
fn update_loads_change_base_only_after_success() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x300;
    mem.write_u32(0x304, 42).unwrap();
    step(&mut cpu, &mut mem, d(33, 2, 1, 4)); // lwzu
    assert_eq!(cpu.gpr[1], 0x304);
    assert_eq!(cpu.gpr[2], 42);
    cpu.gpr[1] = 0x9000_0000;
    mem.write_u32(cpu.pc, d(33, 2, 1, 4)).unwrap();
    let before = cpu.clone();
    assert!(matches!(cpu.step(&mut mem), Err(CpuError::Memory { .. })));
    assert_eq!(cpu, before);
    let instruction = d(33, 1, 1, 0);
    mem.write_u32(cpu.pc, instruction).unwrap();
    assert!(matches!(
        cpu.step(&mut mem),
        Err(CpuError::InvalidInstruction { .. })
    ));
    assert_eq!(cpu, before);
}

#[test]
fn multiple_transfers_preserve_register_order_and_require_alignment() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x400;
    cpu.gpr[30] = 0x1234_5678;
    cpu.gpr[31] = 0x8765_4321;
    step(&mut cpu, &mut mem, d(47, 30, 1, 0));
    assert_eq!(mem.read_u32(0x400).unwrap(), 0x1234_5678);
    assert_eq!(mem.read_u32(0x404).unwrap(), 0x8765_4321);
    cpu.gpr[30] = 0;
    cpu.gpr[31] = 0;
    step(&mut cpu, &mut mem, d(46, 30, 1, 0));
    assert_eq!(cpu.gpr[30], 0x1234_5678);
    assert_eq!(cpu.gpr[31], 0x8765_4321);
    mem.write_u32(cpu.pc, d(46, 30, 1, 1)).unwrap();
    assert!(matches!(
        cpu.step(&mut mem),
        Err(CpuError::Memory {
            source: MemoryError::Unaligned { .. },
            ..
        })
    ));
}

#[test]
fn failed_multiple_transfer_does_not_partially_change_registers_or_memory() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x017f_fffc;
    cpu.gpr[30] = 0x1234_5678;
    cpu.gpr[31] = 0x8765_4321;
    mem.write_u32(0x017f_fffc, 55).unwrap();
    mem.write_u32(cpu.pc, d(47, 30, 1, 0)).unwrap();
    assert!(cpu.step(&mut mem).is_err());
    assert_eq!(mem.read_u32(0x017f_fffc).unwrap(), 55);
    let before = cpu.clone();
    mem.write_u32(cpu.pc, d(46, 30, 1, 0)).unwrap();
    assert!(cpu.step(&mut mem).is_err());
    assert_eq!(cpu, before);
}

#[test]
fn lmw_rejects_a_base_in_the_loaded_range_including_r0() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    for (rt, ra) in [(0, 0), (16, 16), (16, 31)] {
        let instruction = d(46, rt, ra, 0x400);
        mem.write_u32(cpu.pc, instruction).unwrap();
        let before = cpu.clone();
        assert!(matches!(
            cpu.step(&mut mem),
            Err(CpuError::InvalidInstruction { .. })
        ));
        assert_eq!(cpu, before);
    }
}

#[test]
fn spr_encoding_swaps_halves_and_xer_reserved_bits_are_ignored() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = u32::MAX;
    step(&mut cpu, &mut mem, x(467, 1, 1, 0, false)); // mtspr 1,r1
    assert_eq!(cpu.xer, 0xe000_ff7f);
    step(&mut cpu, &mut mem, x(339, 2, 1, 0, false));
    assert_eq!(cpu.gpr[2], cpu.xer);
    // PVR 287 = low half31, high half8.
    step(&mut cpu, &mut mem, x(339, 3, 31, 8, false));
    assert_eq!(cpu.gpr[3], 0x0008_3214);
    let instruction = x(467, 1, 31, 8, false);
    mem.write_u32(cpu.pc, instruction).unwrap();
    assert_eq!(
        cpu.step(&mut mem),
        Err(CpuError::UnsupportedSpr {
            pc: cpu.pc,
            spr: 287
        })
    );
}

#[test]
fn signed_division_extremes_do_not_panic_and_report_overflow() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = i32::MIN as u32;
    cpu.gpr[2] = u32::MAX;
    step(&mut cpu, &mut mem, x(491 + 512, 3, 1, 2, true));
    assert_eq!(cpu.gpr[3], 0);
    assert_eq!(cpu.xer, XER_OV | XER_SO);
    assert_eq!(cpu.cr >> 28, 3);
    cpu.gpr[1] = 17;
    cpu.gpr[2] = 0;
    step(&mut cpu, &mut mem, x(459 + 512, 3, 1, 2, false));
    assert_eq!(cpu.xer, XER_OV | XER_SO);
    cpu.gpr[2] = 5;
    step(&mut cpu, &mut mem, x(459 + 512, 3, 1, 2, false));
    assert_eq!(cpu.gpr[3], 3);
    assert_eq!(cpu.xer, XER_SO);
}

#[test]
fn unknown_instructions_and_unaligned_fetch_are_explicit_faults() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    assert_eq!(
        cpu.step(&mut mem),
        Err(CpuError::UnsupportedInstruction {
            pc: 0,
            instruction: 0
        })
    );
    assert_eq!(cpu.pc, 0);
    cpu.pc = 1;
    assert_eq!(
        cpu.step(&mut mem),
        Err(CpuError::Memory {
            pc: 1,
            source: MemoryError::Unaligned {
                address: 1,
                alignment: 4
            }
        })
    );
    assert_eq!(cpu.pc, 1);
}

fn spr(xo: u32, register: u32, number: u32) -> u32 {
    x(xo, register, number & 31, number >> 5, false)
}

#[test]
fn boot_system_registers_roundtrip_through_guest_instructions() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x1234_5678;
    for number in [
        18, 19, 22, 25, 26, 27, 272, 273, 528, 535, 536, 543, 912, 919,
    ] {
        step(&mut cpu, &mut mem, spr(467, 1, number));
        step(&mut cpu, &mut mem, spr(339, 2, number));
        assert_eq!(cpu.gpr[2], cpu.gpr[1], "SPR {number}");
    }
    cpu.gpr[1] = 0x2032;
    step(&mut cpu, &mut mem, x(146, 1, 0, 0, false)); // mtmsr r1
    step(&mut cpu, &mut mem, x(83, 2, 0, 0, false)); // mfmsr r2
    assert_eq!(cpu.msr, 0x2032);
    assert_eq!(cpu.gpr[2], 0x2032);
    cpu.gpr[1] = 0xabcdef;
    step(&mut cpu, &mut mem, x(210, 1, 7, 0, false)); // mtsr 7,r1
    step(&mut cpu, &mut mem, x(595, 2, 7, 0, false));
    assert_eq!(cpu.gpr[2], 0xabcdef);
    cpu.gpr[3] = 0xb000_0000;
    step(&mut cpu, &mut mem, x(242, 1, 0, 3, false));
    step(&mut cpu, &mut mem, x(659, 2, 0, 3, false));
    assert_eq!(cpu.segment[11], 0xabcdef);
    assert_eq!(cpu.gpr[2], 0xabcdef);
}

#[test]
fn time_base_has_read_and_write_aliases_and_keeps_fractional_clocks() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x1234_5678;
    step(&mut cpu, &mut mem, spr(467, 1, 285));
    cpu.gpr[1] = 0xffff_ffff;
    step(&mut cpu, &mut mem, spr(467, 1, 284));
    assert_eq!(cpu.time_base, 0x1234_5678_ffff_ffff);
    cpu.tick(11);
    assert_eq!(cpu.time_base_phase, 11);
    assert_eq!(cpu.time_base, 0x1234_5678_ffff_ffff);
    cpu.tick(1);
    assert_eq!(cpu.time_base, 0x1234_5679_0000_0000);
    step(&mut cpu, &mut mem, spr(371, 2, 269)); // mftbu
    step(&mut cpu, &mut mem, spr(339, 3, 268)); // mfspr TBL
    assert_eq!(cpu.gpr[2], 0x1234_5679);
    assert_eq!(cpu.gpr[3], 0);
    assert!(cpu.write_spr(268, 1).is_err());
    assert!(cpu.write_spr(269, 1).is_err());
    assert!(cpu.write_spr(287, 1).is_err());
    let mut batched = cpu.clone();
    for cycles in [1, 6, 27, 999] {
        cpu.tick(cycles);
    }
    batched.tick(1033);
    assert_eq!(cpu, batched);
}

#[test]
fn decrementer_latches_crossing_and_negative_write_while_interrupts_disabled() {
    let mut cpu = Cpu::default();
    cpu.write_spr(22, 1).unwrap();
    cpu.tick(12);
    assert_eq!(cpu.spr[22], 0);
    assert!(!cpu.decrementer_pending);
    cpu.tick(12);
    assert_eq!(cpu.spr[22], u32::MAX);
    assert!(cpu.decrementer_pending);
    assert_eq!(cpu.msr & 0x8000, 0);
    cpu.decrementer_pending = false;
    cpu.write_spr(22, 2).unwrap();
    cpu.write_spr(22, 0x8000_0000).unwrap();
    assert!(cpu.decrementer_pending);
}

#[test]
fn syscall_saves_next_pc_and_rfi_restores_interrupt_state() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.pc = 0x100;
    cpu.msr = 0x0000_a032;
    step(&mut cpu, &mut mem, 0x4400_0002);
    assert_eq!(cpu.pc, 0xc00);
    assert_eq!(cpu.spr[26], 0x104);
    assert_eq!(cpu.spr[27], 0xa032);
    assert_eq!(cpu.msr & 0xa032, 0);
    step(&mut cpu, &mut mem, 0x4c00_0064);
    assert_eq!(cpu.pc, 0x104);
    assert_eq!(cpu.msr, 0xa032);
    cpu.msr = 0x40 | (1 << 16) | 0x8000;
    cpu.exception(0x500, 0x200, 0);
    assert_eq!(cpu.pc, 0xfff0_0500);
    assert_eq!(cpu.msr & 1, 1); // exception LE comes from ILE.
    assert_eq!(cpu.spr[26], 0x200);
}

#[test]
fn trap_options_distinguish_signed_unsigned_and_equality() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = u32::MAX;
    cpu.gpr[2] = 0;
    for (option, taken) in [(16, true), (8, false), (4, false), (2, false), (1, true)] {
        let instruction = x(4, option, 1, 2, false);
        mem.write_u32(cpu.pc, instruction).unwrap();
        let before = cpu.clone();
        if taken {
            assert_eq!(
                cpu.step(&mut mem),
                Err(CpuError::Trap {
                    pc: cpu.pc,
                    instruction
                })
            );
            assert_eq!(cpu, before);
        } else {
            cpu.step(&mut mem).unwrap();
        }
    }
    let instruction = d(3, 4, 1, -1);
    mem.write_u32(cpu.pc, instruction).unwrap();
    assert!(matches!(cpu.step(&mut mem), Err(CpuError::Trap { .. })));
}

#[test]
fn coherent_cache_controls_preserve_data_and_dcbz_clears_exactly_one_line() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x301;
    cpu.gpr[2] = 6;
    mem.fill(0x2ff, 66, 0xab).unwrap();
    for opcode in [54, 86, 246, 278, 470, 982] {
        step(&mut cpu, &mut mem, x(opcode, 0, 1, 2, false));
        assert_eq!(mem.read_u32(0x300).unwrap(), 0xabab_abab);
    }
    step(&mut cpu, &mut mem, x(1014, 0, 1, 2, false));
    assert_eq!(mem.read_bytes(0x300, 32).unwrap(), &[0; 32]);
    assert_eq!(mem.read_u8(0x2ff).unwrap(), 0xab);
    assert_eq!(mem.read_u8(0x320).unwrap(), 0xab);
    step(&mut cpu, &mut mem, x(306, 0, 0, 2, false));
    step(&mut cpu, &mut mem, x(566, 0, 0, 0, false));
    cpu.write_spr(1008, 0xcc00).unwrap();
    assert_eq!(cpu.read_spr(1008).unwrap(), 0xc000);
    cpu.write_spr(1008, 0xc00).unwrap();
    assert_eq!(cpu.read_spr(1008).unwrap(), 0xc00); // disabled cache keeps request.
}

#[test]
fn gekko_reservation_survives_ordinary_store_and_stwcx_can_use_another_address() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x8000_0304;
    cpu.gpr[2] = 0;
    mem.write_u32(0x304, 7).unwrap();
    cpu.xer = XER_SO;
    step(&mut cpu, &mut mem, x(20, 3, 1, 2, false)); // lwarx
    assert_eq!(cpu.gpr[3], 7);
    assert_eq!(cpu.reservation, Some(0x300));
    cpu.gpr[4] = 42;
    step(&mut cpu, &mut mem, d(36, 4, 1, 16)); // own store retains reservation
    assert_eq!(cpu.reservation, Some(0x300));
    cpu.gpr[1] = 0xc000_0400; // different physical line, still succeeds on Gekko.
    step(&mut cpu, &mut mem, x(150, 4, 1, 2, true));
    assert_eq!(mem.read_u32(0x400).unwrap(), 42);
    assert_eq!(cpu.reservation, None);
    assert_eq!(cpu.cr >> 28, 3);
    cpu.gpr[4] = 99;
    step(&mut cpu, &mut mem, x(150, 4, 1, 2, true));
    assert_eq!(mem.read_u32(0x400).unwrap(), 42);
    assert_eq!(cpu.cr >> 28, 1);
}

#[test]
fn atomic_words_enforce_alignment_and_invalid_forms() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x301;
    mem.write_u32(cpu.pc, x(20, 3, 1, 0, false)).unwrap();
    assert!(matches!(
        cpu.step(&mut mem),
        Err(CpuError::Memory {
            source: MemoryError::Unaligned { .. },
            ..
        })
    ));
    mem.write_u32(cpu.pc, x(150, 3, 1, 0, false)).unwrap();
    assert!(matches!(
        cpu.step(&mut mem),
        Err(CpuError::InvalidInstruction { .. })
    ));
}

#[test]
fn string_loads_wrap_registers_and_zero_partial_word_low_bytes() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[4] = 0x301;
    mem.write_bytes(0x301, &[1, 2, 3, 4, 5, 6]).unwrap();
    cpu.gpr[0] = u32::MAX;
    step(&mut cpu, &mut mem, x(597, 31, 4, 6, false)); // lswi r31,r4,6
    assert_eq!(cpu.gpr[31], 0x0102_0304);
    assert_eq!(cpu.gpr[0], 0x0506_0000);
    cpu.gpr[4] = 0x501;
    step(&mut cpu, &mut mem, x(725, 31, 4, 6, false)); // stswi r31,r4,6
    assert_eq!(mem.read_bytes(0x501, 6).unwrap(), &[1, 2, 3, 4, 5, 6]);
    // Indexed form uses XER's byte count, with neither address register loaded.
    cpu.gpr[4] = 0x300;
    cpu.gpr[5] = 1;
    cpu.xer = 6;
    step(&mut cpu, &mut mem, x(533, 10, 4, 5, false));
    assert_eq!(cpu.gpr[10], 0x0102_0304);
    assert_eq!(cpu.gpr[11], 0x0506_0000);
    cpu.gpr[4] = 0x600;
    step(&mut cpu, &mut mem, x(661, 10, 4, 5, false));
    assert_eq!(mem.read_bytes(0x601, 6).unwrap(), &[1, 2, 3, 4, 5, 6]);
}

#[test]
fn string_zero_counts_and_invalid_register_overlaps() {
    let mut cpu = Cpu::default();
    let mut mem = Memory::new();
    cpu.gpr[1] = 0x400;
    let bytes: Vec<u8> = (0..32).collect();
    mem.write_bytes(0x400, &bytes).unwrap();
    step(&mut cpu, &mut mem, x(597, 10, 1, 0, false)); // NB=0 means32.
    assert_eq!(cpu.gpr[10], 0x0001_0203);
    assert_eq!(cpu.gpr[17], 0x1c1d_1e1f);
    cpu.xer = 0;
    cpu.gpr[2] = 0;
    cpu.gpr[10] = 42;
    step(&mut cpu, &mut mem, x(533, 10, 1, 2, false)); // indexed0 deterministic unchanged
    assert_eq!(cpu.gpr[10], 42);
    for instruction in [
        x(597, 0, 0, 1, false),
        x(597, 31, 1, 12, false),
        x(533, 1, 1, 2, false),
    ] {
        mem.write_u32(cpu.pc, instruction).unwrap();
        assert!(matches!(
            cpu.step(&mut mem),
            Err(CpuError::InvalidInstruction { .. })
        ));
    }
}
