use ps2::cop0::{BEV, Cop0, EIE, ERL, EXL, TlbEntry, TranslationFault};
use ps2::{Cpu, Memory, Ps2, StepOutcome};

fn cop0() -> Cop0 {
    let mut cp0 = Cop0::default();
    cp0.r[12] = 0; // Kernel with neither reset ERL nor bootstrap vectors.
    cp0
}

#[test]
fn address_alignment_fault_precedes_a_tlb_miss_and_does_not_change_lookup_registers() {
    let mut cpu = Cpu::new(0x8000_1000);
    cpu.cop0.r[12] = 0;
    cpu.cop0.r[10] = 0x7654_3221;
    cpu.cop0.r[4] = 0x1234_5670;
    cpu.r[1] = 0x4000_0001;
    let mut memory = Memory::new();
    memory.write_u32(0x1000, 0x8c22_0000).unwrap();
    cpu.step_system(&mut memory).unwrap();
    assert_eq!(cpu.cop0.r[13] & 0x7c, 4 << 2);
    assert_eq!(cpu.cop0.r[8], 0x4000_0001);
    assert_eq!(cpu.cop0.r[10], 0x7654_3221);
    assert_eq!(cpu.cop0.r[4], 0x1234_5670);
}

#[test]
fn advancing_clock_blocks_detects_compare_crossing_and_random_without_tick_loops() {
    let mut cp = cop0();
    cp.write(6, 9);
    cp.write(9, 0xffff_fffc);
    cp.write(11, 2);
    cp.advance(5);
    assert_eq!(cp.r[9], 1);
    assert_eq!(cp.r[13] & (1 << 15), 0);
    cp.advance(1);
    assert_eq!(cp.r[9], 2);
    assert_eq!(cp.r[13] & (1 << 15), 1 << 15);
    cp.write(11, 2);
    cp.advance(1u64 << 32);
    assert_eq!(cp.r[9], 2);
    assert_eq!(cp.r[13] & (1 << 15), 1 << 15);
    assert!((9..=47).contains(&cp.r[1]));
}

#[test]
fn system_faults_irq_and_software_traps_tick_count_and_compare_exactly_once() {
    // AdEL, TLB miss, reserved instruction, signed ADDI overflow, SYSCALL,
    // BREAK, and ordinary NOP must all advance one system issue tick. The
    // software traps/NOP already tick in step(); converted faults do not.
    for (instruction, source, exception) in [
        (0x8c22_0000, 0x4000_0001, Some(4)),
        (0x8c22_0000, 0x4000_0000, Some(2)),
        (0x0000_0001, 0, Some(10)),
        (0x2022_0001, 0x7fff_ffff, Some(12)),
        (0x0000_000c, 0, Some(8)),
        (0x0000_000d, 0, Some(9)),
        (0, 0, None),
    ] {
        let mut cpu = Cpu::new(0x8000_1000);
        cpu.cop0.r[12] = 0;
        cpu.cop0.write(11, 1);
        cpu.r[1] = source;
        let mut memory = Memory::new();
        memory.write_u32(0x1000, instruction).unwrap();
        assert_eq!(cpu.step_system(&mut memory).unwrap(), StepOutcome::Executed);
        assert_eq!(cpu.cop0.r[9], 1, "instruction {instruction:08x}");
        assert_eq!(
            cpu.cop0.r[1], 46,
            "Random advances once, instruction {instruction:08x}"
        );
        assert_ne!(
            cpu.cop0.r[13] & (1 << 15),
            0,
            "Compare crossed, instruction {instruction:08x}"
        );
        if let Some(code) = exception {
            assert_eq!((cpu.cop0.r[13] >> 2) & 31, code);
        }
    }
    let mut cpu = Cpu::new(0x8000_1000);
    cpu.cop0.r[12] = 1 | EIE | (1 << 10);
    cpu.cop0.r[13] = 1 << 10;
    cpu.cop0.write(11, 1);
    let mut memory = Memory::new();
    memory.write_u32(0x1000, 0x2402_0001).unwrap(); // Must be interrupted before writing v0.
    assert_eq!(cpu.step_system(&mut memory).unwrap(), StepOutcome::Executed);
    assert_eq!(cpu.pc, 0x8000_0200);
    assert_eq!(cpu.r[2], 0);
    assert_eq!(cpu.cop0.r[9], 1);
    assert_eq!(cpu.cop0.r[1], 46);
    assert_ne!(cpu.cop0.r[13] & (1 << 15), 0);
    assert_ne!(cpu.cop0.r[13] & (1 << 10), 0);
}

