//! Gekko loads and stores in the cached RAM mapping. EAX holds the effective
//! address for update forms, ECX the checked byte offset, EDX the data.
//! All exits precede any change to guest state, including in two-lane forms.

use super::{compile_x64::Asm, shared::*};
use std::mem::offset_of;

const EAX: u8 = 0;
const ECX: u8 = 1;
const EDX: u8 = 2;

pub(super) fn memory(a: &mut Asm, w: u32, layout: &Layout, exits: &mut Vec<usize>) -> bool {
    let (d, base) = ((w >> 21) & 31, (w >> 16) & 31);
    let disp = Offset::Constant(w as i16 as i32 as u32);
    if let Some(op) = access(w) {
        let offset = if op.indexed {
            Offset::Register((w >> 11) & 31)
        } else {
            disp
        };
        address(a, base, offset, op.size, op.update);
        if op.load {
            if layout.fast_devices && op.size == 2 && !op.signed && !op.reversed && !op.update {
                let outside = a.jcc(7); // ja
                read(a, op.size, 0, false, false);
                let done = a.jmp();
                a.bind(outside);
                // Polling the CP sees the status cached at the last catch-up or burst.
                a.emit(&[0x81, 0xf9]);
                a.u32(CP_STATUS - 0x8000_0000);
                exits.push(a.jcc(5));
                a.emit(&[0x41, 0x8b, 0x96]); // mov edx,[r14+cp_status]
                a.u32(offset_of!(State, cp_status) as u32);
                a.bind(done);
            } else {
                exits.push(a.jcc(7));
                read(a, op.size, 0, op.signed, op.reversed);
            }
            a.store(EDX, gpr(d));
        } else {
            store_target(a, op.size, layout.fast_devices && !op.update && !op.reversed, exits);
            a.load(EDX, gpr(d));
            write(a, op.size, 0, op.reversed);
        }
        // stwu r1,-n(r1) stores the old r1.
        if op.update {
            a.store(EAX, gpr(base));
        }
        return true;
    }

    let op = w >> 26;
    if op == 46 || op == 47 {
        if op == 46 && base >= d {
            return false;
        }
        address(a, base, disp, 4 * (32 - d), false);
        exits.push(a.jcc(7));
        a.emit(&[0xf6, 0xc1, 3]); // test cl,3
        exits.push(a.jcc(5));
        for n in d..32 {
            let at = (4 * (n - d)) as u8;
            if op == 46 {
                read(a, 4, at, false, false);
                a.store(EDX, gpr(n));
            } else {
                a.load(EDX, gpr(n));
                write(a, 4, at, false);
            }
        }
        return true;
    }

    let Some((kind, load, update, offset)) = float_access(w) else {
        return false;
    };
    let mut integer = None;
    let size = match kind {
        Float::Double => 8,
        Float::Single | Float::Word => 4,
        Float::Quantized { one, gqr: n } => {
            let shift = if load { 16 } else { 0 };
            let value = layout.gqrs[n as usize];
            let format = (value >> shift) & 7;
            let bytes = match format {
                0 => 4,
                4 | 6 => 1,
                5 | 7 => 2,
                _ => return false,
            };
            // Only integer formats consume the signed six-bit scale.
            let mask = if format == 0 { 7 } else { 0x3f07 } << shift;
            a.load(EAX, gqr(n));
            if format == 0 {
                a.emit(&[0xa9]); // test eax, format
                a.u32(mask);
            } else {
                a.emit(&[0x25]); // and eax, mask
                a.u32(mask);
                a.emit(&[0x3d]); // cmp eax, format and scale at translation
                a.u32(value & mask);
                let scale = (((value >> shift) as i32) << 18) >> 26;
                integer = Some((format, scale, bytes, one));
            }
            exits.push(a.jcc(5));
            bytes * if one { 1 } else { 2 }
        }
    };
    address(a, base, offset, size, update);
    if load {
        exits.push(a.jcc(7));
    } else {
        let gather = layout.fast_devices && !update && matches!(kind, Float::Single | Float::Quantized { .. });
        store_target(a, size, gather, exits);
    }
    if let Some((format, scale, bytes, one)) = integer {
        quantized(a, d, load, format, scale, bytes, one);
    } else {
        match (kind, load) {
            (Float::Double, true) => {
                read(a, 8, 0, false, false);
                a.emit(&[0x49, 0x89, 0x94, 0x24]); // mov [r12+fpr],rdx
                a.u32(fpr(d, 0, false) as u32);
            }
            (Float::Double | Float::Word, false) => {
                a.emit(&[0x49, 0x8b, 0x94, 0x24]); // mov rdx,[r12+fpr]
                a.u32(fpr(d, 0, false) as u32);
                write(a, size, 0, false);
            }
            (Float::Word, true) => unreachable!(),
            (Float::Single | Float::Quantized { .. }, true) => {
                if size == 8 {
                    read(a, 8, 0, false, false);
                    a.emit(&[0x48, 0xc1, 0xca, 32]); // ror rdx,32: first single in the low word
                    a.emit(&[0x66, 0x48, 0x0f, 0x6e, 0xc2]); // movq xmm0,rdx
                    // The helper preserves signaling NaNs that cvtps2pd would quiet.
                    a.emit(&[0x0f, 0x28, 0xc8]); // movaps xmm1,xmm0
                    a.emit(&[0x0f, 0xc2, 0xc9, 3]); // cmpunordps xmm1,xmm1
                    a.emit(&[0x0f, 0x50, 0xd1, 0x85, 0xd2]); // movmskps edx,xmm1 ; test edx,edx
                    exits.push(a.jcc(5));
                } else {
                    read(a, 4, 0, false, false);
                    a.emit(&[0x66, 0x0f, 0x6e, 0xc2]); // movd xmm0,edx (upper bits zero)
                    a.emit(&[0x0f, 0x2e, 0xc0]); // ucomiss xmm0,xmm0
                    exits.push(a.jcc(10)); // jp: NaN
                    if kind == Float::Single {
                        a.emit(&[0x0f, 0x14, 0xc0]); // unpcklps xmm0,xmm0
                    } else {
                        a.emit(&[0xba]); // mov edx,1.0f
                        a.u32(1f32.to_bits());
                        a.emit(&[0x66, 0x0f, 0x3a, 0x22, 0xc2, 1]); // pinsrd xmm0,edx,1
                    }
                }
                a.emit(&[0x0f, 0x5a, 0xc0]); // cvtps2pd xmm0,xmm0
                a.emit(&[0x66, 0x41, 0x0f, 0x11, 0x84, 0x24]); // movupd [r12+fpr],xmm0
                a.u32(fpr(d, 0, false) as u32);
            }
            (Float::Single | Float::Quantized { .. }, false) => {
                for lane in 0..size / 4 {
                    a.emit(&[0xf2, 0x41, 0x0f, 0x5a, 0x84, 0x24]); // cvtsd2ss xmm0,[r12+fpr]
                    a.u32(fpr(d, lane, false) as u32);
                    a.emit(&[0x66, 0x0f, 0x7e, 0xc2]); // movd edx,xmm0
                    if kind != Float::Single {
                        // Only psq_st flushes a denormal to signed zero.
                        a.emit(&[0xf7, 0xc2]);
                        a.u32(0x7f80_0000);
                        let normal = a.jcc(5);
                        a.emit(&[0x81, 0xe2]);
                        a.u32(0x8000_0000);
                        a.bind(normal);
                    }
                    write(a, 4, (4 * lane) as u8, false);
                }
            }
        }
    }
    if update {
        a.store(EAX, gpr(base));
    }
    true
}

