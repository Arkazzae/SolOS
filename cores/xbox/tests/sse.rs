// SSE1 single precision: lane results and MXCSR flags worked from IEEE 754
// and the Intel SDM's x86-specific rules, and the CPU's decoding of them.
use xbox::cpu::{CF, Cpu, CpuError, EAX, PF, StepOutcome, ZF};
use xbox::memory::Memory;
use xbox::sse::{self, Arith, DE, IE, OE, PE, QNAN_INDEFINITE, UE, ZE};

const ONE: u32 = 0x3f80_0000;
const TWO: u32 = 0x4000_0000;
const HALF: u32 = 0x3f00_0000;
const MASKED: u32 = 0x1f80;
const FTZ_MASKED: u32 = 0x9f80;

fn f(x: f32) -> u32 {
    x.to_bits()
}

#[test]
fn exact_and_rounded_results_report_precision_only_when_rounded() {
    assert_eq!(sse::arith(Arith::Add, ONE, TWO, MASKED), (f(3.0), 0));
    assert_eq!(
        sse::arith(Arith::Div, ONE, f(3.0), MASKED),
        (0x3eaa_aaab, PE)
    );
    assert_eq!(sse::arith(Arith::Mul, f(1.5), f(1.5), MASKED), (f(2.25), 0));
    // 2^24 + 1 is not a float: the sum rounds to even.
    assert_eq!(
        sse::arith(Arith::Add, f(16_777_216.0), ONE, MASKED),
        (f(16_777_216.0), PE)
    );
    // A huge and a tiny addend: the f64 sum alone would look exact.
    assert_eq!(
        sse::arith(Arith::Add, f(1e30), f(1e-30), MASKED),
        (f(1e30), PE)
    );
    assert_eq!(sse::arith(Arith::Sub, f(0.75), f(0.25), MASKED), (HALF, 0));
}

#[test]
fn overflow_underflow_and_flush_to_zero() {
    let max = 0x7f7f_ffff;
    assert_eq!(
        sse::arith(Arith::Mul, max, TWO, MASKED),
        (0x7f80_0000, OE | PE)
    );
    // An exactly representable denormal result is not an underflow when masked.
    assert_eq!(
        sse::arith(Arith::Mul, 0x0080_0000, HALF, MASKED),
        (0x0040_0000, 0)
    );
    // A rounded denormal is.
    assert_eq!(
        sse::arith(Arith::Mul, 0x0080_0001, HALF, MASKED),
        (0x0040_0000, UE | PE)
    );
    // Flush-to-zero turns any tiny result into a signed zero.
    assert_eq!(
        sse::arith(Arith::Mul, 0x0080_0000, HALF, FTZ_MASKED),
        (0, UE | PE)
    );
    assert_eq!(
        sse::arith(Arith::Mul, 0x8080_0000, HALF, FTZ_MASKED),
        (0x8000_0000, UE | PE)
    );
    // A denormal input is reported as such.
    assert_eq!(sse::arith(Arith::Add, 1, 0, MASKED), (1, DE));
    // Unmasked underflow reports even an exact tiny result.
    assert_eq!(
        sse::arith(Arith::Mul, 0x0080_0000, HALF, MASKED & !(UE << 7)),
        (0x0040_0000, UE)
    );
}

#[test]
fn nans_propagate_the_first_nan_source_quieted_and_invalid_gives_the_indefinite() {
    assert_eq!(
        sse::arith(Arith::Add, 0x7fc0_0001, ONE, MASKED),
        (0x7fc0_0001, 0)
    );
    assert_eq!(
        sse::arith(Arith::Add, ONE, 0x7f80_0001, MASKED),
        (0x7fc0_0001, IE)
    );
    assert_eq!(
        sse::arith(Arith::Mul, 0x7f80_0002, 0x7fc0_0003, MASKED),
        (0x7fc0_0002, IE)
    );
    assert_eq!(
        sse::arith(Arith::Sub, 0x7f80_0000, 0x7f80_0000, MASKED),
        (QNAN_INDEFINITE, IE)
    );
    assert_eq!(
        sse::arith(Arith::Mul, 0, 0xff80_0000, MASKED),
        (QNAN_INDEFINITE, IE)
    );
    assert_eq!(
        sse::arith(Arith::Div, 0, 0x8000_0000, MASKED),
        (QNAN_INDEFINITE, IE)
    );
    assert_eq!(sse::arith(Arith::Div, ONE, 0, MASKED), (0x7f80_0000, ZE));
    assert_eq!(
        sse::arith(Arith::Div, 0xbf80_0000, 0, MASKED),
        (0xff80_0000, ZE)
    );
    // Infinity over zero is exact infinity, not a division by zero.
    assert_eq!(
        sse::arith(Arith::Div, 0x7f80_0000, 0, MASKED),
        (0x7f80_0000, 0)
    );
    assert_eq!(sse::arith(Arith::Div, ONE, 0x7f80_0000, MASKED), (0, 0));
}