#[test]
fn cop2_interlock_keeps_stalling_and_ticking_count_until_vu_clock_debt_is_paid() {
    let mut machine = Ps2::new(0x1000);
    machine.memory_mut().write_u32(0x1000, 0x4821_0001).unwrap(); // QMFC2.I r1,vf0.
    for (offset, word) in [
        (0, 0x8000_03bc), // DIV Q,vf0.x,vf0.x.
        (4, 0x4000_02ff), // Upper NOP with E.
        (8, 0x8000_033c), // Lower NOP.
        (12, 0x0000_02ff),
    ] {
        machine
            .memory_mut()
            .write_u32(0x1100_0000 + offset, word)
            .unwrap();
    }
    machine.cpu_mut().r[1] = 0xfeed;
    machine.memory_mut().vu[0].start_micro(0).unwrap();
    for elapsed in 1..=7 {
        assert_eq!(
            machine.step().unwrap(),
            StepOutcome::Stalled,
            "tick {elapsed}"
        );
        assert_eq!(machine.cpu().pc, 0x1000);
        assert_eq!(machine.cpu().r[1], 0xfeed);
        assert_eq!(machine.instructions(), 0);
        assert_eq!(machine.cpu().cop0.r[9], elapsed);
        assert_eq!(machine.memory().vu_busy(0), elapsed < 7);
    }
    assert_eq!(machine.step().unwrap(), StepOutcome::Executed);
    assert_eq!(machine.cpu().r[1], u128::from(0x3f80_0000u32) << 96);
    assert_eq!(machine.cpu().pc, 0x1004);
    assert_eq!(machine.instructions(), 1);
    assert_eq!(machine.cpu().cop0.r[9], 8);
}

fn low(physical: u32, flags: u32) -> u32 {
    ((physical >> 12) << 6) | flags
}

#[test]
fn all_documented_page_sizes_select_even_odd_and_mask_physical_frame_bits() {
    let mut cp0 = cop0();
    let base = 0x4000_0000;
    for (mask, size) in [
        (0, 4096),
        (0x6000, 16384),
        (0x1e000, 65536),
        (0x7e000, 262144),
        (0x1fe000, 1048576),
        (0x7fe000, 4194304),
        (0x1ffe000, 16777216),
    ] {
        cp0.tlb[7] = TlbEntry {
            page_mask: mask,
            entry_hi: base | 0x42,
            entry_lo: [low(0x0123_4000, 6), low(0x0765_4000, 6)],
        };
        cp0.r[10] = 0x42;
        for (odd, frame) in [(0, 0x0123_4000), (1, 0x0765_4000)] {
            for offset in [0, 1, size - 1] {
                let virtual_address = base + odd * size + offset;
                let physical_address = (frame & !(size - 1)) + offset;
                assert_eq!(
                    cp0.translate(virtual_address, false),
                    Ok(physical_address),
                    "mask {mask:#x}, odd {odd}, offset {offset}"
                );
                assert_eq!(cp0.translate(virtual_address, true), Ok(physical_address));
            }
        }
        assert_eq!(
            cp0.translate(base + size * 2, false),
            Err(TranslationFault::Miss)
        );
    }
}

#[test]
fn valid_dirty_asid_and_both_global_bits_control_lookup_and_probe() {
    let mut cp0 = cop0();
    cp0.tlb[3] = TlbEntry {
        page_mask: 0,
        entry_hi: 0x0040_005a,
        entry_lo: [low(0x1000, 2), low(0x2000, 0)],
    };
    cp0.r[10] = 0x0040_005a;
    assert_eq!(cp0.translate(0x0040_000c, false), Ok(0x100c));
    assert_eq!(
        cp0.translate(0x0040_000c, true),
        Err(TranslationFault::Modified)
    );
    assert_eq!(
        cp0.translate(0x0040_100c, false),
        Err(TranslationFault::Invalid)
    );
    cp0.tlb_probe();
    assert_eq!(cp0.r[0], 3); // Probe does not require V or D.
    cp0.r[10] = 0x0040_0099;
    assert_eq!(
        cp0.translate(0x0040_0000, false),
        Err(TranslationFault::Miss)
    );
    cp0.tlb_probe();
    assert_eq!(cp0.r[0], 0x8000_0000);
    cp0.tlb[3].entry_lo[0] |= 1;
    assert_eq!(
        cp0.translate(0x0040_0000, false),
        Err(TranslationFault::Miss)
    );
    cp0.tlb[3].entry_lo[1] |= 1;
    assert_eq!(cp0.translate(0x0040_0000, false), Ok(0x1000));
    cp0.tlb_probe();
    assert_eq!(cp0.r[0], 3);
    cp0.tlb[3].entry_lo[0] |= 4;
    assert_eq!(cp0.translate(0x0040_0000, true), Ok(0x1000));
}

