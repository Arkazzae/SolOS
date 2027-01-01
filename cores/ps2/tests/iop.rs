#[path = "../src/iop.rs"]
mod iop;

use iop::{Bus, Exception, Iop, StepOutcome, Unsupported};
use std::collections::BTreeMap;

#[derive(Default)]
struct TestBus {
    bytes: BTreeMap<u32, u8>,
    accesses: Vec<(bool, u32, u8)>,
    irq: bool,
    fail_read: Option<u32>,
    fail_write: Option<u32>,
    masks: Vec<(u32, u32, u8)>,
    unsupported_control: Option<u32>,
}

impl TestBus {
    fn seed(&mut self, address: u32, words: &[u32]) {
        for (index, word) in words.iter().enumerate() {
            for (byte, value) in word.to_le_bytes().into_iter().enumerate() {
                self.bytes
                    .insert(address + index as u32 * 4 + byte as u32, value);
            }
        }
    }

    fn byte(&self, address: u32) -> Result<u8, ()> {
        if self.fail_read == Some(address) {
            return Err(());
        }
        if address < 0x4000
            || (0x1fc0_0000..0x1fc0_1000).contains(&address)
            || self.bytes.contains_key(&address)
        {
            Ok(*self.bytes.get(&address).unwrap_or(&0))
        } else {
            Err(())
        }
    }

    fn word(&self, address: u32) -> u32 {
        u32::from_le_bytes(std::array::from_fn(|i| {
            self.byte(address + i as u32).unwrap()
        }))
    }

    fn store(&mut self, address: u32, bytes: &[u8]) -> Result<(), ()> {
        if address >= 0x4000
            || address + bytes.len() as u32 > 0x4000
            || self
                .fail_write
                .is_some_and(|a| (address..address + bytes.len() as u32).contains(&a))
        {
            return Err(());
        }
        for (index, byte) in bytes.iter().enumerate() {
            self.bytes.insert(address + index as u32, *byte);
        }
        Ok(())
    }
}

impl Bus for TestBus {
    type Error = ();

    fn read8(&mut self, address: u32) -> Result<u8, ()> {
        self.accesses.push((false, address, 1));
        self.byte(address)
    }
    fn read16(&mut self, address: u32) -> Result<u16, ()> {
        self.accesses.push((false, address, 2));
        Ok(u16::from_le_bytes([
            self.byte(address)?,
            self.byte(address + 1)?,
        ]))
    }
    fn read32(&mut self, address: u32) -> Result<u32, ()> {
        self.accesses.push((false, address, 4));
        Ok(u32::from_le_bytes([
            self.byte(address)?,
            self.byte(address + 1)?,
            self.byte(address + 2)?,
            self.byte(address + 3)?,
        ]))
    }
    fn write8(&mut self, address: u32, value: u8) -> Result<(), ()> {
        self.accesses.push((true, address, 1));
        self.store(address, &[value])
    }
    fn write16(&mut self, address: u32, value: u16) -> Result<(), ()> {
        self.accesses.push((true, address, 2));
        self.store(address, &value.to_le_bytes())
    }
    fn write32(&mut self, address: u32, value: u32) -> Result<(), ()> {
        self.accesses.push((true, address, 4));
        self.store(address, &value.to_le_bytes())
    }
    fn irq_pending(&self) -> bool {
        self.irq
    }
    fn cache_unsupported(
        &self,
        _address: u32,
        isolated: bool,
        operation: u8,
    ) -> Option<Unsupported> {
        if isolated {
            Some(
                self.unsupported_control
                    .map_or(Unsupported::CacheIsolation, |control| {
                        Unsupported::CacheControl { control, operation }
                    }),
            )
        } else {
            None
        }
    }
    fn write_masked32(&mut self, address: u32, value: u32, enables: u8) -> Result<(), ()> {
        self.masks.push((address, value, enables));
        if address >= 0x4000
            || self
                .fail_write
                .is_some_and(|a| (address..address + 4).contains(&a))
        {
            return Err(());
        }
        for (index, byte) in value.to_le_bytes().into_iter().enumerate() {
            if enables & (1 << index) != 0 {
                self.bytes.insert(address + index as u32, byte);
            }
        }
        Ok(())
    }
}

fn immediate(code: u32, rs: u32, rt: u32, value: i16) -> u32 {
    code << 26 | rs << 21 | rt << 16 | u32::from(value as u16)
}
fn special(rs: u32, rt: u32, rd: u32, sa: u32, function: u32) -> u32 {
    rs << 21 | rt << 16 | rd << 11 | sa << 6 | function
}
fn cop0(kind: u32, rt: u32, rd: u32) -> u32 {
    0x4000_0000 | kind << 21 | rt << 16 | rd << 11
}
fn program(words: &[u32]) -> (Iop, TestBus) {
    let mut bus = TestBus::default();
    bus.seed(0x100, words);
    (Iop::new(0x8000_0100), bus)
}
fn okay(cpu: &mut Iop, bus: &mut TestBus) -> StepOutcome {
    let outcome = cpu.step(bus);
    assert_eq!(outcome.exception, None, "{outcome:?}");
    assert_eq!(outcome.unsupported, None, "{outcome:?}");
    outcome
}