/// When the store misses RAM, accept a FIFO write only if it cannot trigger
/// a burst. The same store instructions then address the gather buffer via
/// R13 + RCX. There are no further guards after updating the byte count.
fn store_target(a: &mut Asm, size: u32, gather: bool, exits: &mut Vec<usize>) {
    if !gather {
        exits.push(a.jcc(7));
        return;
    }
    let ram = a.jcc(6); // jbe
    a.emit(&[0x81, 0xe9]); // sub ecx,FIFO offset
    a.u32(FIFO - 0x8000_0000);
    a.emit(&[0x81, 0xf9]);
    a.u32(FIFO_SIZE);
    exits.push(a.jcc(3)); // jae
    a.emit(&[0x4d, 0x8b, 0x86]); // mov r8,[r14+machine]
    a.u32(offset_of!(State, machine) as u32);
    a.emit(&[0x41, 0x0f, 0xb6, 0x88]); // movzx ecx,byte [r8+gathered]
    a.u32(GATHER_COUNT);
    a.emit(&[0x83, 0xf9, 32 - size as u8]);
    exits.push(a.jcc(3));
    a.emit(&[0x41, 0x80, 0x80]); // add byte [r8+gathered],size
    a.u32(GATHER_COUNT);
    a.emit(&[size as u8]);
    a.emit(&[0x49, 0x8d, 0x8c, 0x08]); // lea rcx,[r8+rcx+gather]
    a.u32(GATHER_BYTES);
    a.emit(&[0x4c, 0x29, 0xe9]); // sub rcx,r13
    a.bind(ram);
}

