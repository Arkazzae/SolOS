use ps2::vu::{Vu, VuError};
const NOP: u32 = 0x2ff;
const LOWER_NOP: u32 = 0x8000_033c;
const ONE: u32 = 0x3f80_0000;
fn bits(v: [u32; 4]) -> u128 {
    v.iter()
        .enumerate()
        .fold(0, |a, (i, v)| a | (u128::from(*v) << (i * 32)))
}
fn words(v: u128) -> [u32; 4] {
    std::array::from_fn(|i| (v >> (i * 32)) as u32)
}
fn floats(v: [f32; 4]) -> u128 {
    bits(v.map(f32::to_bits))
}
fn upper(op: u32, fd: u32, fs: u32, ft: u32, mask: u32) -> u32 {
    (mask << 21) | (ft << 16) | (fs << 11) | (fd << 6) | op
}
fn special(op: u32, fs: u32, ft: u32, mask: u32) -> u32 {
    upper(0x3c | (op & 3), op >> 2, fs, ft, mask)
}
fn macro_op(w: u32) -> u32 {
    0x4a00_0000 | w
}
fn lower(op: u32, is: u32, it: u32, imm: i32, mask: u32) -> u32 {
    (op << 25) | (mask << 21) | (it << 16) | (is << 11) | (imm as u32 & 0x7ff)
}
fn lower_special(op: u32, fs: u32, ft: u32, mask: u32) -> u32 {
    0x8000_0000 | special(op, fs, ft, mask)
}
fn program(pairs: &[(u32, u32)]) -> Vec<u8> {
    pairs
        .iter()
        .flat_map(|(u, l)| l.to_le_bytes().into_iter().chain(u.to_le_bytes()))
        .collect()
}
fn one_pair(v: &mut Vu, upper: u32, lower: u32, data: &mut [u8]) {
    if v.running() {
        v.reset_execution();
    }
    v.start_micro(0).unwrap();
    v.step_micro(&program(&[(upper, lower)]), data).unwrap();
}

#[test]
fn captured_game_sub_and_hardwired_zero() {
    let mut v = Vu::new(0);
    v.vf[0] = u128::MAX;
    v.execute_macro(0x4be0_012c).unwrap(); // Maximo/ZoE startup: VSUB.xyzw vf04,vf00,vf00.
    assert_eq!(v.vector(4), 0);
    assert_eq!(v.vector(0), u128::from(ONE) << 96);
    assert_eq!(v.control(17), 0);
    v.advance(3);
    assert_eq!(v.control(17), 15);
    assert_eq!(v.control(16), 0x41);
}

#[test]
fn masked_broadcast_accumulator_and_multiply_add() {
    let mut v = Vu::new(0);
    v.set_vector(1, floats([2., 3., 4., 5.]));
    v.set_vector(2, floats([10., 20., 30., 40.]));
    v.set_vector(3, floats([-1.; 4]));
    v.execute_macro(macro_op(upper(1, 3, 1, 2, 10))).unwrap(); // add y broadcast, xz.
    assert_eq!(v.vector(3), floats([22., -1., 24., -1.]));
    v.execute_macro(macro_op(special(0x2a, 1, 2, 15))).unwrap(); // mula
    assert_eq!(v.acc, [20., 60., 120., 200.].map(f32::to_bits));
    let e = v.execute_macro(macro_op(upper(0x29, 4, 1, 2, 15))).unwrap();
    assert_eq!(e.cycles, 1); // ACC bypasses the FMAC register hazard checks.
    assert_eq!(v.vector(4), floats([40., 120., 240., 400.]));
}

#[test]
fn scalar_and_broadcast_multiply_match_vector_lanes_with_aliased_ft() {
    // All four flags occur across the lanes. FT supplies a broadcast and
    // receives the result, so every lane must read the pre-issue value.
    let ft = [0.5f32, 2., -1., -2.].map(f32::to_bits);
    for (op, factor) in [
        (0x18, ft[0]),
        (0x19, ft[1]),
        (0x1a, ft[2]),
        (0x1b, ft[3]),
        (0x1c, ft[0]), // Q
        (0x1e, ft[1]), // I
    ] {
        for mask in 0..16 {
            let mut actual = Vu::new(1);
            actual.set_vector(1, bits([0x7fff_ffff, 0x0080_0000, 0x8000_0000, ONE]));
            actual.set_vector(2, bits(ft));
            actual.vi[22] = ft[0];
            actual.vi[21] = ft[1];
            let mut expected = actual.clone();
            expected.set_vector(3, bits([factor; 4]));
            one_pair(&mut actual, upper(op, 2, 1, 2, mask), LOWER_NOP, &mut []);
            one_pair(
                &mut expected,
                upper(0x2a, 2, 1, 3, mask),
                LOWER_NOP,
                &mut [],
            );
            actual.advance(3);
            expected.advance(3);
            assert_eq!(actual.vector(2), expected.vector(2));
            assert_eq!(actual.control(17), expected.control(17));
            assert_eq!(actual.control(16), expected.control(16));
        }
    }
}

