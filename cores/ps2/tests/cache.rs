//! The maintenance operations are specified by the EE instruction manual,
//! pp294-313; these tests also cover their role in the SDK's SIF preflight.
//! https://docs.alexrp.com/mips/ee_insns.pdf
//! https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/src/kernel.S
use ps2::{
    Cpu, CpuError, Memory, StepOutcome,
    cop0::{TlbEntry, TranslationFault},
};

const CODE: u32 = 0x1000;
const CH: u32 = 1 << 18;
const MAINTENANCE: [u32; 9] = [0x07, 0x0a, 0x0b, 0x0c, 0x14, 0x16, 0x18, 0x1a, 0x1c];
const HIT_TRANSLATED: [u32; 4] = [0x0b, 0x18, 0x1a, 0x1c];

fn cache(operation: u32, offset: i16) -> u32 {
    0xbc00_0000 | 8 << 21 | operation << 16 | u32::from(offset as u16)
}

fn install(memory: &mut Memory, address: u32, words: &[u32]) {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    memory.load(address, &bytes).unwrap();
}

fn kernel_cpu(operation: u32, address: u32) -> (Cpu, Memory) {
    let mut memory = Memory::new();
    memory.write_u32(CODE, cache(operation, 0)).unwrap();
    let mut cpu = Cpu::new(0x8000_0000 | CODE);
    cpu.set_system_mode(true);
    cpu.cop0.r[12] = CH; // kernel, CU0=0 still usable, ERL/EXL clear
    cpu.r[8] = u128::from(address);
    cpu.cop0.r[28] = 0x1234_5678;
    cpu.cop0.r[29] = 0x9abc_def0;
    (cpu, memory)
}

fn map_user_code(cpu: &mut Cpu) {
    cpu.jump(CODE);
    cpu.cop0.tlb[0] = TlbEntry {
        entry_hi: 0,
        entry_lo: [0x1b, 0x5b], // cached, valid, global, not dirty
        page_mask: 0,
    };
}

#[test]
fn documented_maintenance_and_data_diagnostics_use_the_actual_reset_state() {
    let mut memory = Memory::new();
    for operation in 0..32 {
        memory.write_u32(CODE, cache(operation, 0)).unwrap();
        let mut cpu = Cpu::new(CODE);
        cpu.r = std::array::from_fn(|index| u128::MAX - index as u128);
        cpu.r[0] = 0;
        cpu.r[8] = 0xffff_ffff; // no operand memory access in raw diagnostics
        cpu.hi = 0x1234;
        cpu.lo = 0x5678;
        cpu.cop0.r[12] |= CH;
        cpu.cop0.r[28] = 0xdead_beef;
        cpu.cop0.r[29] = 0xfeed_face;
        let before = cpu.clone();
        let result = cpu.step(&mut memory);
        if MAINTENANCE.contains(&operation) || matches!(operation, 0x10..=0x13) {
            assert_eq!(result, Ok(StepOutcome::Executed), "op={operation:02x}");
            assert_eq!(cpu.r, before.r);
            assert_eq!((cpu.hi, cpu.lo), (before.hi, before.lo));
            assert_eq!(
                (cpu.cop0.r[28], cpu.cop0.r[29]),
                (
                    if matches!(operation, 0x10 | 0x11) {
                        0
                    } else {
                        0xdead_beef
                    },
                    0xfeed_face
                )
            );
            let expected_ch = if matches!(operation, 0x18 | 0x1a) {
                0
            } else {
                CH
            };
            assert_eq!(cpu.cop0.r[12] & CH, expected_ch);
            assert_eq!(cpu.cop0.r[9], before.cop0.r[9] + 1);
            assert_eq!(cpu.pc, CODE + 4);
        } else {
            assert_eq!(
                result,
                Err(CpuError::ReservedInstruction {
                    pc: CODE,
                    instruction: cache(operation, 0)
                })
            );
            assert_eq!(cpu, before, "unsupported cache op={operation:02x}");
        }
    }
}