#[test]
fn min_and_max_return_the_second_source_for_nans_and_equal_zeros() {
    assert_eq!(sse::arith(Arith::Min, ONE, TWO, MASKED), (ONE, 0));
    assert_eq!(sse::arith(Arith::Max, ONE, TWO, MASKED), (TWO, 0));
    assert_eq!(sse::arith(Arith::Min, 0x7fc0_0000, ONE, MASKED), (ONE, IE));
    assert_eq!(
        sse::arith(Arith::Min, ONE, 0x7fc0_0000, MASKED),
        (0x7fc0_0000, IE)
    );
    assert_eq!(
        sse::arith(Arith::Min, 0, 0x8000_0000, MASKED),
        (0x8000_0000, 0)
    );
    assert_eq!(sse::arith(Arith::Max, 0x8000_0000, 0, MASKED), (0, 0));
}

#[test]
fn square_root_reciprocals_and_conversions() {
    assert_eq!(sse::sqrt(f(4.0)), (TWO, 0));
    assert_eq!(sse::sqrt(TWO), (f(2f32.sqrt()), PE));
    assert_eq!(sse::sqrt(0xbf80_0000), (QNAN_INDEFINITE, IE));
    assert_eq!(sse::sqrt(0x8000_0000), (0x8000_0000, 0));
    assert_eq!(sse::reciprocal(TWO), HALF);
    assert_eq!(sse::reciprocal(0x8000_0000), 0xff80_0000);
    assert_eq!(sse::reciprocal(1), 0x7f80_0000);
    // 2^-127 is below the normal range: flushed.
    assert_eq!(sse::reciprocal(0x7f00_0000), 0);
    assert_eq!(sse::reciprocal_sqrt(f(4.0)), HALF);
    assert_eq!(sse::reciprocal_sqrt(0xbf80_0000), QNAN_INDEFINITE);
    assert_eq!(sse::reciprocal_sqrt(0x7f80_0000), 0);
    assert_eq!(sse::to_i32(f(2.5), true), (2, PE));
    assert_eq!(sse::to_i32(f(2.5), false), (2, PE));
    assert_eq!(sse::to_i32(f(3.5), false), (4, PE));
    assert_eq!(sse::to_i32(f(-2.5), false), ((-2i32) as u32, PE));
    assert_eq!(sse::to_i32(f(2_147_483_648.0), true), (0x8000_0000, IE));
    assert_eq!(sse::to_i32(f(-2_147_483_648.0), true), (0x8000_0000, 0));
    assert_eq!(sse::to_i32(0x7fc0_0000, true), (0x8000_0000, IE));
    assert_eq!(sse::from_i32(16_777_217), (f(16_777_216.0), PE));
    assert_eq!(sse::from_i32((-3i32) as u32), (f(-3.0), 0));
}

