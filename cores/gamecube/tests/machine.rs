#[path = "../examples/support/demo.rs"]
mod demo;

use gamecube::{GameCube, StateError, StopReason};

#[test]
fn executes_a_dol_loop_branch_and_memory_roundtrip() {
    let mut machine = GameCube::from_dol(&demo::dol()).unwrap();
    let report = machine.run(demo::STEPS);
    assert_eq!(report.executed, 42);
    assert_eq!(report.stop, StopReason::BudgetExhausted);
    let cpu = machine.cpu();
    assert_eq!(cpu.pc, demo::ENTRY + 0x40);
    assert_eq!((cpu.gpr[3], cpu.gpr[4]), (demo::RESULT, 0));
    assert_eq!((cpu.gpr[5], cpu.gpr[6], cpu.gpr[7]), (55, 55, 1));
    assert_eq!((cpu.ctr, cpu.cr, cpu.xer), (0, 0x2000_0000, 0));
    for address in [0x4000, 0x8000_4000, 0xc000_4000] {
        assert_eq!(
            machine.memory().read_bytes(address, 8).unwrap(),
            &[0, 0, 0, 55, 0, 0, 0, 1]
        );
    }
}

#[test]
fn the_diagnostic_takes_the_failure_branch_for_an_incorrect_sum() {
    let mut image = demo::dol();
    // Change li r4,10 to li r4,9: the loop must now sum to 45, failing cmpwi 55.
    image[0x108..0x10c].copy_from_slice(&0x3880_0009u32.to_be_bytes());
    let mut machine = GameCube::from_dol(&image).unwrap();
    let report = machine.run(38);
    assert_eq!(report.executed, 38);
    assert_eq!(report.stop, StopReason::BudgetExhausted);
    assert_eq!(machine.cpu().pc, demo::ENTRY + 0x40);
    assert_eq!(machine.memory().read_u32(demo::RESULT).unwrap(), 45);
    assert_eq!(
        machine.memory().read_u32(demo::RESULT + 4).unwrap(),
        u32::MAX
    );
}

#[test]
fn zero_budget_and_guest_self_loop_are_bounded() {
    let mut machine = GameCube::from_dol(&demo::dol()).unwrap();
    assert_eq!(machine.run(0).executed, 0);
    assert_eq!(machine.cpu().pc, demo::ENTRY);
    machine.run(demo::STEPS);
    let pc = machine.cpu().pc;
    assert_eq!(machine.run(10).stop, StopReason::BudgetExhausted);
    assert_eq!(machine.cpu().pc, pc);
    assert_eq!(machine.instructions(), demo::STEPS + 10);
}

#[test]
fn unsupported_instruction_stops_at_fault_without_counting_it() {
    let mut machine = GameCube::from_dol(&demo::dol()).unwrap();
    machine.memory_mut().write_u32(demo::ENTRY + 4, 0).unwrap();
    let report = machine.run(100);
    assert_eq!(report.executed, 1);
    assert!(matches!(report.stop, StopReason::CpuFault(_)));
    assert_eq!(machine.instructions(), 1);
    assert_eq!(machine.cpu().pc, demo::ENTRY + 4);
}

#[test]
fn failed_dol_replacement_preserves_running_machine() {
    let mut machine = GameCube::from_dol(&demo::dol()).unwrap();
    machine.run(11);
    let before = machine.clone();
    assert!(machine.load_dol(&[0; 128]).is_err());
    assert_eq!(machine, before);
}

#[test]
fn loading_a_new_dol_resets_registers_counter_and_previous_ram() {
    let mut machine = GameCube::from_dol(&demo::dol()).unwrap();
    machine.run(42);
    machine.memory_mut().write_u32(0x6000, 0x1234_5678).unwrap();
    machine.load_dol(&demo::dol()).unwrap();
    assert_eq!(machine.cpu().pc, demo::ENTRY);
    assert_eq!(machine.cpu().gpr, [0; 32]);
    assert_eq!(machine.instructions(), 0);
    assert_eq!(machine.memory().read_u32(0x6000).unwrap(), 0);
}