#[test]
fn cross_product_preserves_w() {
    let mut v = Vu::new(0);
    v.set_vector(1, floats([1., 2., 3., 4.]));
    v.set_vector(2, floats([4., 5., 6., 7.]));
    v.set_vector(3, floats([0., 0., 0., 99.]));
    v.acc[3] = 123;
    v.execute_macro(macro_op(special(0x2e, 1, 2, 15))).unwrap();
    v.execute_macro(macro_op(upper(0x2e, 3, 1, 2, 15))).unwrap();
    assert_eq!(v.vector(3), floats([-3., 6., -3., 99.]));
    assert_eq!(v.acc[3], 123);
}

#[test]
fn raw_moves_conversions_and_signed_integer_saturation() {
    let mut v = Vu::new(0);
    v.set_vector(1, bits([16, (-32i32) as u32, i32::MAX as u32, 0]));
    v.execute_macro(macro_op(special(0x11, 1, 2, 15))).unwrap();
    assert_eq!(v.vector(2), floats([1., -2., 134217720., 0.]));
    v.set_vector(
        3,
        bits([0x7fff_ffff, 0xffff_ffff, 0x007f_ffff, (-1.75f32).to_bits()]),
    );
    v.execute_macro(macro_op(special(0x14, 3, 4, 15))).unwrap();
    assert_eq!(
        words(v.vector(4)),
        [0x7fff_ffff, 0x8000_0000, 0, 0xffff_ffff]
    );
    v.execute_macro(macro_op(special(0x31, 3, 5, 15))).unwrap();
    assert_eq!(
        words(v.vector(5)),
        [0xffff_ffff, 0x007f_ffff, (-1.75f32).to_bits(), 0x7fff_ffff]
    );
}

#[test]
fn mac_status_delay_underflow_overflow_and_inactive_lane_clear() {
    let mut v = Vu::new(0);
    v.set_vector(1, bits([0x7fff_ffff, 0x0080_0000, 0x8000_0000, ONE]));
    v.set_vector(2, bits([2f32.to_bits(), 0.5f32.to_bits(), ONE, ONE]));
    v.execute_macro(macro_op(upper(0x2a, 3, 1, 2, 15))).unwrap();
    assert_eq!(words(v.vector(3)), [0x7fff_ffff, 0, 0x8000_0000, ONE]);
    v.advance(3);
    assert_eq!(v.control(17), 0x8426); // O.x U.y S.z Z.yz.
    assert_eq!(v.control(16) & 0x3cf, 0x3cf);
    v.execute_macro(macro_op(upper(0x28, 4, 0, 0, 1))).unwrap();
    v.advance(3);
    assert_eq!(v.control(17), 0);
    assert_eq!(v.control(16) & 15, 0);
    assert_eq!(v.control(16) & 0x3c0, 0x3c0);
}

#[test]
fn max_min_use_extended_exponent_and_preserve_flags() {
    let mut v = Vu::new(0);
    v.set_control(16, 0xfff).unwrap();
    v.set_vector(1, bits([0x7fff_ffff, 0xffff_ffff, 0x8000_0000, 0]));
    v.set_vector(2, bits([0x7f7f_ffff, 0xff7f_ffff, 0, 0x8000_0000]));
    v.execute_macro(macro_op(upper(0x2b, 3, 1, 2, 15))).unwrap();
    assert_eq!(words(v.vector(3)), [0x7fff_ffff, 0xff7f_ffff, 0, 0]);
    v.execute_macro(macro_op(upper(0x2f, 4, 1, 2, 15))).unwrap();
    assert_eq!(
        words(v.vector(4)),
        [0x7f7f_ffff, 0xffff_ffff, 0x8000_0000, 0x8000_0000]
    );
    v.advance(8);
    assert_eq!(v.control(16), 0xfff);
}

#[test]
fn div_waitq_and_exception_flags() {
    let mut v = Vu::new(0);
    v.vi[22] = 123;
    v.set_vector(1, floats([6., 0., 0., 0.]));
    v.set_vector(2, floats([2., 0., 0., 0.]));
    v.execute_macro(macro_op(special(0x38, 1, 2, 0))).unwrap();
    assert_eq!(v.control(22), 123);
    let wait = v.execute_macro(macro_op(special(0x3b, 0, 0, 0))).unwrap();
    assert_eq!(wait.cycles, 7);
    assert_eq!(v.control(22), 3f32.to_bits());
    v.execute_macro(macro_op(special(0x38, 1, 0, 0))).unwrap();
    v.execute_macro(macro_op(special(0x3b, 0, 0, 0))).unwrap();
    assert_eq!(v.control(22), 0x7fff_ffff);
    assert_eq!(v.control(16) & 0x820, 0x820);
}