#[test]
fn compare_predicates_signal_on_quiet_nans_only_for_ordered_less() {
    let nan = 0x7fc0_0000;
    assert_eq!(sse::compare(1, ONE, TWO), (true, 0));
    assert_eq!(sse::compare(1, ONE, nan), (false, IE));
    assert_eq!(sse::compare(0, ONE, nan), (false, 0));
    assert_eq!(sse::compare(3, ONE, nan), (true, 0));
    assert_eq!(sse::compare(4, ONE, nan), (true, 0));
    assert_eq!(sse::compare(5, nan, ONE), (true, IE));
    assert_eq!(sse::compare(7, ONE, TWO), (true, 0));
    assert_eq!(sse::compare(0, 0x7f80_0001, 0x7f80_0001), (false, IE));
    assert_eq!(
        sse::compare_scalar(ONE, TWO, true),
        ((false, false, true), 0)
    );
    assert_eq!(
        sse::compare_scalar(TWO, TWO, true),
        ((true, false, false), 0)
    );
    assert_eq!(
        sse::compare_scalar(nan, ONE, false),
        ((true, true, true), 0)
    );
    assert_eq!(
        sse::compare_scalar(nan, ONE, true),
        ((true, true, true), IE)
    );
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

fn lanes(values: [u32; 4]) -> u128 {
    sse::pack(values)
}

#[test]
fn shuffles_unpacks_and_half_moves() {
    for (code, expected) in [
        (&[0x0f, 0xc6, 0xc1, 0x1b][..], [4, 3, 6, 5]),
        (&[0x0f, 0x14, 0xc1][..], [1, 5, 2, 6]),
        (&[0x0f, 0x15, 0xc1][..], [3, 7, 4, 8]),
        (&[0x0f, 0x12, 0xc1][..], [7, 8, 3, 4]),
        (&[0x0f, 0x16, 0xc1][..], [1, 2, 5, 6]),
    ] {
        let mut program = code.to_vec();
        program.push(0xf4);
        let (mut cpu, mut memory) = machine(&program);
        cpu.xmm[0] = lanes([1, 2, 3, 4]);
        cpu.xmm[1] = lanes([5, 6, 7, 8]);
        run(&mut cpu, &mut memory, 3);
        assert_eq!(sse::lanes(cpu.xmm[0]), expected, "{code:02x?}");
    }
    // movmskps eax, xmm0
    let (mut cpu, mut memory) = machine(&[0x0f, 0x50, 0xc0, 0xf4]);
    cpu.xmm[0] = lanes([0x8000_0000, 1, 0xffff_ffff, 0]);
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.regs[EAX], 0b0101);
}

#[test]
fn aligned_moves_fault_on_misalignment_and_unaligned_moves_do_not() {
    // movaps xmm0, [0x3001]
    let (mut cpu, mut memory) = machine(&[0x0f, 0x28, 0x05, 1, 0x30, 0, 0]);
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Alignment {
            address: 0x3001,
            ..
        })
    ));
    assert_eq!(cpu, before);
    // movups xmm1, [0x3001]; movaps [0x3010], xmm1; movss xmm2, [0x3001]
    let (mut cpu, mut memory) = machine(&[
        0x0f, 0x10, 0x0d, 1, 0x30, 0, 0, 0x0f, 0x29, 0x0d, 0x10, 0x30, 0, 0, 0xf3, 0x0f, 0x10,
        0x15, 1, 0x30, 0, 0, 0xf4,
    ]);
    let data: Vec<u8> = (1..=16).collect();
    memory.write_bytes(0x3001, &data).unwrap();
    cpu.xmm[2] = u128::MAX;
    run(&mut cpu, &mut memory, 5);
    let mut copy = [0; 16];
    memory.read_bytes(0x3010, &mut copy).unwrap();
    assert_eq!(copy[..], data[..]);
    assert_eq!(cpu.xmm[2], 0x0403_0201);
}

#[test]
fn scalar_arithmetic_keeps_the_upper_lanes_and_packed_works_on_all_four() {
    // addss xmm0, xmm1; mulps xmm2, xmm3
    let (mut cpu, mut memory) = machine(&[0xf3, 0x0f, 0x58, 0xc1, 0x0f, 0x59, 0xd3, 0xf4]);
    cpu.xmm[0] = lanes([ONE, 9, 9, 9]);
    cpu.xmm[1] = lanes([TWO, 7, 7, 7]);
    cpu.xmm[2] = lanes([ONE, TWO, f(3.0), f(4.0)]);
    cpu.xmm[3] = lanes([TWO, TWO, HALF, f(0.25)]);
    run(&mut cpu, &mut memory, 4);
    assert_eq!(sse::lanes(cpu.xmm[0]), [f(3.0), 9, 9, 9]);
    assert_eq!(sse::lanes(cpu.xmm[2]), [TWO, f(4.0), f(1.5), ONE]);
    assert_eq!(cpu.mxcsr, MASKED);
}