#[test]
fn reset_prid_zero_and_loader_jump_have_real_iop_state() {
    let mut cpu = Iop::default();
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.status),
        (0xbfc0_0000, 0xbfc0_0004, 0x0040_0000)
    );
    assert_eq!(cpu.read_cop0(15), Some(0x1f));
    assert_eq!(cpu.read_cop0(0), None);
    let mut bus = TestBus::default();
    bus.seed(0x1fc0_0000, &[immediate(9, 0, 0, 23)]);
    cpu.r[0] = u32::MAX;
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.r[0], 0);
    cpu.jump(0x8000_1234);
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.pending_load(), cpu.in_delay_slot()),
        (0x8000_1234, 0x8000_1238, None, false)
    );
}

#[test]
fn integer_alu_shifts_comparisons_and_immediates_keep_32_bit_semantics() {
    let vectors = [
        (special(1, 2, 3, 0, 0x21), 0xffff_ffff, 2, 1),
        (special(1, 2, 3, 0, 0x23), 0, 1, u32::MAX),
        (
            special(1, 2, 3, 0, 0x24),
            0x1234_abcd,
            0xff00_ff00,
            0x1200_ab00,
        ),
        (
            special(1, 2, 3, 0, 0x25),
            0x1234_abcd,
            0xff00_ff00,
            0xff34_ffcd,
        ),
        (
            special(1, 2, 3, 0, 0x26),
            0x1234_abcd,
            0xff00_ff00,
            0xed34_54cd,
        ),
        (
            special(1, 2, 3, 0, 0x27),
            0x1234_abcd,
            0xff00_ff00,
            0x00cb_0032,
        ),
        (special(1, 2, 3, 0, 0x2a), 0xffff_ffff, 0, 1),
        (special(1, 2, 3, 0, 0x2b), 0xffff_ffff, 0, 0),
        (special(0, 2, 3, 4, 0), 0, 0x1234_5678, 0x2345_6780),
        (special(0, 2, 3, 4, 2), 0, 0xf234_5678, 0x0f23_4567),
        (special(0, 2, 3, 4, 3), 0, 0xf234_5678, 0xff23_4567),
        (special(1, 2, 3, 0, 4), 36, 0x1234_5678, 0x2345_6780),
        (special(1, 2, 3, 0, 6), 36, 0xf234_5678, 0x0f23_4567),
        (special(1, 2, 3, 0, 7), 36, 0xf234_5678, 0xff23_4567),
        (immediate(9, 1, 3, -1), 0, 0, u32::MAX),
        (immediate(10, 1, 3, -1), 0x8000_0000, 0, 1),
        (immediate(11, 1, 3, -1), 0x8000_0000, 0, 1),
        (immediate(12, 1, 3, -1), 0x1234_5678, 0, 0x5678),
        (immediate(13, 1, 3, -1), 0x1234_5678, 0, 0x1234_ffff),
        (immediate(14, 1, 3, -1), 0x1234_5678, 0, 0x1234_a987),
        (immediate(15, 0, 3, -1), 0, 0, 0xffff_0000),
    ];
    for (op, a, b, expected) in vectors {
        let (mut cpu, mut bus) = program(&[op]);
        cpu.r[1] = a;
        cpu.r[2] = b;
        okay(&mut cpu, &mut bus);
        assert_eq!(cpu.r[3], expected, "op={op:08x}");
    }
}

#[test]
fn trapping_arithmetic_does_not_write_even_zero_and_wrap_variants_do() {
    for op in [
        special(1, 2, 3, 0, 0x20),
        special(1, 2, 0, 0, 0x20),
        immediate(8, 1, 3, 1),
    ] {
        let (mut cpu, mut bus) = program(&[op]);
        cpu.r[1] = 0x7fff_ffff;
        cpu.r[2] = 1;
        cpu.r[3] = 0x1234;
        assert_eq!(cpu.step(&mut bus).exception, Some(Exception::Overflow));
        assert_eq!(cpu.r[3], 0x1234);
        assert_eq!(
            (cpu.pc, cpu.epc, cpu.cause & 0x7c),
            (0xbfc0_0180, 0x8000_0100, 12 << 2)
        );
    }
    let (mut cpu, mut bus) = program(&[special(1, 2, 3, 0, 0x22)]);
    cpu.r[1] = 0x8000_0000;
    cpu.r[2] = 1;
    assert_eq!(cpu.step(&mut bus).exception, Some(Exception::Overflow));
}

