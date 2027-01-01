//! Instruction words and expectations from DSP56300FM chapters 3–5 and 13.
//! These small programs are independent of any commercial game's microcode.
use xbox::dsp56300::{self as dsp, Cpu, Error, Memories, NoPeripherals, Space, Step, sr};

struct Rig {
    cpu: Cpu,
    x: Vec<u32>,
    y: Vec<u32>,
    p: Vec<u32>,
}

impl Rig {
    fn new(p: &[u32]) -> Self {
        Self {
            cpu: Cpu::default(),
            x: vec![0; 128],
            y: vec![0; 128],
            p: p.to_vec(),
        }
    }
    fn step(&mut self) -> Result<Step, Error> {
        self.cpu.step(
            &mut Memories {
                x: &mut self.x,
                y: &mut self.y,
                p: &mut self.p,
                mapping: dsp::Mapping::Linear,
            },
            &mut NoPeripherals,
        )
    }
    fn run(&mut self, budget: usize) {
        for _ in 0..budget {
            if self.step().unwrap() == Step::Stop {
                return;
            }
        }
        panic!("program did not stop at {:x}", self.cpu.pc);
    }
}

#[test]
fn short_fractional_and_integer_moves_have_different_alignment() {
    let mut r = Rig::new(&[0x248000, 0x300600, 0x2c8000, 0x2e8000, 0x000087]);
    r.step().unwrap();
    assert_eq!(r.cpu.x[0], 0x800000);
    r.step().unwrap();
    assert_eq!(r.cpu.r[0], 6);
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 0x80 << 24);
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], -(1 << 47));
}

#[test]
fn long_immediate_words_are_masked_and_accumulators_sign_extended() {
    let mut r = Rig::new(&[0x56f400, 0xff800001, 0x44f400, 0xff123456, 0x000087]);
    r.run(3);
    assert_eq!(r.cpu.a[0], (-0x7fffffi64) << 24);
    assert_eq!(r.cpu.x[0], 0x123456);
}

#[test]
fn parallel_store_sees_accumulator_before_addition() {
    let mut r = Rig::new(&[0x565840]); // add x0,a a,x:(r0)+
    r.cpu.a[0] = 3 << 24;
    r.cpu.x[0] = 2;
    r.step().unwrap();
    assert_eq!(r.x[0], 3);
    assert_eq!(r.cpu.a[0], 5 << 24);
    assert_eq!(r.cpu.r[0], 1);
}

#[test]
fn parallel_load_overwrites_its_data_register_after_alu_reads_it() {
    let mut r = Rig::new(&[0x44d840]); // add x0,a x:(r0)+,x0
    r.cpu.x[0] = 3;
    r.x[0] = 7;
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 3 << 24);
    assert_eq!(r.cpu.x[0], 7);
}

// Long-move register codes from DSP56300FM Rev. 5, table 12-15;
// instruction format on page 13-127, absolute short address $05.
fn long_at_five(code: u32, load: bool) -> u32 {
    0x400500 | ((code & 4) << 17) | ((code & 3) << 16) | if load { 0x8000 } else { 0 }
}

#[test]
fn all_long_load_register_pairs_follow_the_sign_extension_and_zeroing_table() {
    for code in 0..8 {
        let mut r = Rig::new(&[long_at_five(code, true)]);
        let original = [0x12_010203_040506, 0x34_070809_0a0b0c];
        r.cpu.a = original;
        r.cpu.sr |= 0xff;
        let flags = r.cpu.sr;
        r.x[5] = 0x800001;
        r.y[5] = 0x456789;
        r.step().unwrap();
        let signed_pair = 0x800001_456789 - (1 << 48);
        let a = -0x7fffffi64 << 24;
        let b = 0x456789 << 24;
        let expected = match code {
            0 => [0x12_800001_456789, original[1]],
            1 => [original[0], 0x34_800001_456789],
            2 | 3 => original,
            4 => [signed_pair, original[1]],
            5 => [original[0], signed_pair],
            6 => [a, b],
            7 => [b, a],
            _ => unreachable!(),
        };
        assert_eq!(r.cpu.a, expected, "long register code {code}");
        assert_eq!(
            r.cpu.x,
            if code == 2 {
                [0x456789, 0x800001]
            } else {
                [0, 0]
            }
        );
        assert_eq!(
            r.cpu.y,
            if code == 3 {
                [0x456789, 0x800001]
            } else {
                [0, 0]
            }
        );
        assert_eq!(r.cpu.sr, flags);
    }
}

#[test]
fn all_long_store_register_pairs_select_raw_or_limited_components() {
    let expected = [
        [0x123456, 0x789abc], // raw A1:A0
        [0x89abcd, 0x123456], // raw B1:B0
        [0x405060, 0x102030], // X1:X0
        [0xa0b0c0, 0x708090], // Y1:Y0
        [0x7fffff, 0xffffff], // full A limits a 48-bit fraction
        [0x800000, 0x000000], // full B limits a 48-bit fraction
        [0x7fffff, 0x800000], // AB limits two 24-bit fractions
        [0x800000, 0x7fffff], // BA reverses the components
    ];
    for (code, [x, y]) in expected.into_iter().enumerate() {
        let mut r = Rig::new(&[long_at_five(code as u32, false)]);
        r.cpu.a = [0x12_123456_789abc, 0xfe_89abcd_123456 - (1 << 56)];
        r.cpu.x = [0x102030, 0x405060];
        r.cpu.y = [0x708090, 0xa0b0c0];
        let old = r.cpu.clone();
        r.step().unwrap();
        assert_eq!([r.x[5], r.y[5]], [x, y], "long register code {code}");
        assert_eq!(r.cpu.a, old.a);
        assert_eq!(r.cpu.x, old.x);
        assert_eq!(r.cpu.y, old.y);
        assert_eq!(r.cpu.sr & sr::L != 0, code >= 4);
        assert_eq!(r.cpu.sr & !(sr::L | sr::S), old.sr);
    }
}

#[test]
fn long_fractional_stores_scale_and_limit_all_48_bits_without_changing_the_source() {
    for value in [
        0,
        1,
        -1,
        0x23_456789,
        -(1 << 47),
        (1 << 47) - 1,
        1 << 48,
        -(1 << 48),
        (1 << 55) - 1,
        -(1 << 55),
    ] {
        for (scale, numerator, denominator) in [(0, 1, 1), (sr::S0, 1, 2), (sr::S1, 2, 1)] {
            // Rational fixed-point conversion, rounded towards negative
            // infinity when scaling down, then clamped to signed 1.47.
            let scaled = (i128::from(value) * numerator).div_euclid(denominator);
            let limited = scaled.clamp(-(1 << 47), (1 << 47) - 1);
            for code in [4, 5] {
                let mut r = Rig::new(&[long_at_five(code, false)]);
                r.cpu.a[(code - 4) as usize] = value;
                r.cpu.sr |= scale | sr::C | sr::V | sr::E | sr::N;
                let flags = r.cpu.sr;
                r.step().unwrap();
                assert_eq!(
                    [r.x[5], r.y[5]],
                    [(limited >> 24) as u32 & 0xffffff, limited as u32 & 0xffffff]
                );
                assert_eq!(r.cpu.sr & sr::L != 0, limited != scaled);
                assert_eq!(r.cpu.sr & !(sr::S | sr::L), flags);
                assert_eq!(r.cpu.a[(code - 4) as usize], value);
            }
            // Raw partial-accumulator transfers bypass both scaling and
            // limiting, including when their extension is non-fractional.
            let mut r = Rig::new(&[long_at_five(0, false)]);
            r.cpu.a[0] = value;
            r.cpu.sr |= scale;
            let flags = r.cpu.sr;
            r.step().unwrap();
            assert_eq!(
                [r.x[5], r.y[5]],
                [(value >> 24) as u32 & 0xffffff, value as u32 & 0xffffff]
            );
            assert_eq!(r.cpu.sr, flags);
        }
    }
}

#[test]
fn long_moves_update_one_address_and_store_before_the_alu_changes_its_source() {
    // add x0,a a10,l:(r0)+; move l:(r0)+,b
    let mut r = Rig::new(&[0x405840, 0x49d800]);
    r.cpu.a[0] = 0x12_123456_789abc;
    r.cpu.x[0] = 2;
    r.x[1] = 0x800001;
    r.y[1] = 0xabcdef;
    r.step().unwrap();
    assert_eq!([r.x[0], r.y[0]], [0x123456, 0x789abc]);
    assert_eq!(r.cpu.a[0], 0x12_123458_789abc);
    assert_eq!(r.cpu.r[0], 1);
    r.step().unwrap();
    assert_eq!(r.cpu.r[0], 2);
    assert_eq!(r.cpu.a[1], 0x800001_abcdef - (1 << 48));
}

#[test]
fn class_one_moves_read_all_three_sources_before_committing_destinations() {
    // add x0,a x:(r0)+,x0 a,y0; add y0,a a,x0 y:(r0)+,y0
    for opcode in [0x109840, 0x10d850] {
        let mut r = Rig::new(&[opcode]);
        r.cpu.a[0] = 5 << 24;
        r.cpu.x[0] = 3;
        r.cpu.y[0] = 3;
        r.x[0] = 7;
        r.y[0] = 7;
        r.step().unwrap();
        assert_eq!(r.cpu.a[0], 8 << 24);
        assert_eq!(
            [r.cpu.x[0], r.cpu.y[0]],
            if opcode == 0x109840 { [7, 5] } else { [5, 7] }
        );
        assert_eq!(r.cpu.r[0], 1);
    }
    // move x:(r0)+,a a,y0: the second bus still sees the old A.
    let mut r = Rig::new(&[0x189800]);
    r.cpu.a[0] = 5 << 24;
    r.x[0] = 0x800001;
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], -0x7fffffi64 << 24);
    assert_eq!(r.cpu.y[0], 5);
}