#[test]
fn an_unmasked_exception_faults_with_sticky_flags_and_no_result() {
    // divss xmm0, xmm1 with PE unmasked: 1/3 is inexact.
    let (mut cpu, mut memory) = machine(&[0xf3, 0x0f, 0x5e, 0xc1]);
    cpu.mxcsr = MASKED & !(PE << 7);
    cpu.xmm[0] = lanes([ONE, 0, 0, 0]);
    cpu.xmm[1] = lanes([f(3.0), 0, 0, 0]);
    let error = cpu.step(&mut memory).unwrap_err();
    assert!(matches!(
        error,
        CpuError::SimdFloatingPoint {
            exceptions: 0x20,
            ..
        }
    ));
    assert_eq!(cpu.xmm[0], lanes([ONE, 0, 0, 0]));
    assert_eq!(cpu.mxcsr & 0x3f, PE);
    assert_eq!(cpu.eip, 0x1000);
}

#[test]
fn mxcsr_loads_reject_reserved_bits_and_stores_round_trip() {
    // ldmxcsr [0x3000]; stmxcsr [0x3004]
    let code = [
        0x0f, 0xae, 0x15, 0, 0x30, 0, 0, 0x0f, 0xae, 0x1d, 4, 0x30, 0, 0, 0xf4,
    ];
    let (mut cpu, mut memory) = machine(&code);
    memory.write32(0x3000, 0x9f80 | 0x6000).unwrap();
    run(&mut cpu, &mut memory, 3);
    assert_eq!(memory.read32(0x3004), Ok(0xff80));
    // The Coppermine has no denormals-are-zero bit.
    let (mut cpu, mut memory) = machine(&code);
    memory.write32(0x3000, 0x1f80 | 0x40).unwrap();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Invalid { .. })
    ));
    assert_eq!(cpu.mxcsr, MASKED);
}

#[test]
fn compare_into_flags_conversion_and_logic() {
    // comiss xmm0, xmm1; cvttss2si eax, xmm0; andnps xmm2, xmm3
    let (mut cpu, mut memory) = machine(&[
        0x0f, 0x2f, 0xc1, 0xf3, 0x0f, 0x2c, 0xc0, 0x0f, 0x55, 0xd3, 0xf4,
    ]);
    cpu.xmm[0] = lanes([f(-7.75), 0, 0, 0]);
    cpu.xmm[1] = lanes([ONE, 0, 0, 0]);
    cpu.xmm[2] = lanes([0xffff_0000, 0, u32::MAX, 0]);
    cpu.xmm[3] = lanes([0x1234_5678, 5, 6, 7]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.eflags & (ZF | PF | CF), CF);
    assert_eq!(cpu.regs[EAX], (-7i32) as u32);
    assert_eq!(sse::lanes(cpu.xmm[2]), [0x5678, 5, 0, 7]);
    assert_eq!(cpu.mxcsr & 0x3f, PE);
}

#[test]
fn directed_rounding_stops_explicitly_for_rounding_arithmetic() {
    // addss with MXCSR.RC = toward zero
    let (mut cpu, mut memory) = machine(&[0xf3, 0x0f, 0x58, 0xc1]);
    cpu.mxcsr = MASKED | 0x6000;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Invalid { .. })
    ));
    assert_eq!(cpu, before);
    // MIN does not round, so it runs in any mode.
    let (mut cpu, mut memory) = machine(&[0xf3, 0x0f, 0x5d, 0xc1, 0xf4]);
    cpu.mxcsr = MASKED | 0x6000;
    cpu.xmm[0] = lanes([TWO, 0, 0, 0]);
    cpu.xmm[1] = lanes([ONE, 0, 0, 0]);
    run(&mut cpu, &mut memory, 2);
    assert_eq!(cpu.xmm[0] as u32, ONE);
}
