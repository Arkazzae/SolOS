use ps2::Memory;
use ps2::iop::{Bus, Exception, Iop, Unsupported};

const BIU: u32 = 0xfffe_0130;
const CODE: u32 = 0xa000_6000;

fn imm(op: u32, rs: u32, rt: u32, immediate: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(immediate)
}
fn install(memory: &mut Memory, words: &[u32]) {
    for (i, word) in words.iter().copied().enumerate() {
        Bus::write32(memory, (CODE & 0x1fff_ffff) + i as u32 * 4, word).unwrap();
    }
}
fn okay(cpu: &mut Iop, memory: &mut Memory) {
    let step = cpu.step(memory);
    assert_eq!(step.exception, None, "{step:?}");
    assert_eq!(step.unsupported, None, "{step:?}");
}
fn execute(cpu: &mut Iop, memory: &mut Memory, words: &[u32]) {
    install(memory, words);
    cpu.jump(CODE);
    for _ in words {
        okay(cpu, memory);
    }
}
fn control(memory: &mut Memory, value: u32) {
    Bus::write32(memory, BIU, value).unwrap();
}

#[test]
fn actual_fetch_preserves_stale_code_until_tag_flush_and_kseg1_bypasses() {
    let mut memory = Memory::new();
    let mut cpu = Iop::new(0x8000_1000);
    cpu.status = 0;
    control(&mut memory, 0xd00); // Four-word refill.
    Bus::write32(&mut memory, 0x1000, imm(9, 0, 2, 1)).unwrap();
    okay(&mut cpu, &mut memory);
    assert_eq!(cpu.r[2], 1);
    // EE/DMA-visible storage changes without silently snooping the I-cache.
    memory.write_u32(0x1c00_1000, imm(9, 0, 2, 2)).unwrap();
    cpu.jump(0x1000); // Cached KUSEG is the same physical instruction line.
    okay(&mut cpu, &mut memory);
    assert_eq!(cpu.r[2], 1);
    cpu.jump(0xa000_1000);
    okay(&mut cpu, &mut memory);
    assert_eq!(cpu.r[2], 2);
    control(&mut memory, 0xc04);
    cpu.status = 1 << 16;
    cpu.r[1] = 0x1000;
    execute(&mut cpu, &mut memory, &[imm(0x2b, 1, 0, 0)]);
    assert_eq!(memory.read_u32(0x1c00_1000).unwrap(), imm(9, 0, 2, 2));
    control(&mut memory, 0xd00);
    cpu.status = 0;
    cpu.jump(0x8000_1000);
    okay(&mut cpu, &mut memory);
    assert_eq!(cpu.r[2], 2);
}

#[test]
fn native_loadcore_flush_is_explicit_retains_sram_and_keeps_biu_unchanged() {
    let mut memory = Memory::new();
    control(&mut memory, 0xd00);
    Bus::write32(&mut memory, 0x1300, 0x1111_1111).unwrap();
    assert_eq!(
        Bus::fetch32(&mut memory, 0x1300, true).unwrap(),
        0x1111_1111
    );
    memory.write_u32(0x1c00_1300, 0x2222_2222).unwrap();
    assert_eq!(
        Bus::fetch32(&mut memory, 0x1300, true).unwrap(),
        0x1111_1111
    );
    memory.iop_hardware.invalidate_instruction_cache();
    assert_eq!(Bus::read32(&mut memory, BIU).unwrap(), 0xd00);
    control(&mut memory, 0xc00);
    assert_eq!(
        Bus::data_read(&mut memory, 0x1300, 4, true).unwrap(),
        0x1111_1111
    );
    control(&mut memory, 0xc04);
    assert_eq!(
        Bus::data_read(&mut memory, 0x1300, 4, true).unwrap() & 15,
        0
    );
    control(&mut memory, 0xd00);
    assert_eq!(
        Bus::fetch32(&mut memory, 0x1300, true).unwrap(),
        0x2222_2222
    );
}