#[test]
fn class_two_moves_store_the_old_accumulator_and_load_the_input_register() {
    for (opcode, acc, space) in [(0x081800, 0, Space::X), (0x099800, 1, Space::Y)] {
        let mut r = Rig::new(&[opcode]);
        r.cpu.a[acc] = 5 << 24;
        r.cpu.x[0] = 0x800001;
        r.cpu.y[0] = 0x800001;
        r.step().unwrap();
        assert_eq!(r.cpu.a[acc], -0x7fffffi64 << 24);
        assert_eq!(if space == Space::X { r.x[0] } else { r.y[0] }, 5);
        assert_eq!(r.cpu.r[0], 1);
    }
}

#[test]
fn dual_bus_moves_capture_both_accumulator_sources_and_use_opposite_agu_banks() {
    // move x:(r0)+,a a,y:(r4)+; move a,x:(r0)+ y:(r4)+,a
    for (opcode, load_x) in [(0xba9800, true), (0xfa1800, false)] {
        let mut r = Rig::new(&[opcode]);
        r.cpu.r[0] = 5;
        r.cpu.r[4] = 7;
        r.cpu.a[0] = 9 << 24;
        r.x[5] = 0x800001;
        r.y[7] = 0x800001;
        r.step().unwrap();
        assert_eq!(r.cpu.a[0], -0x7fffffi64 << 24);
        assert_eq!(
            [r.x[5], r.y[7]],
            if load_x { [0x800001, 9] } else { [9, 0x800001] }
        );
        assert_eq!([r.cpu.r[0], r.cpu.r[4]], [6, 8]);
    }
    for opcode in [0xfa9800, 0xba9840] {
        // duplicate bus / ALU destination
        let mut r = Rig::new(&[opcode]);
        assert!(matches!(r.step(), Err(Error::Undefined { pc: 0, .. })));
        assert_eq!(r.cpu.r, [0; 8]);
        assert_eq!((r.cpu.pc, r.cpu.instructions), (0, 0));
    }
}

#[test]
fn dual_bus_peripheral_conflict_executes_only_the_x_access() {
    #[derive(Default)]
    struct Io(Vec<(Space, u32, Option<u32>)>);
    impl dsp::Peripherals for Io {
        fn read(&mut self, space: Space, address: u32) -> Result<u32, dsp::PeripheralError> {
            self.0.push((space, address, None));
            Ok(0x123456)
        }
        fn write(
            &mut self,
            space: Space,
            address: u32,
            value: u32,
        ) -> Result<(), dsp::PeripheralError> {
            self.0.push((space, address, Some(value)));
            Ok(())
        }
    }
    for load in [false, true] {
        // move x:(r0)+,x0 y:(r4)+,y0, or the two reverse stores.
        let mut r = Rig::new(&[if load { 0xf09800 } else { 0xb01800 }]);
        r.cpu.r[0] = 0xffff90;
        r.cpu.r[4] = 0xffffa0;
        r.cpu.x[0] = 0x654321;
        r.cpu.y[0] = 0xabcdef;
        let mut io = Io::default();
        r.cpu
            .step(
                &mut Memories {
                    x: &mut r.x,
                    y: &mut r.y,
                    p: &mut r.p,
                    mapping: dsp::Mapping::Linear,
                },
                &mut io,
            )
            .unwrap();
        assert_eq!(
            io.0,
            vec![(Space::X, 0xffff90, if load { None } else { Some(0x654321) })]
        );
        assert_eq!(r.cpu.x[0], if load { 0x123456 } else { 0x654321 });
        assert_eq!(r.cpu.y[0], 0xabcdef);
        assert_eq!([r.cpu.r[0], r.cpu.r[4]], [0xffff91, 0xffffa1]);
    }
}

#[test]
fn accumulator_transfer_saturates_and_sets_sticky_limit() {
    let mut r = Rig::new(&[0x218400, 0x218400]); // move a1,x0 (raw, unlimited)
    r.cpu.a[0] = 1 << 48;
    r.step().unwrap();
    assert_eq!(r.cpu.x[0], 0);
    r.p[1] = 0x21c400; // move a,x0, full accumulator through limiter
    r.step().unwrap();
    assert_eq!(r.cpu.x[0], 0x7fffff);
    assert_ne!(r.cpu.sr & sr::L, 0);
    assert_eq!(r.cpu.a[0], 1 << 48);
}

#[test]
fn add_carry_overflow_and_compare_borrow_are_distinct() {
    let mut r = Rig::new(&[0x200010, 0x200005]); // add b,a; cmp b,a
    r.cpu.a = [(1 << 55) - 1, 1];
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], -(1 << 55));
    assert_ne!(r.cpu.sr & sr::V, 0);
    assert_eq!(r.cpu.sr & sr::C, 0);
    r.cpu.a = [0, 1];
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 0);
    assert_ne!(r.cpu.sr & sr::C, 0);
    assert_ne!(r.cpu.sr & sr::N, 0);
}

fn wrap56(value: i128) -> i64 {
    let unsigned = value.rem_euclid(1 << 56);
    (if unsigned >= 1 << 55 {
        unsigned - (1 << 56)
    } else {
        unsigned
    }) as i64
}

fn arithmetic_ccr(exact: i128, scale: u32) -> u32 {
    let value = wrap56(exact);
    let sign = match scale {
        sr::S0 => 48,
        sr::S1 => 46,
        _ => 47,
    };
    let range = -(1i64 << sign)..(1i64 << sign);
    let normalized = ((value as u64 >> (sign - 1)) & 3) % 3 != 0;
    (if value < 0 { sr::N } else { 0 })
        | if value == 0 { sr::Z } else { 0 }
        | if !range.contains(&value) { sr::E } else { 0 }
        | if !normalized { sr::U } else { 0 }
        | if i128::from(value) != exact {
            sr::V | sr::L
        } else {
            0
        }
}