#[test]
fn q_writeback_precedes_simultaneous_fsset_when_advancing_multiple_cycles() {
    for (issue, expected) in [(2, 0x820), (3, 0x20), (4, 0x20)] {
        let mut v = Vu::new(1);
        v.set_vector(1, floats([1.; 4]));
        let mut data = vec![0; 0x4000];
        let code = program(&[
            (NOP, lower_special(0x38, 1, 0, 0)), // DIV by zero, ready at 7
            (NOP, lower(0x15, 0, 0, 0, 0)),      // FSSET 0, ready at issue + 4
        ]);
        v.start_micro(0).unwrap();
        v.step_micro(&code, &mut data).unwrap();
        v.advance(issue - 1);
        v.step_micro(&code, &mut data).unwrap();
        let mut single = v.clone();
        v.advance(10);
        for _ in 0..10 {
            single.advance(1);
        }
        assert_eq!(v, single);
        assert_eq!(v.control(16), expected);
    }
}

#[test]
fn rsqrt_zero_divisor_saturates_and_negative_sqrt_is_absolute() {
    let mut v = Vu::new(0);
    v.set_vector(1, bits([0x8000_0000, 0, 0, 0]));
    v.execute_macro(macro_op(special(0x3a, 1, 0, 0))).unwrap();
    let e = v.execute_macro(macro_op(special(0x3b, 0, 0, 0))).unwrap();
    assert_eq!(e.cycles, 13);
    assert_eq!(v.control(22), 0xffff_ffff);
    assert_eq!(v.control(16) & 0xc30, 0x410);
    v.set_vector(2, floats([-4., 0., 0., 0.]));
    v.execute_macro(macro_op(special(0x39, 0, 2, 0))).unwrap();
    v.execute_macro(macro_op(special(0x3b, 0, 0, 0))).unwrap();
    assert_eq!(v.control(22), 2f32.to_bits());
    assert_eq!(v.control(16) & 0x30, 0x10);
}

#[test]
fn random_generator_is_deterministic_and_transfer_is_raw() {
    let mut v = Vu::new(0);
    v.set_vector(1, bits([0xdead_beef, 0, 0, 0]));
    v.execute_macro(macro_op(special(0x42, 1, 0, 0))).unwrap();
    v.execute_macro(macro_op(special(0x40, 0, 2, 15))).unwrap();
    assert_eq!(words(v.vector(2)), [0x3fdb_7dde; 4]);
    v.execute_macro(macro_op(special(0x3c, 1, 3, 0))).unwrap();
    assert_eq!(v.control(3), 0xbeef);
    v.execute_macro(macro_op(special(0x3d, 3, 4, 15))).unwrap();
    assert_eq!(words(v.vector(4)), [0xffff_beef; 4]);
}

