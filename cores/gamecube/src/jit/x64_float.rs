//! Gekko scalar and paired arithmetic. An FPR is two doubles, exactly one unaligned XMM
//! load. Single results round *after* the double operation, including the fused forms.
//! All exits precede both the FPSCR write and the destination write.

use super::{compile_x64::Asm, shared::*};

const EQ: u8 = 4;
const NE: u8 = 5;
const BELOW: u8 = 2;
const ABOVE_EQUAL: u8 = 3;
const PARITY: u8 = 10;

/// MOVUPD for both lanes or MOVSD for a single lane. The memory form of MOVSD also
/// clears the upper half on a load, making scalar narrowing and flag tests safe in pairs.
fn transfer(a: &mut Asm, load: bool, xmm: u8, off: i32, pair: bool) {
    a.emit(&[
        if pair { 0x66 } else { 0xf2 },
        0x41,
        0x0f,
        if load { 0x10 } else { 0x11 },
        0x84 | xmm << 3,
        0x24,
    ]);
    a.u32(off as u32);
}

fn fpscr(a: &mut Asm, load: bool) {
    // mov esi,[r12+FPSCR] or the reverse.
    a.emit(&[0x41, if load { 0x8b } else { 0x89 }, 0xb4, 0x24]);
    a.u32(FPSCR as u32);
}

fn sign_mask(a: &mut Asm, absolute: bool) {
    a.emit(&[0x66, 0x0f, 0x76, 0xc9]); // pcmpeqd xmm1,xmm1
    if absolute {
        a.emit(&[0x66, 0x0f, 0x73, 0xd1, 1]); // psrlq xmm1,1
    } else {
        a.emit(&[0x66, 0x0f, 0x73, 0xf1, 63]); // psllq xmm1,63
    }
}

