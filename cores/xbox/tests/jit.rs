//! Differential checks use synthetic executables and the public machine API.
//! On other targets these also check the opt-in interpreter fallback.
mod common;

use common::{ENTRY, executable};
use xbox::cpu::{EAX, EBP, EBX, ESI, ESP, IF};
use xbox::machine::{Machine, StopReason};
use xbox::nv2a::reg;

const NATIVE: bool = cfg!(all(
    target_os = "linux",
    target_arch = "aarch64",
    target_endian = "little"
));

fn pair(code: &[u8]) -> (Machine, Machine) {
    let image = executable(code, &[]);
    let reference = Machine::load_xbe(&image).unwrap();
    let mut candidate = Machine::load_xbe(&image).unwrap();
    assert_eq!(candidate.jit_stats(), Default::default());
    assert_eq!(candidate.set_jit(true), NATIVE);
    (reference, candidate)
}

fn equal(a: &Machine, b: &Machine) {
    assert_eq!(a.steps, b.steps);
    assert_eq!(a.tsc, b.tsc);
    assert_eq!(a.kernel.cpu, b.kernel.cpu);
    assert!(a.save_state() == b.save_state());
}

#[test]
fn arithmetic_and_every_branch_condition_match_after_each_step() {
    let (mut reference, mut candidate) = pair(&[0x90]);
    let mut instructions = vec![
        vec![0x03, 0xc3],       // add eax,ebx
        vec![0x2b, 0xd8],       // sub ebx,eax
        vec![0x83, 0xc0, 0xff], // add eax,-1
        vec![0x81, 0xeb, 0xff, 0xff, 0xff, 0x7f],
        vec![0x3d, 0, 0, 0, 0x80], // cmp eax,0x80000000
        vec![0x3b, 0xc3],
        vec![0x39, 0xc3],
        vec![0x09, 0xc3],
        vec![0x23, 0xd8],
        vec![0x33, 0xc3],
        vec![0x85, 0xc3],
        vec![0x89, 0xc3],
        vec![0x8b, 0xd8],
        vec![0xbb, 0x67, 0x45, 0x23, 0x81], // mov ebx,imm32
        vec![0x8b, 0x44, 0x24, 0x04],       // mov eax,[esp+4]
        vec![0x8b, 0x5d, 0xfc],             // mov ebx,[ebp-4]
        vec![0x83, 0x3d, 0x00, 0x10, 0x01, 0x00, 0xff], // cmp [ENTRY],-1
        vec![0xc1, 0xe8, 1],
        vec![0xc1, 0xe8, 8],
        vec![0xc1, 0xe8, 31],
        vec![0x0f, 0x6f, 0x04, 0x24], // movq mm0,[esp]
        vec![0x0f, 0x7f, 0xd9],
        vec![0x0f, 0x6f, 0xc3],
        vec![0x0f, 0x71, 0xe0, 0],
        vec![0x0f, 0x71, 0xe0, 19],   // psraw
        vec![0x0f, 0x67, 0xc3],       // packuswb
        vec![0x0f, 0xfd, 0xd8],       // paddw
        vec![0x0f, 0xc5, 0xdb, 0xff], // pextrw
        vec![0x5e],
        vec![0x5c],
        vec![0xc9],
        vec![0xc3],
        vec![0xeb, 0xfe],
        vec![0xe9, 0, 0, 0, 0x80],
    ];
    for cc in 0..16 {
        instructions.push(vec![0x70 | cc, 0xf0]);
        instructions.push(vec![0x0f, 0x80 | cc, 0x56, 0x34, 0x12, 0]);
    }
    let initial = reference.kernel.cpu;
    let values = [0, 1, 0xf, 0x10, 0xff, 0x7fff_ffff, 0x8000_0000, u32::MAX];
    for code in instructions {
        for machine in [&mut reference, &mut candidate] {
            machine.memory.write_bytes(ENTRY, &code).unwrap();
        }
        let before = candidate.jit_stats().native_instructions;
        for i in 0..96 {
            let mut cpu = initial;
            cpu.regs[EAX] = values[i & 7];
            cpu.regs[EBX] = values[(i >> 3) & 7];
            cpu.regs[EBP] = cpu.regs[ESP];
            cpu.st[0].significand = 0xfffe_0100_0000_00fe ^ u64::from(cpu.regs[EAX]);
            cpu.st[3].significand = 0x7fff_8000_00ff_0001 ^ u64::from(cpu.regs[EBX]);
            cpu.fsw = 0x3c00;
            cpu.eflags = IF | 2 | ((i as u32).wrapping_mul(0x9e37_79b9) & 0xcd5);
            for machine in [&mut reference, &mut candidate] {
                machine.kernel.cpu = cpu;
                machine.step().unwrap();
            }
            assert_eq!(
                reference.kernel.cpu, candidate.kernel.cpu,
                "{code:02x?} case {i}"
            );
        }
        if NATIVE {
            assert!(
                candidate.jit_stats().native_instructions > before,
                "{code:02x?}"
            );
        }
    }
    equal(&reference, &candidate);
}