#[test]
fn immediate_load_is_after_upper_and_e_has_one_pair_delay() {
    let mut v = Vu::new(1);
    v.vi[21] = 2f32.to_bits();
    v.set_vector(1, floats([1.; 4]));
    let code = program(&[
        (upper(0x22, 2, 1, 0, 15) | 0x8000_0000, 3f32.to_bits()),
        (upper(0x22, 3, 1, 0, 15) | 0x4000_0000, LOWER_NOP),
        (upper(0x22, 4, 1, 0, 15), LOWER_NOP),
        (upper(0x22, 5, 1, 0, 15), LOWER_NOP),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vector(2), floats([3.; 4]));
    v.step_micro(&code, &mut []).unwrap();
    assert!(v.running());
    assert_eq!(v.vector(3), floats([4.; 4]));
    let e = v.step_micro(&code, &mut []).unwrap();
    assert!(e.stopped);
    assert!(!v.running());
    assert_eq!(v.vector(4), floats([4.; 4]));
    assert_eq!(v.vector(5), 0);
}

#[test]
fn paired_store_reads_old_vf_and_upper_wins_a_same_register_write() {
    let mut v = Vu::new(1);
    let mut data = vec![0; 0x4000];
    v.set_vector(1, floats([2.; 4]));
    v.set_vector(2, floats([10.; 4]));
    one_pair(
        &mut v,
        upper(0x28, 1, 1, 2, 15),
        lower(1, 1, 0, 0, 15),
        &mut data,
    );
    assert_eq!(&data[..16], &floats([2.; 4]).to_le_bytes());
    assert_eq!(v.vector(1), floats([12.; 4]));
    v.reset_execution();
    v.vi[1] = 7;
    one_pair(
        &mut v,
        upper(0x28, 3, 0, 0, 15),
        lower_special(0x34, 1, 3, 15),
        &mut data,
    );
    assert_eq!(v.vi[1], 7);
    assert_eq!(v.vector(3), floats([0., 0., 0., 2.]));
}

#[test]
fn memory_masks_postincrement_predecrement_and_vi_zero() {
    let mut v = Vu::new(1);
    let mut data = vec![0xaa; 0x4000];
    v.vi[1] = 1;
    v.set_vector(2, bits([1, 2, 3, 4]));
    v.execute_macro_with_data(macro_op(special(0x35, 2, 1, 10)), &mut data)
        .unwrap();
    assert_eq!(v.vi[1], 2);
    assert_eq!(&data[16..20], &1u32.to_le_bytes());
    assert_eq!(&data[20..24], &[0xaa; 4]);
    v.execute_macro_with_data(macro_op(special(0x36, 1, 3, 15)), &mut data)
        .unwrap();
    assert_eq!(v.vi[1], 1);
    assert_eq!(words(v.vector(3)), [1, 0xaaaa_aaaa, 3, 0xaaaa_aaaa]);
    data[0x3ff0..0x4000].copy_from_slice(&bits([11, 12, 13, 14]).to_le_bytes());
    v.execute_macro_with_data(macro_op(special(0x36, 0, 4, 15)), &mut data)
        .unwrap();
    assert_eq!(words(v.vector(4)), [11, 12, 13, 14]);
    assert_eq!(v.control(0), 0);
}

#[test]
fn integer_branch_delay_link_and_old_vi_forwarding() {
    let mut v = Vu::new(1);
    v.vi[1] = 3;
    let code = program(&[
        (NOP, 0x8000_0000 | upper(0x32, 1, 1, 1, 0)), // iaddi vi1,vi1,1
        (NOP, lower(0x21, 0, 2, 2, 0)),               // BAL vi2 -> pair4
        (NOP, 0x8000_0000 | upper(0x32, 7, 0, 3, 0)),
        (NOP, 0x8000_0000 | upper(0x32, 9, 0, 3, 0)),
        (NOP | 0x4000_0000, LOWER_NOP),
        (NOP, LOWER_NOP),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[1], 4);
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[2], 3);
    assert_eq!(v.pc(), 16);
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[3], 7);
    assert_eq!(v.pc(), 32);
    let mut v = Vu::new(1);
    v.vi[1] = 1;
    let code = program(&[
        (NOP, 0x8000_0000 | upper(0x32, 31, 1, 1, 0)),
        (NOP, lower(0x29, 1, 0, 2, 0)),
        (NOP, LOWER_NOP),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[1], 0);
    v.step_micro(&code, &mut []).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.pc(), 32); // IBNE sees pre-IADDI value 1, not the new zero.
}

#[test]
fn vu1_branch_in_delay_slot_rolls_back_both_pipelines() {
    let mut v = Vu::new(1);
    let mut data = vec![0; 0x4000];
    let code = program(&[
        (NOP, lower(0x20, 0, 0, 2, 0)),
        (upper(0x28, 1, 0, 0, 15), lower(0x21, 0, 2, 1, 0)),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut data).unwrap();
    let before = v.clone();
    assert_eq!(
        v.step_micro(&code, &mut data),
        Err(VuError::BranchInDelaySlot { pc: 8 })
    );
    assert_eq!(v, before);
}

#[test]
fn clip_history_and_flag_queries_have_pipeline_latency() {
    let mut v = Vu::new(1);
    v.set_vector(1, floats([2., -3., 0., 0.]));
    v.set_vector(2, floats([0., 0., 0., 1.]));
    let code = program(&[
        (special(0x1f, 1, 2, 0), LOWER_NOP),
        (NOP, LOWER_NOP),
        (NOP, LOWER_NOP),
        (NOP, LOWER_NOP),
        (NOP, lower(0x1c, 0, 3, 0, 0)),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.control(18), 0);
    for _ in 0..3 {
        v.step_micro(&code, &mut []).unwrap();
    }
    assert_eq!(v.control(18), 9);
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[3], 9);
}

#[test]
fn efu_waitp_is_real_and_vu0_rejects_efu() {
    let mut v = Vu::new(1);
    v.set_vector(1, floats([3., 4., 0., 0.]));
    v.vi[23] = 99;
    let code = program(&[
        (NOP, lower_special(0x72, 1, 0, 0)),
        (NOP, lower_special(0x7b, 0, 0, 0)),
        (NOP, lower_special(0x64, 0, 2, 15)),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[23], 99);
    let e = v.step_micro(&code, &mut []).unwrap();
    assert_eq!(e.cycles, 17);
    assert_eq!(v.vi[23], 5f32.to_bits());
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vector(2), floats([5.; 4]));
    let mut v = Vu::new(0);
    v.start_micro(0).unwrap();
    let before = v.clone();
    assert!(matches!(
        v.step_micro(&code, &mut []),
        Err(VuError::UnsupportedInstruction { .. })
    ));
    assert_eq!(v, before);
}

#[test]
fn vu1_failed_lower_does_not_retire_upper_dependencies() {
    let mut v = Vu::new(1);
    v.set_vector(1, floats([2.; 4]));
    let code = program(&[
        (upper(0x28, 2, 1, 1, 15), LOWER_NOP),
        (upper(0x28, 3, 2, 1, 15), 0xfe00_0000),
    ]);
    let mut data = vec![0x55; 0x4000];
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut data).unwrap();
    let before = v.clone();
    assert!(v.step_micro(&code, &mut data).is_err());
    assert_eq!(v, before);
    assert_eq!(data, vec![0x55; 0x4000]);
}