#[test]
fn refill_validity_is_per_word_and_tag_collisions_do_not_match() {
    let mut memory = Memory::new();
    control(&mut memory, 0xc00); // Two words only when fetch starts at word 0.
    for i in 0..4 {
        Bus::write32(&mut memory, 0x100 + i * 4, 0x100 + i).unwrap();
    }
    assert_eq!(Bus::fetch32(&mut memory, 0x100, true).unwrap(), 0x100);
    for i in 0..4 {
        Bus::write32(&mut memory, 0x100 + i * 4, 0x200 + i).unwrap();
    }
    assert_eq!(Bus::fetch32(&mut memory, 0x104, true).unwrap(), 0x101);
    assert_eq!(Bus::fetch32(&mut memory, 0x108, true).unwrap(), 0x202);
    Bus::write32(&mut memory, 0x10c, 0x303).unwrap();
    assert_eq!(Bus::fetch32(&mut memory, 0x10c, true).unwrap(), 0x203);
    control(&mut memory, 0xc04);
    assert_eq!(
        Bus::data_read(&mut memory, 0x100, 4, true).unwrap() & 31,
        31
    );
    assert_eq!(
        Bus::data_read(&mut memory, 0x1100, 4, true).unwrap() & 31,
        15
    );
    // Installing a different tag changes validity, not the indexed data SRAM.
    Bus::data_write(&mut memory, 0x1100, 5, 15, true, 4).unwrap();
    assert_eq!(
        Bus::data_read(&mut memory, 0x1100, 4, true).unwrap() & 31,
        21
    );
    assert_eq!(Bus::data_read(&mut memory, 0x100, 4, true).unwrap() & 31, 5);
    control(&mut memory, 0xc00);
    assert_eq!(Bus::data_read(&mut memory, 0x1104, 4, true).unwrap(), 0x101);
}

#[test]
fn isolated_instruction_data_supports_partial_stores_load_delay_and_index_aliases() {
    let mut memory = Memory::new();
    let mut cpu = Iop::new(CODE);
    control(&mut memory, 0xc00);
    cpu.status = 1 << 16;
    cpu.r[1] = 0x120;
    cpu.r[2] = 0x1122_3344;
    cpu.r[3] = 0xaabb_ccdd;
    memory.write_u32(0x1c00_0120, 0x8765_4321).unwrap();
    execute(
        &mut cpu,
        &mut memory,
        &[
            imm(0x2b, 1, 2, 0),
            imm(0x28, 1, 3, 1),
            imm(0x29, 1, 3, 2),
            imm(0x23, 1, 4, 0),
            imm(9, 4, 5, 0), // Load delay observes previous r4.
            imm(0x24, 1, 6, 1),
            imm(0x21, 1, 7, 2),
            0,
        ],
    );
    assert_eq!(cpu.r[4], 0xccdd_dd44);
    assert_eq!(cpu.r[5], 0);
    assert_eq!(cpu.r[6], 0xdd);
    assert_eq!(cpu.r[7], 0xffff_ccdd);
    assert_eq!(memory.read_u32(0x1c00_0120).unwrap(), 0x8765_4321);
    assert_eq!(
        Bus::data_read(&mut memory, 0x1120, 4, true).unwrap(),
        0xccdd_dd44
    );
    execute(
        &mut cpu,
        &mut memory,
        &[
            imm(0x2a, 1, 2, 1), // SWL lanes 0..1 = 22 11.
            imm(0x2e, 1, 3, 3), // SWR lane 3 = dd.
            imm(0x23, 1, 8, 0),
            0,
        ],
    );
    assert_eq!(cpu.r[8], 0xdddd_1122);
    assert_eq!(memory.read_u32(0x1c00_0120).unwrap(), 0x8765_4321);
    execute(
        &mut cpu,
        &mut memory,
        &[imm(0x22, 1, 9, 1), imm(0x26, 1, 9, 2), 0],
    );
    assert_eq!(cpu.r[9], 0x1122_dddd); // Adjacent LWL/LWR arriving-load merge.
}

#[test]
fn data_diagnostics_use_one_kib_scratch_sram_and_do_not_change_ram_or_mmio() {
    let mut memory = Memory::new();
    let mut cpu = Iop::new(CODE);
    cpu.status = 1 << 16;
    cpu.r[1] = 0x150;
    cpu.r[2] = 0x8bad_f00d;
    memory.write_u32(0x1c00_0150, 0x1234_5678).unwrap();
    control(&mut memory, 0xc0);
    execute(&mut cpu, &mut memory, &[imm(0x2b, 1, 2, 0)]);
    assert_eq!(
        Bus::data_read(&mut memory, 0x550, 4, true).unwrap(),
        0x8bad_f00d
    );
    assert_eq!(memory.read_u32(0x1f80_0150).unwrap(), 0x8bad_f00d);
    assert_eq!(memory.read_u32(0x1c00_0150).unwrap(), 0x1234_5678);
    // An isolated store to a normally uncached MMIO address still targets
    // the selected array: it neither acknowledges nor masks interrupts.
    cpu.r[1] = 0xbf80_1074;
    memory.iop_hardware.interrupt_mask = 0x123;
    execute(&mut cpu, &mut memory, &[imm(0x2b, 1, 2, 0)]);
    assert_eq!(memory.iop_hardware.interrupt_mask, 0x123);
    assert_eq!(memory.read_u32(0x1f80_0074).unwrap(), 0x8bad_f00d);
    control(&mut memory, 0xc4);
    cpu.r[1] = 0x150;
    cpu.r[2] = 15;
    execute(&mut cpu, &mut memory, &[imm(0x2b, 1, 2, 0)]);
    assert_eq!(
        Bus::data_read(&mut memory, 0x150, 4, true).unwrap() & 31,
        31
    );
    assert_eq!(
        Bus::data_read(&mut memory, 0x550, 4, true).unwrap() & 31,
        15
    );
    assert_eq!(memory.read_u32(0x1f80_0150).unwrap(), 0x8bad_f00d);
}

