//! Functional packed-integer R5900 operations. Lane zero is the least
//! significant lane. No pipeline timing or multiply-accumulate hazards yet.
//!
//! Encodings and hardware behaviour checked against primary references:
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/R5900OpcodeTables.cpp>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/MMI.cpp>
//! <https://github.com/unknownbrackets/ps2autotests/tree/master/tests/cpu/ee_simd>
//! This is an independent implementation; no external emulator code is included.

#[derive(Clone, Copy)]
enum Alu {
    Add,
    Sub,
    SignedAdd,
    SignedSub,
    UnsignedAdd,
    UnsignedSub,
    Greater,
    Equal,
    Min,
    Max,
}

fn mask(width: u32) -> u64 {
    u64::MAX >> (64 - width)
}

fn lane(value: u128, index: usize, width: u32) -> u64 {
    ((value >> (index as u32 * width)) as u64) & mask(width)
}

fn signed(value: u64, width: u32) -> i64 {
    ((value << (64 - width)) as i64) >> (64 - width)
}

fn pack(width: u32, mut value: impl FnMut(usize) -> u64) -> u128 {
    let mut result = 0;
    for index in 0..(128 / width) as usize {
        result |= u128::from(value(index) & mask(width)) << (index as u32 * width);
    }
    result
}

fn alu(a: u128, b: u128, width: u32, op: Alu) -> u128 {
    pack(width, |i| {
        let (x, y) = (lane(a, i, width), lane(b, i, width));
        let (sx, sy) = (signed(x, width), signed(y, width));
        let min = -(1i64 << (width - 1));
        let max = (1i64 << (width - 1)) - 1;
        match op {
            Alu::Add => x.wrapping_add(y),
            Alu::Sub => x.wrapping_sub(y),
            Alu::SignedAdd => (sx + sy).clamp(min, max) as u64,
            Alu::SignedSub => (sx - sy).clamp(min, max) as u64,
            Alu::UnsignedAdd => (x + y).min(mask(width)),
            Alu::UnsignedSub => x.saturating_sub(y),
            Alu::Greater => {
                if sx > sy {
                    mask(width)
                } else {
                    0
                }
            }
            Alu::Equal => {
                if x == y {
                    mask(width)
                } else {
                    0
                }
            }
            Alu::Min => sx.min(sy) as u64,
            Alu::Max => sx.max(sy) as u64,
        }
    })
}

fn interleave(a: u128, b: u128, width: u32, upper: bool) -> u128 {
    let start = if upper { (64 / width) as usize } else { 0 };
    pack(width, |i| {
        lane(if i & 1 == 0 { b } else { a }, start + i / 2, width)
    })
}

fn compact(a: u128, b: u128, width: u32) -> u128 {
    let half = (64 / width) as usize;
    pack(width, |i| {
        lane(if i < half { b } else { a }, 2 * (i % half), width)
    })
}

fn permute(value: u128, width: u32, order: &[usize]) -> u128 {
    pack(width, |i| lane(value, order[i], width))
}

fn absolute(value: u128, width: u32) -> u128 {
    let max = (1i64 << (width - 1)) - 1;
    pack(width, |i| {
        signed(lane(value, i, width), width).abs().min(max) as u64
    })
}

fn colour(value: u128, expand: bool) -> u128 {
    // RGBA5551 words place their components at bits 0,5,10,15. Expanded
    // components occupy the upper five bits of R/G/B bytes and the alpha MSB.
    pack(32, |i| {
        let input = lane(value, i, 32);
        let mut output = 0;
        for (packed, unpacked, size) in [(0, 3, 5), (5, 11, 5), (10, 19, 5), (15, 31, 1)] {
            let (from, to) = if expand {
                (packed, unpacked)
            } else {
                (unpacked, packed)
            };
            output |= ((input >> from) & mask(size)) << to;
        }
        output
    })
}

fn mmi0(sub: u32, a: u128, b: u128) -> Option<u128> {
    use Alu::*;
    let spec = match sub {
        0 => (32, Add),
        1 => (32, Sub),
        2 => (32, Greater),
        3 => (32, Max),
        4 => (16, Add),
        5 => (16, Sub),
        6 => (16, Greater),
        7 => (16, Max),
        8 => (8, Add),
        9 => (8, Sub),
        10 => (8, Greater),
        16 => (32, SignedAdd),
        17 => (32, SignedSub),
        20 => (16, SignedAdd),
        21 => (16, SignedSub),
        24 => (8, SignedAdd),
        25 => (8, SignedSub),
        18 | 22 | 26 => return Some(interleave(a, b, 32 >> ((sub - 18) / 4), false)),
        19 | 23 | 27 => return Some(compact(a, b, 32 >> ((sub - 19) / 4))),
        30 | 31 => return Some(colour(b, sub == 30)),
        _ => return None,
    };
    Some(alu(a, b, spec.0, spec.1))
}

