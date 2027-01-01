// x87 arithmetic in Ext80 and its decoding: expected values are exact
// integer computations (significand * 2^power), not host floats.
use xbox::cpu::{CF, Cpu, CpuError, EAX, PF, StepOutcome, ZF};
use xbox::fpu::{self, Control, DE, Ext80, IE, PE, Precision, Rounding, ZE};
use xbox::memory::Memory;

fn control(precision: Precision, rounding: Rounding) -> Control {
    Control {
        precision,
        rounding,
        exception_mask: 0x3f,
    }
}

const PC64: Control = Control {
    precision: Precision::Extended64,
    rounding: Rounding::NearestEven,
    exception_mask: 0x3f,
};

fn ext(sign_exponent: u16, significand: u64) -> Ext80 {
    Ext80 {
        sign_exponent,
        significand,
    }
}

fn int(value: i64) -> Ext80 {
    Ext80::from_i64(value)
}

#[test]
fn addition_rounds_once_at_the_precision_control() {
    let r = int(1).add(int(2), false, PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (int(3), 0));
    // 1 + 2^-63 fits 64 bits exactly but not 53.
    let tiny = ext(0x3fff - 63, 1 << 63);
    let r = int(1).add(tiny, false, PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (ext(0x3fff, (1 << 63) | 1), 0));
    let r = int(1)
        .add(
            tiny,
            false,
            control(Precision::Double53, Rounding::NearestEven),
        )
        .unwrap();
    assert_eq!((r.value, r.exceptions, r.rounded_up), (int(1), PE, false));
    let r = int(1)
        .add(tiny, false, control(Precision::Double53, Rounding::Up))
        .unwrap();
    assert_eq!(
        (r.value, r.exceptions, r.rounded_up),
        (ext(0x3fff, (1 << 63) | (1 << 11)), PE, true)
    );
    // An addend 2^-200 below: only its sticky bit reaches the sum.
    let r = int(1).add(ext(0x3fff - 200, 1 << 63), true, PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (int(1), PE));
    let r = int(1)
        .add(
            ext(0x3fff - 200, 1 << 63),
            true,
            control(Precision::Extended64, Rounding::Zero),
        )
        .unwrap();
    assert_eq!(r.value, ext(0x3ffe, u64::MAX));
}

#[test]
fn exact_zeros_take_their_sign_from_the_rounding_mode() {
    assert_eq!(
        int(5).add(int(5), true, PC64).unwrap().value,
        Ext80::zero(false)
    );
    let down = control(Precision::Extended64, Rounding::Down);
    assert_eq!(
        int(5).add(int(5), true, down).unwrap().value,
        Ext80::zero(true)
    );
    let r = Ext80::zero(true)
        .add(Ext80::zero(true), false, PC64)
        .unwrap();
    assert_eq!(r.value, Ext80::zero(true));
    let r = Ext80::infinity(false)
        .add(Ext80::infinity(false), true, PC64)
        .unwrap();
    assert_eq!((r.value, r.exceptions), (Ext80::INDEFINITE, IE));
}

#[test]
fn division_and_square_root_round_their_exact_results() {
    let r = int(1).div(int(3), PC64).unwrap();
    assert_eq!(
        (r.value, r.exceptions, r.rounded_up),
        (ext(0x3ffd, 0xaaaa_aaaa_aaaa_aaab), PE, true)
    );
    let r = int(2)
        .div(int(3), control(Precision::Double53, Rounding::NearestEven))
        .unwrap();
    assert_eq!(r.value, ext(0x3ffe, 0xaaaa_aaaa_aaaa_a800));
    let r = int(-12).div(int(4), PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (int(-3), 0));
    let r = int(1).div(Ext80::zero(false), PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (Ext80::infinity(false), ZE));
    let r = Ext80::zero(false).div(Ext80::zero(true), PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (Ext80::INDEFINITE, IE));
    let r = int(4).sqrt(PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (int(2), 0));
    let r = int(2).sqrt(PC64).unwrap();
    assert_eq!(
        (r.value, r.exceptions, r.rounded_up),
        (ext(0x3fff, 0xb504_f333_f9de_6484), PE, false)
    );
    let r = int(-1).sqrt(PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (Ext80::INDEFINITE, IE));
    assert_eq!(
        Ext80::zero(true).sqrt(PC64).unwrap().value,
        Ext80::zero(true)
    );
    // A denormal operand is reported before computing, and faults if unmasked.
    let denormal = ext(0, 1 << 40);
    assert_eq!(denormal.sqrt(PC64).unwrap().exceptions & DE, DE);
    let strict = Control {
        exception_mask: 0x3f & !DE,
        ..PC64
    };
    assert!(denormal.sqrt(strict).is_err());
}

