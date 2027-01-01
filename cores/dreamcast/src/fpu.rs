//! The SH-4 floating-point unit: single and double arithmetic, the 4x4 matrix and vector instructions,
//! and FMOV in its 32- and 64-bit forms.
//!
//! FPSCR.FR says which of the two register banks is FR0-FR15 and which is XF0-XF15. A double register DRn is
//! the pair FR(2n), FR(2n+1) with the even register holding the high word; XDn is the same pair in the XF bank.
//! FMOV with FPSCR.SZ set moves a pair as two consecutive words, the even register at the lower address.
//! FPSCR.RM (to nearest or to zero) and FPSCR.DN (flush denormals) are honoured by the arithmetic; the
//! console starts with both set to zero and flush. Cause and flag bits are not kept and exceptions are not
//! raised: no program of the console's depends on them.

use crate::cpu::{Bus, FPSCR_DN, FPSCR_FR, FPSCR_PR, FPSCR_SZ, Fault, Sh4};

/// Arithmetic that rounds to nearest or toward zero, for one width. Rounding toward zero takes the
/// rounded-to-nearest result and the exact error of the operation (two-sum, fused multiply-add, the
/// remainder of a division or square root) and steps one unit toward zero when the result overshot.
macro_rules! float_ops {
    ($name:ident, $t:ty) => {
        mod $name {
            fn toward_zero(s: $t, err: $t) -> $t {
                if err != 0.0 && s != 0.0 && (err < 0.0) != (s < 0.0) { <$t>::from_bits(s.to_bits() - 1) } else { s }
            }

            pub fn add(a: $t, b: $t, rz: bool) -> $t {
                let s = a + b;
                if !rz || !a.is_finite() || !b.is_finite() {
                    return s;
                }
                if s.is_infinite() {
                    return <$t>::MAX.copysign(s);
                }
                let bb = s - a;
                toward_zero(s, (a - (s - bb)) + (b - bb))
            }

            pub fn sub(a: $t, b: $t, rz: bool) -> $t {
                add(a, -b, rz)
            }

            pub fn mul(a: $t, b: $t, rz: bool) -> $t {
                let s = a * b;
                if !rz || !a.is_finite() || !b.is_finite() {
                    return s;
                }
                if s.is_infinite() {
                    return <$t>::MAX.copysign(s);
                }
                toward_zero(s, a.mul_add(b, -s))
            }

            pub fn div(a: $t, b: $t, rz: bool) -> $t {
                let q = a / b;
                if !rz || !a.is_finite() || !b.is_finite() || b == 0.0 {
                    return q;
                }
                if q.is_infinite() {
                    return <$t>::MAX.copysign(q);
                }
                // The remainder a - q*b has the sign of a when q fell short, the opposite when it overshot.
                let rem = (-q).mul_add(b, a);
                if rem != 0.0 && q != 0.0 && (rem < 0.0) != (a < 0.0) { <$t>::from_bits(q.to_bits() - 1) } else { q }
            }

            pub fn sqrt(x: $t, rz: bool) -> $t {
                let s = x.sqrt();
                if !rz || !x.is_finite() || x <= 0.0 {
                    return s;
                }
                if (-s).mul_add(s, x) < 0.0 { <$t>::from_bits(s.to_bits() - 1) } else { s }
            }

            /// Flushes a denormal to a zero of the same sign.
            pub fn flush(x: $t, dn: bool) -> $t {
                if dn && x.is_subnormal() { (0.0 as $t).copysign(x) } else { x }
            }
        }
    };
}

float_ops!(single, f32);
float_ops!(double, f64);

/// A double narrowed to single, to nearest or toward zero.
fn narrow(t: f64, rz: bool) -> f32 {
    let r = t as f32;
    if !rz || t.is_nan() || t.is_infinite() {
        return r;
    }
    if r.is_infinite() {
        return f32::MAX.copysign(r);
    }
    if (r as f64).abs() > t.abs() { f32::from_bits(r.to_bits() - 1) } else { r }
}