#[test]
fn blocks_obey_budget_refresh_irq_and_snapshot_boundaries() {
    // add eax,1 / mov ebx,eax / test ebx,ebx / jmp start
    let (mut a, mut b) = pair(&[0x83, 0xc0, 1, 0x8b, 0xd8, 0x85, 0xdb, 0xeb, 0xf7]);
    for m in [&mut a, &mut b] {
        m.tsc = 12_222_200;
        m.memory.write32(reg::PCRTC_INTR_ENABLE, 1).unwrap();
        m.memory.write32(reg::PMC_INTR_ENABLE, 1).unwrap();
        assert_eq!(m.run_until_refresh(0).unwrap(), 0);
        assert_eq!(m.run_until_refresh(999).unwrap(), 500);
        assert_eq!(m.refreshes, 1);
        assert!(m.memory.nv2a().unwrap().irq_pending());
    }
    equal(&a, &b);
    let at_irq = b.jit_stats();
    if NATIVE {
        assert!(at_irq.native_instructions > at_irq.executed_blocks);
        assert_eq!(at_irq.native_instructions + at_irq.fallbacks, 500);
    }
    for m in [&mut a, &mut b] {
        assert_eq!(m.run_until_refresh(17).unwrap(), 17);
    }
    let after_irq = b.jit_stats();
    assert_eq!(
        after_irq.executed_blocks - at_irq.executed_blocks,
        after_irq.native_instructions - at_irq.native_instructions,
    );
    equal(&a, &b);
    let checkpoint = a.save_state();
    assert!(b.load_state(b"not a snapshot").is_err());
    equal(&a, &b);
    b.load_state(&checkpoint).unwrap();
    assert_eq!(b.jit_stats(), after_irq);
    for m in [&mut a, &mut b] {
        m.memory.write32(reg::PCRTC_INTR, 1).unwrap();
        for limit in [1, 2, 3, 4, 63, 65, 499, 500, 501] {
            assert!(matches!(m.run(limit), StopReason::BudgetExhausted));
        }
    }
    equal(&a, &b);
    if NATIVE {
        assert!(b.jit_stats().compiled_blocks > after_irq.compiled_blocks);
    }
    assert!(!b.set_jit(false));
    equal(&a, &b);
}

#[test]
fn physical_alias_edit_rejects_stale_code_and_faults_keep_eip() {
    // mov eax,[ebx] / test eax,eax / jnz start
    let (mut a, mut b) = pair(&[0x8b, 0x03, 0x85, 0xc0, 0x75, 0xfa]);
    for m in [&mut a, &mut b] {
        m.kernel.cpu.regs[EBX] = ENTRY;
        assert!(matches!(m.run(300), StopReason::BudgetExhausted));
        assert_eq!(m.kernel.cpu.eip, ENTRY);
        m.kernel.cpu.regs[EBX] = 0x5000_0000;
        let before = m.kernel.cpu;
        assert!(matches!(m.run(3), StopReason::Cpu(_)));
        assert_eq!(m.kernel.cpu, before);
        // Code replaced via the GPU's physical view of the same RAM.
        let physical = m.memory.physical_address(ENTRY).unwrap();
        m.memory
            .write_physical(physical, &[0xb8, 42, 0, 0, 0, 0xf4])
            .unwrap();
        assert!(matches!(m.run(3), StopReason::Halted));
        assert_eq!(m.kernel.cpu.regs[EAX], 42);
    }
    equal(&a, &b);
    if NATIVE {
        assert!(b.jit_stats().invalidations > 0);
    }
}