#[test]
fn multiply_divide_signed_unsigned_and_hilo_moves_match_edge_vectors() {
    let vectors = [
        (0x18, 0xffff_fffe, 3, 0xffff_ffff, 0xffff_fffa),
        (0x19, 0xffff_fffe, 3, 2, 0xffff_fffa),
        (0x1a, (-7i32) as u32, 3, (-1i32) as u32, (-2i32) as u32),
        (0x1a, 7, (-3i32) as u32, 1, (-2i32) as u32),
        (0x1a, 7, 0, 7, u32::MAX),
        (0x1a, (-7i32) as u32, 0, (-7i32) as u32, 1),
        (0x1a, 0x8000_0000, u32::MAX, 0, 0x8000_0000),
        (0x1b, u32::MAX, 2, 1, 0x7fff_ffff),
        (0x1b, 0x9876_5432, 0, 0x9876_5432, u32::MAX),
    ];
    for (fun, a, b, hi, lo) in vectors {
        let (mut cpu, mut bus) = program(&[
            special(1, 2, 0, 0, fun),
            special(0, 0, 3, 0, 0x10),
            special(0, 0, 4, 0, 0x12),
        ]);
        cpu.r[1] = a;
        cpu.r[2] = b;
        for _ in 0..3 {
            okay(&mut cpu, &mut bus);
        }
        assert_eq!(
            (cpu.hi, cpu.lo, cpu.r[3], cpu.r[4]),
            (hi, lo, hi, lo),
            "fun={fun:x}"
        );
    }
    let (mut cpu, mut bus) = program(&[special(1, 0, 0, 0, 0x11), special(2, 0, 0, 0, 0x13)]);
    cpu.r[1] = 0x1234;
    cpu.r[2] = 0x5678;
    okay(&mut cpu, &mut bus);
    okay(&mut cpu, &mut bus);
    assert_eq!((cpu.hi, cpu.lo), (0x1234, 0x5678));
}

#[test]
fn loads_have_a_delay_and_stores_in_the_delay_observe_the_old_gpr() {
    let (mut cpu, mut bus) = program(&[
        immediate(0x23, 0, 2, 0x200),
        immediate(0x2b, 0, 2, 0x204),
        special(2, 0, 3, 0, 0x21),
    ]);
    bus.seed(0x200, &[0xaabb_ccdd, 0]);
    cpu.r[2] = 0x1122_3344;
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.r[2], 0x1122_3344);
    assert_eq!(cpu.pending_load(), Some((2, 0xaabb_ccdd)));
    okay(&mut cpu, &mut bus);
    assert_eq!(bus.word(0x204), 0x1122_3344);
    assert_eq!(cpu.r[2], 0xaabb_ccdd);
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.r[3], 0xaabb_ccdd);
}

#[test]
fn delay_slot_write_and_second_load_to_same_register_cancel_the_first_load() {
    let (mut cpu, mut bus) = program(&[immediate(0x23, 0, 2, 0x200), immediate(9, 0, 2, 7), 0]);
    bus.seed(0x200, &[0xaabb_ccdd]);
    for _ in 0..3 {
        okay(&mut cpu, &mut bus);
    }
    assert_eq!(cpu.r[2], 7);
    let (mut cpu, mut bus) = program(&[
        immediate(0x23, 0, 2, 0x200),
        immediate(0x23, 0, 2, 0x204),
        special(2, 0, 3, 0, 0x21),
        0,
    ]);
    cpu.r[2] = 9;
    bus.seed(0x200, &[0x1111, 0x2222]);
    for _ in 0..4 {
        okay(&mut cpu, &mut bus);
    }
    assert_eq!((cpu.r[2], cpu.r[3]), (0x2222, 9));
}

#[test]
fn byte_halfword_loads_sign_extend_and_byte_halfword_stores_preserve_neighbours() {
    for (code, offset, expected) in [
        (0x20, 0, 0xffff_ff81),
        (0x24, 0, 0x81),
        (0x21, 2, 0xffff_8002),
        (0x25, 2, 0x8002),
    ] {
        let (mut cpu, mut bus) = program(&[immediate(code, 0, 2, 0x200 + offset), 0]);
        bus.seed(0x200, &[0x8002_7f81]);
        okay(&mut cpu, &mut bus);
        okay(&mut cpu, &mut bus);
        assert_eq!(cpu.r[2], expected);
    }
    let (mut cpu, mut bus) = program(&[immediate(0x28, 0, 2, 0x201), immediate(0x29, 0, 2, 0x202)]);
    cpu.r[2] = 0x1234_abcd;
    bus.seed(0x200, &[0xffff_ffff]);
    okay(&mut cpu, &mut bus);
    okay(&mut cpu, &mut bus);
    assert_eq!(bus.word(0x200), 0xabcd_cdff);
}

