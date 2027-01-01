use psp::memory::USER_BASE;
use psp::{CpuError, Psp, StepOutcome, StopReason};

fn inject(machine: &mut Psp, words: &[u32]) {
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    machine.memory_mut().load(USER_BASE, &bytes).unwrap();
}

const SUM_PROGRAM: [u32; 10] = [
    0x3c08_0880, // lui   t0, 0x0880
    0x3508_1000, // ori   t0, t0, 0x1000 (result address)
    0x2409_000a, // addiu t1, zero, 10
    0x240a_0000, // addiu t2, zero, 0
    0x0149_5021, // addu  t2, t2, t1
    0x2529_ffff, // addiu t1, t1, -1
    0x1520_fffd, // bne   t1, zero, loop
    0x256b_0001, // addiu t3, t3, 1 (delay slot)
    0xad0a_0000, // sw    t2, 0(t0)
    0x0000_000d, // break
];

#[test]
fn loop_runs_across_budgets_and_executes_every_branch_delay_slot() {
    let mut machine = Psp::new(USER_BASE);
    inject(&mut machine, &SUM_PROGRAM);

    let first = machine.run(6).unwrap();
    assert_eq!(first.instructions, 6);
    assert_eq!(first.reason, StopReason::BudgetExhausted);
    assert_eq!(machine.cpu().r[10], 10);
    assert_eq!(machine.cpu().pc, USER_BASE + 24);

    assert_eq!(machine.run(1).unwrap().reason, StopReason::BudgetExhausted);
    assert_eq!(machine.cpu().pc, USER_BASE + 28);
    assert_eq!(machine.cpu().r[11], 0);
    machine.run(1).unwrap();
    assert_eq!(machine.cpu().pc, USER_BASE + 16);
    assert_eq!(machine.cpu().r[11], 1);

    let last = machine.run(100).unwrap();
    assert_eq!(last.reason, StopReason::Break { code: 0 });
    assert_eq!(last.instructions, 38);
    assert_eq!(machine.instructions(), 46);
    assert_eq!(machine.cpu().r[11], 10);
    assert_eq!(machine.memory().read_u32(USER_BASE + 0x1000).unwrap(), 55);
    assert_eq!(machine.cpu().pc, USER_BASE + 40);
}

#[test]
fn zero_budget_preserves_the_machine() {
    let mut machine = Psp::new(USER_BASE);
    inject(&mut machine, &[0x2402_002a, 0x0000_000d]);
    let result = machine.run(0).unwrap();
    assert_eq!(result.reason, StopReason::BudgetExhausted);
    assert_eq!(result.instructions, 0);
    assert_eq!(machine.instructions(), 0);
    assert_eq!(machine.cpu().pc, USER_BASE);
    assert_eq!(machine.cpu().r[2], 0);
}

#[test]
fn a_load_result_is_available_to_the_next_instruction() {
    let mut machine = Psp::new(USER_BASE);
    inject(
        &mut machine,
        &[
            0x3c08_0880, // lui  t0, 0x0880
            0x8d09_1000, // lw   t1, 0x1000(t0)
            0x0129_5021, // addu t2, t1, t1
            0x0000_000d,
        ],
    );
    machine
        .memory_mut()
        .write_u32(USER_BASE + 0x1000, 21)
        .unwrap();
    assert_eq!(
        machine.run(4).unwrap().reason,
        StopReason::Break { code: 0 }
    );
    assert_eq!(machine.cpu().r[10], 42);
}

#[test]
fn host_handles_syscalls_and_can_resume_after_traps() {
    let mut machine = Psp::new(USER_BASE);
    inject(
        &mut machine,
        &[
            (17 << 6) | 0x0c, // syscall 17
            0x2442_0001,      // addiu v0, v0, 1
            (23 << 6) | 0x0d, // break 23
            0x2442_0001,
        ],
    );

    let event = machine.run(100).unwrap();
    assert_eq!(event.reason, StopReason::Syscall { code: 17 });
    assert_eq!(event.instructions, 1);
    assert_eq!(machine.cpu().pc, USER_BASE + 4);
    machine.cpu_mut().r[2] = 41;
    let resumed = machine.run(100).unwrap();
    assert_eq!(resumed.reason, StopReason::Break { code: 23 });
    assert_eq!(resumed.instructions, 2);
    assert_eq!(machine.cpu().r[2], 42);
    assert_eq!(machine.instructions(), 3);
    assert_eq!(machine.step().unwrap(), StepOutcome::Executed);
    assert_eq!(machine.cpu().r[2], 43);
}