#[test]
fn snapshot_resume_matches_uninterrupted_execution() {
    let mut original = GameCube::from_dol(&demo::dol()).unwrap();
    original.run(19);
    let snapshot = original.save_state();
    let mut resumed = GameCube::new();
    resumed.load_state(&snapshot).unwrap();
    assert_eq!(resumed, original);
    assert_eq!(resumed.run(23), original.run(23));
    assert_eq!(resumed, original);
    assert_eq!(resumed.memory().read_u32(demo::RESULT).unwrap(), 55);
    assert_eq!(resumed.memory().read_u32(demo::RESULT + 4).unwrap(), 1);
}

#[test]
fn snapshot_preserves_every_register_and_the_ends_of_ram() {
    let mut machine = GameCube::new();
    let cpu = machine.cpu_mut();
    for (index, value) in cpu.gpr.iter_mut().enumerate() {
        *value = 0x0102_0304u32.wrapping_mul(index as u32 + 1);
    }
    cpu.pc = 0x8000_1234;
    cpu.lr = 0x8000_9876;
    cpu.ctr = 0xfedc_ba98;
    cpu.cr = 0x1234_5678;
    cpu.xer = 0xe000_ff7f;
    machine.memory_mut().write_u8(0, 0x12).unwrap();
    machine.memory_mut().write_u8(0xc17f_ffff, 0x34).unwrap();
    let mut restored = GameCube::new();
    restored.load_state(&machine.save_state()).unwrap();
    assert_eq!(restored, machine);
}

#[test]
fn bad_snapshot_header_size_and_version_preserve_machine() {
    let mut machine = GameCube::from_dol(&demo::dol()).unwrap();
    machine.run(7);
    let before = machine.clone();
    let mut snapshot = machine.save_state();
    assert!(machine.load_state(&snapshot[..snapshot.len() - 1]).is_err());
    assert_eq!(machine, before);
    snapshot.push(0);
    assert!(machine.load_state(&snapshot).is_err());
    assert_eq!(machine, before);
    snapshot.pop();
    snapshot[0] ^= 1;
    assert_eq!(machine.load_state(&snapshot), Err(StateError::InvalidMagic));
    assert_eq!(machine, before);
    snapshot[0] ^= 1;
    snapshot[8..12].copy_from_slice(&17u32.to_le_bytes());
    assert_eq!(
        machine.load_state(&snapshot),
        Err(StateError::UnsupportedVersion(17))
    );
    assert_eq!(machine, before);
}

#[test]
fn floating_point_unavailable_exception_preserves_the_faulting_pc() {
    let mut gc = GameCube::new();
    gc.cpu_mut().pc = 0x100;
    gc.memory_mut().write_u32(0x100, 0xec22_182a).unwrap(); // fadds f1,f2,f3
    gc.step().unwrap();
    assert_eq!(gc.cpu().pc, 0x800);
    assert_eq!(gc.cpu().spr[26], 0x100);
    assert_eq!(gc.fpu().registers[1], [0, 0]);
}

