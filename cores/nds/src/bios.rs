//! Direct-boot BIOS services implemented in Rust, without external ROMs.

use crate::cpu::{Bus, Cpu};
use crate::devices::crc16;
use crate::hardware::BusView;

/// A BIOS call may suspend in IntrWait. The scheduler lets the IRQ handler
/// run before checking its BIOS interrupt flags again.
pub enum Outcome {
    Done(u32),
    Wait(u32),
    Unsupported,
}

pub fn swi(cpu: &mut Cpu, bus: &mut BusView<'_>, function: u8) -> Outcome {
    let [r0, r1, r2, r3] = [cpu.r[0], cpu.r[1], cpu.r[2], cpu.r[3]];
    match function {
        3 => return Outcome::Done(r0.saturating_mul(4).max(1)),
        4 | 5 => {
            let flags = if function == 5 { 1 } else { r1 };
            let location = if bus.core == 0 {
                bus.tcm.dtcm_base() + 0x3ff8
            } else {
                0x0380_fff8
            };
            let mut checked = bus.read32(location);
            if function == 5 || r0 != 0 {
                checked &= !flags;
                bus.write32(location, checked);
            }
            bus.hw.ports[bus.core].ime = true;
            return Outcome::Wait(flags);
        }
        6 | 7 if function == 6 || bus.core == 1 => cpu.halted = true,
        8 if bus.core == 1 => {
            bus.write16(0x0400_0504, if r0 == 0 { 0 } else { 0x200 });
        }
        9 => {
            let a = r0 as i32;
            let b = r1 as i32;
            let (q, rem) = if b == 0 {
                (if a < 0 { 1i32 } else { -1i32 }, a)
            } else {
                (a.wrapping_div(b), a.wrapping_rem(b))
            };
            cpu.r[0] = q as u32;
            cpu.r[1] = rem as u32;
            cpu.r[3] = q.unsigned_abs();
        }
        0xb | 0xc => {
            let width = if function == 0xc || r2 & (1 << 26) != 0 {
                4
            } else {
                2
            };
            let count = r2 & 0x1f_ffff;
            let mut source = r0 & !(width - 1);
            let mut destination = r1 & !(width - 1);
            let fill = r2 & (1 << 24) != 0;
            for _ in 0..count {
                if width == 4 {
                    let value = bus.read32(source);
                    bus.write32(destination, value);
                } else {
                    let value = bus.read16(source);
                    bus.write16(destination, value);
                }
                if !fill {
                    source = source.wrapping_add(width);
                }
                destination = destination.wrapping_add(width);
            }
            return Outcome::Done(count.saturating_mul(2).saturating_add(12));
        }
        0xd => cpu.r[0] = r0.isqrt(),
        0xe => {
            let mut crc = r0 as u16;
            for i in 0..r2 {
                crc = crc16(crc, &[bus.read8(r1.wrapping_add(i))]);
            }
            cpu.r[0] = u32::from(crc);
            return Outcome::Done(r2.saturating_mul(4).saturating_add(16));
        }
        0xf => cpu.r[0] = 0,
        0x10 => {
            let source_len = u32::from(bus.read16(r2));
            let source_width = bus.read8(r2 + 2) as u32;
            let dest_width = bus.read8(r2 + 3) as u32;
            let offset = bus.read32(r2 + 4);
            if ![1, 2, 4, 8].contains(&source_width) || ![1, 2, 4, 8, 16, 32].contains(&dest_width)
            {
                return Outcome::Unsupported;
            }
            let mut output = 0u32;
            let mut bits = 0;
            let mut dest = r1;
            for i in 0..source_len {
                let input = u32::from(bus.read8(r0.wrapping_add(i)));
                for shift in (0..8).step_by(source_width as usize) {
                    let value = (input >> shift) & ((1 << source_width) - 1);
                    let value = if value != 0 || offset >> 31 != 0 {
                        value.wrapping_add(offset & 0x7fff_ffff)
                    } else {
                        0
                    };
                    output |= value.wrapping_shl(bits);
                    bits += dest_width;
                    if bits == 32 {
                        bus.write32(dest, output);
                        dest = dest.wrapping_add(4);
                        bits = 0;
                        output = 0;
                    }
                }
            }
            if bits != 0 {
                bus.write32(dest, output);
            }
        }
        0x11 | 0x14 | 0x16 | 0x18 if bus.core == 0 || function == 0x11 || function == 0x14 => {
            let header = bus.read32(r0);
            let length = (header >> 8) as usize;
            let mut source = r0.wrapping_add(4);
            let mut out = Vec::with_capacity(length);
            match function {
                0x11 => {
                    while out.len() < length {
                        let flags = bus.read8(source);
                        source = source.wrapping_add(1);
                        for bit in (0..8).rev() {
                            if out.len() == length {
                                break;
                            }
                            if flags & (1 << bit) == 0 {
                                out.push(bus.read8(source));
                                source = source.wrapping_add(1);
                            } else {
                                let a = bus.read8(source);
                                let b = bus.read8(source.wrapping_add(1));
                                source = source.wrapping_add(2);
                                let distance = (((a as usize & 15) << 8) | b as usize) + 1;
                                if distance > out.len() {
                                    return Outcome::Unsupported;
                                }
                                for _ in 0..usize::from((a >> 4) + 3).min(length - out.len()) {
                                    out.push(out[out.len() - distance]);
                                }
                            }
                        }
                    }
                }
                0x14 => {
                    while out.len() < length {
                        let control = bus.read8(source);
                        source = source.wrapping_add(1);
                        let count =
                            usize::from(control & 0x7f) + if control & 0x80 != 0 { 3 } else { 1 };
                        if control & 0x80 != 0 {
                            let value = bus.read8(source);
                            source = source.wrapping_add(1);
                            out.resize((out.len() + count).min(length), value);
                        } else {
                            for _ in 0..count.min(length - out.len()) {
                                out.push(bus.read8(source));
                                source = source.wrapping_add(1);
                            }
                        }
                    }
                }
                0x16 => {
                    let mut value = 0u8;
                    for _ in 0..length {
                        value = value.wrapping_add(bus.read8(source));
                        source = source.wrapping_add(1);
                        out.push(value);
                    }
                }
                0x18 => {
                    let mut value = 0u16;
                    for _ in 0..length.div_ceil(2) {
                        value = value.wrapping_add(bus.read16(source));
                        source = source.wrapping_add(2);
                        out.extend_from_slice(&value.to_le_bytes());
                    }
                    out.truncate(length);
                }
                _ => unreachable!(),
            }
            if function == 0x18 {
                for (i, pair) in out.chunks(2).enumerate() {
                    bus.write16(
                        r1.wrapping_add(i as u32 * 2),
                        u16::from(pair[0]) | (u16::from(*pair.get(1).unwrap_or(&0)) << 8),
                    );
                }
            } else {
                for (i, &value) in out.iter().enumerate() {
                    bus.write8(r1.wrapping_add(i as u32), value);
                }
            }
            return Outcome::Done((length as u32).saturating_mul(2).saturating_add(16));
        }
        0x1a if bus.core == 1 => {
            cpu.r[0] = ((f64::from(r0.min(0x40)) * std::f64::consts::FRAC_PI_2 / 64.0).sin()
                * 32768.0)
                .round()
                .min(32767.0) as u32;
        }
        0x1b if bus.core == 1 => {
            cpu.r[0] = ((2f64.powf(f64::from(r0.min(0x300)) / 768.0) - 1.0) * 65536.0) as u32
        }
        0x1c if bus.core == 1 => {
            cpu.r[0] = (127.0 * 10f64.powf(-(f64::from(0x2d4u32.saturating_sub(r0))) / 200.0))
                .min(127.0) as u32
        }
        0x1f if bus.core == 1 => {
            bus.hw.ports[1].halt_requested = r2 & 0xc0 != 0;
            cpu.halted = true;
        }
        0x1f => bus.hw.ports[0].io[0x300] = r0 as u8,
        _ => {
            let _ = r3;
            return Outcome::Unsupported;
        }
    }
    Outcome::Done(16)
}