#[test]
fn scratchpad_mapping_covers_one_contiguous_16k_region_and_honours_asid() {
    let mut cp0 = cop0();
    cp0.tlb[0] = TlbEntry {
        page_mask: 0,
        entry_hi: 0x5000_0012,
        entry_lo: [0x8000_0007, 7],
    };
    cp0.r[10] = 0x12;
    for offset in [0, 0xfff, 0x1000, 0x1fff, 0x2000, 0x3fff] {
        assert_eq!(
            cp0.translate(0x5000_0000 + offset, false),
            Ok(0x7000_0000 + offset)
        );
        assert_eq!(
            cp0.translate(0x5000_0000 + offset, true),
            Ok(0x7000_0000 + offset)
        );
    }
    assert_eq!(
        cp0.translate(0x5000_4000, false),
        Err(TranslationFault::Miss)
    );
    cp0.tlb[0].entry_lo[0] &= !1;
    cp0.tlb[0].entry_lo[1] &= !1;
    cp0.r[10] = 0x13;
    assert_eq!(
        cp0.translate(0x5000_2000, false),
        Err(TranslationFault::Miss)
    );
}

#[test]
fn kernel_segments_and_erl_bypass_are_distinct_from_user_tlb_translation() {
    let mut cp0 = cop0();
    for (virtual_address, physical_address) in [
        (0x8000_1234, 0x1234),
        (0xa123_4567, 0x0123_4567),
        (0xbfc0_0000, 0x1fc0_0000),
    ] {
        assert_eq!(cp0.translate(virtual_address, false), Ok(physical_address));
        cp0.r[12] = 0x10; // User.
        assert_eq!(
            cp0.translate(virtual_address, false),
            Err(TranslationFault::Privilege)
        );
        cp0.r[12] = 0;
    }
    cp0.r[12] = 8; // Supervisor.
    assert_eq!(
        cp0.translate(0xc000_0000, false),
        Err(TranslationFault::Miss)
    );
    assert_eq!(
        cp0.translate(0xe000_0000, false),
        Err(TranslationFault::Privilege)
    );
    cp0.r[12] = 0x10;
    assert_eq!(
        cp0.translate(0xc000_0000, false),
        Err(TranslationFault::Privilege)
    );
    cp0.r[12] = ERL | 0x10;
    assert_eq!(cp0.translate(0x1234_5678, false), Ok(0x1234_5678));
    assert_eq!(cp0.translate(0x8000_1234, false), Ok(0x1234));
    cp0.r[12] = EXL | 0x10;
    assert_eq!(
        cp0.translate(0x1234_5678, false),
        Err(TranslationFault::Miss)
    );
    assert_eq!(cp0.translate(0x8000_1234, false), Ok(0x1234));
}

#[test]
fn tlb_indexed_random_write_and_read_preserve_page_metadata_and_global_and() {
    let mut cp0 = cop0();
    cp0.write(0, 5);
    cp0.write(5, 0x6000);
    cp0.write(10, 0x1234_e055);
    cp0.write(2, low(0x0020_0000, 7));
    cp0.write(3, low(0x0030_0000, 6));
    assert!(cp0.tlb_write(false));
    let entry = cp0.tlb[5];
    cp0.r[2] = 0;
    cp0.r[3] = 0;
    cp0.r[5] = 0;
    cp0.r[10] = 0;
    assert!(cp0.tlb_read());
    assert_eq!(cp0.r[5], 0x6000);
    assert_eq!(cp0.r[10], 0x1234_8055);
    assert_eq!(cp0.r[2], entry.entry_lo[0] & !1);
    assert_eq!(cp0.r[3], entry.entry_lo[1] & !1);
    cp0.r[1] = 47;
    assert!(cp0.tlb_write(true));
    assert_eq!(cp0.tlb[47].entry_lo, [cp0.r[2], cp0.r[3]]);
    cp0.r[0] = 48;
    let before = cp0.clone();
    assert!(!cp0.tlb_write(false));
    assert!(!cp0.tlb_read());
    assert_eq!(cp0, before);
}