pub(super) fn float(a: &mut Asm, w: u32, layout: &Layout, exits: &mut Vec<usize>, flags_dead: bool) -> bool {
    let Some(op) = float_operation(w) else { return false };
    let (d, x, y, z) = ((w >> 21) & 31, (w >> 16) & 31, (w >> 11) & 31, (w >> 6) & 31);
    let dst = fpr(d, 0, false);
    match op {
        FloatOperation::Sign { paired, xo } => {
            transfer(a, true, 0, fpr(y, 0, false), paired);
            if xo != 72 {
                sign_mask(a, xo == 264);
                let op = match xo {
                    40 => 0x57,  // xorpd
                    136 => 0x56, // orpd
                    264 => 0x54, // andpd
                    _ => unreachable!(),
                };
                a.emit(&[0x66, 0x0f, op, 0xc1]);
            }
            transfer(a, false, 0, dst, paired);
        }
        FloatOperation::Merge { a_lane, b_lane } => {
            transfer(a, true, 0, fpr(x, 0, false), true);
            transfer(a, true, 1, fpr(y, 0, false), true);
            a.emit(&[0x66, 0x0f, 0xc6, 0xc1, (a_lane | b_lane << 1) as u8]); // shufpd
            transfer(a, false, 0, dst, true);
        }
        FloatOperation::Select { paired } => {
            transfer(a, true, 3, fpr(x, 0, false), paired);
            transfer(a, true, 1, fpr(y, 0, false), paired);
            transfer(a, true, 2, fpr(z, 0, false), paired);
            // 0 <= A selects C (also when A is negative zero), unordered selects B.
            a.emit(&[0x66, 0x0f, 0x57, 0xc0]); // xorpd xmm0,xmm0
            a.emit(&[0x66, 0x0f, 0xc2, 0xc3, 2]); // cmplepd xmm0,xmm3
            a.emit(&[0x66, 0x0f, 0x38, 0x15, 0xca]); // blendvpd xmm1,xmm2,xmm0
            transfer(a, false, 1, dst, paired);
        }
        FloatOperation::Compare { lane } => {
            transfer(a, true, 0, fpr(x, lane, false), false);
            transfer(a, true, 1, fpr(y, lane, false), false);
            a.emit(&[0x66, 0x0f, 0x2e, 0xc1]); // ucomisd xmm0,xmm1
            exits.push(a.jcc(PARITY)); // ordered and signalling NaN exceptions need the helper
            a.emit(&[0xb9, 4, 0, 0, 0, 0xb8, 8, 0, 0, 0, 0xba, 2, 0, 0, 0]);
            a.emit(&[0x0f, 0x42, 0xc8, 0x0f, 0x44, 0xca]); // cmovb ecx,eax; cmove ecx,edx
            let shift = 28 - 4 * (d >> 2);
            a.load(0, CPU_CR);
            a.emit(&[0x25]);
            a.u32(!(15 << shift));
            a.emit(&[0x89, 0xca, 0xc1, 0xe2, shift as u8, 0x09, 0xd0]); // eax |= ecx << shift
            a.store(0, CPU_CR);
            fpscr(a, true);
            a.emit(&[0x81, 0xe6]);
            a.u32(!0xf000);
            a.emit(&[0xc1, 0xe1, 12, 0x09, 0xce]); // esi |= ecx << 12
            fpscr(a, false);
        }
        FloatOperation::Arithmetic { kind, operation } => {
            let dead = flags_dead && layout.sticky_inexact;
            fpscr(a, true);
            a.emit(&[0x40, 0xf6, 0xc6, 3]); // test sil,3: only round-to-nearest
            exits.push(a.jcc(NE));
            let sum = matches!(operation, 10 | 11);
            let pair = kind == Precision::Paired && !sum;
            transfer(a, true, 0, fpr(x, 0, false), pair);
            if !matches!(operation, 12 | 13 | 25) {
                transfer(a, true, 1, fpr(y, u32::from(sum), false), pair);
            }
            if matches!(operation, 12..=15 | 25 | 28..=31) {
                transfer(a, true, 2, fpr(z, 0, false), pair);
                if matches!(operation, 12..=15) {
                    // ps_muls0/1 and ps_madds0/1 broadcast one multiplier.
                    a.emit(&[0x66, 0x0f, 0xc6, 0xd2, 3 * (operation as u8 & 1)]);
                }
            }
            calculate(a, operation, pair);
            if kind == Precision::Double {
                check_double(a, exits);
                if !dead {
                    result_flags(a);
                }
                transfer(a, false, 0, dst, false);
            } else {
                round_single(a, pair, exits, dead);
                if !pair {
                    if sum {
                        // Only the sum determines the flags. Copy the other lane verbatim.
                        transfer(a, true, 1, fpr(z, 0, false), true);
                        if operation == 10 {
                            a.emit(&[0x66, 0x0f, 0xc6, 0xc1, 2]); // [sum, C1]
                        } else {
                            a.emit(&[0x66, 0x0f, 0x14, 0xc8, 0x66, 0x0f, 0x28, 0xc1]); // [C0, sum]
                        }
                    } else {
                        a.emit(&[0x66, 0x0f, 0x14, 0xc0]); // unpcklpd xmm0,xmm0
                    }
                }
                transfer(a, false, 0, dst, true);
            }
        }
    }
    true
}

fn calculate(a: &mut Asm, op: u32, pair: bool) {
    let prefix = if pair { 0x66 } else { 0xf2 };
    match op {
        18 => a.emit(&[prefix, 0x0f, 0x5e, 0xc1]),           // div A,B
        20 => a.emit(&[prefix, 0x0f, 0x5c, 0xc1]),           // sub A,B
        10 | 11 | 21 => a.emit(&[prefix, 0x0f, 0x58, 0xc1]), // add A,B
        12 | 13 | 25 => a.emit(&[prefix, 0x0f, 0x59, 0xc2]), // mul A,C
        14 | 15 | 28..=31 => {
            // vfmadd132pd/sd or vfmsub132pd/sd xmm0,xmm1,xmm2: A*C +/- B.
            let sub = op == 28 || op == 30;
            let opcode = 0x98 | (u8::from(sub) << 1) | u8::from(!pair);
            a.emit(&[0xc4, 0xe2, 0xf1, opcode, 0xc2]);
            if op >= 30 {
                // Negate after fusion: exact cancellation must become -0.
                sign_mask(a, false);
                a.emit(&[0x66, 0x0f, 0x57, 0xc1]);
            }
        }
        _ => unreachable!(),
    }
}