#[test]
fn translated_hits_require_a_valid_mapping_but_not_a_dirty_tlb_entry() {
    for operation in HIT_TRANSLATED {
        let (mut cpu, mut memory) = kernel_cpu(operation, 0x0040_003f);
        let before = cpu.clone();
        assert_eq!(
            cpu.step(&mut memory),
            Err(CpuError::Translation {
                address: 0x0040_003f,
                write: false,
                fault: TranslationFault::Miss,
            })
        );
        assert_eq!(cpu, before);
        cpu.cop0.tlb[0] = TlbEntry {
            entry_hi: 0x0040_0000,
            entry_lo: [0xd9, 0x119], // PFNs3/4, cached/global but invalid
            page_mask: 0,
        };
        let before = cpu.clone();
        assert_eq!(
            cpu.step(&mut memory),
            Err(CpuError::Translation {
                address: 0x0040_003f,
                write: false,
                fault: TranslationFault::Invalid,
            })
        );
        assert_eq!(cpu, before);
        cpu.cop0.tlb[0].entry_lo[0] |= 2; // valid, D remains0
        assert_eq!(cpu.step(&mut memory), Ok(StepOutcome::Executed));
        assert_eq!(memory.read_u32(0x3000).unwrap(), 0);
    }
}

#[test]
fn index_and_btac_only_operations_use_virtual_bits_without_tlb_or_alignment_faults() {
    for operation in [0x07, 0x0a, 0x0c, 0x14, 0x16] {
        for address in [1, 0x0040_003f, 0x8000_0001, u32::MAX] {
            let (mut cpu, mut memory) = kernel_cpu(operation, address);
            map_user_code(&mut cpu);
            cpu.cop0.r[12] = (1 << 28) | 0x10 | CH; // user, CU0 explicitly enabled
            assert_eq!(
                cpu.step(&mut memory),
                Ok(StepOutcome::Executed),
                "op={operation:02x},addr={address:08x}"
            );
            assert_eq!(cpu.cop0.r[12] & CH, CH);
        }
    }
}

#[test]
fn cache_hit_miss_does_not_read_an_unmapped_bus_or_consume_fifo_payload() {
    for operation in HIT_TRANSLATED {
        // KSEG0 physical address outside installed RAM: a cache miss does not
        // become an ordinary data bus read and cannot cause a bus error.
        let (mut cpu, mut memory) = kernel_cpu(operation, 0x9f00_003f);
        memory.sif.fifo[0].push_quad(0x1234_5678).unwrap();
        assert_eq!(cpu.step(&mut memory), Ok(StepOutcome::Executed));
        assert_eq!(memory.sif.fifo[0].peek_quad(), Some(0x1234_5678));
        // Same rule for undefined-on-hardware uncached/SPR operands. The
        // coherent model applies no data-side effect and gives no cache claim.
        for address in [0xb000_f200u32, 0x7000_0001] {
            cpu.cop0.r[12] |= 4; // ERL direct mapping for low SPR address
            cpu.jump(0x8000_0000 | CODE);
            cpu.r[8] = u128::from(address);
            assert_eq!(cpu.step(&mut memory), Ok(StepOutcome::Executed));
            assert_eq!(memory.sif.fifo[0].peek_quad(), Some(0x1234_5678));
        }
    }
}

#[test]
fn cache_obeys_cu0_and_hit_address_privilege_with_architectural_exception_entry() {
    for operation in MAINTENANCE {
        let (mut cpu, mut memory) = kernel_cpu(operation, 0x0040_003f);
        map_user_code(&mut cpu);
        cpu.cop0.r[12] = 0x10 | CH; // user, CU0 unavailable
        let before = cpu.clone();
        assert_eq!(
            cpu.step(&mut memory),
            Err(CpuError::CoprocessorUnusable {
                pc: CODE,
                coprocessor: 0
            })
        );
        assert_eq!(cpu, before);
        assert_eq!(cpu.step_system(&mut memory), Ok(StepOutcome::Executed));
        assert_eq!(cpu.cop0.r[13] >> 2 & 31, 11);
        assert_eq!(cpu.cop0.r[13] >> 28 & 3, 0);
        assert_eq!(cpu.cop0.r[14], CODE);
        assert_eq!(cpu.cop0.r[9], 1);
    }
    for operation in HIT_TRANSLATED {
        let (mut cpu, mut memory) = kernel_cpu(operation, 0x8000_003f);
        map_user_code(&mut cpu);
        cpu.cop0.r[12] = 0x1000_0010 | CH;
        let before = cpu.clone();
        assert_eq!(
            cpu.step(&mut memory),
            Err(CpuError::Translation {
                address: 0x8000_003f,
                write: false,
                fault: TranslationFault::Privilege,
            })
        );
        assert_eq!(cpu, before);
        cpu.step_system(&mut memory).unwrap();
        assert_eq!(cpu.cop0.r[13] >> 2 & 31, 4); // address load, never store
        assert_eq!(cpu.cop0.r[8], 0x8000_003f);
        assert_eq!(cpu.cop0.r[12] & CH, CH); // fault cannot overwrite CH
    }
}