#[test]
fn unsupported_instruction_is_reported_at_its_pc_without_counting_it() {
    let mut machine = Psp::new(USER_BASE);
    inject(&mut machine, &[0x2402_002a, 0x0000_003f]); // addiu; reserved Allegrex function
    assert!(
        matches!(machine.run(10), Err(CpuError::ReservedInstruction {
        pc,
        instruction: 0x0000_003f,
    }) if pc == USER_BASE + 4)
    );
    assert_eq!(machine.cpu().pc, USER_BASE + 4);
    assert_eq!(machine.cpu().r[2], 42);
    assert_eq!(machine.instructions(), 1);
    assert!(machine.step().is_err());
    assert_eq!(machine.instructions(), 1);
}

#[test]
fn fixed_address_elf_loads_and_executes_the_same_program() {
    let mut elf = vec![0u8; 0x100 + SUM_PROGRAM.len() * 4];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4..7].copy_from_slice(&[1, 1, 1]); // ELF32, little-endian, version 1
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&8u16.to_le_bytes()); // EM_MIPS
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[24..28].copy_from_slice(&USER_BASE.to_le_bytes());
    elf[28..32].copy_from_slice(&52u32.to_le_bytes());
    elf[40..42].copy_from_slice(&52u16.to_le_bytes());
    elf[42..44].copy_from_slice(&32u16.to_le_bytes());
    elf[44..46].copy_from_slice(&1u16.to_le_bytes());
    elf[52..56].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    elf[56..60].copy_from_slice(&0x100u32.to_le_bytes());
    elf[60..64].copy_from_slice(&USER_BASE.to_le_bytes());
    elf[64..68].copy_from_slice(&USER_BASE.to_le_bytes());
    elf[68..72].copy_from_slice(&(SUM_PROGRAM.len() as u32 * 4).to_le_bytes());
    elf[72..76].copy_from_slice(&0x1004u32.to_le_bytes()); // Includes result/BSS.
    elf[76..80].copy_from_slice(&7u32.to_le_bytes()); // PF_R|PF_W|PF_X
    elf[80..84].copy_from_slice(&4u32.to_le_bytes());
    for (index, word) in SUM_PROGRAM.iter().enumerate() {
        elf[0x100 + index * 4..0x104 + index * 4].copy_from_slice(&word.to_le_bytes());
    }

    let mut machine = Psp::with_elf(&elf).unwrap();
    assert_eq!(machine.memory().read_u32(USER_BASE + 0x1000).unwrap(), 0);
    assert_eq!(
        machine.run(100).unwrap().reason,
        StopReason::Break { code: 0 }
    );
    assert_eq!(machine.instructions(), 46);
    assert_eq!(machine.memory().read_u32(USER_BASE + 0x1000).unwrap(), 55);
}

#[test]
fn quick_resume_preserves_a_delay_slot_and_rejects_bad_states_atomically() {
    let mut machine = Psp::new(USER_BASE);
    inject(&mut machine, &SUM_PROGRAM);
    machine.run(7).unwrap();
    let mut state = machine.save_state();
    let expected = machine.run(100).unwrap();

    let mut resumed = Psp::new(USER_BASE);
    resumed.cpu_mut().r[8] = 123;
    state[32] ^= 1;
    assert!(resumed.load_state(&state).is_err());
    assert_eq!(resumed.cpu().r[8], 123);
    state[32] ^= 1;
    assert!(Psp::new(USER_BASE + 4).load_state(&state).is_err());
    resumed.load_state(&state).unwrap();
    assert_eq!(resumed.run(100).unwrap(), expected);
    assert_eq!(resumed.memory().read_u32(USER_BASE + 0x1000).unwrap(), 55);
    assert_eq!(resumed.cpu().r[11], 10);
}