#[test]
fn count_compare_wrap_and_acknowledge_preserve_other_pending_interrupts() {
    let mut cp0 = cop0();
    cp0.r[13] = 1 << 10;
    assert!(cp0.write(9, u32::MAX - 1));
    assert!(cp0.write(11, 0));
    cp0.tick();
    assert_eq!(cp0.r[9], u32::MAX);
    assert_eq!(cp0.r[13], 1 << 10);
    cp0.tick();
    assert_eq!(cp0.r[9], 0);
    assert_eq!(cp0.r[13], (1 << 15) | (1 << 10));
    cp0.write(9, 99);
    assert_ne!(cp0.r[13] & (1 << 15), 0); // Count write does not acknowledge.
    cp0.write(11, 100);
    assert_eq!(cp0.r[13], 1 << 10);
    cp0.tick();
    assert_eq!(cp0.r[13], (1 << 15) | (1 << 10));
    cp0.write(11, 100);
    cp0.tick();
    assert_eq!(cp0.r[13], 1 << 10); // Equality is not a sticky level comparison.
}

#[test]
fn wired_resets_random_and_random_never_selects_a_wired_entry() {
    let mut cp0 = cop0();
    for wired in [0, 5, 46, 47] {
        cp0.write(6, wired);
        assert_eq!(cp0.r[1], 47);
        for _ in 0..100 {
            cp0.tick();
            assert!((wired..=47).contains(&cp0.r[1]));
        }
    }
}

#[test]
fn ei_di_user_and_supervisor_gate_changes_only_master_enable() {
    for mode in [0, 8, 16] {
        for gate in [0, 1 << 17, EXL, ERL] {
            let mut cp0 = cop0();
            let original = mode | gate | BEV | 1 | (1 << 15);
            cp0.r[12] = original;
            let allowed = mode == 0 || gate != 0;
            cp0.set_interrupt_enabled(true);
            assert_eq!(cp0.r[12], original | if allowed { EIE } else { 0 });
            cp0.r[12] = original | EIE;
            cp0.set_interrupt_enabled(false);
            assert_eq!(cp0.r[12], original | if allowed { 0 } else { EIE });
        }
    }
}

#[test]
fn pending_interrupt_requires_both_master_enables_matching_mask_and_no_exception_level() {
    let mut cp0 = cop0();
    for bit in [10, 11, 15] {
        let pending = 1 << bit;
        cp0.r[13] = pending;
        for status in [
            0,
            1,
            EIE,
            pending,
            1 | EIE,
            1 | pending,
            EIE | pending,
            1 | EIE | pending | EXL,
            1 | EIE | pending | ERL,
        ] {
            cp0.r[12] = status;
            assert!(!cp0.interrupt_pending(), "status {status:#x}");
        }
        cp0.r[12] = 1 | EIE | pending;
        assert!(cp0.interrupt_pending());
    }
    cp0.r[12] = 1 | EIE | (1 << 12);
    cp0.r[13] = 1 << 12;
    assert!(!cp0.interrupt_pending());
}

#[test]
fn exception_vectors_distinguish_refill_invalid_interrupt_and_bootstrap() {
    for bootstrap in [false, true] {
        let base = if bootstrap { 0xbfc0_0200 } else { 0x8000_0000 };
        for (code, refill, offset) in [
            (2, true, 0),
            (3, true, 0),
            (2, false, 0x180),
            (1, false, 0x180),
            (8, false, 0x180),
            (0, false, 0x200),
        ] {
            let mut cp0 = cop0();
            cp0.r[12] = if bootstrap { BEV } else { 0 };
            assert_eq!(
                cp0.exception(code, 0x1234_5678, false, None, refill),
                base + offset
            );
            assert_eq!(cp0.r[14], 0x1234_5678);
            assert_eq!((cp0.r[13] >> 2) & 31, u32::from(code));
            assert_ne!(cp0.r[12] & EXL, 0);
        }
    }
}

#[test]
fn delay_slot_exception_saves_branch_pc_and_nested_exception_preserves_epc_and_bd() {
    let mut cp0 = cop0();
    assert_eq!(
        cp0.exception(2, 0x0040_1004, true, Some(0x1234_5678), true),
        0x8000_0000
    );
    assert_eq!(cp0.r[14], 0x0040_1000);
    assert_ne!(cp0.r[13] & (1 << 31), 0);
    assert_eq!(
        cp0.exception(3, 0x8000_0184, false, Some(0x7654_3210), true),
        0x8000_0180
    );
    assert_eq!(cp0.r[14], 0x0040_1000);
    assert_ne!(cp0.r[13] & (1 << 31), 0);
    assert_eq!((cp0.r[13] >> 2) & 31, 3);
    assert_eq!(cp0.r[8], 0x7654_3210);
}

