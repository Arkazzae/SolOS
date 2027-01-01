use ps2::cop0::{BEV, ERL, EXL};
use ps2::memory::BIOS_SIZE;
use ps2::{Cpu, Memory, MemoryError, Ps2, StepOutcome};

#[test]
fn firmware_aliases_share_read_only_bytes_and_failed_replacement_preserves_rom() {
    let mut bios = vec![0; BIOS_SIZE];
    bios[..4].copy_from_slice(&0x4002_7800u32.to_le_bytes()); // MFC0 v0,PRId.
    bios[BIOS_SIZE - 1] = 0x5a;
    let mut memory = Memory::new();
    assert!(memory.read_u32(0xbfc0_0000).is_err());
    memory.load_bios(&bios).unwrap();
    for address in [0x1fc0_0000, 0x9fc0_0000, 0xbfc0_0000] {
        assert_eq!(memory.read_u32(address).unwrap(), 0x4002_7800);
        assert_eq!(
            memory.read_u8(address + BIOS_SIZE as u32 - 1).unwrap(),
            0x5a
        );
        assert!(matches!(
            memory.write_u32(address, 0),
            Err(MemoryError::ReadOnly { .. })
        ));
    }
    assert!(memory.load_bios(&[0; 4]).is_err());
    assert_eq!(memory.read_u32(0xbfc0_0000).unwrap(), 0x4002_7800);
    let mut machine = Ps2::with_bios(&bios).unwrap();
    machine.step().unwrap();
    assert_eq!(machine.cpu().r[2], 0x2e20);
    assert_eq!(machine.cpu().pc, 0xbfc0_0004);
}

#[test]
fn syscall_in_hardware_delay_slot_vectors_and_eret_resumes_from_epc() {
    let mut cpu = Cpu::new(0x8000_1000);
    cpu.cop0.r[12] &= !(ERL | BEV);
    let mut memory = Memory::new();
    memory.write_u32(0x1000, 0x1000_0002).unwrap(); // BEQ $zero,$zero,+2.
    memory.write_u32(0x1004, 0x0000_000c).unwrap();
    memory.write_u32(0x180, 0x4200_0018).unwrap(); // ERET.
    cpu.step_system(&mut memory).unwrap();
    cpu.step_system(&mut memory).unwrap();
    assert_eq!(cpu.pc, 0x8000_0180);
    assert_eq!(cpu.cop0.r[14], 0x8000_1000);
    assert_eq!(cpu.cop0.r[13] & 0x8000_007c, 0x8000_0020);
    assert_eq!(cpu.cop0.r[12] & EXL, EXL);
    cpu.cop0.r[14] = 0x8000_2000;
    cpu.step_system(&mut memory).unwrap();
    assert_eq!(cpu.pc, 0x8000_2000);
    assert_eq!(cpu.cop0.r[12] & EXL, 0);
    assert!(!cpu.in_delay_slot());
}

#[test]
fn cop1_transfers_preserve_bits_upper_gpr_and_memory_fault_atomicity() {
    let mut cpu = Cpu::new(0x1000);
    let mut memory = Memory::new();
    let code = [0x4481_1000, 0x4403_1000, 0xe422_0000, 0xc424_0000];
    for (i, word) in code.into_iter().enumerate() {
        memory.write_u32(0x1000 + i as u32 * 4, word).unwrap();
    }
    cpu.r[1] = 0x8000_0001; // MTC1 arbitrary denormal bits remain unchanged.
    cpu.r[3] = 0x1234u128 << 64;
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.fpu.r[2], 0x8000_0001);
    assert_eq!(
        cpu.r[3],
        (0x1234u128 << 64) | u128::from(0xffff_ffff_8000_0001u64)
    );
    cpu.r[1] = 0x200;
    cpu.step(&mut memory).unwrap();
    assert_eq!(memory.read_u32(0x200).unwrap(), 0x8000_0001);
    cpu.r[1] = 0x201;
    let before = cpu.clone();
    assert!(cpu.step(&mut memory).is_err());
    assert_eq!(cpu, before);
    cpu.r[1] = 0x200;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.fpu.r[4], 0x8000_0001);
}

#[test]
fn cop1_likely_branch_skips_faulting_slot_and_mtsa_masks_to_four_bits() {
    let mut cpu = Cpu::new(0x1000);
    let mut memory = Memory::new();
    memory.write_u32(0x1000, 0x4503_0001).unwrap(); // BC1TL with false condition.
    memory.write_u32(0x1004, 0xffff_ffff).unwrap();
    memory.write_u32(0x1008, 0x0020_0029).unwrap(); // MTSA r1.
    memory.write_u32(0x100c, 0x0000_1028).unwrap(); // MFSA v0.
    cpu.r[1] = u128::MAX;
    assert_eq!(cpu.step(&mut memory).unwrap(), StepOutcome::Executed);
    assert_eq!(cpu.pc, 0x1008);
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.sa, 15);
    assert_eq!(cpu.r[2], 15);
}