/// A normal or zero result rules out all of calculate's exceptional cases: NaN
/// operands propagate, and division by zero and overflow give infinity or NaN.
fn check_double(a: &mut Asm, exits: &mut Vec<usize>) {
    a.emit(&[0x66, 0x48, 0x0f, 0x7e, 0xc0]); // movq rax,xmm0
    a.emit(&[0x48, 0x01, 0xc0]); // add rax,rax (drop sign)
    let zero = a.jcc(EQ);
    a.emit(&[0x48, 0xc1, 0xe8, 53, 0xff, 0xc8, 0x3d]); // exponent - 1
    a.u32(0x7fe);
    exits.push(a.jcc(ABOVE_EQUAL));
    a.bind(zero);
}

/// XMM0 holds the raw doubles. Narrow together and reject special or tiny results
/// before committing either lane. A zero is safe only if the raw value was also zero.
fn round_single(a: &mut Asm, pair: bool, exits: &mut Vec<usize>, dead: bool) {
    a.emit(&[0x66, 0x0f, 0x5a, 0xc8]); // cvtpd2ps xmm1,xmm0
    for lane in 0..=u8::from(pair) {
        if lane == 0 {
            a.emit(&[0x66, 0x0f, 0x7e, 0xc8]); // movd eax,xmm1
        } else {
            a.emit(&[0x66, 0x0f, 0x3a, 0x16, 0xc8, 1]); // pextrd eax,xmm1,1
        }
        a.emit(&[0x01, 0xc0, 0x2d]); // (bits << 1) - (min_normal << 1)
        a.u32(0x0100_0000);
        a.emit(&[0x3d]);
        a.u32(0xfe00_0000); // (infinity - min_normal) << 1
        let normal = a.jcc(BELOW);
        if lane == 0 {
            a.emit(&[0x66, 0x48, 0x0f, 0x7e, 0xc0]); // movq rax,xmm0
        } else {
            a.emit(&[0x66, 0x48, 0x0f, 0x3a, 0x16, 0xc0, 1]); // pextrq rax,xmm0,1
        }
        a.emit(&[0x48, 0x01, 0xc0]); // add rax,rax
        exits.push(a.jcc(NE));
        a.bind(normal);
    }
    if dead {
        a.emit(&[0x0f, 0x5a, 0xc1]); // cvtps2pd xmm0,xmm1
        return;
    }
    a.emit(&[0x0f, 0x5a, 0xd1]); // cvtps2pd xmm2,xmm1
    a.emit(&[0x66, 0x0f, 0x28, 0xda]); // movapd xmm3,xmm2
    a.emit(&[0x66, 0x0f, 0x38, 0x29, 0xd8]); // pcmpeqq xmm3,xmm0
    a.emit(&[0x66, 0x0f, 0x50, 0xc3, 0x83, 0xf8, 3]); // movmskpd eax,xmm3; cmp eax,3
    let exact = a.jcc(EQ);
    // Raw and rounded have equal signs. A signed integer comparison of the
    // encodings therefore compares magnitudes, even for negative values.
    a.emit(&[0x66, 0x0f, 0x28, 0xda, 0x66, 0x0f, 0x38, 0x37, 0xd8]); // pcmpgtq xmm3,xmm0
    a.emit(&[0x31, 0xd2, 0x66, 0x0f, 0x38, 0x17, 0xdb]); // xor edx,edx; ptest xmm3,xmm3
    a.emit(&[0x0f, 0x95, 0xc2, 0xc1, 0xe2, 18]); // setne dl; shl edx,18
    a.emit(&[0x81, 0xca]);
    a.u32(FI);
    raise_inexact(a);
    let ready = a.jmp();
    a.bind(exact);
    a.emit(&[0x31, 0xd2]); // xor edx,edx
    a.bind(ready);
    a.emit(&[0x66, 0x0f, 0x28, 0xc2]); // movapd xmm0,xmm2
    classify(a);
}

/// FPSCR in ESI. Update FX on a new XX and derive VX and FEX as in Fpu::summary.
fn raise_inexact(a: &mut Asm) {
    a.emit(&[0xf7, 0xc6]);
    a.u32(XX);
    let set = a.jcc(NE);
    a.emit(&[0x81, 0xce]);
    a.u32(XX | FX);
    a.bind(set);
    a.emit(&[0x81, 0xe6]);
    a.u32(!(VX | FEX));
    a.emit(&[0xf7, 0xc6]);
    a.u32(INVALID);
    let valid = a.jcc(EQ);
    a.emit(&[0x81, 0xce]);
    a.u32(VX);
    a.bind(valid);
    a.emit(&[0x89, 0xf1, 0xc1, 0xe9, 22, 0x21, 0xf1, 0xf6, 0xc1, 0xf8]); // test (esi >> 22) & esi,0xf8
    let disabled = a.jcc(EQ);
    a.emit(&[0x81, 0xce]);
    a.u32(FEX);
    a.bind(disabled);
}