#[test]
fn vi_interrupt_saves_the_next_pc_and_rfi_restores_it_after_acknowledgement() {
    let mut gc = GameCube::new();
    gc.cpu_mut().pc = 0x100;
    gc.cpu_mut().msr = 1 << 15;
    for address in (0x100..0x200).step_by(4) {
        gc.memory_mut().write_u32(address, 0x4800_0004).unwrap(); // b .+4
    }
    gc.memory_mut().write_u32(0x500, 0x4c00_0064).unwrap(); // rfi
    gc.memory_mut()
        .write_u32(0xcc00_3004, gamecube::devices::PI_VI)
        .unwrap();
    // A whole NTSC field (263 lines of 30888 CPU clocks) reaches the
    // default retrace interrupt.
    gc.memory_mut().tick(16_000_000);
    assert!(gc.memory().devices.interrupt_pending());
    // Interrupts are taken when the devices next catch up: at the first branch after a slice.
    let mut steps = 0;
    while gc.cpu().pc != 0x500 {
        gc.step().unwrap();
        steps += 1;
        assert!(steps <= 64, "interrupt not taken within a slice");
    }
    let resume = 0x100 + steps * 4;
    assert_eq!(gc.cpu().spr[26], resume);
    assert_eq!(gc.cpu().msr & (1 << 15), 0);
    for offset in [0x30, 0x34, 0x38, 0x3c] {
        let address = 0xcc00_2000 + offset;
        let value = gc.memory().read_u16(address).unwrap();
        gc.memory_mut().write_u16(address, value & !0x8000).unwrap();
    }
    gc.cpu_mut().decrementer_pending = false;
    gc.step().unwrap();
    assert_eq!(gc.cpu().pc, resume);
    assert_ne!(gc.cpu().msr & (1 << 15), 0);
}

#[test]
fn snapshot_preserves_fpu_reservation_aram_and_locked_cache() {
    let mut original = GameCube::new();
    original.cpu_mut().reservation = Some(0x4000);
    original.cpu_mut().spr[912] = 0x0600_0400;
    original.fpu_mut().registers[31] = [(-1.25f64).to_bits(), 123.5f64.to_bits()];
    original.fpu_mut().fpscr = 0x8200_0001;
    original
        .memory_mut()
        .write_u32(0xe000_0120, 0x0123_4567)
        .unwrap();
    original.memory_mut().devices.dsp.aram_mut()[0x00ff_ffff] = 0x9a;
    original.memory_mut().devices.gx.cp[0xa0] = 0x1234;
    original.memory_mut().tick(12345);
    let mut restored = GameCube::new();
    restored.load_state(&original.save_state()).unwrap();
    assert_eq!(restored, original);
}

#[test]
fn locked_cache_dma_moves_blocks_both_ways() {
    // mtspr DMAU, r3 then mtspr DMAL, r4 (the trigger bit starts the DMA).
    let mtspr = |spr: u32, rs: u32| (31 << 26) | (rs << 21) | ((spr & 31) << 16) | ((spr >> 5) << 11) | (467 << 1);
    let mut gc = GameCube::new();
    let pattern: Vec<u8> = (0..32).map(|i| i * 7 + 1).collect();
    gc.memory_mut().write_bytes(0x8000_1000, &pattern).unwrap();
    for (i, word) in [mtspr(922, 3), mtspr(923, 4), mtspr(922, 5), mtspr(923, 6)].into_iter().enumerate() {
        gc.memory_mut().write_u32(0x100 + i as u32 * 4, word).unwrap();
    }
    gc.cpu_mut().pc = 0x100;
    // One block from RAM to the cache, then one block back to 0x80002000.
    gc.cpu_mut().gpr[3] = 0x8000_1000;
    gc.cpu_mut().gpr[4] = 0xe000_0000 | 0x10 | 1 << 2 | 2;
    gc.cpu_mut().gpr[5] = 0x8000_2000;
    gc.cpu_mut().gpr[6] = 0xe000_0000 | 1 << 2 | 2;
    gc.run(2);
    assert_eq!(gc.memory().read_bytes(0xe000_0000, 32).unwrap(), &pattern[..]);
    assert_eq!(gc.cpu().spr[923] & 2, 0, "the trigger bit clears");
    gc.run(2);
    assert_eq!(gc.memory().read_bytes(0x8000_2000, 32).unwrap(), &pattern[..]);
}

