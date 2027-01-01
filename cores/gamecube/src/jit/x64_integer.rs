//! Gekko integer instructions on x86-64. The result is in EAX, ECX and EDX are
//! scratch, and CPU fields are updated before the next guest instruction.
use super::{compile_x64::Asm, shared::*};
use std::mem::offset_of;

const EAX: u8 = 0;
const ECX: u8 = 1;
const EDX: u8 = 2;

/// Group 1 immediate operation on EAX. Use the sign-extended byte form when possible.
fn immediate(a: &mut Asm, op: u8, value: u32) {
    if value as i8 as i32 as u32 == value {
        a.emit(&[0x83, 0xc0 | op << 3, value as u8]);
    } else {
        a.emit(&[0x05 | op << 3]);
        a.u32(value);
    }
}

/// Merge the selected bits of EAX into a CPU word.
fn merge(a: &mut Asm, offset: i32, mask: u32) {
    if mask != u32::MAX {
        a.load(ECX, offset);
        a.emit(&[0x81, 0xe1]); // and ecx, !mask
        a.u32(!mask);
        a.emit(&[0x09, 0xc8]); // or eax, ecx
    }
    a.store(EAX, offset);
}

/// Consume flags immediately after CMP or TEST. The low bit of each CR field
/// is XER.SO at the time of the comparison.
fn compare(a: &mut Asm, field: u32, signed: bool) {
    let shift = 28 - field * 4;
    a.emit(&[0xb8]);
    a.u32(2); // equal
    a.emit(&[0xb9]);
    a.u32(4);
    a.emit(&[0x0f, if signed { 0x4f } else { 0x47 }, 0xc1]); // cmovg/a eax,ecx
    a.emit(&[0xb9]);
    a.u32(8);
    a.emit(&[0x0f, if signed { 0x4c } else { 0x42 }, 0xc1]); // cmovl/b eax,ecx
    a.load(ECX, CPU_XER);
    a.emit(&[0xc1, 0xe9, 31, 0x09, 0xc8]); // shr ecx,31; or eax,ecx
    if shift != 0 {
        a.emit(&[0xc1, 0xe0, shift as u8]);
    }
    merge(a, CPU_CR, 15 << shift);
}

fn result(a: &mut Asm, dst: u32, record: bool) {
    a.store(EAX, gpr(dst));
    if record {
        a.emit(&[0x85, 0xc0]); // test eax,eax
        compare(a, 0, true);
    }
}

/// Save CF into XER.CA while keeping EAX intact.
fn carry(a: &mut Asm) {
    a.emit(&[0x19, 0xc9, 0x81, 0xe1]); // sbb ecx,ecx; and ecx,XER_CA
    a.u32(XER_CA);
    a.load(EDX, CPU_XER);
    a.emit(&[0x81, 0xe2]);
    a.u32(!XER_CA);
    a.emit(&[0x09, 0xca]); // or edx,ecx
    a.store(EDX, CPU_XER);
}

/// Subtraction is addition with rA complemented. The extended forms use
/// XER.CA as their incoming carry, including subfze and subfme.
fn add_carry(a: &mut Asm, x: u32, ra: u32, rb: u32) {
    a.load(EAX, gpr(ra));
    if matches!(x, 8 | 136 | 200 | 232) {
        a.emit(&[0xf7, 0xd0]); // not eax
    }
    if x < 200 {
        a.load(ECX, gpr(rb));
    }
    if x == 10 {
        a.emit(&[0x01, 0xc8]); // add eax,ecx
    } else {
        if x == 8 {
            a.emit(&[0xf9]); // stc
        } else {
            a.load(EDX, CPU_XER);
            a.emit(&[0x0f, 0xba, 0xe2, 29]); // bt edx,29
        }
        match x {
            200 | 202 => immediate(a, 2, 0),        // adc eax,0
            232 | 234 => immediate(a, 2, u32::MAX), // adc eax,-1
            _ => a.emit(&[0x11, 0xc8]),             // adc eax,ecx
        }
    }
    carry(a);
}

/// The interpreter returns zero in both cases where host division would fault.
fn divide(a: &mut Asm, signed: bool) {
    a.emit(&[0x85, 0xc9]); // test ecx,ecx
    let zero = a.jcc(4);
    let mut overflow = None;
    if signed {
        immediate(a, 7, 0x8000_0000); // cmp eax,INT_MIN
        let ordinary = a.jcc(5);
        a.emit(&[0x83, 0xf9, 0xff]); // cmp ecx,-1
        overflow = Some(a.jcc(4));
        a.bind(ordinary);
        a.emit(&[0x99, 0xf7, 0xf9]); // cdq; idiv ecx
    } else {
        a.emit(&[0x31, 0xd2, 0xf7, 0xf1]); // xor edx,edx; div ecx
    }
    let done = a.jmp();
    a.bind(zero);
    if let Some(at) = overflow {
        a.bind(at);
    }
    a.emit(&[0x31, 0xc0]); // xor eax,eax
    a.bind(done);
}