#[test]
fn lwl_lwr_each_offset_and_adjacent_pairs_merge_the_arriving_value() {
    let cases = [
        (0x22, [0x44bb_ccdd, 0x3344_ccdd, 0x2233_44dd, 0x1122_3344]),
        (0x26, [0x1122_3344, 0xaa11_2233, 0xaabb_1122, 0xaabb_cc11]),
    ];
    for (code, expected) in cases {
        for (offset, expected) in expected.into_iter().enumerate() {
            let (mut cpu, mut bus) = program(&[immediate(code, 0, 2, 0x200 + offset as i16), 0]);
            cpu.r[2] = 0xaabb_ccdd;
            bus.seed(0x200, &[0x1122_3344]);
            okay(&mut cpu, &mut bus);
            okay(&mut cpu, &mut bus);
            assert_eq!(cpu.r[2], expected, "code={code:x}, offset={offset}");
        }
    }
    for reverse in [false, true] {
        let mut ops = [immediate(0x22, 0, 2, 0x204), immediate(0x26, 0, 2, 0x201)];
        if reverse {
            ops.reverse();
        }
        let (mut cpu, mut bus) = program(&[ops[0], ops[1], 0]);
        bus.seed(0x200, &[0x1312_1110, 0x1716_1514]);
        for _ in 0..3 {
            okay(&mut cpu, &mut bus);
        }
        assert_eq!(cpu.r[2], 0x1413_1211);
    }
}

#[test]
fn swl_swr_use_actual_byte_enables_and_complete_unaligned_pairs() {
    for (code, expected, enables) in [
        (
            0x2a,
            [0xaabb_cc11, 0xaabb_1122, 0xaa11_2233, 0x1122_3344],
            [1, 3, 7, 15],
        ),
        (
            0x2e,
            [0x1122_3344, 0x2233_44dd, 0x3344_ccdd, 0x44bb_ccdd],
            [15, 14, 12, 8],
        ),
    ] {
        for offset in 0..4 {
            let (mut cpu, mut bus) = program(&[immediate(code, 0, 2, 0x200 + offset as i16)]);
            bus.seed(0x200, &[0xaabb_ccdd]);
            cpu.r[2] = 0x1122_3344;
            okay(&mut cpu, &mut bus);
            assert_eq!(bus.word(0x200), expected[offset]);
            assert_eq!(bus.masks[0].2, enables[offset]);
            assert_eq!(
                bus.accesses.len(),
                1,
                "only instruction fetch; no spurious MMIO read"
            );
        }
    }
    let (mut cpu, mut bus) = program(&[immediate(0x2a, 0, 2, 0x204), immediate(0x2e, 0, 2, 0x201)]);
    cpu.r[2] = 0x1234_5678;
    bus.seed(0x200, &[0xffff_ffff, 0xffff_ffff]);
    okay(&mut cpu, &mut bus);
    okay(&mut cpu, &mut bus);
    assert_eq!(
        (bus.word(0x200), bus.word(0x204)),
        (0x3456_78ff, 0xffff_ff12)
    );
}

#[test]
fn conditional_branches_have_delay_slots_both_taken_and_not_taken() {
    for taken in [false, true] {
        let (mut cpu, mut bus) = program(&[
            immediate(4, 1, 0, 2),
            immediate(9, 0, 2, 1),
            immediate(9, 0, 3, 2),
            immediate(9, 0, 4, 3),
        ]);
        cpu.r[1] = u32::from(!taken);
        okay(&mut cpu, &mut bus);
        assert_eq!(cpu.pc, 0x8000_0104);
        assert!(cpu.in_delay_slot());
        okay(&mut cpu, &mut bus);
        assert_eq!(cpu.r[2], 1);
        assert_eq!(cpu.pc, if taken { 0x8000_010c } else { 0x8000_0108 });
        assert!(!cpu.in_delay_slot());
    }
}

#[test]
fn branch_comparisons_link_and_negative_offsets_use_signed_32_bit_inputs() {
    for (code, rt, value, taken) in [
        (1, 0, u32::MAX, true),
        (1, 1, u32::MAX, false),
        (1, 16, 0, false),
        (1, 17, 0, true),
        (6, 0, u32::MAX, true),
        (6, 0, 0, true),
        (6, 0, 1, false),
        (7, 0, 0, false),
        (7, 0, 1, true),
    ] {
        let (mut cpu, mut bus) = program(&[immediate(code, 1, rt, -1), 0]);
        cpu.r[1] = value;
        okay(&mut cpu, &mut bus);
        okay(&mut cpu, &mut bus);
        assert_eq!(cpu.pc, if taken { 0x8000_0100 } else { 0x8000_0108 });
        if code == 1 && rt & 16 != 0 {
            assert_eq!(cpu.r[31], 0x8000_0108);
        }
    }
}

#[test]
fn jumps_use_pc_plus_four_high_bits_and_jalr_snapshots_aliased_source() {
    let mut bus = TestBus::default();
    bus.seed(0x0fff_fffc, &[3 << 26 | 8]);
    bus.seed(0x1000_0000, &[0]);
    let mut cpu = Iop::new(0x8fff_fffc);
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.r[31], 0x9000_0004);
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 0x9000_0020);
    let (mut cpu, mut bus) = program(&[special(5, 0, 5, 0, 9), 0]);
    cpu.r[5] = 0x8000_0200;
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.r[5], 0x8000_0108);
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 0x8000_0200);
}