#[test]
fn sdk_style_flush_invalidates_every_index_and_restores_biu_sbus_and_dmaen() {
    // The functional sequence is independently assembled from the SDK's
    // FlushIcache/FlushDcache contract, not a copy of its function body.
    for (size, diagnostic) in [(4096, 0xc04), (1024, 0xc4)] {
        let mut memory = Memory::new();
        let mut cpu = Iop::new(CODE);
        cpu.status = 0;
        control(&mut memory, diagnostic);
        for address in (0..size).step_by(16) {
            Bus::data_write(&mut memory, address, 15, 15, true, 4).unwrap();
            memory
                .write_u32(0x1c00_0000 + address, 0x4567_89ab)
                .unwrap();
        }
        control(&mut memory, 0x1e988); // Normal scratchpad + I-cache state.
        Bus::write32(&mut memory, 0x1f80_1450, 0x8000_0009).unwrap();
        Bus::write32(&mut memory, 0x1f80_1578, 1).unwrap();
        cpu.r[1] = 0xbf80_1450;
        cpu.r[2] = 0xbf80_1578;
        cpu.r[3] = BIU;
        cpu.r[4] = diagnostic;
        cpu.r[5] = 1 << 16;
        cpu.r[7] = size;
        cpu.r[10] = !1;
        cpu.r[31] = 0xa000_7000;
        let words = [
            imm(0x23, 1, 8, 0),
            0,
            8 << 21 | 10 << 16 | 9 << 11 | 0x24, // AND r9,r8,r10.
            imm(0x2b, 1, 9, 0),
            imm(0x23, 2, 11, 0),
            0,
            imm(0x2b, 2, 0, 0),
            imm(0x23, 3, 12, 0),
            0,
            imm(0x2b, 3, 4, 0),
            0x4080_6000 | 5 << 16, // MTC0 r5,Status.
            imm(0x2b, 6, 0, 0),
            imm(9, 6, 6, 16),
            imm(5, 6, 7, (-3i16) as u16),
            0,
            0x4080_6000, // MTC0 zero,Status.
            imm(0x2b, 3, 12, 0),
            imm(0x2b, 2, 11, 0),
            imm(0x2b, 1, 8, 0),
            31 << 21 | 8,
            0,
        ];
        install(&mut memory, &words);
        for _ in 0..(size / 16 * 4 + 17) {
            if cpu.pc == cpu.r[31] {
                break;
            }
            okay(&mut cpu, &mut memory);
        }
        assert_eq!(cpu.pc, cpu.r[31]);
        assert_eq!(cpu.status, 0);
        assert_eq!(Bus::read32(&mut memory, BIU).unwrap(), 0x1e988);
        assert_eq!(Bus::read32(&mut memory, 0x1f80_1450).unwrap(), 0x8000_0009);
        assert_eq!(Bus::read32(&mut memory, 0x1f80_1578).unwrap(), 1);
        control(&mut memory, diagnostic);
        for address in (0..size).step_by(16) {
            assert_eq!(
                Bus::data_read(&mut memory, address, 4, true).unwrap() & 15,
                0
            );
            assert_eq!(memory.read_u32(0x1c00_0000 + address).unwrap(), 0x4567_89ab);
        }
    }
}