/// BC0T and BC0F test CPCOND0: true when every channel D_PCR watches has its D_STAT flag set (and
/// so when it watches none).
#[test]
fn bc0_branches_on_the_dma_controllers_priority_condition() {
    const BC0F: u32 = 0x4100_0000;
    const BC0T: u32 = 0x4101_0000;
    const BC0FL: u32 = 0x4102_0000;
    const BC0TL: u32 = 0x4103_0000;
    // Each case: instruction, D_PCR bits, D_STAT flags, whether the branch is taken.
    for (word, pcr, stat, taken) in [
        (BC0T, 0, 0, true),
        (BC0F, 0, 0, false),
        (BC0T, 0b101, 0b001, false),
        (BC0F, 0b101, 0b001, true),
        (BC0T, 0b101, 0b101, true),
        (BC0T, 0b101, 0b111, true),
        // Channels 10 and above are not part of the condition.
        (BC0T, 1 << 10, 0, true),
        (BC0T, 0x3ff, 0x3fe, false),
        (BC0T, 0x3ff, 0x3ff, true),
    ] {
        let mut cpu = Cpu::new(0x1000);
        let mut memory = Memory::new();
        memory.write_u32(0x1000, word | 4).unwrap();
        memory.write_u32(0x1004, 0).unwrap();
        memory.write_u32(0x1000_e020, pcr).unwrap();
        memory.hardware.dma_stat = stat;
        cpu.step(&mut memory).unwrap();
        cpu.step(&mut memory).unwrap();
        let after = if taken { 0x1014 } else { 0x1008 };
        assert_eq!(
            cpu.pc, after,
            "{word:#010x} with PCR {pcr:#x} and STAT {stat:#x}"
        );
    }
    // The likely forms drop their delay slot when the branch is not taken.
    for (word, taken) in [(BC0TL, false), (BC0FL, true)] {
        let mut cpu = Cpu::new(0x1000);
        let mut memory = Memory::new();
        memory.write_u32(0x1000, word | 4).unwrap();
        memory.write_u32(0x1004, 0xffff_ffff).unwrap();
        memory.write_u32(0x1000_e020, 1).unwrap();
        cpu.step(&mut memory).unwrap();
        if taken {
            cpu.step(&mut memory).unwrap_err(); // The reserved word in the slot runs.
        } else {
            assert_eq!(cpu.pc, 0x1008);
        }
    }
}

/// MFC0/MTC0 of register 25 reach the performance counters: PCCR with the low bits 0, PCR0 with 1
/// and PCR1 with 3. They count processor cycles (one per instruction here) while PCCR.CTE is set,
/// in the privilege modes the control field names.
#[test]
fn performance_counters_count_cycles_in_the_chosen_modes() {
    const CTE: u32 = 1 << 31;
    const KERNEL0: u32 = 1 << 2;
    const USER0: u32 = 1 << 4;
    const KERNEL1: u32 = 1 << 12;
    const CYCLE0: u32 = 1 << 5;
    const CYCLE1: u32 = 1 << 15;
    let mtc0 = |rt: u32, select: u32| 0x4080_c800 | rt << 16 | select;
    let mfc0 = |rt: u32, select: u32| 0x4000_c800 | rt << 16 | select;
    for (control, counts0, counts1) in [
        // Both counters on cycles in the kernel (the machine starts there).
        (CTE | CYCLE0 | KERNEL0 | CYCLE1 | KERNEL1, true, true),
        // Counter 0 asked for user mode only: it stays at zero.
        (CTE | CYCLE0 | USER0 | CYCLE1 | KERNEL1, false, true),
        // No enable bit.
        (CYCLE0 | KERNEL0 | CYCLE1 | KERNEL1, false, false),
    ] {
        let mut cpu = Cpu::new(0x1000);
        let mut memory = Memory::new();
        for (i, word) in [
            mtc0(1, 1), // PCR0 = 0
            mtc0(1, 3), // PCR1 = 0
            mtc0(2, 0), // PCCR = control
            0,          // nop
            0,          // nop
            mfc0(3, 1), // v1 = PCR0
            mfc0(4, 3), // a0 = PCR1
            mfc0(5, 0), // a1 = PCCR
        ]
        .into_iter()
        .enumerate()
        {
            memory.write_u32(0x1000 + i as u32 * 4, word).unwrap();
        }
        cpu.r[1] = 0;
        cpu.r[2] = u128::from(control);
        for _ in 0..8 {
            cpu.step(&mut memory).unwrap();
        }
        // The reads are the 6th and 7th instructions after PCCR was written (the MTC0 itself
        // counts when it is the one that turns the counters on, as the ticks follow it).
        let (pcr0, pcr1) = (cpu.r[3] as u32, cpu.r[4] as u32);
        assert_eq!(pcr0 != 0, counts0, "counter 0 under {control:#x}");
        assert_eq!(pcr1 != 0, counts1, "counter 1 under {control:#x}");
        if counts0 {
            assert!((3..=6).contains(&pcr0), "{pcr0}");
        }
        assert_eq!(cpu.r[5] as u32, control & 0x800f_fbfe);
    }
}