#[test]
fn vu1_lower_store_reads_before_parallel_upper_write() {
    let mut v = Vu::new(1);
    let old = floats([2., 3., 4., 5.]);
    v.set_vector(1, old);
    let mut data = vec![0; 0x4000];
    one_pair(
        &mut v,
        upper(0x28, 1, 1, 1, 15),
        lower(1, 1, 0, -1, 15),
        &mut data,
    );
    assert_eq!(v.vector(1), floats([4., 6., 8., 10.]));
    assert_eq!(&data[0x3ff0..], &old.to_le_bytes());
}

#[test]
fn vu1_quad_transfers_match_checked_memory_for_all_lane_masks() {
    // A shorter data slice forces checked addressing. Use identical in-range
    // addresses and compare all pipeline state, including VF dependencies.
    for mask in 0..16 {
        let code = program(&[
            (NOP, lower(0, 3, 5, -1, mask)),
            (upper(0x28, 5, 5, 5, 15), lower(1, 5, 4, 1, mask)),
            (NOP, lower(0, 4, 0, 1, mask)),
            (NOP, lower(1, 0, 4, 2, mask)),
        ]);
        let mut fast = Vu::new(1);
        fast.vi[3] = 1;
        fast.vi[4] = 7;
        fast.set_vector(5, floats([1.; 4]));
        fast.start_micro(0).unwrap();
        let mut checked = fast.clone();
        let mut data = vec![0xaa; 0x4000];
        data[..16].copy_from_slice(&floats([2., 3., 4., 5.]).to_le_bytes());
        let mut short = data[..0x100].to_vec();
        for _ in 0..4 {
            let got = fast.step_micro(&code, &mut data).unwrap();
            let expected = checked.step_micro(&code, &mut short).unwrap();
            assert_eq!(got, expected);
            assert_eq!(fast, checked);
            assert_eq!(&data[..short.len()], short.as_slice());
        }
    }
}

#[test]
fn rejected_macro_does_not_retire_pending_flags_or_change_the_peer() {
    let mut vu = Vu::new(0);
    let mut peer = Vu::new(1);
    let add = macro_op(upper(0x28, 1, 0, 0, 15));
    vu.execute_macro(add).unwrap();
    peer.execute_macro(add).unwrap();
    let before = vu.clone();
    let other = peer.clone();
    // A valid instruction consuming vf1 would stall and retire flags.
    // The reserved upper opcode must fail before any such wait.
    let bad = macro_op(special(0x2b, 1, 2, 15));
    assert!(
        vu.execute_macro_with_peer(bad, &mut [], Some(&mut peer))
            .is_err()
    );
    assert_eq!(vu, before);
    assert_eq!(peer, other);
    let consume = macro_op(upper(0x2a, 2, 1, 1, 15));
    let effect = vu
        .execute_macro_with_peer(consume, &mut [], Some(&mut peer))
        .unwrap();
    assert_eq!(effect.cycles, 4);
    assert_eq!(vu.control(17), 14);
    assert_eq!(peer, other);
}

#[test]
fn faults_preserve_state_and_do_not_touch_data() {
    let mut v = Vu::new(0);
    v.set_vector(1, floats([2.; 4]));
    let before = v.clone();
    assert_eq!(
        v.execute_macro(macro_op(special(0x34, 0, 2, 15))),
        Err(VuError::DataRequired)
    );
    assert_eq!(v, before);
    assert!(v.execute_macro(macro_op(0x33)).is_err());
    assert_eq!(v, before);
    let code = program(&[(upper(0x28, 2, 1, 1, 15), 0xfe00_0000)]);
    v.start_micro(0).unwrap();
    let before = v.clone();
    let mut data = vec![0xaa; 0x1000];
    assert!(v.step_micro(&code, &mut data).is_err());
    assert_eq!(v, before);
    assert_eq!(data, vec![0xaa; 0x1000]);
    v.reset_execution();
    v.vi[1] = 0x400;
    v.start_micro(0).unwrap();
    let before = v.clone();
    let code = program(&[(upper(0x28, 2, 1, 1, 15), lower(0, 1, 3, 0, 15))]);
    assert!(matches!(
        v.step_micro(&code, &mut data),
        Err(VuError::PeerRegisterWindow { .. })
    ));
    assert_eq!(v, before);
}