impl Sh4 {
    #[inline]
    fn fr_bank(&self) -> usize {
        (self.fpscr >> 21) as usize & 1
    }

    #[inline]
    fn fr(&self, i: usize) -> f32 {
        f32::from_bits(self.fp[self.fr_bank()][i])
    }

    #[inline]
    fn set_fr(&mut self, i: usize, v: f32) {
        let bank = self.fr_bank();
        self.fp[bank][i] = v.to_bits();
    }

    #[inline]
    fn xf(&self, i: usize) -> f32 {
        f32::from_bits(self.fp[self.fr_bank() ^ 1][i])
    }

    /// The double in the register pair that starts at the even index `i` of the FR bank.
    #[inline]
    fn dr(&self, i: usize) -> f64 {
        let bank = &self.fp[self.fr_bank()];
        f64::from_bits((bank[i] as u64) << 32 | bank[i + 1] as u64)
    }

    #[inline]
    fn set_dr(&mut self, i: usize, v: f64) {
        let bank = self.fr_bank();
        let bits = v.to_bits();
        self.fp[bank][i] = (bits >> 32) as u32;
        self.fp[bank][i + 1] = bits as u32;
    }

    /// A 64-bit operand of FMOV: bank 0 or 1 by the register number's low bit, the pair by the rest.
    fn pair(&self, reg: usize) -> u64 {
        let bank = &self.fp[self.fr_bank() ^ (reg & 1)];
        let i = reg & !1;
        (bank[i + 1] as u64) << 32 | bank[i] as u64
    }

    fn set_pair(&mut self, reg: usize, v: u64) {
        let bank = self.fr_bank() ^ (reg & 1);
        let i = reg & !1;
        self.fp[bank][i + 1] = (v >> 32) as u32;
        self.fp[bank][i] = v as u32;
    }

    /// Rounding toward zero, and flushing denormals.
    fn fp_mode(&self) -> (bool, bool) {
        (self.fpscr & 3 == 1, self.fpscr & FPSCR_DN != 0)
    }

    fn double_ok(&self, regs: &[usize]) -> Result<(), Fault> {
        if regs.iter().any(|r| r & 1 != 0) {
            Err(Fault::new(if self.delay().is_some() { 0x1A0 } else { 0x180 }, 0x100))
        } else {
            Ok(())
        }
    }