fn constant(a: &mut Asm, xmm: u8, value: f64) {
    if value == 0.0 {
        a.emit(&[0x0f, 0x57, 0xc0 | (xmm << 3) | xmm]); // xorps
    } else {
        a.emit(&[0x48, 0xbe]); // movabs rsi,value
        a.imm64(value.to_bits());
        a.emit(&[0x66, 0x48, 0x0f, 0x6e, 0xc6 | (xmm << 3)]); // movq xmm,rsi
    }
}

/// Integer lanes scale exactly in a double. For stores, minsd selects its
/// second operand on NaN, matching the interpreter's saturation to maximum.
fn quantized(a: &mut Asm, d: u32, load: bool, format: u32, scale: i32, bytes: u32, one: bool) {
    if scale != 0 {
        constant(a, 1, 2f64.powi(if load { -scale } else { scale }));
    }
    if !load {
        let (min, max) = match format {
            4 => (0., 255.),
            5 => (0., 65535.),
            6 => (-128., 127.),
            _ => (-32768., 32767.),
        };
        constant(a, 2, max);
        constant(a, 3, min);
    }
    for lane in 0..if one { 1 } else { 2 } {
        let at = (lane * bytes) as u8;
        if load {
            read(a, bytes, at, format >= 6, false);
            a.emit(&[0xf2, 0x0f, 0x2a, 0xc2]); // cvtsi2sd xmm0,edx
        } else {
            a.emit(&[0xf2, 0x41, 0x0f, 0x10, 0x84, 0x24]); // movsd xmm0,[r12+fpr]
            a.u32(fpr(d, lane, false) as u32);
        }
        if scale != 0 {
            a.emit(&[0xf2, 0x0f, 0x59, 0xc1]); // mulsd xmm0,xmm1
        }
        if load {
            a.emit(&[0xf2, 0x41, 0x0f, 0x11, 0x84, 0x24]); // movsd [r12+fpr],xmm0
            a.u32(fpr(d, lane, false) as u32);
        } else {
            a.emit(&[0xf2, 0x0f, 0x5d, 0xc2]); // minsd xmm0,xmm2
            a.emit(&[0xf2, 0x0f, 0x5f, 0xc3]); // maxsd xmm0,xmm3
            a.emit(&[0xf2, 0x0f, 0x2c, 0xd0]); // cvttsd2si edx,xmm0
            write(a, bytes, at, false);
        }
    }
    if load && one {
        a.emit(&[0x48, 0xba]); // movabs rdx,1.0
        a.imm64(1f64.to_bits());
        a.emit(&[0x49, 0x89, 0x94, 0x24]);
        a.u32(fpr(d, 1, false) as u32);
    }
}

/// Form a 32-bit wrapping effective address and compare its offset in
/// 0x80000000..0x81800000 against the last valid start of this transfer.
/// A 32-bit destination also clears the upper half of the host index.
fn address(a: &mut Asm, base: u32, offset: Offset, size: u32, update: bool) {
    let mut displacement = 0x8000_0000u32;
    match offset {
        Offset::Constant(value) if base == 0 => {
            a.emit(&[0xb9]); // mov ecx,offset
            a.u32(value.wrapping_add(displacement));
        }
        Offset::Constant(value) => {
            a.load(EAX, gpr(base));
            if update && value != 0 {
                a.emit(&[0x05]); // add eax,imm32
                a.u32(value);
            } else {
                displacement = displacement.wrapping_add(value);
            }
            a.emit(&[0x8d, 0x88]); // lea ecx,[rax+disp32]
            a.u32(displacement);
        }
        Offset::Register(b) => {
            a.load(EAX, gpr(b));
            if base != 0 {
                a.load(ECX, gpr(base));
                if update {
                    a.emit(&[0x01, 0xc8]); // add eax,ecx
                    a.emit(&[0x8d, 0x88]);
                } else {
                    a.emit(&[0x8d, 0x8c, 0x08]); // lea ecx,[rax+rcx+disp32]
                }
            } else {
                a.emit(&[0x8d, 0x88]);
            }
            a.u32(displacement);
        }
    }
    a.emit(&[0x81, 0xf9]); // cmp ecx,limit
    a.u32(RAM_SIZE - size);
}