/// The MMU maps a page through the hashed page table SDR1 points at: stores and loads reach the
/// physical page and mark its entry changed and referenced; a load or store on a page without an
/// entry is a DSI exception (the address in DAR, why in DSISR) and code there an ISI.
#[test]
fn the_page_table_maps_pages_and_missing_ones_fault() {
    let mut gc = GameCube::new();
    let (sdr1, vsid, address) = (0x0010_0000u32, 0x77u32, 0x7e00_1000u32);
    let page = (address >> 12) & 0xffff;
    let hash = (vsid & 0x7_ffff) ^ page;
    let group = (sdr1 & 0xfe00_0000) | ((((sdr1 >> 16) & 0x1ff) | ((hash >> 10) & sdr1 & 0x1ff)) << 16)
        | ((hash & 0x3ff) << 6);
    gc.memory_mut().write_u32(0x8000_0000 | group, 0x8000_0000 | vsid << 7 | page >> 10).unwrap();
    gc.memory_mut().write_u32(0x8000_0004 | group, 0x0020_0000 | 2).unwrap();
    gc.memory_mut().mmu.sdr1 = sdr1;
    gc.memory_mut().mmu.segments[7] = vsid;
    gc.memory_mut().write_u32(address | 0x10, 0x1234_5678).unwrap();
    assert_eq!(gc.memory().read_u32(0x8020_0010).unwrap(), 0x1234_5678);
    assert_eq!(gc.memory().read_u32(address | 0x10).unwrap(), 0x1234_5678);
    assert_eq!(gc.memory().read_u32(0x8000_0004 | group).unwrap() & 0x180, 0x180);
    // lwz r3,0(r4) and stw r3,0(r4) on a page with no entry.
    for (instruction, dsisr) in [(0x8064_0000u32, 0x4000_0000u32), (0x9064_0000, 0x4200_0000)] {
        gc.cpu_mut().pc = 0x100;
        gc.cpu_mut().gpr[3] = 5;
        gc.cpu_mut().gpr[4] = 0x7e00_2000;
        gc.memory_mut().write_u32(0x100, instruction).unwrap();
        gc.step().unwrap();
        assert_eq!(gc.cpu().pc, 0x300);
        assert_eq!((gc.cpu().spr[19], gc.cpu().spr[18], gc.cpu().spr[26]), (0x7e00_2000, dsisr, 0x100));
        assert_eq!(gc.cpu().gpr[3], 5);
    }
    gc.cpu_mut().pc = 0x7e00_3000;
    gc.step().unwrap();
    assert_eq!(gc.cpu().pc, 0x400);
    assert_eq!(gc.cpu().spr[26], 0x7e00_3000);
    assert_eq!(gc.cpu().spr[27] & 0x4000_0000, 0x4000_0000);
}

/// An idle loop waiting for a flag its decrementer handler sets: `run`, which counts the loop's
/// laps between the devices' catch-ups instead of running them, leaves the machine exactly as
/// stepping each instruction does.
#[test]
fn idle_loop_laps_counted_by_run_match_stepping() {
    let program: [(u32, &[u32]); 2] = [
        (
            0x8000_3000,
            &[
                0x3da0_8000, // lis r13,0x8000
                0x61ad_4000, // ori r13,r13,0x4000
                0x3880_03e8, // li r4,1000
                0x7c96_03a6, // mtdec r4
                0x7ca0_00a6, // mfmsr r5
                0x60a5_8000, // ori r5,r5,0x8000 (EE)
                0x7ca0_0124, // mtmsr r5
                0x800d_0000, // wait: lwz r0,0(r13)
                0x2800_0000, // cmplwi r0,0
                0x4182_fff8, // beq wait
                0x38c6_0001, // addi r6,r6,1
                0x3800_0000, // li r0,0
                0x900d_0000, // stw r0,0(r13)
                0x4bff_ffe8, // b wait
            ],
        ),
        (
            0x900,
            &[
                0x38e0_0001, // li r7,1
                0x90ed_0000, // stw r7,0(r13)
                0x3900_01f4, // li r8,500
                0x7d16_03a6, // mtdec r8
                0x4c00_0064, // rfi
            ],
        ),
    ];
    let mut stepped = GameCube::new();
    for (base, words) in program {
        for (index, &word) in words.iter().enumerate() {
            stepped.memory_mut().write_u32(base + index as u32 * 4, word).unwrap();
        }
    }
    stepped.cpu_mut().pc = 0x8000_3000;
    let mut run = stepped.clone();
    for _ in 0..2_000_000 {
        stepped.step().unwrap();
    }
    let report = run.run(2_000_000);
    assert_eq!(report.executed, 2_000_000);
    assert!(stepped.cpu().gpr[6] > 100, "the handler set the flag {} times", stepped.cpu().gpr[6]);
    assert_eq!(run.cpu(), stepped.cpu());
    assert!(run == stepped, "the machines differ");
}