/// A variable shift takes six bits of rB. A 64-bit shift therefore also
/// handles counts 32..63, including sign extension on negative values.
fn shift(a: &mut Asm, x: u32, rb: u32) {
    if x == 824 {
        a.emit(&[0xb9]);
        a.u32(rb); // srawi
    } else {
        a.load(ECX, gpr(rb));
    }
    match x {
        24 => a.emit(&[0x48, 0xd3, 0xe0]),  // shl rax,cl
        536 => a.emit(&[0x48, 0xd3, 0xe8]), // shr rax,cl
        _ => {
            // Arithmetic shifts set CA iff a negative input lost a nonzero bit.
            a.emit(&[0x89, 0xc2, 0x48, 0x63, 0xc0]); // mov edx,eax; movsxd rax,eax
            a.emit(&[0x48, 0xd3, 0xf8]); // sar rax,cl
            a.emit(&[0x48, 0x89, 0xc6, 0x48, 0xd3, 0xe6]); // mov rsi,rax; shl rsi,cl
            a.emit(&[0x39, 0xf2, 0x0f, 0x95, 0xc1]); // cmp edx,esi; setne cl
            a.emit(&[0xc1, 0xea, 31, 0x21, 0xd1]); // shr edx,31; and ecx,edx
            a.emit(&[0xd1, 0xe9]); // shr ecx,1 -> CF
            carry(a);
        }
    }
}

/// The CPU's time base excludes the device clocks deferred by earlier blocks.
fn time_base(a: &mut Asm, upper: bool) {
    a.emit(&[0x0f, 0xb6, 0x85]); // movzx eax,byte [rbp+phase]
    a.u32(CPU_TIME_BASE_PHASE as u32);
    a.emit(&[0x41, 0x03, 0x86]); // add eax,[r14+pending]
    a.u32(offset_of!(State, pending) as u32);
    a.emit(&[0xb9]);
    a.u32(12);
    a.emit(&[0x31, 0xd2, 0xf7, 0xf1]); // xor edx,edx; div ecx
    a.emit(&[0x48, 0x03, 0x85]); // add rax,[rbp+time_base]
    a.u32(CPU_TIME_BASE as u32);
    if upper {
        a.emit(&[0x48, 0xc1, 0xe8, 32]);
    }
}

/// Combine EAX and ECX, placing the result in EAX. GPR and CR logic have
/// different opcodes for the same eight Boolean operations.
fn logic(a: &mut Asm, x: u32) {
    if matches!(x, 60 | 412 | 129 | 417) {
        a.emit(&[0xf7, 0xd1]); // not ecx
    }
    let op = match x {
        28 | 60 | 476 | 129 | 225 | 257 => 0x21, // and
        284 | 316 | 193 | 289 => 0x31,           // xor
        _ => 0x09,                               // or
    };
    a.emit(&[op, 0xc8]);
    if matches!(x, 124 | 284 | 476 | 33 | 225 | 289) {
        a.emit(&[0xf7, 0xd0]); // not eax
    }
}