#[test]
fn vu0_peer_register_window_reads_and_writes_vu1_vf_and_vi() {
    let mut vu0 = Vu::new(0);
    let mut vu1 = Vu::new(1);
    let mut data = vec![0u8; 0x1000];

    // 1. Read VU1 TPC (VI[26]) from VU0: address 0x43a0 (qword 0x43a).
    vu1.start_micro(0x120).unwrap();
    assert_eq!(vu1.control(26), 0x120 / 8);
    vu0.vi[1] = 0x43a;
    // Lower instruction 0x81e1_0b7c: LQD.xyzw vf01, (vi01++) -> subop 0x34
    // op=0x3c, subop=0x34, rt=1, is=1
    let lqd = 0x4a00_0000 | (31 << 21) | (1 << 16) | (1 << 11) | (13 << 6) | 0x3c;
    vu0.execute_macro_with_peer(lqd, &mut data, Some(&mut vu1))
        .unwrap();
    assert_eq!(words(vu0.vector(1))[0], 0x120 / 8);

    // 2. Write to VU1 VF05 from VU0: address 0x4050 (qword 0x405).
    vu0.set_vector(2, floats([11., 22., 33., 44.]));
    vu0.vi[1] = 0x405;
    // Lower instruction SQ.xyzw vf02, 0(vi01) -> primary 1, fs=2 (source vf), it=1 (base vi)
    let sq = lower(1, 2, 1, 0, 15);
    one_pair_with_peer(
        &mut vu0,
        upper(0x2ff, 0, 0, 0, 0),
        sq,
        &mut data,
        Some(&mut vu1),
    );
    assert_eq!(vu1.vector(5), floats([11., 22., 33., 44.]));

    // 3. Write to VU1 VI04 from VU0: address 0x4240 (qword 0x424).
    vu0.vi[2] = 0x1234;
    vu0.vi[1] = 0x424;
    // Primary 5 ISW.x vi02, 0(vi01)
    let isw = lower(5, 1, 2, 0, 8);
    one_pair_with_peer(
        &mut vu0,
        upper(0x2ff, 0, 0, 0, 0),
        isw,
        &mut data,
        Some(&mut vu1),
    );
    assert_eq!(vu1.control(4), 0x1234);
}

fn one_pair_with_peer(v: &mut Vu, upper: u32, lower: u32, data: &mut [u8], peer: Option<&mut Vu>) {
    if v.running() {
        v.reset_execution();
    }
    v.start_micro(0).unwrap();
    v.step_micro_with_peer(&program(&[(upper, lower)]), data, peer)
        .unwrap();
}

#[test]
fn micro_call_and_control_pc_are_in_instruction_units() {
    let mut v = Vu::new(0);
    v.execute_macro(macro_op(0x38 | (7 << 6))).unwrap();
    assert!(v.running());
    assert_eq!(v.pc(), 56);
    assert_eq!(v.control(26), 7);
    assert_eq!(v.execute_macro(macro_op(NOP)), Err(VuError::Busy));
    v.reset_execution();
    v.vi[27] = 13;
    v.execute_macro(macro_op(0x39)).unwrap();
    assert_eq!(v.pc(), 104);
}

#[test]
fn vif_pointer_moves_and_debug_interrupts() {
    let mut v = Vu::new(1);
    v.set_vif_pointers(47, 12);
    v.set_control(28, 0x400).unwrap();
    let code = program(&[
        (NOP, lower_special(0x68, 0, 1, 0)),
        (NOP | (1 << 28), lower_special(0x69, 0, 2, 0)),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[1], 47);
    let e = v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.vi[2], 12);
    assert!(e.interrupt && e.stopped);
}

#[test]
fn synthetic_microprogram_emits_a_gif_packet_via_xgkick() {
    let mut v = Vu::new(1);
    let mut data = vec![0; 0x4000];
    // A+D GIFtag: one loop, EOP, one register descriptor (A+D=0xe).
    let tag = (1u128 << 15) | 1 | (1u128 << 60) | (0xeu128 << 64);
    data[..16].copy_from_slice(&tag.to_le_bytes());
    v.set_vector(2, bits([0x0000_0006, 0, 0x00, 0])); // PRIM register, raw A+D payload.
    v.vi[1] = 4;
    v.vi[2] = 5;
    v.vi[3] = 4;
    let code = program(&[
        (NOP, lower(0, 0, 1, 0, 15)),
        (NOP, lower(1, 2, 2, 0, 15)),
        (NOP, LOWER_NOP),
        (NOP, LOWER_NOP),
        (NOP, lower(1, 1, 1, 0, 15)),
        (NOP | 0x4000_0000, lower_special(0x6c, 3, 0, 0)),
        (NOP, LOWER_NOP),
    ]);
    v.start_micro(0).unwrap();
    let mut kick = None;
    for _ in 0..7 {
        let e = v.step_micro(&code, &mut data).unwrap();
        kick = kick.or(e.xgkick);
    }
    assert_eq!(kick, Some(64));
    assert!(!v.running());
    assert_eq!(u128::from_le_bytes(data[64..80].try_into().unwrap()), tag);
    assert_eq!(
        u128::from_le_bytes(data[80..96].try_into().unwrap()),
        v.vector(2)
    );
    let mut gs = ps2::gs::Gs::new();
    for qword in data[64..96].chunks_exact(16) {
        gs.push_gif(u128::from_le_bytes(qword.try_into().unwrap()))
            .unwrap();
    }
    assert_eq!(gs.register(0), Some(6));
}