/// Read [r13 + rcx + at] to EDX (RDX for doubles). Byte-reversed PowerPC
/// operations already use the host byte order.
fn read(a: &mut Asm, size: u32, at: u8, signed: bool, reversed: bool) {
    match size {
        1 => a.emit(&[0x41, 0x0f, if signed { 0xbe } else { 0xb6 }]),
        2 if reversed => a.emit(&[0x41, 0x0f, 0xb7]),
        2 => a.emit(&[0x66, 0x41, 0x0f, 0x38, 0xf0]), // movbe dx,m16
        4 if reversed => a.emit(&[0x41, 0x8b]),
        4 => a.emit(&[0x41, 0x0f, 0x38, 0xf0]),
        8 => a.emit(&[0x49, 0x0f, 0x38, 0xf0]),
        _ => unreachable!(),
    }
    a.emit(&[0x54, 0x0d, at]);
    if size == 2 && !reversed {
        a.emit(&[0x0f, if signed { 0xbf } else { 0xb7 }, 0xd2]);
    }
}

/// Write the low bytes of RDX to [r13 + rcx + at].
fn write(a: &mut Asm, size: u32, at: u8, reversed: bool) {
    match size {
        1 => a.emit(&[0x41, 0x88]),
        2 if reversed => a.emit(&[0x66, 0x41, 0x89]),
        2 => a.emit(&[0x66, 0x41, 0x0f, 0x38, 0xf1]),
        4 if reversed => a.emit(&[0x41, 0x89]),
        4 => a.emit(&[0x41, 0x0f, 0x38, 0xf1]),
        8 => a.emit(&[0x49, 0x0f, 0x38, 0xf1]),
        _ => unreachable!(),
    }
    a.emit(&[0x54, 0x0d, at]);
}