#[test]
fn compares_order_signed_values_and_treat_nans_as_unordered() {
    use std::cmp::Ordering::*;
    assert_eq!(int(1).compare(int(2), true), Ok((Some(Less), 0)));
    assert_eq!(
        int(-1).compare(Ext80::zero(false), true),
        Ok((Some(Less), 0))
    );
    assert_eq!(int(-3).compare(int(-2), true), Ok((Some(Less), 0)));
    assert_eq!(
        Ext80::zero(true).compare(Ext80::zero(false), true),
        Ok((Some(Equal), 0))
    );
    assert_eq!(
        Ext80::infinity(false).compare(int(7), true),
        Ok((Some(Greater), 0))
    );
    let nan = ext(0x7fff, 0xc000_0000_0000_0000);
    assert_eq!(int(1).compare(nan, true), Ok((None, IE)));
    assert_eq!(int(1).compare(nan, false), Ok((None, 0)));
    assert_eq!(
        int(1).compare(ext(0x7fff, 0x8000_0000_0000_0001), false),
        Ok((None, IE))
    );
}

#[test]
fn integral_rounding_and_integer_stores_follow_rc() {
    let two_and_half = ext(0x4000, 0xa000_0000_0000_0000);
    for (rounding, expected) in [
        (Rounding::NearestEven, 2),
        (Rounding::Down, 2),
        (Rounding::Up, 3),
        (Rounding::Zero, 2),
    ] {
        let c = control(Precision::Extended64, rounding);
        assert_eq!(
            two_and_half.round_to_integral(c).unwrap().value,
            int(expected)
        );
        assert_eq!(two_and_half.to_integer(32, c).unwrap().value, expected);
    }
    let r = ext(0xc000, 0xa000_0000_0000_0000)
        .round_to_integral(control(Precision::Extended64, Rounding::Down));
    assert_eq!(r.unwrap().value, int(-3));
    assert_eq!(
        ext(0x3ffd, 0xcccc_cccc_cccc_cccd)
            .round_to_integral(PC64)
            .unwrap()
            .value,
        Ext80::zero(false)
    );
    let r = int(32768).to_integer(16, PC64).unwrap();
    assert_eq!((r.value, r.exceptions), (-32768, IE));
    assert_eq!(
        int(-32768).to_integer(16, PC64).unwrap(),
        fpu::Outcome {
            value: -32768,
            exceptions: 0,
            rounded_up: false
        }
    );
    assert_eq!(int(i64::MIN).to_integer(64, PC64).unwrap().value, i64::MIN);
    assert_eq!(
        int(10_000_000_000).to_integer(32, PC64).unwrap().exceptions,
        IE
    );
    assert_eq!(
        Ext80::INDEFINITE.to_integer(64, PC64).unwrap().value,
        i64::MIN
    );
}