#[test]
fn hit_tlb_fault_in_a_branch_delay_slot_reports_effective_address_and_branch_epc() {
    let (mut cpu, mut memory) = kernel_cpu(0x18, 0x0040_0040);
    install(&mut memory, CODE, &[0x1000_0002, cache(0x18, -1), 0, 0]);
    cpu.step_system(&mut memory).unwrap();
    assert!(cpu.in_delay_slot());
    cpu.step_system(&mut memory).unwrap();
    assert_eq!(cpu.cop0.r[14], 0x8000_0000 | CODE);
    assert_eq!(cpu.cop0.r[13] >> 31, 1);
    assert_eq!(cpu.cop0.r[13] >> 2 & 31, 2); // load TLB refill, not misalignment
    assert_eq!(cpu.cop0.r[8], 0x0040_003f);
    assert_eq!(cpu.cop0.r[12] & CH, CH);
    assert_eq!(cpu.cop0.r[9], 2);
}

#[test]
fn self_modifying_code_is_visible_after_writeback_and_instruction_invalidate() {
    let mut memory = Memory::new();
    install(
        &mut memory,
        CODE,
        &[
            0x3c08_8000,
            0x3508_2000, // t0=cached alias of target
            0x3c09_2402,
            0x3529_1234, // t1=ADDIU v0,zero,0x1234
            0xad09_0000,
            0x0000_000f,
            cache(0x18, 0),
            0x0000_000f, // DHWBIN + SYNC.L
            cache(0x0b, 0),
            0x0000_040f, // IHIN + SYNC.P
            0x0100_0008,
            0,
        ],
    );
    install(&mut memory, 0x2000, &[0x2402_0001, 0x0000_000d]);
    let mut cpu = Cpu::new(CODE);
    for _ in 0..13 {
        assert_eq!(cpu.step(&mut memory), Ok(StepOutcome::Executed));
    }
    assert_eq!(cpu.r[2], 0x1234);
    assert_eq!(memory.read_u32(0x2000).unwrap(), 0x2402_1234);
    assert_eq!(memory.read_u32(0xa000_2000).unwrap(), 0x2402_1234);
    assert_eq!(cpu.step(&mut memory), Ok(StepOutcome::Break { code: 0 }));
}

#[test]
fn guest_sif_preflight_flush_preserves_cpu_stores_visible_to_real_ee_and_iop_dma() {
    let mut memory = Memory::new();
    let mut words = vec![0x3c08_8000, 0x3508_3000]; // cached source address
    for (index, value) in [
        0x8000_4000u32,
        4,
        0,
        0,
        0x1122_3344,
        0x5566_7788,
        0x99aa_bbcc,
        0xddee_ff00,
    ]
    .into_iter()
    .enumerate()
    {
        words.extend([
            0x3c09_0000 | value >> 16,
            0x3529_0000 | value & 0xffff,
            0xad09_0000 | (index as u32 * 4),
        ]);
    }
    words.extend([
        0x0000_000f,
        cache(0x18, 0),
        0x0000_000f, // SDK SIF writeback preflight
        0x3c0a_1000,
        0x354a_c400, // t2=EE SIF1 controller
        0x2409_3000,
        0xad49_0010, // MADR
        0x2409_0002,
        0xad49_0020, // header + payload QWC
        0x2409_0101,
        0xad49_0000, // actual DMA start
    ]);
    install(&mut memory, CODE, &words);
    for (address, value) in [
        (0x1f80_1570, 8 << 12),
        (0x1f80_1578, 1),
        (0x1f80_1538, 0x4100_0300),
    ] {
        ps2::iop::Bus::write32(&mut memory, address, value).unwrap();
    }
    memory.write_u32(0x1000_e000, 1).unwrap();
    let mut cpu = Cpu::new(CODE);
    for _ in 0..words.len() {
        cpu.step(&mut memory).unwrap();
        memory.advance(1);
        assert_eq!(memory.device_error, None);
    }
    let expected = 0xddee_ff00_99aa_bbcc_5566_7788_1122_3344;
    assert_eq!(memory.read_u128(0x3010).unwrap(), expected);
    assert_eq!(memory.read_u128(0x1c00_4000).unwrap(), expected);
    assert_ne!(memory.hardware.dma_stat & (1 << 6), 0);
    assert_eq!(memory.iop_hardware.dma.channels[10].chcr & (1 << 24), 0);
    assert!(memory.sif.fifo[1].is_empty());
}