#[test]
fn exception_bd_bt_epc_target_and_status_stack_follow_the_faulting_delay_slot() {
    for taken in [false, true] {
        let (mut cpu, mut bus) = program(&[immediate(4, 1, 0, 7), 0x0000_000c]);
        cpu.status = 0x0040_003f;
        cpu.r[1] = u32::from(!taken);
        // Kernel mode for instruction fetch, with the other stack bits set.
        cpu.status &= !2;
        let previous_status = cpu.status;
        cpu.target_address = 0xfeed_beef;
        okay(&mut cpu, &mut bus);
        let result = cpu.step(&mut bus);
        assert_eq!(result.exception, Some(Exception::Syscall));
        assert_eq!(result.pc, 0x8000_0104);
        assert_eq!(cpu.epc, 0x8000_0100);
        assert_eq!(
            cpu.cause & 0xc000_007c,
            0x8000_0020 | u32::from(taken) << 30
        );
        assert_eq!(
            cpu.target_address,
            if taken { 0x8000_0120 } else { 0xfeed_beef }
        );
        assert_eq!(
            cpu.status,
            previous_status & !0x3f | (previous_status & 15) << 2
        );
        assert_eq!(cpu.pc, 0xbfc0_0180);
        assert!(!cpu.in_delay_slot());
    }
}

#[test]
fn pending_load_retires_on_syscall_data_fault_fetch_fault_and_interrupt() {
    for next in [0x0000_000c, immediate(0x23, 0, 2, 0x201)] {
        let (mut cpu, mut bus) = program(&[immediate(0x23, 0, 2, 0x200), next]);
        bus.seed(0x200, &[0x1234_5678]);
        okay(&mut cpu, &mut bus);
        assert!(cpu.step(&mut bus).exception.is_some());
        assert_eq!(cpu.r[2], 0x1234_5678);
        assert_eq!(cpu.pending_load(), None);
    }
    for interrupt in [false, true] {
        let (mut cpu, mut bus) = program(&[immediate(0x23, 0, 2, 0x200), 0]);
        bus.seed(0x200, &[0x1234_5678]);
        okay(&mut cpu, &mut bus);
        if interrupt {
            cpu.status |= 0x401;
            bus.irq = true;
        } else {
            bus.fail_read = Some(0x104);
        }
        assert_eq!(
            cpu.step(&mut bus).exception,
            Some(if interrupt {
                Exception::Interrupt
            } else {
                Exception::InstructionBus
            })
        );
        assert_eq!(cpu.r[2], 0x1234_5678);
        assert_eq!(cpu.pending_load(), None);
    }
}

#[test]
fn interrupts_use_ip2_and_software_masks_without_fetching_or_executing() {
    let (mut cpu, mut bus) = program(&[immediate(9, 0, 2, 7)]);
    bus.irq = true;
    cpu.status |= 0x400; // Mask on but IE disabled.
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.r[2], 7);
    cpu.jump(0x8000_0100);
    cpu.status |= 1;
    bus.accesses.clear();
    let outcome = cpu.step(&mut bus);
    assert_eq!(
        (outcome.exception, outcome.instruction),
        (Some(Exception::Interrupt), None)
    );
    assert!(bus.accesses.is_empty());
    assert_eq!((cpu.epc, cpu.cause & 0x400), (0x8000_0100, 0x400));
    bus.irq = false;
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.cause & 0x400, 0);
    let (mut cpu, mut bus) = program(&[0]);
    cpu.status = 0x201;
    cpu.write_cop0(13, 0x200);
    assert_eq!(cpu.step(&mut bus).exception, Some(Exception::Interrupt));
    assert_eq!(cpu.pc, 0x8000_0080);
}

#[test]
fn interrupt_in_a_delay_slot_records_the_branch_and_target() {
    let (mut cpu, mut bus) = program(&[2 << 26 | 0x80, immediate(9, 0, 2, 7)]);
    cpu.status |= 0x401;
    okay(&mut cpu, &mut bus);
    bus.irq = true;
    assert_eq!(cpu.step(&mut bus).exception, Some(Exception::Interrupt));
    assert_eq!(
        (
            cpu.epc,
            cpu.cause & 0xc000_0000,
            cpu.target_address,
            cpu.r[2]
        ),
        (0x8000_0100, 0xc000_0000, 0x8000_0200, 0)
    );
}