#[test]
fn scale_extract_and_remainders_are_exact() {
    let r = ext(0x3fff, 0xc000_0000_0000_0000)
        .scale(int(3), PC64)
        .unwrap();
    assert_eq!(r.value, int(12));
    let minus_2_7 = ext(0xc000, 0xaccc_cccc_cccc_cccd);
    assert_eq!(
        int(1).scale(minus_2_7, PC64).unwrap().value,
        ext(0x3ffd, 1 << 63)
    );
    let (exponent, significand) = int(12).extract(PC64).unwrap();
    assert_eq!(
        (exponent.value, significand),
        (int(3), ext(0x3fff, 0xc000_0000_0000_0000))
    );
    let r = int(7).remainder(int(3), false, PC64).unwrap();
    assert_eq!((r.value.value, r.quotient, r.complete), (int(1), 2, true));
    let r = int(-7).remainder(int(3), false, PC64).unwrap();
    assert_eq!((r.value.value, r.quotient), (int(-1), 2));
    let r = int(7).remainder(int(4), true, PC64).unwrap();
    assert_eq!((r.value.value, r.quotient), (int(-1), 2));
    // |a| in (b/2, b): FPREM1 still rounds the quotient to 1.
    let r = int(3).remainder(int(4), true, PC64).unwrap();
    assert_eq!((r.value.value, r.quotient), (int(-1), 1));
    let r = int(2).remainder(int(4), true, PC64).unwrap();
    assert_eq!((r.value.value, r.quotient), (int(2), 0));
    // 2^100 by 3: partial steps until complete; 2^100 = 1 (mod 3).
    let mut value = ext(0x3fff + 100, 1 << 63);
    let mut steps = 0;
    loop {
        let r = value.remainder(int(3), false, PC64).unwrap();
        value = r.value.value;
        steps += 1;
        if r.complete {
            break;
        }
    }
    assert_eq!((value, steps), (int(1), 2));
}

#[test]
fn constants_round_by_rc() {
    assert_eq!(
        Ext80::constant(3, Rounding::NearestEven),
        ext(0x4000, 0xc90f_daa2_2168_c235)
    );
    assert_eq!(
        Ext80::constant(3, Rounding::Down),
        ext(0x4000, 0xc90f_daa2_2168_c234)
    );
    assert_eq!(
        Ext80::constant(1, Rounding::Up),
        ext(0x4000, 0xd49a_784b_cd1b_8aff)
    );
    assert_eq!(
        Ext80::constant(1, Rounding::NearestEven),
        ext(0x4000, 0xd49a_784b_cd1b_8afe)
    );
    assert_eq!(Ext80::constant(6, Rounding::Up), Ext80::zero(false));
}

fn machine(code: &[u8]) -> (Cpu, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 0x4000).unwrap();
    memory.write_bytes(0x1000, code).unwrap();
    (Cpu::new(0x1000, 0x5000), memory)
}

fn run(cpu: &mut Cpu, memory: &mut Memory, limit: usize) {
    for _ in 0..limit {
        if cpu.step(memory).unwrap() == StepOutcome::Halted {
            return;
        }
    }
    panic!("did not halt in {limit} steps");
}

fn st(cpu: &Cpu, index: usize) -> Ext80 {
    cpu.st[((usize::from(cpu.fsw >> 11) & 7) + index) & 7]
}

#[test]
fn integer_loads_arithmetic_and_rounded_integer_store() {
    // fild [0x3000] (7); fidiv word [0x3004] (2); fistp [0x3008]; fld1; fld1; faddp; fstp [0x300c]
    let (mut cpu, mut memory) = machine(&[
        0xdb, 0x05, 0, 0x30, 0, 0, 0xde, 0x35, 4, 0x30, 0, 0, 0xdb, 0x1d, 8, 0x30, 0, 0, 0xd9,
        0xe8, 0xd9, 0xe8, 0xde, 0xc1, 0xd9, 0x1d, 0x0c, 0x30, 0, 0, 0xf4,
    ]);
    memory.write32(0x3000, 7).unwrap();
    memory.write16(0x3004, 2).unwrap();
    run(&mut cpu, &mut memory, 10);
    assert_eq!(memory.read32(0x3008), Ok(4)); // 3.5 to even
    assert_eq!(memory.read32(0x300c), Ok(2.0f32.to_bits()));
    assert_eq!(cpu.ftw, 0xffff);
}