fn mmi1(sub: u32, a: u128, b: u128, sa: u32) -> Option<u128> {
    use Alu::*;
    let spec = match sub {
        1 | 5 => return Some(absolute(b, if sub == 1 { 32 } else { 16 })),
        2 => (32, Equal),
        3 => (32, Min),
        4 => {
            return Some(pack(16, |i| {
                let (x, y) = (lane(a, i, 16), lane(b, i, 16));
                if i < 4 { x.wrapping_sub(y) } else { x + y }
            }));
        }
        6 => (16, Equal),
        7 => (16, Min),
        10 => (8, Equal),
        16 => (32, UnsignedAdd),
        17 => (32, UnsignedSub),
        20 => (16, UnsignedAdd),
        21 => (16, UnsignedSub),
        24 => (8, UnsignedAdd),
        25 => (8, UnsignedSub),
        18 | 22 | 26 => return Some(interleave(a, b, 32 >> ((sub - 18) / 4), true)),
        27 => {
            // SA stores bytes modulo sixteen, not a bit shift count. Taking
            // the low 128 bits of ((rs:rt) >> (8*SA)) never shifts by 128.
            let shift = (sa & 15) * 8;
            return Some(if shift == 0 {
                b
            } else {
                (b >> shift) | (a << (128 - shift))
            });
        }
        _ => return None,
    };
    Some(alu(a, b, spec.0, spec.1))
}

fn variable_shift(a: u128, b: u128, op: u32) -> u128 {
    pack(64, |i| {
        let shift = lane(a, i * 2, 32) as u32 & 31;
        let value = lane(b, i * 2, 32) as u32;
        let result = match op {
            0 => value << shift,
            1 => value >> shift,
            _ => ((value as i32) >> shift) as u32,
        };
        result as i32 as i64 as u64
    })
}

fn pure(function: u32, sub: u32, a: u128, b: u128, hi: u128, lo: u128, sa: u32) -> Option<u128> {
    Some(match (function, sub) {
        (8, _) => return mmi0(sub, a, b),
        (40, _) => return mmi1(sub, a, b, sa),
        (9, 2) => variable_shift(a, b, 0),
        (9, 3) => variable_shift(a, b, 1),
        (41, 3) => variable_shift(a, b, 2),
        (9, 8) => hi,
        (9, 9) => lo,
        (9, 10) => pack(16, |i| {
            lane(
                if i & 1 == 0 { b } else { a },
                if i & 1 == 0 { i / 2 } else { i / 2 + 4 },
                16,
            )
        }),
        (41, 10) => pack(16, |i| lane(if i & 1 == 0 { b } else { a }, i & !1, 16)),
        (9, 14) => (a << 64) | u128::from(b as u64),
        (41, 14) => (b & (u128::from(u64::MAX) << 64)) | (a >> 64),
        (9, 18) => a & b,
        (9, 19) => a ^ b,
        (41, 18) => a | b,
        (41, 19) => !(a | b),
        (9, 26) => permute(b, 16, &[2, 1, 0, 3, 6, 5, 4, 7]),
        (9, 27) => permute(b, 16, &[3, 2, 1, 0, 7, 6, 5, 4]),
        (9, 30) => permute(b, 32, &[2, 1, 0, 3]),
        (9, 31) => permute(b, 32, &[1, 2, 0, 3]),
        (41, 26) => permute(b, 16, &[0, 2, 1, 3, 4, 6, 5, 7]),
        (41, 27) => permute(b, 16, &[0, 0, 0, 0, 4, 4, 4, 4]),
        (41, 30) => permute(b, 32, &[0, 2, 1, 3]),
        (48, 0 | 1) => pack(32, |i| {
            lane(
                if i & 1 == 0 { lo } else { hi },
                (i / 2) * 2 + sub as usize,
                32,
            )
        }),
        (48, 2) => pack(64, |i| {
            let accumulator = (lane(hi, i * 2, 32) << 32) | lane(lo, i * 2, 32);
            (accumulator as i64).clamp(i32::MIN as i64, i32::MAX as i64) as u64
        }),
        (48, 3) => pack(16, |i| {
            lane(
                if i % 4 < 2 { lo } else { hi },
                (i / 4) * 4 + (i % 2) * 2,
                16,
            )
        }),
        (48, 4) => pack(16, |i| {
            let word = lane(if i % 4 < 2 { lo } else { hi }, (i / 4) * 2 + i % 2, 32) as i32;
            word.clamp(i16::MIN as i32, i16::MAX as i32) as u64
        }),
        (52 | 54 | 55 | 60 | 62 | 63, _) => {
            let width = if function < 60 { 16 } else { 32 };
            let shift = sub & (width - 1);
            pack(width, |i| {
                let value = lane(b, i, width);
                match function & 7 {
                    4 => value << shift,
                    6 => value >> shift,
                    _ => (signed(value, width) >> shift) as u64,
                }
            })
        }
        _ => return None,
    })
}