#[test]
fn memory_blocks_match_registers_and_written_bytes() {
    if !super::supported() {
        return;
    }
    let mut gc = crate::GameCube::new();
    gc.jit.enabled = true;
    gc.jit.verify = true;
    gc.cpu_mut().msr |= MSR_FP;
    // End each block immediately after the memory operation. The block verifier
    // compares all registers (including the updated base) and any stored bytes.
    let mut words = Vec::new();
    for op in 32..=55 {
        let d = if matches!(op, 46 | 47) { 28 } else { 4 };
        let disp = if matches!(op, 46 | 47) { 0xfffc } else { 0xfffd };
        words.push((op << 26 | d << 21 | 3 << 16 | disp, 0));
    }
    words.push((37 << 26 | 3 << 21 | 3 << 16 | 0xffe0, 0)); // stwu r3,-32(r3)
    for x in 0..1024 {
        let w = 31 << 26 | 4 << 21 | 3 << 16 | 5 << 11 | x << 1;
        if access(w).is_some() || float_access(w).is_some() {
            words.push((w, 0));
        }
    }
    for gqr in [0, 0x0104_0104, 0x3f05_3f05, 0x2006_2006, 0x1f07_1f07] {
        for one in [0, 1] {
            for op in [56, 57, 60, 61] {
                words.push((op << 26 | 4 << 21 | 3 << 16 | one << 15 | 2 << 12 | 0xffd, gqr));
            }
            for x in [6, 7, 38, 39] {
                words.push((4 << 26 | 4 << 21 | 3 << 16 | 5 << 11 | one << 10 | 2 << 7 | x << 1, gqr));
            }
        }
    }
    for (i, (w, format)) in words.into_iter().enumerate() {
        let pc = 0x8000_4000 + 8 * i as u32;
        gc.memory_mut().write_u32(pc, w).unwrap();
        gc.memory_mut().write_u32(pc + 4, 0x4bff_fffc).unwrap();
        for pair in [[-2.75, 120.5], [f64::NAN, f64::NEG_INFINITY], [1e-40, -1e-40]] {
            let cpu = gc.cpu_mut();
            cpu.pc = pc;
            cpu.gpr[3] = 0x8002_0020;
            cpu.gpr[4] = 0x81ff_00ef;
            cpu.gpr[5] = 0xffff_fffd;
            cpu.spr[914] = format;
            gc.fpu_mut().registers[4] = pair.map(f64::to_bits);
            gc.memory_mut().write_u64(0x8002_001d, 0xab01_2345_bf80_0000).unwrap();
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

#[test]
fn unfilled_fifo_stores_and_status_polls_stay_in_the_block() {
    if !super::supported() {
        return;
    }
    let mut gc = crate::GameCube::new();
    gc.jit.enabled = true;
    gc.cpu_mut().msr |= MSR_FP;
    gc.cpu_mut().pc = 0x8000_4000;
    gc.cpu_mut().gpr[3] = FIFO;
    gc.cpu_mut().gpr[4] = 0x1234_5678;
    gc.cpu_mut().gpr[5] = CP_STATUS;
    gc.cpu_mut().spr[913] = 0x0107; // signed halfwords, scale 1
    gc.fpu_mut().registers[4] = [1.5f64.to_bits(), (-2.25f64).to_bits()];
    let words = [
        36 << 26 | 4 << 21 | 3 << 16,           // stw
        52 << 26 | 4 << 21 | 3 << 16,           // stfs
        60 << 26 | 4 << 21 | 3 << 16 | 1 << 12, // psq_st signed
        60 << 26 | 4 << 21 | 3 << 16,           // psq_st singles
        40 << 26 | 6 << 21 | 5 << 16,           // lhz CP status
        0x4800_0004,
    ];
    for (i, w) in words.iter().enumerate() {
        gc.memory_mut().write_u32(0x8000_4000 + 4 * i as u32, *w).unwrap();
    }
    assert_eq!(gc.run(words.len() as u64).executed, words.len() as u64);
    assert_eq!(gc.jit.stats.instructions, words.len() as u64);
    assert_eq!(gc.cpu().gpr[6], u32::from(gc.memory().devices.cp_status()));
    assert_eq!(gc.memory().devices.gathered, 20);
    assert_eq!(
        &gc.memory().devices.gather[..20],
        &[
            0x12, 0x34, 0x56, 0x78, 0x3f, 0xc0, 0, 0, 0, 3, 0xff, 0xfc, 0x3f, 0xc0, 0, 0, 0xc0, 0x10, 0, 0,
        ]
    );
}

#[test]
fn paired_store_guards_the_entire_range_and_the_translated_format_before_updating() {
    if !super::supported() {
        return;
    }
    let mut gc = crate::GameCube::new();
    gc.jit.enabled = true;
    gc.jit.verify = true;
    gc.cpu_mut().msr |= MSR_FP;
    gc.cpu_mut().pc = 0x8000_4000;
    gc.cpu_mut().gpr[3] = 0x817f_fff8;
    gc.fpu_mut().registers[4] = [1.5f64.to_bits(), 2.5f64.to_bits()];
    // psq_stu f4,4(r3),0,0 aims at the last four bytes of RAM.
    let store = 61 << 26 | 4 << 21 | 3 << 16 | 4;
    gc.memory_mut().write_u32(0x8000_4000, store).unwrap();
    gc.memory_mut().write_u32(0x8000_4004, 0x4bff_fffc).unwrap();
    gc.memory_mut().write_u32(0x817f_fffc, 0xaabb_ccdd).unwrap();
    assert_eq!(gc.run(2).executed, 0);
    assert_eq!(gc.cpu().gpr[3], 0x817f_fff8);
    assert_eq!(gc.memory().read_u32(0x817f_fffc).unwrap(), 0xaabb_ccdd);
    // Re-enter the same block with two unsigned bytes instead of two singles.
    gc.cpu_mut().spr[912] = 4;
    assert_eq!(gc.run(2).executed, 2);
    assert_eq!(gc.cpu().gpr[3], 0x817f_fffc);
    assert_eq!(gc.memory().read_u32(0x817f_fffc).unwrap(), 0x0102_ccdd);
}
