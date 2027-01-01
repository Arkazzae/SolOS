// MMX and the Pentium III's SSE integer additions on MMX registers; lanes
// are listed lowest first in the comments.
use xbox::cpu::{Cpu, EAX, StepOutcome};
use xbox::fpu::Ext80;
use xbox::memory::Memory;

fn machine(code: &[u8]) -> (Cpu, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 0x4000).unwrap();
    let mut program = code.to_vec();
    program.push(0xf4);
    memory.write_bytes(0x1000, &program).unwrap();
    (Cpu::new(0x1000, 0x5000), memory)
}

fn run(cpu: &mut Cpu, memory: &mut Memory) {
    for _ in 0..16 {
        if cpu.step(memory).unwrap() == StepOutcome::Halted {
            return;
        }
    }
    panic!("did not halt");
}

/// One instruction on mm0 = a, mm1 = b; returns mm0.
fn op(code: &[u8], a: u64, b: u64) -> u64 {
    let (mut cpu, mut memory) = machine(code);
    cpu.st[0] = Ext80 {
        sign_exponent: 0xffff,
        significand: a,
    };
    cpu.st[1] = Ext80 {
        sign_exponent: 0xffff,
        significand: b,
    };
    cpu.regs[1] = 0x1234_abcd;
    run(&mut cpu, &mut memory);
    cpu.st[0].significand
}

// Words: a = [0x7fff, 0x8000, 5, -2], b = [-1, 1, 7, 2].
const A: u64 = 0xfffe_0005_8000_7fff;
const B: u64 = 0x0002_0007_0001_ffff;

#[test]
fn byte_adds_wrap_or_saturate() {
    // a bytes [fe ff 10 7f 80 00 ff 01], b [03 00 10 01 80 00 01 01]
    let (a, b) = (0x01ff_0080_7f10_fffe, 0x0101_0080_0110_0003);
    assert_eq!(op(&[0x0f, 0xfc, 0xc1], a, b), 0x0200_0000_8020_ff01);
    assert_eq!(op(&[0x0f, 0xdc, 0xc1], a, b), 0x02ff_00ff_8020_ffff);
}

#[test]
fn word_arithmetic_compares_and_multiplies() {
    assert_eq!(op(&[0x0f, 0xe9, 0xc1], A, B), 0xfffc_fffe_8000_7fff); // psubsw
    assert_eq!(op(&[0x0f, 0x65, 0xc1], A, B), 0x0000_0000_0000_ffff); // pcmpgtw
    assert_eq!(op(&[0x0f, 0xe5, 0xc1], A, B), 0xffff_0000_ffff_ffff); // pmulhw
    assert_eq!(op(&[0x0f, 0xf5, 0xc1], A, B), 0x0000_001f_ffff_0001); // pmaddwd
    assert_eq!(op(&[0x0f, 0xd5, 0xc1], A, B), 0xfffc_0023_8000_8001); // pmullw
}

#[test]
fn packs_unpacks_shuffles_and_shifts() {
    assert_eq!(op(&[0x0f, 0x67, 0xc1], A, B), 0x0207_0100_0005_00ff); // packuswb
    assert_eq!(op(&[0x0f, 0x63, 0xc1], A, B), 0x0207_01ff_fe05_807f); // packsswb
    assert_eq!(op(&[0x0f, 0x60, 0xc1], A, B), 0x0080_0100_ff7f_ffff); // punpcklbw
    assert_eq!(op(&[0x0f, 0x6a, 0xc1], A, B), 0x0002_0007_fffe_0005); // punpckhdq
    assert_eq!(op(&[0x0f, 0x70, 0xc1, 0x1b], A, B), 0xffff_0001_0007_0002); // pshufw
    assert_eq!(op(&[0x0f, 0x71, 0xe0, 4], A, 0), 0xffff_0000_f800_07ff); // psraw 4
    assert_eq!(op(&[0x0f, 0x71, 0xe0, 40], A, 0), 0xffff_0000_ffff_0000); // psraw past the width
    assert_eq!(op(&[0x0f, 0x73, 0xf0, 8], A, 0), 0xfe00_0580_007f_ff00); // psllq 8
    assert_eq!(op(&[0x0f, 0xd3, 0xc1], A, 64), 0); // psrlq by a register count of 64
}

#[test]
fn sse_integer_additions() {
    assert_eq!(op(&[0x0f, 0xc4, 0xc1, 1], A, 0), 0xfffe_0005_abcd_7fff); // pinsrw mm0, ecx, 1
    assert_eq!(
        op(
            &[0x0f, 0xf6, 0xc1],
            0x0807_0605_0403_0201,
            0x0102_0304_0506_0708
        ),
        32
    ); // psadbw
    assert_eq!(op(&[0x0f, 0xe0, 0xc1], 0xff01, 0xff02), 0xff02); // pavgb
    assert_eq!(op(&[0x0f, 0xea, 0xc1], A, B), 0xfffe_0005_8000_ffff); // pminsw
    let (mut cpu, mut memory) = machine(&[0x0f, 0xc5, 0xc0, 2, 0x0f, 0xd7, 0xc8]);
    cpu.st[0] = Ext80 {
        sign_exponent: 0xffff,
        significand: A,
    };
    run(&mut cpu, &mut memory);
    assert_eq!(cpu.regs[EAX], 5); // pextrw eax, mm0, 2
    assert_eq!(cpu.regs[1], 0xc9); // pmovmskb ecx, mm0
}

#[test]
fn mmx_registers_alias_the_x87_and_emms_frees_them() {
    // fld1; movd mm2, eax; movq [0x3000], mm2; movd ecx, mm2
    let (mut cpu, mut memory) = machine(&[
        0xd9, 0xe8, 0x0f, 0x6e, 0xd0, 0x0f, 0x7f, 0x15, 0, 0x30, 0, 0, 0x0f, 0x7e, 0xd1,
    ]);
    cpu.regs[EAX] = 0xdead_beef;
    run(&mut cpu, &mut memory);
    assert_eq!(
        cpu.st[2],
        Ext80 {
            sign_exponent: 0xffff,
            significand: 0xdead_beef
        }
    );
    assert_eq!((cpu.ftw, cpu.fsw & 0x3800), (0, 0));
    assert_eq!(memory.read32(0x3000), Ok(0xdead_beef));
    assert_eq!(cpu.regs[1], 0xdead_beef);
    let (mut cpu, mut memory) = machine(&[0x0f, 0x6e, 0xd0, 0x0f, 0x77]);
    run(&mut cpu, &mut memory);
    assert_eq!(cpu.ftw, 0xffff);
}