#[test]
fn reversed_register_forms_subtract_the_other_way() {
    // fild 10; fild 3 (ST0=3, ST1=10); fsub st0,st1 → -7; then DC E1: st1 = st0 - st1 = -17
    let (mut cpu, mut memory) = machine(&[
        0xdb, 0x05, 0, 0x30, 0, 0, 0xdb, 0x05, 4, 0x30, 0, 0, 0xd8, 0xe1, 0xdc, 0xe1, 0xf4,
    ]);
    memory.write32(0x3000, 10).unwrap();
    memory.write32(0x3004, 3).unwrap();
    run(&mut cpu, &mut memory, 6);
    assert_eq!(st(&cpu, 0), int(-7));
    assert_eq!(st(&cpu, 1), int(-17));
}

#[test]
fn compares_set_condition_codes_or_eflags() {
    // fild 1; fild 2 (ST0=2, ST1=1); fcom st1; fnstsw ax; fucomi st0,st1; fcomip st0,st1
    let (mut cpu, mut memory) = machine(&[
        0xdb, 0x05, 0, 0x30, 0, 0, 0xdb, 0x05, 4, 0x30, 0, 0, 0xd8, 0xd1, 0xdf, 0xe0, 0xdb, 0xe9,
        0xdf, 0xf1, 0xf4,
    ]);
    memory.write32(0x3000, 1).unwrap();
    memory.write32(0x3004, 2).unwrap();
    run(&mut cpu, &mut memory, 8);
    // Greater: C0 = C2 = C3 = 0; ZF = PF = CF = 0; one pop left ST0 = 1.
    assert_eq!(cpu.regs[EAX] & 0x4500, 0);
    assert_eq!(cpu.eflags & (ZF | PF | CF), 0);
    assert_eq!(st(&cpu, 0), int(1));
    // fldz; fcomip with an empty ST1 after... compare equal values instead.
    let (mut cpu, mut memory) = machine(&[0xd9, 0xe8, 0xd9, 0xe8, 0xdf, 0xf1, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.eflags & (ZF | PF | CF), ZF);
}

#[test]
fn exchange_sign_operations_and_conditional_move() {
    // fild 5; fild 9; fxch st1; fchs; fabs... then fcmovb st0,st1 with CF set
    let (mut cpu, mut memory) = machine(&[
        0xdb, 0x05, 0, 0x30, 0, 0, 0xdb, 0x05, 4, 0x30, 0, 0, 0xd9, 0xc9, 0xd9, 0xe0, 0xf9, 0xda,
        0xc1, 0xf4,
    ]);
    memory.write32(0x3000, 5).unwrap();
    memory.write32(0x3004, 9).unwrap();
    run(&mut cpu, &mut memory, 8);
    // After fxch: ST0=5, ST1=9; fchs: ST0=-5; stc; fcmovb copies ST1.
    assert_eq!(st(&cpu, 0), int(9));
    assert_eq!(st(&cpu, 1), int(9));
    let (mut cpu, mut memory) = machine(&[0xdb, 0x05, 0, 0x30, 0, 0, 0xd9, 0xe1, 0xf4]);
    memory.write32(0x3000, (-4i32) as u32).unwrap();
    run(&mut cpu, &mut memory, 3);
    assert_eq!(st(&cpu, 0), int(4));
}

#[test]
fn environment_and_full_state_round_trip() {
    // fld1; fnsave [0x3000]; (now empty) frstor [0x3000]; fnstenv [0x3100]
    let (mut cpu, mut memory) = machine(&[
        0xd9, 0xe8, 0xdd, 0x35, 0, 0x30, 0, 0, 0xdd, 0x25, 0, 0x30, 0, 0, 0xd9, 0x35, 0, 0x31, 0,
        0, 0xf4,
    ]);
    cpu.step(&mut memory).unwrap();
    let saved = cpu;
    cpu.step(&mut memory).unwrap();
    assert_eq!((cpu.fcw, cpu.ftw), (0x037f, 0xffff));
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        (cpu.fcw, cpu.fsw, cpu.ftw),
        (saved.fcw, saved.fsw, saved.ftw)
    );
    assert_eq!(st(&cpu, 0), Ext80::ONE);
    cpu.fcw = 0x027f & !1;
    cpu.step(&mut memory).unwrap();
    assert_eq!(memory.read32(0x3100), Ok(0xffff_0000 | 0x027e));
    // FNSTENV masks every exception afterwards.
    assert_eq!(cpu.fcw, 0x027f);
}