#[test]
fn rfe_only_pops_status_and_a_jr_delay_slot_returns_to_epc() {
    let (mut cpu, mut bus) = program(&[cop0(0, 26, 14), 0, special(26, 0, 0, 0, 8), 0x4200_0010]);
    cpu.epc = 0x8000_0300;
    cpu.status = 0x0040_003c;
    for _ in 0..4 {
        okay(&mut cpu, &mut bus);
    }
    assert_eq!(cpu.pc, 0x8000_0300);
    assert_eq!(cpu.status, 0x0040_003f);
    let (mut cpu, mut bus) = program(&[0x4200_0010]);
    cpu.epc = 0x8000_0300;
    cpu.status = 0x0040_003c;
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.pc, 0x8000_0104);
}

#[test]
fn cop0_moves_have_load_delay_and_cause_and_read_only_register_write_masks() {
    let (mut cpu, mut bus) = program(&[
        cop0(0, 2, 15),
        special(2, 0, 3, 0, 0x21),
        cop0(4, 4, 13),
        cop0(4, 4, 14),
    ]);
    cpu.r[2] = 7;
    cpu.r[4] = u32::MAX;
    cpu.epc = 0x1234;
    cpu.cause = 0x8000_0050;
    for _ in 0..4 {
        okay(&mut cpu, &mut bus);
    }
    assert_eq!((cpu.r[2], cpu.r[3], cpu.epc), (0x1f, 7, 0x1234));
    assert_eq!(cpu.cause, 0x8000_0350);
    for index in [3, 5, 7, 9, 11] {
        cpu.write_cop0(index, 0x1234);
        assert_eq!(cpu.read_cop0(index), Some(0x1234));
    }
    cpu.write_cop0(8, u32::MAX);
    cpu.write_cop0(15, u32::MAX);
    assert_eq!((cpu.read_cop0(8), cpu.read_cop0(15)), (Some(0), Some(0x1f)));
}

#[test]
fn user_mode_checks_memory_and_cop0_privilege_before_touching_the_bus() {
    let (mut cpu, mut bus) = program(&[0]);
    cpu.status |= 2;
    assert_eq!(cpu.step(&mut bus).exception, Some(Exception::AddressLoad));
    assert_eq!(cpu.bad_vaddr, 0x8000_0100);
    assert!(bus.accesses.is_empty());
    for (op, expected, bad) in [
        (
            immediate(0x23, 1, 2, 0),
            Exception::AddressLoad,
            Some(0xa000_0200),
        ),
        (
            immediate(0x2b, 1, 2, 0),
            Exception::AddressStore,
            Some(0xa000_0200),
        ),
        (cop0(0, 2, 15), Exception::CoprocessorUnusable, None),
    ] {
        let (mut cpu, mut bus) = program(&[op]);
        cpu.jump(0x100);
        cpu.status |= 2;
        cpu.r[1] = 0xa000_0200;
        let result = cpu.step(&mut bus);
        assert_eq!(result.exception, Some(expected));
        assert_eq!(result.fault_address, bad);
        assert_eq!(bus.accesses, [(false, 0x100, 4)]);
    }
    let (mut cpu, mut bus) = program(&[cop0(0, 2, 15), 0]);
    cpu.jump(0x100);
    cpu.status |= 0x1000_0002;
    okay(&mut cpu, &mut bus);
    okay(&mut cpu, &mut bus);
    assert_eq!(cpu.r[2], 0x1f);
}

#[test]
fn alignment_errors_precede_bus_access_and_keep_failed_stores_atomic() {
    for (op, expected, address) in [
        (immediate(0x21, 0, 2, 0x201), Exception::AddressLoad, 0x201),
        (immediate(0x23, 0, 2, 0x202), Exception::AddressLoad, 0x202),
        (immediate(0x29, 0, 2, 0x201), Exception::AddressStore, 0x201),
        (immediate(0x2b, 0, 2, 0x202), Exception::AddressStore, 0x202),
    ] {
        let (mut cpu, mut bus) = program(&[op]);
        bus.seed(0x200, &[0x1122_3344]);
        cpu.r[2] = 0x1234;
        let result = cpu.step(&mut bus);
        assert_eq!(
            (result.exception, result.fault_address),
            (Some(expected), Some(address))
        );
        assert_eq!(cpu.bad_vaddr, address);
        assert_eq!(bus.word(0x200), 0x1122_3344);
        assert_eq!(bus.accesses, [(false, 0x100, 4)]);
    }
    let (mut cpu, mut bus) = program(&[special(1, 0, 0, 0, 8), 0]);
    cpu.r[1] = 0x8000_0201;
    okay(&mut cpu, &mut bus);
    okay(&mut cpu, &mut bus);
    let outcome = cpu.step(&mut bus);
    assert_eq!(
        (outcome.exception, cpu.epc, cpu.bad_vaddr),
        (Some(Exception::AddressLoad), 0x8000_0201, 0x8000_0201)
    );
    assert_eq!(cpu.cause & (1 << 31), 0);
}