fn result_flags(a: &mut Asm) {
    a.emit(&[0x31, 0xd2]);
    classify(a);
}

/// EDX holds FR|FI. ADD sets CF from the sign, ZF from the magnitude.
fn classify(a: &mut Asm) {
    a.emit(&[0x81, 0xe6]);
    a.u32(!(FR | FI | 0x1f000));
    a.emit(&[0x09, 0xd6]); // or esi,edx
    a.emit(&[0xb9]);
    a.u32(4 << 12);
    a.emit(&[0xba]);
    a.u32(8 << 12);
    a.emit(&[0xbf]);
    a.u32(2 << 12);
    a.emit(&[0x66, 0x48, 0x0f, 0x7e, 0xc0, 0x48, 0x01, 0xc0]); // movq rax,xmm0; add rax,rax
    a.emit(&[0xb8]);
    a.u32(0x12 << 12);
    a.emit(&[0x0f, 0x42, 0xca, 0x0f, 0x42, 0xf8, 0x0f, 0x44, 0xcf]); // cmovb ecx,edx; cmovb edi,eax; cmove ecx,edi
    a.emit(&[0x09, 0xce]); // or esi,ecx
    fpscr(a, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One instruction per block keeps all the FPSCR flags live. The verifier
    /// compares the native result with Fpu::execute before the next block.
    #[test]
    fn arithmetic_matches_the_interpreter_lane_for_lane() {
        if !crate::jit::supported() {
            return;
        }
        let mut gc = crate::GameCube::new();
        gc.jit.enabled = true;
        gc.jit.verify = true;
        gc.cpu_mut().pc = 0x8000_4000;
        gc.cpu_mut().msr |= MSR_FP;
        let mut n = 0;
        for (x, y, z, flags) in [
            ([1.25, -2.0], [1.5, 0.7], [-0.5, 3.75], 0),
            ([-0.0, 0.0], [0.0, -0.0], [0.0, 1.0], FR | FI),
            ([1.0 + 2f64.powi(-24), -0.1], [-1.0, 0.1], [1.0, 2.0], 8),
            ([-3.0, 2.0], [2.0, -3.0], [0.1, 0.3], XX),
            ([f64::MAX, f64::MIN_POSITIVE], [1.0, -0.1], [2.0, 0.25], 0),
            ([1.0, f64::NAN], [0.1, 0.2], [0.0, 2.0], 0),
            ([0.1, 0.2], [0.3, 0.4], [0.5, 0.6], 1),
        ] {
            for op in [4, 59, 63] {
                for sub in [
                    0, 32, 64, 96, 40, 72, 136, 264, 528, 560, 592, 624, 10, 11, 12, 13, 14, 15, 18, 20, 21, 23, 25,
                    28, 29, 30, 31,
                ] {
                    let ra = if matches!(sub, 40 | 72 | 136 | 264) { 0 } else { 1 };
                    let rb = if matches!(sub, 12 | 13 | 25) { 0 } else { 2 };
                    let rc = if matches!(sub, 10..=15 | 23 | 25 | 28..=31) {
                        3
                    } else {
                        0
                    };
                    // Overlap a source except in comparisons, which target CR3.
                    let d = if matches!(sub, 0 | 32 | 64 | 96) { 12 } else { 3 };
                    let word = op << 26 | d << 21 | ra << 16 | rb << 11 | rc << 6 | sub << 1;
                    if float_operation(word).is_none() {
                        continue;
                    }
                    gc.fpu_mut().registers[1] = x.map(f64::to_bits);
                    gc.fpu_mut().registers[2] = y.map(f64::to_bits);
                    gc.fpu_mut().registers[3] = z.map(f64::to_bits);
                    gc.fpu_mut().fpscr = flags;
                    let pc = gc.cpu().pc;
                    gc.memory_mut().write_u32(pc, word).unwrap();
                    gc.memory_mut().write_u32(pc + 4, 0x4800_0004).unwrap(); // b .+4
                    assert_eq!(gc.run(2).executed, 2);
                    n += 2;
                }
            }
        }
        assert_eq!(gc.jit.stats.instructions, n);
    }
}