    pub(crate) fn exec_fpu<B: Bus>(&mut self, bus: &mut B, op: u32) -> Result<(), Fault> {
        self.fpu_enabled()?;
        let n = ((op >> 8) & 15) as usize;
        let m = ((op >> 4) & 15) as usize;
        let double = self.fpscr & FPSCR_PR != 0;
        let pairs = self.fpscr & FPSCR_SZ != 0;
        match op & 15 {
            0x0..=0x3 => {
                let (rz, dn) = self.fp_mode();
                if double {
                    self.double_ok(&[n, m])?;
                    let (a, b) = (double::flush(self.dr(n), dn), double::flush(self.dr(m), dn));
                    let v = match op & 15 {
                        0 => double::add(a, b, rz),
                        1 => double::sub(a, b, rz),
                        2 => double::mul(a, b, rz),
                        _ => double::div(a, b, rz),
                    };
                    self.set_dr(n, double::flush(v, dn));
                } else {
                    let (a, b) = (single::flush(self.fr(n), dn), single::flush(self.fr(m), dn));
                    let v = match op & 15 {
                        0 => single::add(a, b, rz),
                        1 => single::sub(a, b, rz),
                        2 => single::mul(a, b, rz),
                        _ => single::div(a, b, rz),
                    };
                    self.set_fr(n, single::flush(v, dn));
                }
            }
            0x4 | 0x5 => {
                let t = if double {
                    self.double_ok(&[n, m])?;
                    let (a, b) = (self.dr(n), self.dr(m));
                    if op & 15 == 4 { a == b } else { a > b }
                } else {
                    let (a, b) = (self.fr(n), self.fr(m));
                    if op & 15 == 4 { a == b } else { a > b }
                };
                self.sr = (self.sr & !1) | t as u32;
            }
            0x6 => {
                let addr = self.r[m].wrapping_add(self.r[0]);
                if pairs {
                    let v = bus.read64(addr)?;
                    self.set_pair(n, v);
                } else {
                    let v = bus.read32(addr)?;
                    let bank = self.fr_bank();
                    self.fp[bank][n] = v;
                }
            }
            0x7 => {
                let addr = self.r[n].wrapping_add(self.r[0]);
                if pairs {
                    bus.write64(addr, self.pair(m))?;
                } else {
                    bus.write32(addr, self.fp[self.fr_bank()][m])?;
                }
            }
            0x8 => {
                let addr = self.r[m];
                if pairs {
                    let v = bus.read64(addr)?;
                    self.set_pair(n, v);
                } else {
                    let v = bus.read32(addr)?;
                    let bank = self.fr_bank();
                    self.fp[bank][n] = v;
                }
            }
            0x9 => {
                let addr = self.r[m];
                if pairs {
                    let v = bus.read64(addr)?;
                    self.r[m] = addr.wrapping_add(8);
                    self.set_pair(n, v);
                } else {
                    let v = bus.read32(addr)?;
                    self.r[m] = addr.wrapping_add(4);
                    let bank = self.fr_bank();
                    self.fp[bank][n] = v;
                }
            }
            0xA => {
                let addr = self.r[n];
                if pairs {
                    bus.write64(addr, self.pair(m))?;
                } else {
                    bus.write32(addr, self.fp[self.fr_bank()][m])?;
                }
            }
            0xB => {
                if pairs {
                    let addr = self.r[n].wrapping_sub(8);
                    bus.write64(addr, self.pair(m))?;
                    self.r[n] = addr;
                } else {
                    let addr = self.r[n].wrapping_sub(4);
                    bus.write32(addr, self.fp[self.fr_bank()][m])?;
                    self.r[n] = addr;
                }
            }
            0xC => {
                if pairs {
                    let v = self.pair(m);
                    self.set_pair(n, v);
                } else {
                    let bank = self.fr_bank();
                    self.fp[bank][n] = self.fp[bank][m];
                }
            }
            0xE => {
                if double {
                    return Err(Fault::new(0x180, 0x100));
                }
                let (rz, dn) = self.fp_mode();
                let (a, b, c) = (self.fr(0), self.fr(m), self.fr(n));
                let (a, b, c) = (single::flush(a, dn), single::flush(b, dn), single::flush(c, dn));
                let v = narrow((a as f64).mul_add(b as f64, c as f64), rz);
                self.set_fr(n, single::flush(v, dn));
            }
            0xD => self.exec_fpu_d(op, n, m, double)?,
            _ => return Err(Fault::new(if self.delay().is_some() { 0x1A0 } else { 0x180 }, 0x100)),
        }
        Ok(())
    }