#[test]
fn bus_errors_keep_badvaddr_and_report_the_original_virtual_access_address() {
    for (op, write) in [
        (immediate(0x23, 1, 0, 0), false),
        (immediate(0x2b, 1, 2, 0), true),
        (immediate(0x2e, 1, 2, 1), true),
    ] {
        let (mut cpu, mut bus) = program(&[op]);
        cpu.r[1] = 0xa000_0200;
        cpu.r[2] = 0x9876_5432;
        cpu.bad_vaddr = 0x1234;
        bus.seed(0x200, &[0xaabb_ccdd]);
        if write {
            bus.fail_write = Some(0x200);
        } else {
            bus.fail_read = Some(0x200);
        }
        let result = cpu.step(&mut bus);
        assert_eq!(result.exception, Some(Exception::DataBus));
        assert_eq!(
            result.fault_address,
            Some(0xa000_0200 + u32::from(op >> 26 == 0x2e))
        );
        assert_eq!(cpu.bad_vaddr, 0x1234);
        assert_eq!(cpu.r[0], 0);
        assert_eq!(cpu.r[2], 0x9876_5432);
        bus.fail_read = None;
        assert_eq!(bus.word(0x200), 0xaabb_ccdd);
    }
    let mut cpu = Iop::new(0xbfc0_1000);
    let mut bus = TestBus::default();
    cpu.bad_vaddr = 0x1234;
    let outcome = cpu.step(&mut bus);
    assert_eq!(
        (outcome.exception, outcome.fault_address, cpu.bad_vaddr),
        (Some(Exception::InstructionBus), Some(0xbfc0_1000), 0x1234)
    );
}

#[test]
fn kseg_aliases_translate_but_kernel_high_control_addresses_are_preserved() {
    for base in [0x200, 0x8000_0200, 0xa000_0200] {
        let (mut cpu, mut bus) = program(&[immediate(0x23, 1, 2, 0), 0]);
        cpu.r[1] = base;
        bus.seed(0x200, &[0x1234_5678]);
        okay(&mut cpu, &mut bus);
        okay(&mut cpu, &mut bus);
        assert_eq!(cpu.r[2], 0x1234_5678);
        assert_eq!(bus.accesses[1], (false, 0x200, 4));
    }
    let (mut cpu, mut bus) = program(&[immediate(0x23, 1, 2, 0), 0]);
    cpu.r[1] = 0xfffe_0130;
    bus.seed(0xfffe_0130, &[0x1234_5678]);
    okay(&mut cpu, &mut bus);
    okay(&mut cpu, &mut bus);
    assert_eq!(bus.accesses[1], (false, 0xfffe_0130, 4));
}

#[test]
fn no_gte_fpu_tlb_eret_cache_or_reserved_opcode_is_silently_executed() {
    for op in [
        0x4200_0001,
        0x4200_0002,
        0x4200_0006,
        0x4200_0008,
        0x4200_0018,
        0xbc00_0000,
        0x7400_0000,
        cop0(2, 2, 12),
    ] {
        let (mut cpu, mut bus) = program(&[op]);
        assert_eq!(
            cpu.step(&mut bus).exception,
            Some(Exception::ReservedInstruction),
            "op={op:08x}"
        );
    }
    for (code, cop) in [(0x11, 1), (0x12, 2), (0x13, 3), (0x32, 2), (0x3a, 2)] {
        for enabled in [false, true] {
            let (mut cpu, mut bus) = program(&[code << 26]);
            if enabled {
                cpu.status |= 1 << (28 + cop);
            }
            let outcome = cpu.step(&mut bus);
            assert_eq!(
                outcome.exception,
                Some(if enabled {
                    Exception::ReservedInstruction
                } else {
                    Exception::CoprocessorUnusable
                })
            );
            assert_eq!(cpu.cause >> 28 & 3, if enabled { 0 } else { cop });
            assert_eq!(bus.accesses.len(), 1);
        }
    }
}

#[test]
fn unsupported_cache_isolation_keeps_pc_ram_and_pending_load_unchanged() {
    let (mut cpu, mut bus) = program(&[immediate(0x23, 0, 2, 0x200), immediate(0x2b, 0, 3, 0x204)]);
    bus.seed(0x200, &[0x1234_5678, 0xaabb_ccdd]);
    cpu.r[3] = 0x9876_5432;
    okay(&mut cpu, &mut bus);
    cpu.status |= 1 << 16;
    let before = cpu.clone();
    let outcome = cpu.step(&mut bus);
    assert_eq!(outcome.unsupported, Some(Unsupported::CacheIsolation));
    assert_eq!(outcome.exception, None);
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.steps, cpu.pending_load(), cpu.r),
        (
            before.pc,
            before.next_pc,
            before.steps,
            before.pending_load(),
            before.r
        )
    );
    assert_eq!(bus.word(0x204), 0xaabb_ccdd);
    cpu.status &= !(1 << 16);
    okay(&mut cpu, &mut bus);
    assert_eq!((cpu.r[2], bus.word(0x204)), (0x1234_5678, 0x9876_5432));
    let (mut cpu, mut bus) = program(&[immediate(0x2b, 0, 3, 0x201)]);
    cpu.status |= 1 << 16;
    assert_eq!(cpu.step(&mut bus).exception, Some(Exception::AddressStore));
}