#[test]
fn mmx_unpack_loop_and_pending_x87_fault_match() {
    // paddw mm6,[esi+eax*8] / psraw mm6,6 / packuswb mm6,mm6 /
    // pextrw ecx,mm6,1 / jmp start
    let (mut a, mut b) = pair(&[
        0x0f, 0xfd, 0x34, 0xc6, 0x0f, 0x71, 0xe6, 6, 0x0f, 0x67, 0xf6, 0x0f, 0xc5, 0xce, 1, 0xeb,
        0xef,
    ]);
    for m in [&mut a, &mut b] {
        m.kernel.cpu.regs[ESI] = ENTRY + 0x38;
        m.kernel.cpu.regs[EAX] = 1;
        m.memory
            .write_bytes(ENTRY + 0x40, &0x4400_1234_8000_003fu64.to_le_bytes())
            .unwrap();
        assert!(matches!(m.run(300), StopReason::BudgetExhausted));
        assert_eq!(m.kernel.cpu.eip, ENTRY);
        m.kernel.cpu.fcw &= !1;
        m.kernel.cpu.fsw |= 1;
        let before = m.kernel.cpu;
        assert!(matches!(
            m.run(4),
            StopReason::Cpu(xbox::cpu::CpuError::FloatingPoint { .. })
        ));
        assert_eq!(m.kernel.cpu, before);
    }
    equal(&a, &b);
    if NATIVE {
        let stats = b.jit_stats();
        assert!(stats.native_instructions > stats.executed_blocks);
    }
}

#[test]
fn hot_ram_read_falls_back_for_mmio_page_edges_and_unsupported_forms() {
    // mov eax,[ebx] / jmp start
    let (mut a, mut b) = pair(&[0x8b, 0x03, 0xeb, 0xfc]);
    for m in [&mut a, &mut b] {
        m.memory.map_zeroed(0x2000, 0x2000).unwrap();
        m.memory.write32(0x2ffe, 0xdead_beef).unwrap();
        m.kernel.cpu.regs[EBX] = ENTRY;
        assert!(matches!(m.run(512), StopReason::BudgetExhausted));
        if m.jit_stats().enabled {
            assert!(m.jit_stats().native_instructions > 0);
        }
        for address in [0x2ffe, reg::PMC_INTR] {
            m.kernel.cpu.regs[EBX] = address;
            let before = m.jit_stats();
            assert!(matches!(m.run(2), StopReason::BudgetExhausted));
            assert_eq!(m.kernel.cpu.regs[EAX], m.memory.read32(address).unwrap());
            if before.enabled {
                assert!(m.jit_stats().fallbacks > before.fallbacks);
            }
        }

        // Even a valid loop at the end of a page must use precise fetches.
        let tail = ENTRY + 4092;
        m.memory
            .write_bytes(tail, &[0x03, 0xc3, 0xeb, 0xfc])
            .unwrap();
        m.kernel.cpu.eip = tail;
        let old = m.jit_stats();
        assert!(matches!(m.run(128), StopReason::BudgetExhausted));
        assert_eq!(old.native_instructions, m.jit_stats().native_instructions);

        // A 66 prefix selects an unsupported SSE2 form of the MMX operation.
        m.kernel.cpu.eip = ENTRY;
        m.memory
            .write_bytes(ENTRY, &[0x66, 0x0f, 0xfd, 0xc1])
            .unwrap();
        let cpu = m.kernel.cpu;
        assert!(matches!(
            m.run(4),
            StopReason::Cpu(xbox::cpu::CpuError::Unsupported { .. })
        ));
        assert_eq!(m.kernel.cpu, cpu);
    }
    equal(&a, &b);
}