/// Which word of HI (true) or LO each of the eight halfword products of PMULTH and its relatives
/// lands in.
const HALFWORD_SLOTS: [(bool, usize); 8] = [
    (false, 0),
    (false, 1),
    (true, 0),
    (true, 1),
    (false, 2),
    (false, 3),
    (true, 2),
    (true, 3),
];
fn halfword_result(lo: &[u32; 4], hi: &[u32; 4]) -> u128 {
    pack(32, |i| {
        u64::from(match i {
            0 => lo[0],
            1 => hi[0],
            2 => lo[2],
            _ => hi[2],
        })
    })
}

fn quotient(a: u32, b: u32, unsigned: bool) -> (u32, u32) {
    if b == 0 {
        (
            if !unsigned && (a as i32) < 0 {
                1
            } else {
                u32::MAX
            },
            a,
        )
    } else if unsigned {
        (a / b, a % b)
    } else if a == i32::MIN as u32 && b == u32::MAX {
        (a, 0)
    } else {
        (
            ((a as i32) / (b as i32)) as u32,
            ((a as i32) % (b as i32)) as u32,
        )
    }
}

/// Executes supported packed MMI instructions. Unsupported encodings return
/// false without changing any register, including a host-poisoned `$zero`.
/// Inputs are snapshotted before any write, so rd may alias either source.
pub fn execute(
    instruction: u32,
    r: &mut [u128; 32],
    hi: &mut u128,
    lo: &mut u128,
    sa: u32,
) -> bool {
    if instruction >> 26 != 28 {
        return false;
    }
    let rs = ((instruction >> 21) & 31) as usize;
    let rt = ((instruction >> 16) & 31) as usize;
    let rd = ((instruction >> 11) & 31) as usize;
    let sub = (instruction >> 6) & 31;
    let function = instruction & 63;
    let (a, b) = (
        if rs == 0 { 0 } else { r[rs] },
        if rt == 0 { 0 } else { r[rt] },
    );
    let (old_hi, old_lo) = (*hi, *lo);
    let value = if let Some(value) = pure(function, sub, a, b, old_hi, old_lo, sa) {
        Some(value)
    } else {
        match (function, sub) {
            (41, 8) => {
                *hi = a;
                None
            }
            (41, 9) => {
                *lo = a;
                None
            }
            (49, 0) => {
                // PMTHL.LW replaces alternating words; the other words survive.
                *lo = pack(32, |i| {
                    if i & 1 == 0 {
                        lane(a, i, 32)
                    } else {
                        lane(old_lo, i, 32)
                    }
                });
                *hi = pack(32, |i| {
                    if i & 1 == 0 {
                        lane(a, i + 1, 32)
                    } else {
                        lane(old_hi, i, 32)
                    }
                });
                None
            }
            (9, 0 | 4 | 12) | (41, 0 | 12) => {
                // PMULTW/UW, PMADDW/UW and PMSUBW use the two even words.
                // Each accumulator joins the low words of its HI/LO bank.
                // Sign-extend both result halves independently on writeback.
                let unsigned = function == 41;
                let products = pack(64, |i| {
                    let (x, y) = (lane(a, i * 2, 32), lane(b, i * 2, 32));
                    let product = if unsigned {
                        x * y
                    } else {
                        ((x as i32 as i64) * (y as i32 as i64)) as u64
                    };
                    let acc = (lane(old_hi, i * 2, 32) << 32) | lane(old_lo, i * 2, 32);
                    match sub {
                        0 => acc.wrapping_add(product),
                        4 => acc.wrapping_sub(product),
                        _ => product,
                    }
                });
                *lo = pack(64, |i| {
                    lane(products, i * 2, 32) as u32 as i32 as i64 as u64
                });
                *hi = pack(64, |i| {
                    lane(products, i * 2 + 1, 32) as u32 as i32 as i64 as u64
                });
                Some(products)
            }
            (9, 16 | 20 | 28) => {
                // PMADDH, PMSUBH and PMULTH: eight signed halfword products. Product n lands in
                // one word of LO or HI, in the order LO0 LO1 HI0 HI1 LO2 LO3 HI2 HI3; PMADDH adds
                // to what the word held, PMSUBH subtracts from it, PMULTH replaces it. rd gets
                // LO0 HI0 LO2 HI2.
                let mut lo_words: [u32; 4] = std::array::from_fn(|i| lane(old_lo, i, 32) as u32);
                let mut hi_words: [u32; 4] = std::array::from_fn(|i| lane(old_hi, i, 32) as u32);
                for (n, (high, word)) in HALFWORD_SLOTS.into_iter().enumerate() {
                    let product = signed(lane(a, n, 16), 16) * signed(lane(b, n, 16), 16);
                    let target = if high {
                        &mut hi_words[word]
                    } else {
                        &mut lo_words[word]
                    };
                    *target = match sub {
                        16 => target.wrapping_add(product as u32),
                        20 => target.wrapping_sub(product as u32),
                        _ => product as u32,
                    };
                }
                *lo = pack(32, |i| u64::from(lo_words[i]));
                *hi = pack(32, |i| u64::from(hi_words[i]));
                Some(halfword_result(&lo_words, &hi_words))
            }
            (9, 17 | 21) => {
                // PHMADH and PHMSBH: each pair of halfword products n, n+1 gives the first word
                // of its slot pair (the odd product plus, or minus, the even one) and, in the
                // second word, the odd product (PHMADH) or its complement (PHMSBH). The four pairs
                // fill LO0-1, HI0-1, LO2-3 and HI2-3, replacing them. rd gets LO0 HI0 LO2 HI2.
                let mut lo_words = [0u32; 4];
                let mut hi_words = [0u32; 4];
                for pair in 0..4 {
                    let product =
                        |n: usize| (signed(lane(a, n, 16), 16) * signed(lane(b, n, 16), 16)) as u32;
                    let odd = product(pair * 2 + 1);
                    let even = product(pair * 2);
                    let (first, second) = if sub == 17 {
                        (odd.wrapping_add(even), odd)
                    } else {
                        (odd.wrapping_sub(even), !odd)
                    };
                    let words = if pair & 1 == 0 {
                        &mut lo_words
                    } else {
                        &mut hi_words
                    };
                    words[pair / 2 * 2] = first;
                    words[pair / 2 * 2 + 1] = second;
                }
                *lo = pack(32, |i| u64::from(lo_words[i]));
                *hi = pack(32, |i| u64::from(hi_words[i]));
                Some(halfword_result(&lo_words, &hi_words))
            }
            (9 | 41, 13) => {
                let unsigned = function == 41;
                *lo = pack(64, |i| {
                    quotient(
                        lane(a, i * 2, 32) as u32,
                        lane(b, i * 2, 32) as u32,
                        unsigned,
                    )
                    .0 as i32 as i64 as u64
                });
                *hi = pack(64, |i| {
                    quotient(
                        lane(a, i * 2, 32) as u32,
                        lane(b, i * 2, 32) as u32,
                        unsigned,
                    )
                    .1 as i32 as i64 as u64
                });
                None
            }
            (9, 29) => {
                // PDIVBW divides each signed word by rt's low signed halfword.
                let divisor = lane(b, 0, 16) as u16 as i16 as i32 as u32;
                *lo = pack(32, |i| {
                    u64::from(quotient(lane(a, i, 32) as u32, divisor, false).0)
                });
                *hi = pack(32, |i| {
                    u64::from(quotient(lane(a, i, 32) as u32, divisor, false).1)
                });
                None
            }
            _ => return false,
        }
    };
    if let Some(value) = value
        && rd != 0
    {
        r[rd] = value;
    }
    r[0] = 0;
    true
}