#[test]
fn bus_cache_mode_diagnostic_preserves_the_pending_instruction() {
    let (mut cpu, mut bus) = program(&[immediate(0x23, 0, 2, 0x200), immediate(0x2b, 0, 3, 0x204)]);
    bus.seed(0x200, &[0x1234_5678, 0xaabb_ccdd]);
    okay(&mut cpu, &mut bus);
    cpu.status |= 1 << 16;
    bus.unsupported_control = Some(0xc01);
    let before = cpu.clone();
    assert_eq!(
        cpu.step(&mut bus).unsupported,
        Some(Unsupported::CacheControl {
            control: 0xc01,
            operation: 0x2b
        })
    );
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.r, cpu.pending_load(), cpu.steps),
        (
            before.pc,
            before.next_pc,
            before.r,
            before.pending_load(),
            before.steps
        )
    );
    assert_eq!(bus.word(0x204), 0xaabb_ccdd);
}

#[test]
fn native_firmware_can_delegate_irq_entry_without_hiding_cause_or_changing_raw_step() {
    let (mut cpu, mut bus) = program(&[immediate(9, 0, 2, 7), 0]);
    cpu.status = 0x401;
    bus.irq = true;
    assert_eq!(cpu.step_delegated_interrupts(&mut bus).exception, None);
    assert_eq!(cpu.r[2], 7);
    assert_eq!(cpu.cause & 0x400, 0x400);
    assert_eq!(cpu.pc, 0x8000_0104);
    assert_eq!(cpu.step(&mut bus).exception, Some(Exception::Interrupt));
    assert_eq!(cpu.epc, 0x8000_0104);
    assert_eq!(cpu.status & 0x3f, 4);
}

#[test]
fn native_exception_load_commit_keeps_the_resumable_pipeline_position() {
    let (mut cpu, mut bus) = program(&[immediate(0x23, 0, 2, 0x200), immediate(0x2b, 0, 2, 0x204)]);
    bus.seed(0x200, &[0x1234_5678, 0]);
    okay(&mut cpu, &mut bus);
    let position = (cpu.pc, cpu.next_pc, cpu.in_delay_slot(), cpu.steps);
    cpu.retire_pending_load();
    assert_eq!(cpu.pending_load(), None);
    assert_eq!(cpu.r[2], 0x1234_5678);
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.in_delay_slot(), cpu.steps),
        position
    );
    okay(&mut cpu, &mut bus);
    assert_eq!(bus.word(0x204), 0x1234_5678);
}

#[test]
fn undefined_cp0_values_and_enabled_debugging_stop_explicitly() {
    let (mut cpu, mut bus) = program(&[cop0(0, 2, 16)]);
    let outcome = cpu.step(&mut bus);
    assert_eq!(outcome.unsupported, Some(Unsupported::Cop0Register(16)));
    assert_eq!(cpu.pc, 0x8000_0100);
    assert_eq!(cpu.steps, 0);
    let (mut cpu, mut bus) = program(&[0]);
    cpu.write_cop0(7, 1 << 23);
    assert_eq!(
        cpu.step(&mut bus).unsupported,
        Some(Unsupported::HardwareBreakpoints)
    );
    assert!(bus.accesses.is_empty());
}

#[test]
fn synthetic_reset_rom_runs_prid_detection_a_loop_and_ram_io_without_firmware_hle() {
    let mut bus = TestBus::default();
    bus.seed(
        0x1fc0_0000,
        &[
            cop0(0, 2, 15),
            0,
            immediate(11, 2, 3, 0x59),
            immediate(4, 3, 0, 10),
            immediate(15, 0, 4, 0xa000u16 as i16),
            immediate(9, 0, 5, 5),
            immediate(9, 0, 6, 0),
            special(6, 5, 6, 0, 0x21),
            immediate(9, 5, 5, -1),
            immediate(5, 5, 0, -3),
            0,
            immediate(0x2b, 4, 6, 0x200),
            immediate(0x23, 4, 7, 0x200),
            0,
            0x0000_000d,
        ],
    );
    let mut cpu = Iop::default();
    for _ in 0..30 {
        okay(&mut cpu, &mut bus);
    }
    let result = cpu.step(&mut bus);
    assert_eq!(result.exception, Some(Exception::Break));
    assert_eq!(
        (cpu.r[2], cpu.r[3], cpu.r[6], cpu.r[7], bus.word(0x200)),
        (0x1f, 1, 15, 15, 15)
    );
    assert_eq!((cpu.epc, cpu.steps), (0xbfc0_0038, 31));
    assert_eq!(cpu.pc, 0xbfc0_0180);
}