pub(super) fn integer(a: &mut Asm, w: u32) -> bool {
    if !translated(w) {
        return false;
    }
    let op = w >> 26;
    let (d, ra, rb) = ((w >> 21) & 31, (w >> 16) & 31, (w >> 11) & 31);
    let rc = w & 1 != 0;
    let simm = w as i16 as i32 as u32;
    let x = xo(w);
    match op {
        7 => {
            a.load(EAX, gpr(ra));
            a.emit(&[0x69, 0xc0]);
            a.u32(simm); // imul eax,eax,simm
            result(a, d, false);
        }
        8 => {
            a.load(ECX, gpr(ra));
            a.emit(&[0xb8]);
            a.u32(simm);
            a.emit(&[0x29, 0xc8, 0xf5]); // sub eax,ecx; cmc (no borrow)
            carry(a);
            result(a, d, false);
        }
        10 | 11 => {
            a.load(EAX, gpr(ra));
            immediate(a, 7, if op == 10 { w & 0xffff } else { simm });
            compare(a, d >> 2, op == 11);
        }
        12 | 13 => {
            a.load(EAX, gpr(ra));
            immediate(a, 0, simm);
            carry(a);
            result(a, d, op == 13);
        }
        14 | 15 => {
            let value = if op == 14 { simm } else { w << 16 };
            if ra == 0 {
                a.emit(&[0xb8]);
                a.u32(value);
            } else {
                a.load(EAX, gpr(ra));
                if value != 0 {
                    immediate(a, 0, value);
                }
            }
            result(a, d, false);
        }
        19 => match x {
            0 => {
                a.load(EAX, CPU_CR);
                let (from, to) = (28 - ra, 28 - d);
                a.emit(&[0xc1, 0xe8, from as u8]);
                immediate(a, 4, 15);
                a.emit(&[0xc1, 0xe0, to as u8]);
                merge(a, CPU_CR, 15 << to);
            }
            33 | 129 | 193 | 225 | 257 | 289 | 417 | 449 => {
                a.load(EAX, CPU_CR);
                a.emit(&[0x89, 0xc1]); // mov ecx,eax
                a.emit(&[0xc1, 0xe8, (31 - ra) as u8]);
                a.emit(&[0xc1, 0xe9, (31 - rb) as u8]);
                logic(a, x);
                immediate(a, 4, 1);
                a.emit(&[0xc1, 0xe0, (31 - d) as u8]);
                merge(a, CPU_CR, 1 << (31 - d));
            }
            150 => {} // isync
            _ => return false,
        },
        20 | 21 | 23 => {
            let mask = crate::cpu::rotate_mask((w >> 6) & 31, (w >> 1) & 31);
            a.load(EAX, gpr(d));
            if op == 23 {
                a.load(ECX, gpr(rb));
                a.emit(&[0xd3, 0xc0]); // rol eax,cl
            } else if rb != 0 {
                a.emit(&[0xc1, 0xc0, rb as u8]); // rol eax,rb
            }
            if mask != u32::MAX {
                immediate(a, 4, mask);
            }
            if op == 20 {
                merge(a, gpr(ra), mask);
                if rc {
                    a.emit(&[0x85, 0xc0]);
                    compare(a, 0, true);
                }
            } else {
                result(a, ra, rc);
            }
        }
        24..=29 => {
            let value = if op & 1 == 0 { w & 0xffff } else { w << 16 };
            if value != 0 || op >= 28 || d != ra {
                a.load(EAX, gpr(d));
                if value != 0 || op >= 28 {
                    immediate(
                        a,
                        match op {
                            24 | 25 => 1,
                            26 | 27 => 6,
                            _ => 4,
                        },
                        value,
                    );
                }
                result(a, ra, op >= 28);
            }
        }
        31 => match x {
            0 | 32 => {
                a.load(EAX, gpr(ra));
                a.load(ECX, gpr(rb));
                a.emit(&[0x39, 0xc8]); // cmp eax,ecx
                compare(a, d >> 2, x == 0);
            }
            8 | 10 | 136 | 138 | 200 | 202 | 232 | 234 => {
                add_carry(a, x, ra, rb);
                result(a, d, rc);
            }
            11 | 75 | 40 | 235 | 266 | 459 | 491 => {
                a.load(EAX, gpr(if x == 40 { rb } else { ra }));
                a.load(ECX, gpr(if x == 40 { ra } else { rb }));
                match x {
                    11 | 75 => {
                        a.emit(&[0xf7, if x == 11 { 0xe1 } else { 0xe9 }]); // mul/imul ecx
                        a.emit(&[0x89, 0xd0]); // mov eax,edx
                    }
                    40 => a.emit(&[0x29, 0xc8]),        // sub eax,ecx
                    235 => a.emit(&[0x0f, 0xaf, 0xc1]), // imul eax,ecx
                    266 => a.emit(&[0x01, 0xc8]),       // add eax,ecx
                    _ => divide(a, x == 491),
                }
                result(a, d, rc);
            }
            104 => {
                a.load(EAX, gpr(ra));
                a.emit(&[0xf7, 0xd8]); // neg eax
                result(a, d, rc);
            }
            19 | 83 => {
                a.load(EAX, if x == 19 { CPU_CR } else { CPU_MSR });
                result(a, d, false);
            }
            144 => {
                let fields = (w >> 12) & 255;
                let mask = (0..8)
                    .filter(|i| fields & (1 << i) != 0)
                    .fold(0u32, |m, i| m | 15 << (4 * i));
                a.load(EAX, gpr(d));
                immediate(a, 4, mask);
                merge(a, CPU_CR, mask);
            }
            28 | 60 | 124 | 284 | 316 | 412 | 444 | 476 => {
                a.load(EAX, gpr(d));
                if x != 444 || d != rb {
                    a.load(ECX, gpr(rb));
                    logic(a, x);
                }
                result(a, ra, rc);
            }
            24 | 536 | 792 | 824 => {
                a.load(EAX, gpr(d));
                shift(a, x, rb);
                result(a, ra, rc);
            }
            26 | 922 | 954 => {
                a.load(EAX, gpr(d));
                match x {
                    922 => a.emit(&[0x0f, 0xbf, 0xc0]),     // movsx eax,ax
                    954 => a.emit(&[0x0f, 0xbe, 0xc0]),     // movsx eax,al
                    _ => a.emit(&[0xf3, 0x0f, 0xbd, 0xc0]), // lzcnt eax,eax
                }
                result(a, ra, rc);
            }
            339 | 371 => {
                let number = spr(w);
                match number {
                    287 => {
                        a.emit(&[0xb8]);
                        a.u32(0x0008_3214);
                    }
                    268 | 269 => time_base(a, number == 269),
                    _ => a.load(EAX, mfspr_offset(number).unwrap()),
                }
                result(a, d, false);
            }
            467 => {
                let number = spr(w);
                a.load(EAX, gpr(d));
                if number == 1 {
                    immediate(a, 4, 0xe000_ff7f);
                }
                a.store(EAX, mtspr_offset(number).unwrap());
            }
            54 | 86 | 246 | 278 | 470 | 598 | 854 => {} // cache hints, sync, eieio
            _ => return false,
        },
        _ => return false,
    }
    true
}