#[test]
fn shifted_add_subtract_use_two_arithmetic_stages_and_the_final_stage_carry() {
    let values = [
        -(1 << 55),
        -(1 << 54),
        -(1 << 47),
        -17,
        -1,
        0,
        1,
        17,
        (1 << 47) - 1,
        1 << 54,
        (1 << 55) - 1,
    ];
    for old in values {
        for source in values {
            for (opcode, left, subtract) in [
                (0x12, true, false),
                (0x02, false, false),
                (0x16, true, true),
                (0x06, false, true),
            ] {
                let wide_shift = if left {
                    i128::from(old) * 2
                } else {
                    i128::from(old).div_euclid(2)
                };
                let shifted = i128::from(wrap56(wide_shift));
                let result = shifted
                    + if subtract {
                        -i128::from(source)
                    } else {
                        i128::from(source)
                    };
                let a = shifted.rem_euclid(1 << 56);
                let b = i128::from(source).rem_euclid(1 << 56);
                let carry = if subtract { a < b } else { a + b >= 1 << 56 };
                for scale in [0, sr::S0, sr::S1] {
                    for dest in 0..=1 {
                        let mut r = Rig::new(&[0x200000 | opcode | (dest << 3)]);
                        r.cpu.a[dest as usize] = old;
                        r.cpu.a[(dest ^ 1) as usize] = source;
                        r.cpu.sr |= scale | sr::S | sr::C | sr::V | sr::N | sr::Z | sr::E | sr::U;
                        let flags = arithmetic_ccr(result, scale)
                            | if carry { sr::C } else { 0 }
                            | if wide_shift != shifted {
                                sr::V | sr::L
                            } else {
                                0
                            };
                        r.step().unwrap();
                        assert_eq!(r.cpu.a[dest as usize], wrap56(result));
                        assert_eq!(r.cpu.a[(dest ^ 1) as usize], source);
                        assert_eq!(
                            r.cpu.sr,
                            sr::CP0 | sr::CP1 | sr::I0 | sr::I1 | sr::S | scale | flags,
                            "opcode={opcode:x} old={old:x} source={source:x} scale={scale:x}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn max_variants_compare_full_accumulators_and_preserve_flags_except_carry() {
    let values: [i64; 9] = [
        -(1 << 55),
        -(1 << 48),
        -17,
        -1,
        0,
        1,
        17,
        1 << 48,
        (1 << 55) - 1,
    ];
    for a in values {
        for b in values {
            for (opcode, transfer) in [(0x20001d, a >= b), (0x200015, a.abs() >= b.abs())] {
                for flags in [0, 0x3e, 0xff] {
                    let mut r = Rig::new(&[opcode]);
                    r.cpu.a = [a, b];
                    r.cpu.sr |= flags;
                    let expected_sr = (r.cpu.sr & !sr::C) | if transfer { 0 } else { sr::C };
                    r.step().unwrap();
                    assert_eq!(r.cpu.a, [a, if transfer { a } else { b }]);
                    assert_eq!(r.cpu.sr, expected_sr);
                }
            }
        }
    }
}

#[test]
fn maxm_parallel_moves_use_b_as_the_destination_and_capture_old_values() {
    for opcode in [0x568015, 0x56801d] {
        // MAXM/MAX a,b x:$00,a
        let mut r = Rig::new(&[opcode]);
        r.cpu.a = [9 << 24, 5 << 24];
        r.x[0] = 3;
        r.step().unwrap();
        assert_eq!(r.cpu.a, [3 << 24, 9 << 24]);
    }
    for opcode in [0x575815, 0x57581d] {
        // MAXM/MAX a,b b,x:(r0)+
        let mut r = Rig::new(&[opcode]);
        r.cpu.a = [9 << 24, 5 << 24];
        r.step().unwrap();
        assert_eq!(r.cpu.a[1], 9 << 24);
        assert_eq!(r.x[0], 5);
        assert_eq!(r.cpu.r[0], 1);
    }
    for opcode in [0x578015, 0x57801d] {
        // duplicate B destination
        let mut r = Rig::new(&[opcode]);
        assert!(matches!(r.step(), Err(Error::Undefined { pc: 0, .. })));
        assert_eq!(r.cpu.instructions, 0);
    }
}

#[test]
fn magnitude_and_unsigned_compares_preserve_sources_and_use_distinct_widths() {
    for dest in 0..=1 {
        for a in [-(1 << 55), -(1 << 48), -17, -1, 0, 1, 17, (1 << 55) - 1] {
            for b in [-(1 << 55), -(1 << 48), -17, -1, 0, 1, 17, (1 << 55) - 1] {
                for opcode in [0x200007 | (dest << 3), 0x0c1ff0 | dest] {
                    let mut r = Rig::new(&[opcode]);
                    r.cpu.a[dest as usize] = a;
                    r.cpu.a[(dest ^ 1) as usize] = b;
                    r.cpu.sr |= 0xff;
                    let old = r.cpu.clone();
                    let flags = if opcode & 0x200000 != 0 {
                        let difference = i128::from(a).abs() - i128::from(b).abs();
                        (old.sr & !(sr::C | sr::V | sr::N | sr::Z | sr::E | sr::U))
                            | arithmetic_ccr(difference, 0)
                            | if a.abs() < b.abs() { sr::C } else { 0 }
                    } else {
                        let a = i128::from(a).rem_euclid(1 << 48);
                        let b = i128::from(b).rem_euclid(1 << 48);
                        let difference = (a - b).rem_euclid(1 << 48);
                        (old.sr & !(sr::C | sr::V | sr::N | sr::Z))
                            | if a < b { sr::C } else { 0 }
                            | if difference >= 1 << 47 { sr::N } else { 0 }
                            | if difference == 0 { sr::Z } else { 0 }
                    };
                    r.step().unwrap();
                    assert_eq!(r.cpu.a, old.a);
                    assert_eq!(r.cpu.sr, flags);
                }
            }
        }
    }
    for (field, word) in [(4, 0x800001), (5, 0xffffff), (6, 0x123456), (7, 0)] {
        for dest in 0..=1 {
            for a in [0, 1, -1, 0x12_123456_000001, -0x12_800001_000000] {
                let mut r = Rig::new(&[0x0c1ff0 | (field << 1) | dest]);
                r.cpu.a[dest as usize] = a;
                r.cpu.x = [0x800001, 0x123456];
                r.cpu.y = [0xffffff, 0];
                r.cpu.sr |= 0xff;
                let old = r.cpu.clone();
                let a = i128::from(a).rem_euclid(1 << 48);
                let b = i128::from(word) * (1 << 24);
                let difference = (a - b).rem_euclid(1 << 48);
                let flags = (old.sr & !(sr::C | sr::V | sr::N | sr::Z))
                    | if a < b { sr::C } else { 0 }
                    | if difference >= 1 << 47 { sr::N } else { 0 }
                    | if difference == 0 { sr::Z } else { 0 };
                r.step().unwrap();
                assert_eq!(r.cpu.sr, flags);
                assert_eq!(r.cpu.a, old.a);
                assert_eq!(r.cpu.x, old.x);
                assert_eq!(r.cpu.y, old.y);
            }
        }
    }
}

#[test]
fn clb_counts_every_leading_prefix_sign_extends_and_zeroes_the_low_word() {
    for leading in 1..=56 {
        let positive = if leading == 56 {
            0
        } else {
            1i64 << (55 - leading)
        };
        for value in [positive, !positive] {
            let count = if value == 0 { 0 } else { 9i64 - leading };
            for source in 0..=1 {
                for dest in 0..=1 {
                    let mut r = Rig::new(&[0x0c1e00 | (source << 1) | dest]);
                    r.cpu.a = [0x12_345678_abcdef, 0x34_56789a_bcdef0];
                    r.cpu.a[source as usize] = value;
                    r.cpu.sr |= 0xff;
                    let old = r.cpu.clone();
                    r.step().unwrap();
                    assert_eq!(r.cpu.a[dest as usize], count << 24);
                    if source != dest {
                        assert_eq!(r.cpu.a[source as usize], value);
                    }
                    assert_eq!(
                        r.cpu.sr,
                        (old.sr & !(sr::N | sr::Z | sr::V))
                            | if count < 0 { sr::N } else { 0 }
                            | if count == 0 { sr::Z } else { 0 }
                    );
                }
            }
        }
    }
}

#[test]
fn normf_covers_the_full_signed_count_range_and_preserves_carry() {
    for value in [
        0,
        1,
        -1,
        0x12_345678_abcdef,
        -0x12_345678_abcdef,
        -(1 << 55),
        (1 << 55) - 1,
    ] {
        for amount in -55i32..=56 {
            let exact = if amount < 0 {
                i128::from(value) * (1i128 << -amount)
            } else {
                i128::from(value).div_euclid(1 << amount)
            };
            for scale in [0, sr::S0, sr::S1] {
                for carry in [0, sr::C] {
                    for dest in 0..=1 {
                        let mut r = Rig::new(&[0x0c1e28 | dest]); // NORMF X0,D
                        r.cpu.a[dest as usize] = value;
                        r.cpu.x[0] = amount as u32 & 0xffffff;
                        r.cpu.sr |= scale | sr::S | sr::V | sr::Z | sr::N | sr::E | sr::U | carry;
                        r.step().unwrap();
                        assert_eq!(r.cpu.a[dest as usize], wrap56(exact));
                        assert_eq!(
                            r.cpu.sr,
                            sr::CP0
                                | sr::CP1
                                | sr::I0
                                | sr::I1
                                | scale
                                | sr::S
                                | carry
                                | arithmetic_ccr(exact, scale)
                        );
                    }
                }
            }
        }
    }
    let mut r = Rig::new(&[0x0c1e24]); // NORMF A1,A reads A1 before changing A
    r.cpu.a[0] = -17;
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], -34);
    for amount in [-0x800000i32, -256, -56, 57, 256, 0x7fffff] {
        let mut r = Rig::new(&[0x0c1e28]);
        r.cpu.a[0] = 17;
        r.cpu.x[0] = amount as u32 & 0xffffff;
        let old = r.cpu.clone();
        assert!(matches!(r.step(), Err(Error::Undefined { pc: 0, .. })));
        assert_eq!(r.cpu.a, old.a);
        assert_eq!(r.cpu.sr, old.sr);
        assert_eq!((r.cpu.pc, r.cpu.instructions), (0, 0));
    }
}

#[test]
fn norm_uses_previous_flags_refreshes_no_shift_flags_and_counts_linearly() {
    for flags in 0..256 {
        for counter in [0, 0xffffff] {
            let mut r = Rig::new(&[0x01db15]); // NORM R3,A
            r.cpu.a[0] = 0x123 << 24;
            r.cpu.r[3] = counter;
            r.cpu.m[3] = 0; // counter arithmetic is independent of AGU modifiers
            r.cpu.sr |= flags;
            let delta = if flags & sr::E != 0 {
                1
            } else if flags & sr::U != 0 && flags & sr::Z == 0 {
                -1
            } else {
                0
            };
            let exact = match delta {
                -1 => 0x246 << 24,
                1 => 0x123 << 23,
                _ => 0x123 << 24,
            };
            let preserved = r.cpu.sr & !(sr::E | sr::U | sr::N | sr::Z | sr::V);
            r.step().unwrap();
            assert_eq!(r.cpu.a[0], exact);
            assert_eq!(r.cpu.r[3], counter.wrapping_add_signed(delta) & 0xffffff);
            assert_eq!(r.cpu.sr, preserved | arithmetic_ccr(i128::from(exact), 0));
        }
    }
    // The stale-Z sequence from the b1 hardware capture must initially
    // refresh flags without shifting, then shift exactly twice.
    let mut r = Rig::new(&[0x01d915; 3]);
    r.cpu.a[0] = 0x123 << 24;
    r.cpu.sr |= sr::Z | sr::U;
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 0x123 << 24);
    assert_eq!(r.cpu.r[1], 0);
    r.step().unwrap();
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 0x48c << 24);
    assert_eq!(r.cpu.r[1], 0xfffffe);
}

#[test]
fn logical_immediate_changes_only_the_accumulator_middle_word() {
    let mut r = Rig::new(&[0x0140c6, 0x00ff00]);
    r.cpu.a[0] = 0x12_345678_abcdef;
    r.cpu.x[0] = 17;
    r.cpu.sr |= sr::C | sr::E | sr::U;
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 0x12_005600_abcdef);
    assert_eq!(r.cpu.x[0], 17);
    assert_eq!(r.cpu.sr & (sr::C | sr::E | sr::U), sr::C | sr::E | sr::U);
}

#[test]
fn arithmetic_shifts_match_serial_bit_transfers_for_every_defined_count() {
    let values = [
        0,
        1,
        -1,
        0x12_345678_abcdef,
        -0x12_345678_abcdef,
        (1 << 55) - 1,
        -(1 << 55),
        1 << 54,
        -(1 << 54),
    ];
    for value in values {
        for left in [false, true] {
            for amount in 0..=55 {
                let mut bits: [bool; 56] = std::array::from_fn(|i| value & (1i64 << i) != 0);
                let mut carry = false;
                let mut overflow = false;
                for _ in 0..amount {
                    if left {
                        carry = bits[55];
                        for i in (1..56).rev() {
                            bits[i] = bits[i - 1];
                        }
                        bits[0] = false;
                        overflow |= carry != bits[55];
                    } else {
                        carry = bits[0];
                        for i in 0..55 {
                            bits[i] = bits[i + 1];
                        }
                    }
                }
                let unsigned: i64 = bits
                    .iter()
                    .enumerate()
                    .map(|(i, b)| i64::from(*b) << i)
                    .sum();
                let expected = unsigned - if bits[55] { 1 << 56 } else { 0 };
                for scale in [0, sr::S0, sr::S1] {
                    for source in 0..=1 {
                        let dest = source ^ 1;
                        let opcode = (if left { 0x0c1d00 } else { 0x0c1c00 })
                            | (source << 7)
                            | (amount << 1)
                            | dest;
                        let mut r = Rig::new(&[opcode]);
                        r.cpu.a[source as usize] = value;
                        // Preserve sticky S; clear stale C/V/Z/E/U/N as appropriate.
                        r.cpu.sr |= scale | sr::S | sr::C | sr::V | sr::Z | sr::E | sr::U | sr::N;
                        let sign = match scale {
                            sr::S0 => 48,
                            sr::S1 => 46,
                            _ => 47,
                        };
                        let extension = bits[sign..].iter().any(|b| *b != bits[55]);
                        let flags = if carry { sr::C } else { 0 }
                            | if overflow { sr::V | sr::L } else { 0 }
                            | if bits[55] { sr::N } else { 0 }
                            | if unsigned == 0 { sr::Z } else { 0 }
                            | if extension { sr::E } else { 0 }
                            | if bits[sign] == bits[sign - 1] {
                                sr::U
                            } else {
                                0
                            };
                        r.step().unwrap();
                        assert_eq!(
                            r.cpu.a,
                            if source == 0 {
                                [value, expected]
                            } else {
                                [expected, value]
                            }
                        );
                        assert_eq!(
                            r.cpu.sr,
                            sr::CP0 | sr::CP1 | sr::I0 | sr::I1 | sr::S | scale | flags,
                            "value={value:x} left={left} amount={amount} scale={scale:x}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn logical_shifts_preserve_extension_low_word_and_arithmetic_flags() {
    for word in [0, 1, 0x800000, 0xffffff, 0x123456, 0xa5a5a5] {
        for left in [false, true] {
            for amount in 0..=24 {
                // A 24-cell shift register is independent of the interpreter's
                // whole-word shifts, including the count-zero carry rule.
                let mut bits: Vec<bool> = (0..24).rev().map(|i| word & (1 << i) != 0).collect();
                let mut carry = false;
                for _ in 0..amount {
                    if left {
                        carry = bits.remove(0);
                        bits.push(false);
                    } else {
                        carry = bits.pop().unwrap();
                        bits.insert(0, false);
                    }
                }
                let expected = bits.iter().fold(0i64, |n, bit| n * 2 + i64::from(*bit));
                for dest in 0..=1 {
                    let opcode = (if left { 0x0c1e80 } else { 0x0c1ec0 }) | (amount << 1) | dest;
                    let mut r = Rig::new(&[opcode]);
                    r.cpu.a[dest as usize] = 0x12_000000_abcdef | (i64::from(word) << 24);
                    r.cpu.sr |= sr::S | sr::L | sr::E | sr::U | sr::C | sr::V | sr::Z | sr::N;
                    r.step().unwrap();
                    assert_eq!(
                        r.cpu.a[dest as usize],
                        0x12_000000_abcdef | (expected << 24)
                    );
                    let flags = if carry { sr::C } else { 0 }
                        | if expected == 0 { sr::Z } else { 0 }
                        | if bits[0] { sr::N } else { 0 };
                    assert_eq!(
                        r.cpu.sr,
                        sr::CP0 | sr::CP1 | sr::I0 | sr::I1 | sr::S | sr::L | sr::E | sr::U | flags
                    );
                }
            }
        }
    }
}

#[test]
fn rotates_form_a_25_bit_ring_through_carry_and_preserve_other_words() {
    for word in [0, 1, 0x800000, 0xffffff, 0xa5a5a5] {
        for carry in [0, 1] {
            for left in [false, true] {
                let opcode = 0x200000 | if left { 0x37 } else { 0x27 };
                let mut r = Rig::new(&vec![opcode; 25]);
                let initial = 0x12_000000_abcdef | (i64::from(word) << 24);
                r.cpu.a[0] = initial;
                r.cpu.sr |= sr::S | sr::L | sr::E | sr::U | sr::V | carry;
                let mut ring = (word << 1) | carry;
                for _ in 0..25 {
                    ring = if left {
                        ((ring << 1) | (ring >> 24)) & 0x1ffffff
                    } else {
                        (ring >> 1) | ((ring & 1) << 24)
                    };
                    r.step().unwrap();
                    assert_eq!(
                        r.cpu.a[0],
                        0x12_000000_abcdef | (i64::from(ring >> 1) << 24)
                    );
                    assert_eq!(r.cpu.sr & sr::C, ring & 1);
                    assert_eq!(r.cpu.sr & sr::N != 0, ring & 0x1000000 != 0);
                    assert_eq!(r.cpu.sr & sr::Z != 0, ring >> 1 == 0);
                    assert_eq!(r.cpu.sr & sr::V, 0);
                    assert_eq!(
                        r.cpu.sr & (sr::S | sr::L | sr::E | sr::U),
                        sr::S | sr::L | sr::E | sr::U
                    );
                }
                assert_eq!(r.cpu.a[0], initial);
                assert_eq!(r.cpu.sr & sr::C, carry);
            }
        }
    }
}

#[test]
fn shift_register_counts_obey_their_width_and_undefined_counts_stop() {
    let mut r = Rig::new(&[0x0c1e49, 0x0c1e69]); // asl/asr x0,a,b
    r.cpu.x[0] = 0xabc002; // arithmetic uses only bits 5..0
    r.cpu.a[0] = -17;
    r.step().unwrap();
    assert_eq!(r.cpu.a[1], -68);
    r.step().unwrap();
    assert_eq!(r.cpu.a[1], -5);
    for opcode in [0x0c1d70, 0x0c1c70, 0x0c1eb2, 0x0c1ef2, 0x0c1e18, 0x0c1e38] {
        let mut r = Rig::new(&[opcode]);
        r.cpu.x[0] = 0x100;
        r.cpu.a[0] = 0x12_345678_abcdef;
        let old = r.cpu.clone();
        assert!(
            matches!(r.step(), Err(Error::Undefined { pc: 0, .. })),
            "opcode {opcode:x}"
        );
        assert_eq!(r.cpu.a, old.a);
        assert_eq!(r.cpu.sr, old.sr);
        assert_eq!((r.cpu.pc, r.cpu.instructions), (0, 0));
    }
}

#[test]
fn single_bit_parallel_shifts_match_immediate_forms_and_keep_sticky_limit() {
    for (parallel, immediate) in [
        (0x32, 0x0c1d02),
        (0x22, 0x0c1c02),
        (0x33, 0x0c1e82),
        (0x23, 0x0c1ec2),
    ] {
        for value in [0, 1, -1, -(1 << 55), (1 << 55) - 1, 0x12_345678_abcdef] {
            for dest in 0..=1 {
                let mut p = Rig::new(&[0x200000 | parallel | (dest << 3)]);
                let mut i =
                    Rig::new(&[immediate | dest | if parallel & 1 == 0 { dest << 7 } else { 0 }]);
                p.cpu.a[dest as usize] = value;
                p.cpu.sr |= sr::L | sr::C | sr::V;
                i.cpu = p.cpu.clone();
                p.step().unwrap();
                i.step().unwrap();
                assert_eq!(p.cpu.a, i.cpu.a);
                assert_eq!(p.cpu.sr, i.cpu.sr);
                assert_ne!(p.cpu.sr & sr::L, 0);
            }
        }
    }
}

#[test]
fn relative_branches_are_based_at_the_opcode_word() {
    let mut r = Rig::new(&[0x000000, 0x050c01, 0x000000]); // bra +1
    r.cpu.pc = 1;
    r.step().unwrap();
    assert_eq!(r.cpu.pc, 2);
}

#[test]
fn call_and_return_preserve_the_return_address_and_sr() {
    let mut r = Rig::new(&[0x0bf080, 3, 0x000087, 0x000008, 0x00000c]);
    r.step().unwrap();
    assert_eq!((r.cpu.sp, r.cpu.sc), (1, 1));
    r.run(3);
    assert_eq!(r.cpu.a[0], 1);
    assert_eq!(r.cpu.sp, 0);
    assert_eq!(r.cpu.sc, 0);
    assert_eq!(r.cpu.pc, 3);
}

#[test]
fn mcpx_reset_and_ssh_push_preserve_the_stack_slots_low_half() {
    // Fill slot 1's two halves, then pop SSH into X0. A later SSH-only
    // push must retain SSL, including across the DSP bootstrap reset.
    for reset in [false, true] {
        let mut r = Rig::new(&[0x05f43c, 0x123456, 0x05f43d, 0xabcdef, 0x0444bc]);
        for _ in 0..3 {
            r.step().unwrap();
        }
        assert_eq!((r.cpu.sp, r.cpu.sc), (0, 0));
        if reset {
            r.cpu.reset_mcpx();
        }
        r.p = vec![0x05f43c, 0x654321, 0x0445bd, 0x0444bc];
        r.cpu.pc = 0;
        for _ in 0..3 {
            r.step().unwrap();
        }
        assert_eq!(r.cpu.x, [0x654321, 0xabcdef]);
        assert_eq!((r.cpu.sp, r.cpu.sc), (0, 0));
    }
}

#[test]
fn repeat_executes_the_following_instruction_exactly_count_times() {
    let mut r = Rig::new(&[0x0603a0, 0x565800, 0x000087]);
    r.cpu.a[0] = 5 << 24;
    r.cpu.lc = 19;
    r.run(5);
    assert_eq!(&r.x[..4], &[5, 5, 5, 0]);
    assert_eq!(r.cpu.r[0], 3);
    assert_eq!(r.cpu.lc, 19);
}

#[test]
fn repeat_zero_annuls_the_next_instruction() {
    let mut r = Rig::new(&[0x0600a0, 0x000008, 0x000087]);
    r.run(2);
    assert_eq!(r.cpu.a[0], 0);
}

#[test]
fn do_loop_restores_la_lc_and_uses_the_last_word_address() {
    let mut r = Rig::new(&[0x060280, 4, 0x000008, 0x44f400, 7, 0x000087]);
    r.cpu.la = 123;
    r.cpu.lc = 29;
    r.run(6);
    assert_eq!(r.cpu.a[0], 2);
    assert_eq!(r.cpu.x[0], 7);
    assert_eq!((r.cpu.la, r.cpu.lc, r.cpu.sp), (123, 29, 0));
    assert_eq!(r.cpu.sr & sr::LF, 0);
}

#[test]
fn modulo_addressing_wraps_with_a_non_power_of_two_size() {
    let mut r = Rig::new(&[0x565800, 0x565000]);
    r.cpu.r[0] = 20;
    r.cpu.m[0] = 4;
    r.step().unwrap();
    assert_eq!(r.cpu.r[0], 16);
    r.step().unwrap();
    assert_eq!(r.cpu.r[0], 20);
}

#[test]
fn movep_direction_is_write_peripheral_when_w_is_set() {
    use dsp::{Ea, Op, Operand, Reg};
    let io = Operand::Mem(Space::X, Ea::Io(0xffffd4));
    assert_eq!(
        dsp::decode(0x08ce14, 0).unwrap().op,
        Op::Move {
            src: Operand::Reg(Reg::A),
            dst: io
        }
    );
    assert_eq!(
        dsp::decode(0x084e14, 0).unwrap().op,
        Op::Move {
            src: io,
            dst: Operand::Reg(Reg::A)
        }
    );
}

#[test]
fn conditions_match_the_manual_for_every_ccr_value() {
    for flags in 0..256 {
        let mut cpu = Cpu::default();
        cpu.sr = flags;
        let c = flags & sr::C != 0;
        let z = flags & sr::Z != 0;
        let n = flags & sr::N != 0;
        let v = flags & sr::V != 0;
        let e = flags & sr::E != 0;
        let u = flags & sr::U != 0;
        let l = flags & sr::L != 0;
        let expected = [
            !c,
            n == v,
            !z,
            !n,
            !(z || (!u && !e)),
            !e,
            !l,
            !z && n == v,
            c,
            n != v,
            z,
            n,
            z || (!u && !e),
            e,
            l,
            z || n != v,
        ];
        for (cc, value) in expected.into_iter().enumerate() {
            assert_eq!(cpu.condition(cc as u8), value);
        }
    }
}

#[test]
fn last_single_word_instruction_does_not_fetch_an_extension() {
    let mut r = Rig::new(&[0]);
    r.step().unwrap();
    assert_eq!(r.cpu.pc, 1);
}

#[test]
fn stack_overflow_reserved_instructions_and_unmapped_io_are_errors() {
    let mut r = Rig::new(&[0x0d0000]); // jsr 0
    for _ in 0..15 {
        r.step().unwrap();
    }
    assert!(matches!(r.step(), Err(Error::StackOverflow { pc: 0 })));
    let mut r = Rig::new(&[0x000007]);
    assert!(matches!(r.step(), Err(Error::Reserved { pc: 0, .. })));
    let mut r = Rig::new(&[0x44f000, 0xffffc5]);
    assert!(matches!(
        r.step(),
        Err(Error::Bus {
            space: Space::X,
            address: 0xffffc5,
            write: false,
            ..
        })
    ));
}

#[test]
fn unsupported_modes_do_not_run_as_normal_arithmetic() {
    for mode in [sr::DM, sr::SC, sr::SA] {
        let mut r = Rig::new(&[0x200013]);
        r.cpu.sr |= mode;
        assert!(matches!(r.step(), Err(Error::Unimplemented { pc: 0, .. })));
        assert_eq!(r.cpu.instructions, 0);
    }
    let mut r = Rig::new(&[0x200011]);
    r.cpu.sr |= 0xc00;
    assert!(matches!(r.step(), Err(Error::Undefined { pc: 0, .. })));
}

#[test]
fn empty_signed_fields_extend_the_bit_before_the_offset() {
    // EXTRACT #control,A,B. The manual's sign position is offset + width - 1;
    // exercise both values of that bit without shifting a host integer by 64.
    for offset in 1..=56 {
        for sign in [0, 1] {
            let mut r = Rig::new(&[0x0c1801, offset]);
            r.cpu.a[0] = (sign << (offset - 1)) & ((1i64 << 56) - 1);
            if r.cpu.a[0] & (1i64 << 55) != 0 { r.cpu.a[0] -= 1i64 << 56; }
            let source = r.cpu.a[0];
            r.step().unwrap();
            assert_eq!(r.cpu.a, [source, -sign], "offset {offset}, sign {sign}");
            assert_eq!(r.cpu.sr & sr::C, 0);
            assert_eq!(r.cpu.sr & sr::V, 0);
        }
    }
}

fn word_fraction(word: u32) -> i128 {
    let value = i128::from(word & 0xffffff);
    if value >= 0x800000 {
        value - 0x1000000
    } else {
        value
    }
}

// An exact rational oracle: choose the nearest integer on a quantization
// lattice using quotient/remainder. It does not use the core's add-and-mask
// rounding algorithm, host floating point, or another emulator.
fn rounded_reference(value: i128, mode: u32) -> i128 {
    let denominator = match mode & 0xc00 {
        0x400 => 1i128 << 25,
        0x800 => 1i128 << 23,
        _ => 1i128 << 24,
    };
    let mut quotient = value.div_euclid(denominator);
    let remainder = value.rem_euclid(denominator);
    if remainder * 2 > denominator
        || (remainder * 2 == denominator && (mode & sr::RM != 0 || quotient.rem_euclid(2) == 1))
    {
        quotient += 1;
    }
    quotient * denominator
}

fn assert_arithmetic(cpu: &Cpu, d: usize, exact: i128, mode: u32, rounded: bool, context: u32) {
    let result = if rounded {
        rounded_reference(exact, mode)
    } else {
        exact
    };
    let modulus = 1i128 << 56;
    let wrapped = (result + (1i128 << 55)).rem_euclid(modulus) - (1i128 << 55);
    assert_eq!(
        i128::from(cpu.a[d]),
        wrapped,
        "opcode {context:06x}, mode {mode:06x}"
    );
    let overflow = result != wrapped;
    let integer_bit = match mode & 0xc00 {
        0x400 => 48,
        0x800 => 46,
        _ => 47,
    };
    let e = wrapped < -(1i128 << integer_bit) || wrapped >= (1i128 << integer_bit);
    let u = ((wrapped >> integer_bit) & 1) == ((wrapped >> (integer_bit - 1)) & 1);
    let mut expected = mode & (sr::C | sr::S | sr::L);
    if wrapped < 0 {
        expected |= sr::N;
    }
    if wrapped == 0 {
        expected |= sr::Z;
    }
    if e {
        expected |= sr::E;
    }
    if u {
        expected |= sr::U;
    }
    if overflow {
        expected |= sr::V | sr::L;
    }
    assert_eq!(
        cpu.sr & 0xff,
        expected,
        "CCR: opcode {context:06x}, mode {mode:06x}, exact {exact:x}"
    );
}

#[test]
fn all_parallel_multiply_forms_match_exact_fractional_arithmetic() {
    // QQQ operands in DSP56300FM table 12-16, indexed here as X0,X1,Y0,Y1.
    let pairs = [
        (0, 0),
        (2, 2),
        (1, 0),
        (3, 2),
        (0, 3),
        (2, 0),
        (1, 2),
        (3, 1),
    ];
    for words in [
        [0x400000, 0x7fffff, 0x800000, 0xffffff],
        [1, 0x123456, 0x654321, 0xc00000],
        [0, 1, 0x800001, 0x7ffffe],
    ] {
        for (pair, &(left, right)) in pairs.iter().enumerate() {
            for flags in 0u32..16 {
                let d = (flags >> 3) as usize;
                let negate = flags & 4 != 0;
                let accumulate = flags & 2 != 0;
                let round = flags & 1 != 0;
                let opcode = 0x200080 | ((pair as u32) << 4) | flags;
                for mode in [sr::C, sr::S | sr::L | 0x400, sr::C | sr::RM | 0x800] {
                    for previous in [0, (1i64 << 55) - 1, -(1i64 << 55)] {
                        let mut r = Rig::new(&[opcode]);
                        r.cpu.x = [words[0], words[1]];
                        r.cpu.y = [words[2], words[3]];
                        r.cpu.a[d] = previous;
                        r.cpu.sr = mode | sr::N | sr::V | sr::Z;
                        r.step().unwrap();
                        let product = word_fraction(words[left]) * word_fraction(words[right]) * 2;
                        let exact = if negate { -product } else { product }
                            + if accumulate { i128::from(previous) } else { 0 };
                        assert_arithmetic(&r.cpu, d, exact, mode, round, opcode);
                    }
                }
            }
        }
    }
}

#[test]
fn rounded_multiply_reads_its_sources_before_the_parallel_load() {
    let mut r = Rig::new(&[0x44d8c1]); // mpyr x0,y1,a x:(r0)+,x0
    r.cpu.x[0] = 0x400000;
    r.cpu.y[1] = 0x400000;
    r.x[0] = 0x7fffff;
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 1 << 45); // 0.5 * 0.5 = 0.25
    assert_eq!(r.cpu.x[0], 0x7fffff);
    assert_eq!(r.cpu.r[0], 1);
}

#[test]
fn rnd_handles_positive_negative_ties_scaling_and_56_bit_overflow() {
    for mode in [0, sr::RM, 0x400, sr::RM | 0x400, 0x800, sr::RM | 0x800] {
        let unit = match mode & 0xc00 {
            0x400 => 1i64 << 25,
            0x800 => 1i64 << 23,
            _ => 1i64 << 24,
        };
        for whole in -4..=4 {
            for offset in [-1, 0, 1] {
                let input = whole * unit + unit / 2 + offset;
                let mut r = Rig::new(&[0x200011]);
                r.cpu.a[0] = input;
                r.cpu.sr = mode | sr::C;
                r.step().unwrap();
                assert_arithmetic(&r.cpu, 0, i128::from(input), mode | sr::C, true, 0x200011);
            }
        }
        for input in [(1i64 << 55) - 1, -(1i64 << 55), 0] {
            let mut r = Rig::new(&[0x200019]); // rnd b
            r.cpu.a[1] = input;
            r.cpu.sr = mode | sr::L;
            r.step().unwrap();
            assert_arithmetic(&r.cpu, 1, i128::from(input), mode | sr::L, true, 0x200019);
        }
    }
}

#[test]
fn signed_multiply_immediate_preserves_source_registers() {
    let words = [0x123456, 0x7fffff, 0x800000, 0xffffff];
    // qq in this encoding is X0,Y0,X1,Y1.
    for (qq, index) in [0, 2, 1, 3].into_iter().enumerate() {
        for flags in 0..16 {
            let opcode = 0x0141c0 | ((qq as u32) << 4) | flags;
            let d = (flags >> 3) as usize;
            let mut r = Rig::new(&[opcode, 0xff800001]);
            r.cpu.x = [words[0], words[1]];
            r.cpu.y = [words[2], words[3]];
            r.cpu.a[d] = 0x123456789;
            r.cpu.sr = sr::C | sr::RM;
            r.step().unwrap();
            let product = word_fraction(0x800001) * word_fraction(words[index]) * 2;
            let exact = if flags & 4 != 0 { -product } else { product }
                + if flags & 2 != 0 { 0x123456789 } else { 0 };
            assert_arithmetic(&r.cpu, d, exact, sr::C | sr::RM, flags & 1 != 0, opcode);
            assert_eq!(r.cpu.x, [words[0], words[1]]);
            assert_eq!(r.cpu.y, [words[2], words[3]]);
            assert_eq!(r.cpu.pc, 2);
        }
    }
}

#[test]
fn multiply_by_every_encoded_power_of_two_uses_fractional_weight() {
    let words = [0x123457, 0x800001, 0x654321, 0xffffff];
    // QQ is Y1,X0,Y0,X1 for the immediate power-of-two form.
    for (qq, index) in [3, 0, 2, 1].into_iter().enumerate() {
        for n in 0..=31 {
            for flags in 0..16 {
                let opcode = 0x0100c0 | (n << 8) | ((qq as u32) << 4) | flags;
                let d = (flags >> 3) as usize;
                let mut r = Rig::new(&[opcode]);
                r.cpu.x = [words[0], words[1]];
                r.cpu.y = [words[2], words[3]];
                r.cpu.a[d] = -1;
                r.cpu.sr = sr::C;
                r.step().unwrap();
                let product = if (1..=23).contains(&n) {
                    word_fraction(words[index]) * (1i128 << (23 - n)) * 2
                } else {
                    0
                };
                let exact = if flags & 4 != 0 { -product } else { product }
                    + if flags & 2 != 0 { -1 } else { 0 };
                assert_arithmetic(&r.cpu, d, exact, sr::C, flags & 1 != 0, opcode);
            }
        }
    }
}

#[test]
fn mixed_multiply_and_dmac_obey_each_operands_signedness() {
    let pairs = [
        (0, 0),
        (2, 2),
        (1, 0),
        (3, 2),
        (0, 3),
        (2, 0),
        (1, 2),
        (3, 1),
        (1, 1),
        (3, 3),
        (0, 1),
        (2, 3),
        (3, 0),
        (0, 2),
        (2, 1),
        (1, 3),
    ];
    let words = [0x800001, 0xffffff, 0x123456, 0x876543];
    // Each family: encoding, first signed, second signed, accumulate, shift.
    let families = [
        (0x012780, true, false, false, false),
        (0x0127c0, false, false, false, false),
        (0x012680, true, false, true, false),
        (0x0126c0, false, false, true, false),
        (0x012480, true, true, true, true),
        (0x012580, true, false, true, true),
        (0x0125c0, false, false, true, true),
    ];
    for (base, signed_left, signed_right, accumulate, shift) in families {
        for (pair, (left, right)) in pairs.into_iter().enumerate() {
            for flags in 0..4 {
                let d = (flags >> 1) as usize;
                let opcode = base | ((pair as u32) & 15) | (flags << 4);
                let mut r = Rig::new(&[opcode]);
                r.cpu.x = [words[0], words[1]];
                r.cpu.y = [words[2], words[3]];
                let old = -0x123456789abci64;
                r.cpu.a[d] = old;
                r.cpu.sr = sr::C | sr::S;
                r.step().unwrap();
                let l = if signed_left {
                    word_fraction(words[left])
                } else {
                    i128::from(words[left])
                };
                let rr = if signed_right {
                    word_fraction(words[right])
                } else {
                    i128::from(words[right])
                };
                let product = l * rr * 2;
                let previous = if !accumulate {
                    0
                } else if shift {
                    i128::from(old).div_euclid(1 << 24)
                } else {
                    i128::from(old)
                };
                let exact = previous + if flags & 1 != 0 { -product } else { product };
                assert_arithmetic(&r.cpu, d, exact, sr::C | sr::S, false, opcode);
            }
        }
    }
}

#[test]
fn fft_scaling_flag_uses_the_bus_source_and_is_sticky() {
    // SR's S[1:0] table: no scaling tests bit 46 xor 45; down tests 47 xor
    // 46, up tests 45 xor 44. Use literal SR bits to check the mode mapping.
    for (mode, bit) in [(0, 46), (0x400, 47), (0x800, 45)] {
        for source in [0, 1] {
            let opcode = if source == 0 { 0x21c400 } else { 0x21e400 };
            let mut r = Rig::new(&[opcode, opcode]); // move a/b,x0
            r.cpu.sr = mode;
            r.cpu.a[source] = 1 << bit;
            r.step().unwrap();
            assert_ne!(r.cpu.sr & sr::S, 0);
            r.cpu.a = [0, 0];
            r.step().unwrap();
            assert_ne!(r.cpu.sr & sr::S, 0);
        }
    }
    let mut r = Rig::new(&[0x21c400]);
    r.cpu.a[1] = 1 << 46; // Growth in B does not affect a read of A.
    r.step().unwrap();
    assert_eq!(r.cpu.sr & sr::S, 0);
    let mut r = Rig::new(&[0x21c400]);
    r.cpu.a[0] = 1 << 48;
    r.step().unwrap();
    assert_ne!(r.cpu.sr & sr::L, 0);
    assert_eq!(r.cpu.sr & sr::S, 0);
}

#[test]
fn mcpx_cache_control_never_silently_executes_as_nop() {
    // These instructions hang on published MCPX probes. Until that device
    // state is modelled, diagnose them rather than fabricating progress.
    for opcode in [0x000001, 0x000002, 0x000003] {
        let mut r = Rig::new(&[opcode]);
        assert!(matches!(r.step(), Err(Error::Unimplemented { pc: 0, .. })));
        assert_eq!(r.cpu.instructions, 0);
        assert_eq!(r.cpu.pc, 0);
    }
}

fn snapshot_word(cpu: &Cpu, name: &str) -> u32 {
    match name {
        "pc" => cpu.pc,
        "sr" => cpu.sr,
        "omr" => cpu.omr,
        "la" => cpu.la,
        "lc" => cpu.lc,
        "sp" => cpu.sp,
        "ep" => cpu.ep,
        "sz" => cpu.sz,
        "sc" => cpu.sc,
        "vba" => cpu.vba,
        "x0" => cpu.x[0],
        "x1" => cpu.x[1],
        "y0" => cpu.y[0],
        "y1" => cpu.y[1],
        _ => {
            let bytes = name.as_bytes();
            assert_eq!(bytes.len(), 2, "unknown snapshot register {name}");
            let n = usize::from(bytes[1] - b'0');
            match bytes[0] {
                b'r' => cpu.r[n],
                b'n' => cpu.n[n],
                b'm' => cpu.m[n],
                b'a' | b'b' => {
                    ((cpu.a[usize::from(bytes[0] == b'b')] >> (n * 24)) as u32)
                        & if n == 2 { 0xff } else { 0xffffff }
                }
                _ => panic!("unknown snapshot register {name}"),
            }
        }
    }
}

fn seed_word(cpu: &mut Cpu, name: &str, word: u32) {
    match name {
        "pc" => cpu.pc = word,
        "sr" => cpu.sr = word,
        "omr" => cpu.omr = word,
        "la" => cpu.la = word,
        "lc" => cpu.lc = word,
        "sp" => cpu.sp = word,
        "ep" => cpu.ep = word,
        "sz" => cpu.sz = word,
        "sc" => cpu.sc = word,
        "vba" => cpu.vba = word,
        "x0" => cpu.x[0] = word,
        "x1" => cpu.x[1] = word,
        "y0" => cpu.y[0] = word,
        "y1" => cpu.y[1] = word,
        _ => {
            let bytes = name.as_bytes();
            assert_eq!(bytes.len(), 2, "unknown snapshot register {name}");
            let n = usize::from(bytes[1] - b'0');
            match bytes[0] {
                b'r' => cpu.r[n] = word,
                b'n' => cpu.n[n] = word,
                b'm' => cpu.m[n] = word,
                b'a' | b'b' => {
                    let d = usize::from(bytes[0] == b'b');
                    let mask = (if n == 2 { 0xff } else { 0xffffff }) << (n * 24);
                    let value = (cpu.a[d] & !mask) | (i64::from(word) << (n * 24));
                    cpu.a[d] = (value << 8) >> 8;
                }
                _ => panic!("unknown snapshot register {name}"),
            }
        }
    }
}

#[test]
fn arithmetic_matches_eleven_captured_mcpx_register_transitions() {
    captured_register_transitions(include_str!("common/dsp-b11-multiply.txt"), 11);
}

#[test]
fn shifts_match_seven_captured_mcpx_register_transitions() {
    captured_register_transitions(include_str!("common/dsp-b1-shifts.txt"), 7);
}

#[test]
fn parallel_moves_match_eleven_captured_mcpx_register_and_memory_transitions() {
    captured_register_transitions(include_str!("common/dsp-b2-moves.txt"), 11);
}

#[test]
fn shifted_arithmetic_and_normalization_match_eighteen_captured_mcpx_transitions() {
    captured_register_transitions(include_str!("common/dsp-alu-normalize.txt"), 18);
}

#[test]
fn divide_bit_fields_and_vsl_match_twelve_captured_mcpx_transitions() {
    captured_register_transitions(include_str!("common/dsp-bitfields-divide.txt"), 12);
}

fn seed_captured_memory(rig: &mut Rig, fields: std::str::SplitWhitespace<'_>) {
    for field in fields {
        let (key, value) = field.split_once('=').unwrap();
        let address = usize::from_str_radix(&key[2..], 16).unwrap();
        assert_eq!(key.as_bytes()[1], b'm');
        let words = match key.as_bytes()[0] {
            b'x' => &mut rig.x,
            b'y' => &mut rig.y,
            b'p' => &mut rig.p,
            _ => panic!("unknown memory key {key}"),
        };
        words[address] = u32::from_str_radix(value, 16).unwrap();
    }
}

fn captured_register_transitions(fixture: &str, expected_cases: usize) {
    let mut rig = Rig::new(&[]);
    let mut name = "";
    let mut start = 0;
    let mut end = 0;
    let mut budget = 0;
    let mut cases = 0;
    for line in fixture.lines() {
        let mut fields = line.split_whitespace();
        match fields.next() {
            None | Some("#") => continue,
            Some("case") => {
                name = fields.next().unwrap();
                start = u32::from_str_radix(fields.next().unwrap(), 16).unwrap();
                end = u32::from_str_radix(fields.next().unwrap(), 16).unwrap();
                budget = fields.next().unwrap().parse::<u64>().unwrap();
                rig = Rig::new(&vec![0; 4096]);
                cases += 1;
            }
            Some("initial") => {
                for field in fields {
                    let (register, word) = field.split_once('=').unwrap();
                    seed_word(
                        &mut rig.cpu,
                        register,
                        u32::from_str_radix(word, 16).unwrap(),
                    );
                }
                assert_eq!(rig.cpu.pc, start);
                assert_eq!(
                    rig.cpu.sp, 0,
                    "fixture case requires private stack state: {name}"
                );
            }
            Some("program") => {
                for (offset, word) in fields.enumerate() {
                    rig.p[start as usize + offset] = u32::from_str_radix(word, 16).unwrap();
                }
                while rig.cpu.pc != end && rig.cpu.instructions < budget {
                    rig.step().unwrap_or_else(|e| panic!("{name}: {e}"));
                }
                assert_eq!(rig.cpu.pc, end, "{name}: did not reach captured endpoint");
            }
            Some("initial_memory") => {
                rig.x.resize(0xc00, 0);
                rig.y.resize(0x800, 0);
                seed_captured_memory(&mut rig, fields);
            }
            Some("expected") => {
                for field in fields {
                    let (register, word) = field.split_once('=').unwrap();
                    assert_eq!(
                        snapshot_word(&rig.cpu, register),
                        u32::from_str_radix(word, 16).unwrap(),
                        "{name}: {register}"
                    );
                }
            }
            Some("expected_memory") => {
                let mut expected = Rig::new(&vec![0; 4096]);
                expected.x.resize(0xc00, 0);
                expected.y.resize(0x800, 0);
                seed_captured_memory(&mut expected, fields);
                for address in (0..0x400).chain(0x500..0xc00) {
                    assert_eq!(
                        rig.x[address], expected.x[address],
                        "{name}: X:{address:04x}"
                    );
                }
                assert_eq!(rig.y, expected.y, "{name}: Y memory");
                assert_eq!(
                    rig.p[0x7c0..0x800],
                    expected.p[0x7c0..0x800],
                    "{name}: P operand window"
                );
            }
            Some("end") => {}
            Some(other) => panic!("unknown fixture directive {other}"),
        }
    }
    assert_eq!(cases, expected_cases);
}

#[test]
fn arithmetic_saturation_limits_adds_to_48_bits_by_the_true_sign() {
    const MAX: i64 = (1 << 47) - 1;
    const MIN: i64 = -(1 << 47);
    const MAX56: i64 = (1 << 55) - 1;
    const MIN56: i64 = -(1 << 55);
    // ADD B,A (0x200010) with A and B as given: what A holds, and whether V
    // and L were set.
    for (a, b, saturated, limited) in [
        (MAX, 1, true, MAX),
        (MIN, -1, true, MIN),
        (MAX - 5, 5, false, MAX),
        (MIN + 5, -5, false, MIN),
        (1 << 47, 0, true, MAX),
        (-(1 << 47) - 1, 0, true, MIN),
        (MAX56, MAX56, true, MAX),
        (MIN56, MIN56, true, MIN),
        (3 << 24, 4 << 24, false, 7 << 24),
    ] {
        let mut r = Rig::new(&[0x200010]);
        r.cpu.sr |= sr::SM;
        r.cpu.a = [a, b];
        r.step().unwrap();
        assert_eq!(r.cpu.a[0], limited, "{a:x} + {b:x}");
        assert_eq!(r.cpu.sr & (sr::V | sr::L), if saturated { sr::V | sr::L } else { 0 });
        assert_eq!(r.cpu.sr & sr::N != 0, limited < 0);
        assert_eq!(r.cpu.sr & sr::E, 0, "an extension byte is never in use after a limit");
    }
    // Without SM the sum is kept to 56 bits: it wraps and sets V and L, and
    // 2^47 is an ordinary result that uses the extension byte.
    let mut r = Rig::new(&[0x200010]);
    r.cpu.a = [MAX56, MAX56];
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], -2);
    assert_eq!(r.cpu.sr & (sr::V | sr::L), sr::V | sr::L);
    let mut r = Rig::new(&[0x200010]);
    r.cpu.a = [MAX, 1];
    r.step().unwrap();
    assert_eq!(r.cpu.a[0], 1 << 47);
    assert_eq!(r.cpu.sr & (sr::V | sr::L | sr::E), sr::E);
}

#[test]
fn arithmetic_saturation_limits_a_mac_and_keeps_the_limit_flag() {
    // MAC (flags 2) of 0.5 * 0.5 = 2^45 onto an accumulator near the 48-bit top.
    for (before, expected, saturated) in [
        ((1i64 << 47) - 101, (1i64 << 47) - 1, true),
        ((1i64 << 47) - (1 << 45) - 1, (1i64 << 47) - 1, false),
        (-(1i64 << 47), -(1i64 << 47) + (1 << 45), false),
    ] {
        let mut r = Rig::new(&[0x200080 | 2]);
        r.cpu.sr |= sr::SM;
        r.cpu.x = [0x400000; 2];
        r.cpu.y = [0x400000; 2];
        r.cpu.a[0] = before;
        r.step().unwrap();
        assert_eq!(r.cpu.a[0], expected, "{before:x}");
        assert_eq!(r.cpu.sr & (sr::V | sr::L), if saturated { sr::V | sr::L } else { 0 });
    }
    // L is sticky: a later in-range result leaves it set, V follows the result.
    let mut r = Rig::new(&[0x200010, 0x200013]);
    r.cpu.sr |= sr::SM;
    r.cpu.a = [(1 << 47) - 1, 1];
    r.step().unwrap();
    assert_eq!(r.cpu.sr & (sr::V | sr::L), sr::V | sr::L);
    r.step().unwrap();
    assert_eq!(r.cpu.sr & (sr::V | sr::L), sr::L);
    assert_eq!(r.cpu.a[0], 0);
}

#[test]
fn arithmetic_saturation_runs_other_operations_while_results_fit_in_48_bits() {
    // ASL A, TST A, NEG A, CMP B,A, RND A, DEC A and CMP #11,A have no
    // published saturation rule: inside 48 bits they are the same with or
    // without the mode, outside it they stop instead of guessing.
    let opcodes = [0x200032, 0x200003, 0x200036, 0x200005, 0x200011, 0x00000a, 0x014b85];
    for opcode in opcodes {
        let mut plain = Rig::new(&[opcode]);
        let mut mode = Rig::new(&[opcode]);
        mode.cpu.sr |= sr::SM;
        for r in [&mut plain, &mut mode] {
            r.cpu.a = [3 << 24, 1 << 24];
            r.step().unwrap();
        }
        assert_eq!(mode.cpu.a, plain.cpu.a, "{opcode:x}");
        assert_eq!(mode.cpu.sr & !sr::SM, plain.cpu.sr, "{opcode:x}");
    }
    // A result outside 48 bits: 2^46 doubled, -2^47 negated, 2^47 - 1 less -2^46.
    for (opcode, a, b) in [
        (0x200032, 1i64 << 46, 0),
        (0x200036, -(1i64 << 47), 0),
        (0x200005, (1i64 << 47) - 1, -(1i64 << 46)),
    ] {
        let mut r = Rig::new(&[opcode]);
        r.cpu.sr |= sr::SM;
        r.cpu.a = [a, b];
        assert!(matches!(r.step(), Err(Error::Unimplemented { pc: 0, .. })), "{opcode:x}");
    }
    // An accumulator already using its extension byte stops them before they run.
    for opcode in opcodes {
        let mut r = Rig::new(&[opcode]);
        r.cpu.sr |= sr::SM;
        r.cpu.a = [1 << 47, 0];
        assert!(matches!(r.step(), Err(Error::Unimplemented { pc: 0, .. })), "{opcode:x}");
        assert_eq!(r.cpu.instructions, 0);
    }
    // CLR, ADD, a logical operation and a move run whatever A and B hold.
    let mut r = Rig::new(&[0x200013, 0x200018, 0x200046, 0x000000]);
    r.cpu.sr |= sr::SM;
    r.cpu.a = [1 << 50, 1 << 50];
    for _ in 0..4 {
        r.step().unwrap();
    }
}

#[test]
fn lua_loads_the_updated_address_and_leaves_the_register_alone() {
    // LUA (r5+24),r0: the displacement is linear and r5 is not updated.
    let mut r = Rig::new(&[0x040d80]);
    r.cpu.r[5] = 0x80;
    r.step().unwrap();
    assert_eq!((r.cpu.r[0], r.cpu.r[5]), (0x98, 0x80));
    // LUA (r2+-3),n2 (displacement -3 is 0x7d), wrapping below zero to 24 bits.
    let mut r = Rig::new(&[0x043ada, 0x043ada]);
    r.cpu.r[2] = 0x10;
    r.step().unwrap();
    assert_eq!((r.cpu.n[2], r.cpu.r[2]), (0x0d, 0x10));
    r.cpu.r[2] = 1;
    r.step().unwrap();
    assert_eq!(r.cpu.n[2], 0xff_fffe);
    // LUA (r1)+n1,r2 and LUA (r3)-,r4 with linear modifiers.
    let mut r = Rig::new(&[0x044912, 0x045314]);
    r.cpu.r[1] = 0x20;
    r.cpu.n[1] = 5;
    r.cpu.r[3] = 0x40;
    r.cpu.m = [0xff_ffff; 8];
    r.step().unwrap();
    r.step().unwrap();
    assert_eq!((r.cpu.r[2], r.cpu.r[1]), (0x25, 0x20));
    assert_eq!((r.cpu.r[4], r.cpu.r[3]), (0x3f, 0x40));
    // LUA (r0)+,r1 with a modulo-4 buffer wraps from 3 to 0.
    let mut r = Rig::new(&[0x045811]);
    r.cpu.r[0] = 3;
    r.cpu.m[0] = 3;
    r.step().unwrap();
    assert_eq!((r.cpu.r[1], r.cpu.r[0]), (0, 3));
}

#[test]
fn stack_extension_runs_like_the_hardware_stack_until_the_first_spill() {
    use xbox::dsp56300::omr;
    // JSR 0 over and over: each call pushes one entry (the return address and
    // SR). With OMR.SEN the first 14 pushes are the ordinary stack's; the 15th
    // would copy the oldest entry out to memory at EP, which stops the run.
    let mut r = Rig::new(&[0x0bf080, 0]);
    r.cpu.omr |= omr::SEN;
    r.cpu.ep = 0xbe0;
    r.cpu.sz = 0x20;
    for depth in 1..=14 {
        r.step().unwrap();
        assert_eq!(r.cpu.sp, depth);
    }
    assert!(matches!(r.step(), Err(Error::Unimplemented { pc: 0, .. })));
    assert_eq!(r.cpu.sp, 14);
    assert_eq!(r.cpu.instructions, 14);
    // Without the extension 15 entries fit and the 16th overflows.
    let mut r = Rig::new(&[0x0bf080, 0]);
    for _ in 0..15 {
        r.step().unwrap();
    }
    assert!(matches!(r.step(), Err(Error::StackOverflow { pc: 0 })));
}

#[test]
fn tcc_transfers_when_its_condition_holds_and_changes_no_flags() {
    // TLT X0,A (0x029040): A takes X0 if N xor V.
    for (flags, takes) in [(sr::N, true), (sr::V, true), (0, false), (sr::N | sr::V, false)] {
        let mut r = Rig::new(&[0x029040]);
        r.cpu.sr |= flags;
        let before = r.cpu.sr;
        r.cpu.a[0] = 5 << 24;
        r.cpu.x[0] = 0x123456;
        r.step().unwrap();
        assert_eq!(r.cpu.a[0], if takes { 0x123456 << 24 } else { 5 << 24 });
        assert_eq!(r.cpu.sr, before);
    }
    // TCC R1,R2 (0x020902): R2 takes R1 while C is clear.
    for (carry, takes) in [(0, true), (sr::C, false)] {
        let mut r = Rig::new(&[0x020902]);
        r.cpu.sr |= carry;
        r.cpu.r[1] = 0x77;
        r.cpu.r[2] = 0x11;
        r.step().unwrap();
        assert_eq!(r.cpu.r[2], if takes { 0x77 } else { 0x11 });
    }
    // TGE X0,B R3,R4 (0x03134c): both transfers or neither; B takes the sign
    // extended X0 and the other accumulator and R3 stay.
    for (flags, takes) in [(0, true), (sr::N, false)] {
        let mut r = Rig::new(&[0x03134c]);
        r.cpu.sr |= flags;
        r.cpu.a = [9 << 24, 3 << 24];
        r.cpu.x[0] = 0x800000;
        r.cpu.r[3] = 0x40;
        r.cpu.r[4] = 0x20;
        r.step().unwrap();
        assert_eq!(r.cpu.a[1], if takes { -(1i64 << 47) } else { 3 << 24 });
        assert_eq!(r.cpu.a[0], 9 << 24);
        assert_eq!(r.cpu.r[4], if takes { 0x40 } else { 0x20 });
        assert_eq!(r.cpu.r[3], 0x40);
    }
}

#[test]
fn changed_program_words_and_extension_fetch_faults_are_visible_on_reexecution() {
    let mut r = Rig::new(&[0x44f400, 0x123456]);
    r.step().unwrap();
    assert_eq!(r.cpu.x[0], 0x123456);
    r.cpu.pc = 0;
    r.p[1] = 0x76abcd;
    r.step().unwrap();
    assert_eq!(r.cpu.x[0], 0x76abcd);
    r.cpu.pc = 0;
    r.p.pop();
    assert!(matches!(r.step(), Err(Error::Bus { space: Space::P, address: 1, .. })));
    r.cpu.pc = 0;
    r.p[0] = 0x248000;
    r.step().unwrap();
    assert_eq!(r.cpu.x[0], 0x800000);
    assert_eq!(r.cpu.pc, 1);
}