#[test]
fn tlb_fault_updates_vpn_context_but_address_error_preserves_tlb_lookup_state() {
    let mut cp0 = cop0();
    cp0.r[4] = 0xa580_0000;
    cp0.r[10] = 0x0040_005a;
    cp0.exception(2, 0x8000_1000, false, Some(0x1234_5678), true);
    assert_eq!(cp0.r[8], 0x1234_5678);
    assert_eq!(cp0.r[4], 0xa580_0000 | ((0x1234_5678 >> 9) & 0x007f_fff0));
    assert_eq!(cp0.r[10], 0x1234_405a);
    let context = cp0.r[4];
    let entry_hi = cp0.r[10];
    cp0.exception(4, 0x8000_0184, false, Some(0x1111_1111), false);
    assert_eq!(cp0.r[8], 0x1111_1111);
    assert_eq!(cp0.r[4], context);
    assert_eq!(cp0.r[10], entry_hi);
}

#[test]
fn eret_uses_error_epc_before_epc_and_clears_only_the_selected_level() {
    let mut cp0 = cop0();
    cp0.r[12] = EXL | ERL | EIE | BEV;
    cp0.r[14] = 0x1234_5678;
    cp0.r[30] = 0x8765_4320;
    cp0.r[13] = 0x8000_8008;
    assert_eq!(cp0.eret(), 0x8765_4320);
    assert_eq!(cp0.r[12], EXL | EIE | BEV);
    assert_eq!(cp0.eret(), 0x1234_5678);
    assert_eq!(cp0.r[12], EIE | BEV);
    assert_eq!(cp0.r[13], 0x8000_8008);
}

#[test]
fn system_load_uses_odd_tlb_page_and_preserves_upper_gpr_half() {
    let mut memory = Memory::new();
    memory
        .write_u32(0x1000, (35 << 26) | (1 << 21) | (2 << 16))
        .unwrap();
    memory.write_u32(0x4000, 0xdead_beef).unwrap();
    let mut cpu = Cpu::new(0x8000_1000);
    cpu.cop0 = cop0();
    cpu.cop0.tlb[0] = TlbEntry {
        page_mask: 0,
        entry_hi: 0x0040_005a,
        entry_lo: [low(0x3000, 6), low(0x4000, 6)],
    };
    cpu.cop0.r[10] = 0x5a;
    cpu.r[1] = 0x0040_1000;
    cpu.r[2] = 0x1234_5678_9abc_def0_u128 << 64;
    assert_eq!(cpu.step_system(&mut memory), Ok(StepOutcome::Executed));
    assert_eq!(
        cpu.r[2],
        (0x1234_5678_9abc_def0_u128 << 64) | 0xffff_ffff_dead_beef
    );
    assert_eq!(cpu.pc, 0x8000_1004);
}

#[test]
fn system_fault_in_delay_slot_vectors_and_eret_restarts_the_branch() {
    let mut memory = Memory::new();
    memory.write_u32(0x1000, (4 << 26) | 1).unwrap(); // BEQ, target 0x1008.
    memory
        .write_u32(0x1004, (35 << 26) | (1 << 21) | (2 << 16))
        .unwrap();
    memory
        .write_u32(0x180, (16 << 26) | (16 << 21) | 24)
        .unwrap(); // ERET.
    let mut cpu = Cpu::new(0x8000_1000);
    cpu.cop0 = cop0();
    cpu.r[1] = 0x8000_2001;
    cpu.r[2] = 0xfeed;
    cpu.step_system(&mut memory).unwrap();
    cpu.step_system(&mut memory).unwrap();
    assert_eq!(cpu.pc, 0x8000_0180);
    assert_eq!(cpu.cop0.r[14], 0x8000_1000);
    assert_eq!(cpu.cop0.r[8], 0x8000_2001);
    assert_eq!((cpu.cop0.r[13] >> 2) & 31, 4);
    assert_ne!(cpu.cop0.r[13] & (1 << 31), 0);
    assert_eq!(cpu.r[2], 0xfeed);
    cpu.step_system(&mut memory).unwrap();
    assert_eq!(cpu.pc, 0x8000_1000);
    assert!(!cpu.in_delay_slot());
    assert_eq!(cpu.cop0.r[12] & EXL, 0);
}