/// Check whole CPU state after each individual operation. The branch back
/// delimits each block so the next instruction cannot hide a flag mismatch.
#[test]
fn integer_blocks_match_the_interpreter_at_word_boundaries() {
    if !super::supported() {
        return;
    }
    let mut gc = crate::GameCube::new();
    gc.jit.enabled = true;
    gc.jit.verify = true;
    let mut words = vec![0x7c00_0026, 0x7c0f_f120, 0x4c80_0000, 0x7c00_00a6];
    for op in [7, 8, 10, 11, 12, 13, 14, 15, 20, 21, 23, 24, 25, 26, 27, 28, 29] {
        for imm in [0, 1, 0x1235, 0x8000, 0xffff] {
            words.push(op << 26 | 4 << 21 | 5 << 16 | imm);
        }
    }
    for x in [
        0, 8, 10, 11, 19, 24, 26, 28, 32, 40, 60, 75, 104, 124, 136, 138, 200, 202, 232, 234, 235, 266, 284, 316, 412,
        444, 459, 476, 536, 792, 824, 922, 954,
    ] {
        for b in [0, 6, 31] {
            for rc in [0, 1] {
                let w = 31 << 26 | 4 << 21 | 5 << 16 | b << 11 | x << 1 | rc;
                if translated(w) {
                    words.push(w);
                }
            }
        }
    }
    for x in [33, 129, 193, 225, 257, 289, 417, 449] {
        words.push(19 << 26 | 31 << 21 | 5 << 16 | 6 << 11 | x << 1);
    }
    for number in [1, 8, 9, 26, 27, 268, 269, 272, 287, 916] {
        for x in [339, 371, 467] {
            let w = 31 << 26 | 4 << 21 | (number & 31) << 16 | (number & 0x3e0) << 6 | x << 1;
            if translated(w) {
                words.push(w);
            }
        }
    }
    let values = [0, 1, 31, 32, 63, 0x7fff_ffff, 0x8000_0000, 0x8765_4321, u32::MAX];
    for (i, w) in words.into_iter().enumerate() {
        let pc = 0x8000_4000 + 8 * i as u32;
        gc.memory_mut().write_u32(pc, w).unwrap();
        gc.memory_mut().write_u32(pc + 4, 0x4bff_fffc).unwrap();
        for (j, v) in values.into_iter().enumerate() {
            let cpu = gc.cpu_mut();
            cpu.pc = pc;
            cpu.gpr[4] = v;
            cpu.gpr[5] = v;
            cpu.gpr[6] = values[(j + 2) % values.len()];
            cpu.gpr[31] = values[values.len() - j - 1];
            cpu.cr = 0x7654_3210 ^ v;
            cpu.xer = (v.rotate_left(29) & 0xe000_0000) | 0x1234;
            let before = gc.jit.stats.instructions;
            assert_eq!(gc.run(2).executed, 2, "{w:#010x}");
            assert_eq!(
                gc.jit.stats.instructions - before,
                2,
                "{w:#010x} fell back to the interpreter"
            );
        }
    }
}