#[test]
fn idle_loop_4_instruction_match_stepping() {
    let program: [(u32, &[u32]); 2] = [
        (
            0x8000_3000,
            &[
                0x3da0_8000, // lis r13,0x8000
                0x3880_03e8, // li r4,1000
                0x7c96_03a6, // mtdec r4
                0x7ca0_00a6, // mfmsr r5
                0x60a5_8000, // ori r5,r5,0x8000 (EE)
                0x7ca0_0124, // mtmsr r5
                // 4-instruction idle loop:
                // 0x8000_3018: addi r10, r13, 0x4000
                0x394d_4000,
                // 0x8000_301c: lhz r4, 10(r10)
                0xa08a_000a,
                // 0x8000_3020: rlwinm. r4, r4, 0, 22, 22
                0x5484_05a7,
                // 0x8000_3024: bne 0x8000_3018 (delta = -12 = 0xfff4)
                0x4082_fff4,
                0x38c6_0001, // addi r6,r6,1
                0x3800_0200, // li r0,0x0200
                0xb00a_000a, // sth r0,10(r10)
                0x4bff_ffe8, // b 0x8000_3018 (delta = -24)
            ],
        ),
        (
            0x900,
            &[
                0x38e0_0000, // li r7,0 (clear the flag)
                0xb0ea_000a, // sth r7,10(r10)
                0x3900_01f4, // li r8,500
                0x7d16_03a6, // mtdec r8
                0x4c00_0064, // rfi
            ],
        ),
    ];
    let mut stepped = GameCube::new();
    for (base, words) in program {
        for (index, &word) in words.iter().enumerate() {
            stepped.memory_mut().write_u32(base + index as u32 * 4, word).unwrap();
        }
    }
    stepped.cpu_mut().pc = 0x8000_3000;
    stepped.memory_mut().write_u16(0x8000_400a, 0x0200).unwrap();
    let mut run = stepped.clone();
    for _ in 0..2_000_000 {
        stepped.step().unwrap();
    }
    let report = run.run(2_000_000);
    assert_eq!(report.executed, 2_000_000);
    assert!(stepped.cpu().gpr[6] > 100, "the handler set the flag {} times", stepped.cpu().gpr[6]);
    assert_eq!(run.cpu(), stepped.cpu());
    assert!(run == stepped, "the machines differ");
}