    /// The one-operand instructions, FIPR, FTRV and the mode switches.
    fn exec_fpu_d(&mut self, op: u32, n: usize, m: usize, double: bool) -> Result<(), Fault> {
        let bank = self.fr_bank();
        match m {
            0x0 => self.fp[bank][n] = self.fpul,
            0x1 => self.fpul = self.fp[bank][n],
            0x2 => {
                let i = self.fpul as i32;
                if double {
                    self.double_ok(&[n])?;
                    self.set_dr(n, i as f64);
                } else {
                    let (rz, _) = self.fp_mode();
                    self.set_fr(n, narrow(i as f64, rz));
                }
            }
            0x3 => {
                self.fpul = if double {
                    self.double_ok(&[n])?;
                    trunc_f64(self.dr(n))
                } else {
                    trunc_f32(self.fr(n))
                };
            }
            0x4 => {
                // The sign of a double is in the high word, the odd register.
                let at = if double { self.double_ok(&[n]).map(|()| n)? } else { n };
                self.fp[bank][at] ^= 0x8000_0000;
            }
            0x5 => {
                let at = if double { self.double_ok(&[n]).map(|()| n)? } else { n };
                self.fp[bank][at] &= 0x7FFF_FFFF;
            }
            0x6 => {
                let (rz, dn) = self.fp_mode();
                if double {
                    self.double_ok(&[n])?;
                    let v = double::sqrt(double::flush(self.dr(n), dn), rz);
                    self.set_dr(n, double::flush(v, dn));
                } else {
                    let v = single::sqrt(single::flush(self.fr(n), dn), rz);
                    self.set_fr(n, single::flush(v, dn));
                }
            }
            0x7 => {
                let (rz, dn) = self.fp_mode();
                let v = narrow(1.0 / (self.fr(n) as f64).sqrt(), rz);
                self.set_fr(n, single::flush(v, dn));
            }
            0x8 => self.set_fr(n, 0.0),
            0x9 => self.set_fr(n, 1.0),
            // FCNVSD and FCNVDS mean something only with PR set; without it they do nothing.
            0xA if double => {
                self.double_ok(&[n])?;
                let v = f32::from_bits(self.fpul) as f64;
                self.set_dr(n, v);
            }
            0xB if double => {
                self.double_ok(&[n])?;
                let (rz, _) = self.fp_mode();
                self.fpul = narrow(self.dr(n), rz).to_bits();
            }
            0xA | 0xB => {}
            0xE => {
                // FIPR FVm,FVn: the inner product goes to the last element of FVn.
                let (a, b) = ((n >> 2) * 4, (n & 3) * 4);
                let mut sum = 0.0f64;
                for i in 0..4 {
                    sum += self.fr(a + i) as f64 * self.fr(b + i) as f64;
                }
                let (rz, dn) = self.fp_mode();
                self.set_fr(a + 3, single::flush(narrow(sum, rz), dn));
            }
            0xF => match n {
                3 => self.fpscr ^= FPSCR_SZ,
                0xB => self.fpscr ^= FPSCR_FR,
                _ if n & 1 == 0 => {
                    // FSCA: sine and cosine of the angle in FPUL's low 16 bits, 65536 to a turn.
                    let angle = (self.fpul & 0xFFFF) as f64 * (std::f64::consts::TAU / 65536.0);
                    let d = n & 0xE;
                    // The console's table holds 26 fractional bits, cut toward zero.
                    let cut = |v: f64| ((v * 67108864.0).trunc() / 67108864.0) as f32;
                    self.set_fr(d, cut(angle.sin()));
                    self.set_fr(d + 1, cut(angle.cos()));
                }
                _ if n & 3 == 1 => {
                    // FTRV XMTRX,FVn: the XF bank is a 4x4 matrix in column order.
                    let v = (n >> 2) * 4;
                    let x: [f64; 4] = std::array::from_fn(|i| self.fr(v + i) as f64);
                    let (rz, dn) = self.fp_mode();
                    let mut out = [0.0f32; 4];
                    for (row, slot) in out.iter_mut().enumerate() {
                        let mut sum = 0.0f64;
                        for (col, xc) in x.iter().enumerate() {
                            sum += self.xf(col * 4 + row) as f64 * xc;
                        }
                        *slot = single::flush(narrow(sum, rz), dn);
                    }
                    for (i, value) in out.into_iter().enumerate() {
                        self.set_fr(v + i, value);
                    }
                }
                _ => return Err(Fault::new(0x180, 0x100)),
            },
            _ => {
                let _ = op;
                return Err(Fault::new(0x180, 0x100));
            }
        }
        Ok(())
    }
}

/// FTRC: truncation to a 32-bit integer, saturating; a NaN gives the largest positive number.
fn trunc_f32(x: f32) -> u32 {
    if x.is_nan() { 0x7FFF_FFFF } else { x as i32 as u32 }
}

fn trunc_f64(x: f64) -> u32 {
    if x.is_nan() { 0x7FFF_FFFF } else { x as i32 as u32 }
}