#[test]
fn captured_ilw_and_ilwr_lane_decoder_for_every_mask() {
    // Hardware captures, including the surprising .yz/.xyzw/mask0 -> W:
    // https://github.com/PCSX2/pcsx2/issues/14919
    const EXPECTED: [u32; 16] = [
        44, 44, 33, 33, 22, 22, 44, 44, 11, 11, 33, 33, 22, 22, 44, 44,
    ];
    let mut data = vec![0; 0x4000];
    data[..16].copy_from_slice(&bits([11, 22, 33, 44]).to_le_bytes());
    for mask in 0..16 {
        let mut v = Vu::new(1);
        one_pair(&mut v, NOP, lower(4, 0, 1, 0, mask), &mut data);
        assert_eq!(v.vi[1], EXPECTED[mask as usize], "ILW mask{mask}");
        v.reset_execution();
        v.execute_macro_with_data(macro_op(special(0x3e, 0, 2, mask)), &mut data)
            .unwrap();
        assert_eq!(v.vi[2], EXPECTED[mask as usize], "ILWR mask{mask}");
    }
}

#[test]
fn hazards_track_each_lane_and_mr32_rotates_its_read_mask() {
    let mut v = Vu::new(0);
    v.set_vector(1, floats([1., 2., 3., 4.]));
    v.execute_macro(macro_op(upper(0x28, 1, 1, 0, 4))).unwrap(); // write Y only.
    let e = v.execute_macro(macro_op(special(0x30, 1, 2, 8))).unwrap(); // read X only.
    assert_eq!(e.cycles, 1);
    let e = v.execute_macro(macro_op(special(0x31, 1, 3, 8))).unwrap(); // read Y -> write X.
    assert_eq!(e.cycles, 3);
    assert_eq!(words(v.vector(3))[0], 2f32.to_bits());
}

