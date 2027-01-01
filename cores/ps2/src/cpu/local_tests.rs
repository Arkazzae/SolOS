use super::{Cpu, CpuError, Memory, StepOutcome};
use crate::memory::RAM_SIZE;

/// Run each local memory operation against a full bus step, including
/// misaligned accesses, $zero and aliases of the last quadword in RAM.
#[test]
fn local_data_matches_the_full_bus() {
    let (mut reference, mut direct) = (Memory::new(), Memory::new());
    let end = RAM_SIZE as u32 - 16;
    for base in [0, 0x2000_0000, 0x3000_0000, 0x8000_0000, 0xa000_0000] {
        for cache in [0, 1 << 16] {
            for op in [
                26, 27, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 49, 55,
                57, 63,
            ] {
                for (rt, pos) in [(0, 0), (3, 0), (4, 0), (4, 15)] {
                    let mut a = Cpu::new(0);
                    a.r[0] = u128::MAX;
                    a.r[3] = u128::from(base + end + 16);
                    a.r[4] = 0xfe12_3456_7890_abcd_0123_4567_89ab_cdef;
                    a.fpu.r[rt as usize] = 0xcafe_babe;
                    a.cop0.r[16] = cache | 3;
                    let mut b = a.clone();
                    let word = op << 26 | 3 << 21 | rt << 16 | (0xfff0 + pos);
                    for mem in [&mut reference, &mut direct] {
                        mem.write_u32(0, word).unwrap();
                        mem.write_u128(end, 0xfedc_ba98_7654_3210_8000_0000_8000_8080)
                            .unwrap();
                    }
                    let expected = a.step(&mut reference);
                    let (n, actual) = b.run_local(&mut direct, 1);
                    assert_eq!(n, u64::from(expected.is_ok()));
                    assert_eq!(actual, expected.map(|_| ()));
                    assert_eq!(b, a, "word={word:08x}, base={base:08x}, cache={cache}");
                    assert_eq!(direct.read_u128(end), reference.read_u128(end));
                }
            }
        }
    }
}

#[test]
fn local_fetch_sees_a_store_through_an_alias_and_stops_before_cop0() {
    let mut mem = Memory::new();
    mem.write_u32(0, 0xac22_0004).unwrap(); // sw v0,4(at)
    mem.write_u32(4, 0x0000_000d).unwrap(); // break, overwritten below
    mem.write_u32(8, 0x4004_4800).unwrap(); // mfc0 a0,Count
    let mut cpu = Cpu::new(0);
    cpu.r[1] = 0x2000_0000;
    cpu.r[2] = 0x2403_ffff; // addiu v1,zero,-1
    cpu.cop0.r[9] = u32::MAX - 1;
    cpu.cop0.r[11] = 0;
    cpu.cop0.pccr = 0x8000_0024;
    assert_eq!(cpu.run_local(&mut mem, 8), (2, Ok(())));
    assert_eq!(cpu.r[3], u128::from(u64::MAX));
    assert_eq!(cpu.cop0.r[9], 0);
    assert_ne!(cpu.cop0.r[13] & (1 << 15), 0);
    assert_eq!(cpu.cop0.pcr[0], 2);
    assert_eq!(cpu.step(&mut mem), Ok(StepOutcome::Executed));
    assert_eq!(cpu.r[4], 0);
}

#[test]
fn local_counters_charge_only_retired_instructions_at_a_branch_fault() {
    let mut mem = Memory::new();
    mem.write_u32(0, 0x1000_0002).unwrap(); // unconditional branch
    mem.write_u32(4, 0x0c00_0010).unwrap(); // jal in delay slot
    let mut cpu = Cpu::new(0);
    cpu.cop0.r[6] = 47;
    assert_eq!(cpu.run_local(&mut mem, 0), (0, Ok(())));
    assert_eq!(
        cpu.run_local(&mut mem, 7),
        (1, Err(CpuError::BranchInDelaySlot { pc: 4 }))
    );
    assert_eq!(cpu.cop0.r[9], 1);
    assert_eq!(cpu.cop0.r[1], 47);
    assert_eq!(cpu.pc, 4);
    assert!(cpu.in_delay_slot());
    assert_eq!(cpu.r[31], 0);
}

#[test]
fn forward_byte_loops_match_individual_steps_at_partial_iterations_and_aliases() {
    let (mut reference, mut direct) = (Memory::new(), Memory::new());
    for tail in [[0x14c4_fffb, 0x2463_0001, 0], [0x2463_0001, 0x14c4_fffa, 0]] {
        for mem in [&mut reference, &mut direct] {
            for (i, word) in [0x90a2_0000, 0x24c6_ffff, 0x24a5_0001, 0xa062_0000]
                .into_iter()
                .chain(tail)
                .enumerate()
            {
                mem.write_u32(i as u32 * 4, word).unwrap();
            }
        }
        let period = if tail[0] >> 26 == 5 { 6 } else { 7 };
        for dst in [0xa000_0300, 0x2000_0203, 0x3000_01fc] {
            for steps in [23, 24, 57, 127, 31 * period, 32 * period] {
                let mut a = Cpu::new(0);
                a.r[2] = u128::MAX;
                a.r[3] = dst;
                a.r[4] = u128::from(u64::MAX);
                a.r[5] = 0x200;
                a.r[6] = 31;
                let mut b = a.clone();
                for mem in [&mut reference, &mut direct] {
                    for i in 0..96 {
                        mem.write_u8(0x200 + i, (i as u8).wrapping_mul(17)).unwrap();
                    }
                }
                for _ in 0..steps {
                    assert_eq!(a.step(&mut reference), Ok(StepOutcome::Executed));
                }
                assert_eq!(b.run_local(&mut direct, steps), (steps, Ok(())));
                assert_eq!(a, b);
                for i in 0..32 {
                    assert_eq!(
                        reference.read_u8(dst as u32 + i),
                        direct.read_u8(dst as u32 + i)
                    );
                }
            }
        }
    }
}

#[test]
fn forward_byte_loop_rejects_cached_or_self_modifying_stores() {
    let mut mem = Memory::new();
    for (i, word) in [
        0x90a2_0000,
        0x24c6_ffff,
        0x24a5_0001,
        0xa062_0000,
        0x14c4_fffb,
        0x2463_0001,
    ]
    .into_iter()
    .enumerate()
    {
        mem.write_u32(i as u32 * 4, word).unwrap();
    }
    let mut cpu = Cpu::new(0);
    cpu.r[3] = 0x2000_0010;
    cpu.r[5] = 0x200;
    cpu.r[6] = 31;
    assert_eq!(cpu.copy_bytes(&mut mem, 120), 0);
    cpu.r[3] = 0x300;
    assert_eq!(cpu.copy_bytes(&mut mem, 120), 120);
    cpu.cop0.r[16] |= 1 << 16;
    assert_eq!(cpu.copy_bytes(&mut mem, 60), 0);
}