#[test]
fn remainder_loop_rounding_control_square_root_and_extended_memory() {
    // fild 3; fild 100; fprem → 1 (ST0), C3 set (q = 33 = 0b100001: C0=0 C3=0 C1=1)
    let (mut cpu, mut memory) = machine(&[
        0xdb, 0x05, 0, 0x30, 0, 0, 0xdb, 0x05, 4, 0x30, 0, 0, 0xd9, 0xf8, 0xf4,
    ]);
    memory.write32(0x3000, 3).unwrap();
    memory.write32(0x3004, 100).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(st(&cpu, 0), int(1));
    assert_eq!(cpu.fsw & 0x4700, 0x200);
    // fldcw [0x3000] (round up); fld m80 [0x3010] (2.5); frndint; fsqrt? → sqrt(3); fstp m80 [0x3020]
    let (mut cpu, mut memory) = machine(&[
        0xd9, 0x2d, 0, 0x30, 0, 0, 0xdb, 0x2d, 0x10, 0x30, 0, 0, 0xd9, 0xfc, 0xd9, 0xfa, 0xdb,
        0x3d, 0x20, 0x30, 0, 0, 0xf4,
    ]);
    memory.write16(0x3000, 0x0b7f).unwrap();
    memory
        .write_bytes(0x3010, &[0, 0, 0, 0, 0, 0, 0, 0xa0, 0, 0x40])
        .unwrap();
    run(&mut cpu, &mut memory, 8);
    let mut bytes = [0; 10];
    memory.read_bytes(0x3020, &mut bytes).unwrap();
    // sqrt(3) rounded up at 64 bits: 0xddb3d742c265539d|..., the next bits non-zero.
    assert_eq!(
        u64::from_le_bytes(bytes[..8].try_into().unwrap()),
        0xddb3_d742_c265_539e
    );
    assert_eq!(u16::from_le_bytes([bytes[8], bytes[9]]), 0x3fff);
    assert_eq!(cpu.ftw, 0xffff);
}

#[test]
fn reserved_and_unimplemented_encodings_stop_without_changes() {
    for code in [
        &[0xd9, 0xd9][..],
        &[0xdf, 0x25, 0, 0x30, 0, 0][..],
        &[0xdb, 0x0d, 0, 0x30, 0, 0][..],
    ] {
        let (mut cpu, mut memory) = machine(code);
        let before = cpu;
        assert!(matches!(
            cpu.step(&mut memory),
            Err(CpuError::Unsupported { .. })
        ));
        assert_eq!(cpu, before);
    }
}

/// Runs `code` (x87 loads, one transcendental, stores to 0x3100.. as
/// doubles) and returns the stored doubles' bits.
fn doubles(code: &[u8], count: usize) -> (Cpu, Vec<u64>) {
    let (mut cpu, mut memory) = machine(code);
    memory.write_bytes(0x3000, &0.5f64.to_le_bytes()).unwrap();
    run(&mut cpu, &mut memory, 20);
    let mut out = Vec::new();
    for n in 0..count as u32 {
        let mut bytes = [0; 8];
        memory.read_bytes(0x3100 + n * 8, &mut bytes).unwrap();
        out.push(u64::from_le_bytes(bytes));
    }
    (cpu, out)
}