#[test]
fn ilw_branch_stalls_but_flag_query_vi_write_uses_ordinary_bypass() {
    let mut v = Vu::new(1);
    let mut data = vec![0; 0x4000];
    data[..4].copy_from_slice(&1u32.to_le_bytes());
    let code = program(&[
        (NOP, lower(4, 0, 1, 0, 8)),
        (NOP, lower(0x29, 1, 0, 2, 0)),
        (NOP, LOWER_NOP),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut data).unwrap();
    let e = v.step_micro(&code, &mut data).unwrap();
    assert_eq!(e.cycles, 4);
    v.step_micro(&code, &mut data).unwrap();
    assert_eq!(v.pc(), 32);
    let mut v = Vu::new(1);
    v.set_control(18, 1).unwrap();
    let code = program(&[
        (NOP, lower(0x12, 0, 0, 1, 0)),
        (NOP, lower(0x29, 1, 0, 2, 0)),
        (NOP, LOWER_NOP),
    ]);
    v.start_micro(0).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    v.step_micro(&code, &mut []).unwrap();
    assert_eq!(v.pc(), 32);
}

#[test]
fn zero_destination_lqi_updates_address_without_reading_memory() {
    let mut v = Vu::new(0);
    v.vi[1] = 0x400;
    v.execute_macro(macro_op(special(0x34, 1, 0, 15))).unwrap();
    assert_eq!(v.vi[1], 0x401);
    assert_eq!(v.vector(0), u128::from(ONE) << 96);
}

#[test]
fn sqrt_negative_zero_sets_invalid_and_rsqrt_ignores_denominator_sign() {
    let mut v = Vu::new(0);
    v.set_vector(1, bits([0x8000_0000, 0, 0, 0]));
    v.execute_macro(macro_op(special(0x39, 0, 1, 0))).unwrap();
    v.execute_macro(macro_op(special(0x3b, 0, 0, 0))).unwrap();
    assert_eq!(v.vi[22], 0);
    assert_eq!(v.vi[16] & 0x30, 0x10);
    v.set_vector(2, floats([2., 0., 0., 0.]));
    v.execute_macro(macro_op(special(0x3a, 2, 1, 0))).unwrap();
    v.execute_macro(macro_op(special(0x3b, 0, 0, 0))).unwrap();
    assert_eq!(v.vi[22], 0x7fff_ffff);
    assert_eq!(v.vi[16] & 0x30, 0x30);
}

#[test]
fn integer_fmac_uses_the_captured_asymmetric_multiplier_and_guard_bits() {
    // The same EE FMAC array is used by VU, including ft-dependent loss in
    // Booth columns. These vectors distinguish it from host f32 multiplication.
    let mut v = Vu::new(0);
    v.set_vector(
        1,
        bits([0x3f80_0000, 0x3f80_0001, 0x0080_0003, 0x3f80_0000]),
    );
    v.set_vector(
        2,
        bits([0x3fff_ffff, 0x3f7f_fffe, 0x8080_0000, 0x3380_0000]),
    );
    v.execute_macro(macro_op(upper(0x2a, 3, 1, 2, 8))).unwrap();
    assert_eq!(words(v.vector(3))[0], 0x3fff_fffe);
    v.execute_macro(macro_op(upper(0x2a, 4, 2, 1, 8))).unwrap();
    assert_eq!(words(v.vector(4))[0], 0x3fff_ffff);
    v.acc = [0xbf80_0000; 4];
    v.execute_macro(macro_op(upper(0x29, 5, 1, 2, 4))).unwrap();
    assert_eq!(words(v.vector(5))[1], 0xb380_0000);
    v.execute_macro(macro_op(upper(0x28, 6, 1, 2, 2))).unwrap();
    assert_eq!(words(v.vector(6))[2], 0x0040_0000);
    v.execute_macro(macro_op(upper(0x2c, 7, 1, 2, 1))).unwrap();
    assert_eq!(words(v.vector(7))[3], 0x3f7f_ffff);
}

#[test]
fn vf_hazards_follow_both_pipelines_and_expire_per_lane() {
    // At cycle 0, the upper writes vf31.x and LQ writes vf16.w. At
    // cycle 1 the upper writes vf31.y. A read of X or W waits until
    // cycle 4, while a read of both X and Y must wait until cycle 5.
    let mut data = vec![0; 0x4000];
    for (reg, mask, delay) in [(31, 8, 2), (31, 12, 3), (16, 1, 2), (16, 2, 0)] {
        let code = program(&[
            (upper(0x28, 31, 0, 0, 8), lower(0, 0, 16, 0, 1)),
            (upper(0x28, 31, 0, 0, 4), LOWER_NOP),
            (upper(0x28, 3, reg, 0, mask), LOWER_NOP),
        ]);
        for elapsed in [0, 1, 2, 3, 4, 17] {
            let mut v = Vu::new(1);
            v.start_micro(0).unwrap();
            v.step_micro(&code, &mut data).unwrap();
            v.step_micro(&code, &mut data).unwrap();
            v.advance(elapsed);
            let e = v.step_micro(&code, &mut data).unwrap();
            assert_eq!(e.cycles, 1 + (delay as u32).saturating_sub(elapsed));
        }
    }
}

#[test]
fn vu1_redecodes_each_half_of_an_overwritten_pair() {
    let mut bus = ps2::Memory::new();
    let code = 0x1100_8000;
    bus.write_u128(0x1100_c000, floats([2., 3., 4., 5.]))
        .unwrap();
    bus.write_u128(0x1100_fff0, floats([6., 7., 8., 9.]))
        .unwrap();
    bus.write_u32(code + 4, NOP | (1 << 30)).unwrap();
    bus.write_u32(code + 8, LOWER_NOP).unwrap();
    bus.write_u32(code + 12, NOP).unwrap();
    for (offset, expected) in [(0, 2.), (-1, 6.)] {
        bus.write_u32(code, lower(0, 0, 1, offset, 15)).unwrap();
        bus.vu[1].start_micro(0).unwrap();
        bus.advance(12);
        assert!(bus.device_error.is_none());
        assert_eq!(words(bus.vu[1].vector(1))[0], f32::to_bits(expected));
    }
    // A write to the high word introduces a destination conflict. The LQ
    // from the last quadword must now be suppressed.
    bus.write_u32(code + 4, upper(0x2c, 1, 0, 0, 15) | (1 << 30))
        .unwrap();
    bus.vu[1].start_micro(0).unwrap();
    bus.advance(12);
    assert!(bus.device_error.is_none());
    assert_eq!(bus.vu[1].vector(1), 0);
    bus.write_u32(code, 0xfe00_0000).unwrap();
    bus.vu[1].start_micro(0).unwrap();
    let before = bus.vu[1].clone();
    bus.advance(1);
    assert!(bus.device_error.is_some());
    assert_eq!(bus.vu[1], before);
}