#[test]
fn idle_loop_4_instruction_load_start_match_stepping() {
    let program: [(u32, &[u32]); 2] = [
        (
            0x8000_3000,
            &[
                0x3da0_8000, // lis r13,0x8000
                0x3880_03e8, // li r4,1000
                0x7c96_03a6, // mtdec r4
                0x7ca0_00a6, // mfmsr r5
                0x60a5_8000, // ori r5,r5,0x8000 (EE)
                0x7ca0_0124, // mtmsr r5
                // Setup before loop:
                // 0x8000_3018: addi r10, r13, 0x4000
                0x394d_4000,
                // Loop starts at load (0x8000_301c):
                // 0x8000_301c: lha r4, 10(r10) (opcode 42)
                0xa88a_000a,
                // 0x8000_3020: rlwinm. r4, r4, 0, 22, 22
                0x5484_05a7,
                // 0x8000_3024: bne 0x8000_3018 (delta = -12 = 0xfff4)
                0x4082_fff4,
                0x38c6_0001, // addi r6,r6,1
                0x3800_0200, // li r0,0x0200
                0xb00a_000a, // sth r0,10(r10)
                0x4bff_ffe8, // b 0x8000_3018 (delta = -24)
            ],
        ),
        (
            0x900,
            &[
                0x38e0_0000, // li r7,0 (clear the flag)
                0xb0ea_000a, // sth r7,10(r10)
                0x3900_01f4, // li r8,500
                0x7d16_03a6, // mtdec r8
                0x4c00_0064, // rfi
            ],
        ),
    ];
    let mut stepped = GameCube::new();
    for (base, words) in program {
        for (index, &word) in words.iter().enumerate() {
            stepped.memory_mut().write_u32(base + index as u32 * 4, word).unwrap();
        }
    }
    // Start directly at the load instruction
    stepped.cpu_mut().pc = 0x8000_301c;
    stepped.cpu_mut().gpr[13] = 0x8000_0000;
    stepped.cpu_mut().gpr[10] = 0x8000_4000;
    stepped.memory_mut().write_u16(0x8000_400a, 0x0200).unwrap();
    let mut run = stepped.clone();
    assert_eq!(run.idle_loop_at(0x8000_301c), Some(4));
    for _ in 0..2_000_000 {
        stepped.step().unwrap();
    }
    let report = run.run(2_000_000);
    assert_eq!(report.executed, 2_000_000);
    assert_eq!(run.cpu(), stepped.cpu());
    assert!(run == stepped, "the machines differ");
}

#[test]
fn a_load_that_advances_its_address_is_not_an_idle_loop() {
    let mut stepped = GameCube::new();
    let start = 0x8000_3000;
    for (i, word) in [
        0xa464_0002, // lhzu r3,2(r4): advance through halfwords
        0x2c03_0000, // cmpwi r3,0
        0x4182_fff8, // beq back to the load
        0x4800_0000, // stop at a self-loop once a nonzero halfword is found
    ].into_iter().enumerate() {
        stepped.memory_mut().write_u32(start + i as u32 * 4, word).unwrap();
    }
    stepped.cpu_mut().pc = start;
    stepped.cpu_mut().gpr[4] = 0x8000_5000;
    stepped.memory_mut().write_u16(0x8000_5010, 1).unwrap();
    let mut run = stepped.clone();
    for _ in 0..100 { stepped.step().unwrap(); }
    assert_eq!(run.run(100).executed, 100);
    assert_eq!(run.cpu(), stepped.cpu());
    assert!(run == stepped);
}

#[test]
fn an_idle_loop_checks_the_flag_again_on_the_next_run() {
    let mut run = GameCube::new();
    let start = 0x8000_3000;
    for (i, word) in [
        0xa064_0000, // lhz r3,0(r4)
        0x2c03_0000, // cmpwi r3,0
        0x4182_fff8, // beq back to the load while zero
        0x4800_0000,
    ].into_iter().enumerate() {
        run.memory_mut().write_u32(start + i as u32 * 4, word).unwrap();
    }
    run.cpu_mut().pc = start;
    run.cpu_mut().gpr[4] = 0x8000_5000;
    assert_eq!(run.run(6).executed, 6); // learn one lap's timing
    run.memory_mut().write_u16(0x8000_5000, 1).unwrap();
    let mut stepped = run.clone();
    for _ in 0..3 { stepped.step().unwrap(); }
    assert_eq!(run.run(3).executed, 3);
    assert_eq!(run.cpu(), stepped.cpu(), "a changed flag must be loaded before any laps are skipped");
    assert!(run == stepped);
}