const FSTP_3100: [u8; 6] = [0xdd, 0x1d, 0, 0x31, 0, 0];
const FSTP_3108: [u8; 6] = [0xdd, 0x1d, 8, 0x31, 0, 0];

#[test]
fn tangent_pushes_one_and_sine_cosine_come_from_one_reduction() {
    // fld1; fptan; fstp [0x3100] (the pushed 1.0); fstp [0x3108] (tan 1)
    let code = [
        &[0xd9, 0xe8, 0xd9, 0xf2][..],
        &FSTP_3100,
        &FSTP_3108,
        &[0xf4],
    ]
    .concat();
    let (cpu, out) = doubles(&code, 2);
    assert_eq!(out, [1f64.to_bits(), 0x3ff8_eb24_5cbe_e3a6]);
    assert_eq!(cpu.fsw & 0x400, 0);
    // fld qword [0x3000] (0.5); fsincos; fstp cos; fstp sin
    let code = [
        &[0xdd, 0x05, 0, 0x30, 0, 0, 0xd9, 0xfb][..],
        &FSTP_3100,
        &FSTP_3108,
        &[0xf4],
    ]
    .concat();
    let (_, out) = doubles(&code, 2);
    assert_eq!(out, [0x3fec_1528_065b_7d50, 0x3fde_aee8_744b_05f0]);
}

#[test]
fn arctangent_logarithm_and_power_of_two() {
    // fld1; fld1; fpatan → atan2(1, 1)
    let code = [
        &[0xd9, 0xe8, 0xd9, 0xe8, 0xd9, 0xf3][..],
        &FSTP_3100,
        &[0xf4],
    ]
    .concat();
    let (cpu, out) = doubles(&code, 1);
    assert_eq!(out[0], 0x3fe9_21fb_5444_2d18);
    assert_eq!(cpu.ftw, 0xffff);
    // fild 3 (y); fild 8 (x); fyl2x → 3 log2 8 = 9
    let (mut cpu, mut memory) = machine(&[
        0xdb, 0x05, 0, 0x30, 0, 0, 0xdb, 0x05, 4, 0x30, 0, 0, 0xd9, 0xf1, 0xf4,
    ]);
    memory.write32(0x3000, 3).unwrap();
    memory.write32(0x3004, 8).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(st(&cpu, 0), int(9));
    // fld qword 0.5; f2xm1 → sqrt(2) - 1 within one ulp of the true value
    let code = [
        &[0xdd, 0x05, 0, 0x30, 0, 0, 0xd9, 0xf0][..],
        &FSTP_3100,
        &[0xf4],
    ]
    .concat();
    let (_, out) = doubles(&code, 1);
    assert!(out[0].abs_diff(0x3fda_8279_99fc_ef33) <= 1, "{:#x}", out[0]);
}

#[test]
fn out_of_range_operands_set_c2_and_stay() {
    // fld m80 2^63; fsin → C2 set, ST(0) unchanged
    let (mut cpu, mut memory) = machine(&[0xdb, 0x2d, 0x10, 0x30, 0, 0, 0xd9, 0xfe, 0xf4]);
    memory
        .write_bytes(0x3010, &[0, 0, 0, 0, 0, 0, 0, 0x80, 0x3e, 0x40])
        .unwrap();
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.fsw & 0x400, 0x400);
    assert_eq!(st(&cpu, 0), ext(0x403e, 1 << 63));
    // fldz; fcos → exactly 1, C2 clear
    let (mut cpu, mut memory) = machine(&[0xd9, 0xee, 0xd9, 0xff, 0xf4]);
    run(&mut cpu, &mut memory, 3);
    assert_eq!((st(&cpu, 0), cpu.fsw & 0x400), (Ext80::ONE, 0));
}