#[test]
fn unsupported_modes_preserve_pending_load_pc_ram_and_array_state() {
    for (configuration, operation) in [
        (0xc01, 0x2b),
        (0xc02, 0x2b),
        (0xcc0, 0x2b),
        (0x400, 0x2b),
        (0x80, 0x2b),
        (0xc04, 0x28),
    ] {
        let mut memory = Memory::new();
        let mut cpu = Iop::new(CODE);
        install(
            &mut memory,
            &[imm(0x23, 0, 2, 0x100), imm(operation, 0, 3, 0x100)],
        );
        Bus::write32(&mut memory, 0x100, 0x1234_5678).unwrap();
        okay(&mut cpu, &mut memory);
        cpu.status = 1 << 16;
        cpu.r[3] = 0xdead_beef;
        control(&mut memory, configuration);
        let before = cpu.clone();
        let outcome = cpu.step(&mut memory);
        assert_eq!(
            outcome.unsupported,
            Some(Unsupported::CacheControl {
                control: configuration,
                operation: operation as u8
            })
        );
        assert_eq!(outcome.exception, None);
        assert_eq!(
            (cpu.pc, cpu.next_pc, cpu.steps, cpu.r, cpu.pending_load()),
            (
                before.pc,
                before.next_pc,
                before.steps,
                before.r,
                before.pending_load()
            )
        );
        assert_eq!(Bus::read32(&mut memory, 0x100).unwrap(), 0x1234_5678);
    }
    // The tagged ordinary D-cache is an explicit frontier as well; enabling
    // DS without RAM does not quietly fall back to coherent normal RAM.
    let mut memory = Memory::new();
    let mut cpu = Iop::new(CODE);
    install(&mut memory, &[imm(0x2b, 0, 2, 0x100)]);
    cpu.status = 0;
    cpu.r[2] = u32::MAX;
    control(&mut memory, 0xc0);
    assert_eq!(
        cpu.step(&mut memory).unsupported,
        Some(Unsupported::CacheControl {
            control: 0xc0,
            operation: 0x2b
        })
    );
    assert_eq!(Bus::read32(&mut memory, 0x100).unwrap(), 0);
    // KSEG1 data still uses the bus when normal tagged D-cache is selected.
    cpu.r[1] = 0xa000_0100;
    execute(&mut cpu, &mut memory, &[imm(0x2b, 1, 2, 0)]);
    assert_eq!(Bus::read32(&mut memory, 0x100).unwrap(), u32::MAX);
}

#[test]
fn isolation_does_not_bypass_alignment_privilege_or_instruction_bus_faults() {
    for (address, status, exception) in [
        (0x101, 1 << 16, Exception::AddressStore),
        (0x8000_0100, (1 << 16) | 2, Exception::AddressStore),
    ] {
        let mut memory = Memory::new();
        let mut cpu = Iop::new(0x6000); // User-accessible instruction address.
        install(&mut memory, &[imm(0x2b, 1, 2, 0)]);
        cpu.r[1] = address;
        cpu.r[2] = u32::MAX;
        cpu.status = status;
        control(&mut memory, 0xc01); // Also unsupported, but address fault wins.
        let outcome = cpu.step(&mut memory);
        assert_eq!(outcome.exception, Some(exception));
        assert_eq!(outcome.unsupported, None);
        assert_eq!(cpu.bad_vaddr, address);
        assert_eq!(Bus::read32(&mut memory, 0x100).unwrap(), 0);
    }
    let mut memory = Memory::new();
    control(&mut memory, 0xd00);
    let mut cpu = Iop::new(0x9fc0_0000); // Absent ROM must not fill cache with zero.
    assert_eq!(
        cpu.step(&mut memory).exception,
        Some(Exception::InstructionBus)
    );
    control(&mut memory, 0xc04);
    assert_eq!(
        Bus::data_read(&mut memory, 0x1fc0_0000, 4, true).unwrap() & 15,
        0
    );
}

#[test]
fn sbus_control_preserves_partial_lanes_and_raises_only_documented_ee_signal() {
    let mut memory = Memory::new();
    Bus::write32(&mut memory, 0x1f80_1450, 0x8000_0019).unwrap();
    assert_eq!(memory.hardware.intc_stat, 0);
    Bus::write16(&mut memory, 0x1f80_1452, 0xabcd).unwrap();
    assert_eq!(Bus::read32(&mut memory, 0x1f80_1450).unwrap(), 0xabcd_0019);
    Bus::write8(&mut memory, 0x1f80_1450, 0x1b).unwrap();
    assert_eq!(memory.hardware.intc_stat, 2);
    Bus::write_masked32(&mut memory, 0x1f80_1450, 0x19, 1).unwrap();
    assert_eq!(Bus::read16(&mut memory, 0x1f80_1450).unwrap(), 0x19);
    assert_eq!(Bus::read16(&mut memory, 0x1f80_1452).unwrap(), 0xabcd);
    assert_eq!(memory.hardware.intc_stat, 2); // Clearing signal does not ACK EE.
}
