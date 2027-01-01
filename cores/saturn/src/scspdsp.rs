//! The SCSP's effect DSP: a 128-step microprogram run once per sample over 24-bit data, with a multiplier, a small
//! ring buffer in sound RAM (for delays and reverb), and the mixer's inputs and outputs. Reverb, chorus and the
//! like are programs for it.
//!
//! The instruction format and its odd corners (the 16-bit floating-point sample format of the ring buffer, the shifter
//! modes, memory access only on odd steps) follow the behaviour the BSD-licensed `scspdsp` of MAME records
//! (copyright ElSemi and R. Belmont); this is an independent implementation of the same instruction set.
use savestate::state;

/// Packs a 24-bit value into the ring buffer's 16-bit float: sign, a 4-bit exponent and 11 bits of mantissa.
fn pack(val: i32) -> u16 {
    let sign = ((val >> 23) & 1) as u32;
    let mut temp = ((val ^ (val << 1)) & 0xff_ffff) as u32;
    let mut exponent = 0u32;
    for _ in 0..12 {
        if temp & 0x80_0000 != 0 {
            break;
        }
        temp <<= 1;
        exponent += 1;
    }
    let mut v = val;
    if exponent < 12 {
        v = (v << exponent) & 0x3f_ffff;
    } else {
        v <<= 11;
    }
    v >>= 11;
    v &= 0x7ff;
    (v as u32 | sign << 15 | exponent << 11) as u16
}

fn unpack(val: u16) -> i32 {
    let sign = i32::from(val >> 15 & 1);
    let mut exponent = i32::from(val >> 11 & 15);
    let mantissa = i32::from(val & 0x7ff);
    let mut u = mantissa << 11;
    if exponent > 11 {
        exponent = 11;
        u |= sign << 22;
    } else {
        u |= (sign ^ 1) << 22;
    }
    u |= sign << 23;
    u = (u << 8) >> 8;
    u >> exponent
}

fn sext(v: i32, bits: u32) -> i32 {
    (v << (32 - bits)) >> (32 - bits)
}

#[derive(Clone)]
pub struct Dsp {
    pub coef: [u16; 64],
    pub madrs: [u16; 32],
    pub mpro: [u16; 512],
    pub temp: [i32; 128],
    pub mems: [i32; 32],
    pub mixs: [i32; 16],
    pub exts: [i32; 2],
    pub efreg: [i32; 16],
    /// The ring buffer's length in words and its base (in 4K-word units).
    pub rbl: u32,
    pub rbp: u32,
    dec: u32,
    stopped: bool,
    last_step: usize,
}

state!(Dsp { coef, madrs, mpro, temp, mems, mixs, exts, efreg, rbl, rbp, dec, stopped, last_step });

impl Default for Dsp {
    fn default() -> Self {
        Self::new()
    }
}

impl Dsp {
    pub fn new() -> Self {
        Self {
            coef: [0; 64],
            madrs: [0; 32],
            mpro: [0; 512],
            temp: [0; 128],
            mems: [0; 32],
            mixs: [0; 16],
            exts: [0; 2],
            efreg: [0; 16],
            rbl: 8 * 1024,
            rbp: 0,
            dec: 0,
            stopped: true,
            last_step: 0,
        }
    }

    /// The program was written: the DSP runs, as far as its last non-empty step.
    pub fn start(&mut self) {
        self.stopped = false;
        let mut last = 0;
        for i in (0..128).rev() {
            if self.mpro[i * 4..i * 4 + 4].iter().any(|&w| w != 0) {
                last = i + 1;
                break;
            }
        }
        self.last_step = last;
    }

    /// A slot sends its sample into mix input `sel`.
    pub fn set_sample(&mut self, sample: i32, sel: usize) {
        self.mixs[sel & 15] += sample;
    }

    fn ram_word(ram: &[u8], addr: u32) -> u16 {
        let a = (addr as usize) & (ram.len() - 2);
        u16::from_be_bytes([ram[a], ram[a + 1]])
    }

    fn set_ram_word(ram: &mut [u8], addr: u32, v: u16) {
        let a = (addr as usize) & (ram.len() - 2);
        ram[a..a + 2].copy_from_slice(&v.to_be_bytes());
    }

    /// One sample's worth of the program, over the sound RAM for the ring buffer.
    pub fn step(&mut self, ram: &mut [u8]) {
        if self.stopped {
            return;
        }
        self.efreg = [0; 16];
        let mut acc: i32 = 0;
        let mut memval: i32 = 0;
        let mut frc_reg: i32 = 0;
        let mut y_reg: i32 = 0;
        let mut adrs_reg: u32 = 0;
        for step in 0..self.last_step {
            let ip = &self.mpro[step * 4..step * 4 + 4];
            let (w0, w1, w2, w3) = (u32::from(ip[0]), u32::from(ip[1]), u32::from(ip[2]), u32::from(ip[3]));
            let tra = (w0 >> 8) & 0x7f;
            let twt = (w0 >> 7) & 1;
            let twa = w0 & 0x7f;
            let xsel = (w1 >> 15) & 1;
            let ysel = (w1 >> 13) & 3;
            let ira = (w1 >> 6) & 0x3f;
            let iwt = (w1 >> 5) & 1;
            let iwa = (w1 & 0x1f) as usize;
            let table = (w2 >> 15) & 1;
            let mwt = (w2 >> 14) & 1;
            let mrd = (w2 >> 13) & 1;
            let ewt = (w2 >> 12) & 1;
            let ewa = ((w2 >> 8) & 15) as usize;
            let adrl = (w2 >> 7) & 1;
            let frcl = (w2 >> 6) & 1;
            let shift = (w2 >> 4) & 3;
            let yrl = (w2 >> 3) & 1;
            let negb = (w2 >> 2) & 1;
            let zero = (w2 >> 1) & 1;
            let bsel = w2 & 1;
            let nofl = (w3 >> 15) & 1;
            let coef = ((w3 >> 9) & 0x3f) as usize;
            let masa = ((w3 >> 2) & 0x1f) as usize;
            let adreb = (w3 >> 1) & 1;
            let nxadr = w3 & 1;

            let tidx = ((tra + self.dec) & 0x7f) as usize;
            let mut inputs: i32 = match ira {
                0..=0x1f => self.mems[ira as usize],
                0x20..=0x2f => self.mixs[(ira - 0x20) as usize] << 4,
                0x30..=0x31 => self.exts[(ira - 0x30) as usize] << 8,
                _ => return,
            };
            inputs = sext(inputs, 24);
            if iwt != 0 {
                self.mems[iwa] = memval;
                if ira as usize == iwa {
                    inputs = memval;
                }
            }
            let b = if zero == 0 {
                let b = if bsel != 0 { acc } else { sext(self.temp[tidx], 24) };
                if negb != 0 { 0i32.wrapping_sub(b) } else { b }
            } else {
                0
            };
            let x = if xsel != 0 { inputs } else { sext(self.temp[tidx], 24) };
            let mut y = match ysel {
                0 => frc_reg,
                1 => i32::from(self.coef[coef]) >> 3,
                2 => (y_reg >> 11) & 0x1fff,
                _ => (y_reg >> 4) & 0x0fff,
            };
            if yrl != 0 {
                y_reg = inputs;
            }
            let shifted = match shift {
                0 => acc.clamp(-0x80_0000, 0x7f_ffff),
                1 => acc.wrapping_mul(2).clamp(-0x80_0000, 0x7f_ffff),
                2 => sext(acc.wrapping_mul(2), 24),
                _ => sext(acc, 24),
            };
            y = sext(y, 13);
            let v = (i64::from(x) * i64::from(y)) >> 12;
            acc = (v as i32).wrapping_add(b);
            if twt != 0 {
                self.temp[((twa + self.dec) & 0x7f) as usize] = shifted;
            }
            if frcl != 0 {
                frc_reg = if shift == 3 { shifted & 0x0fff } else { (shifted >> 11) & 0x1fff };
            }
            if mrd != 0 || mwt != 0 {
                let mut addr = u32::from(self.madrs[masa]);
                if table == 0 {
                    addr = addr.wrapping_add(self.dec);
                }
                if adreb != 0 {
                    addr = addr.wrapping_add(adrs_reg & 0x0fff);
                }
                if nxadr != 0 {
                    addr = addr.wrapping_add(1);
                }
                if table == 0 {
                    addr &= self.rbl - 1;
                } else {
                    addr &= 0xffff;
                }
                addr = (addr + (self.rbp << 12)) << 1;
                // Memory is touched on odd steps only.
                if mrd != 0 && step & 1 != 0 {
                    memval = if nofl != 0 {
                        i32::from(Self::ram_word(ram, addr)) << 8
                    } else {
                        unpack(Self::ram_word(ram, addr))
                    };
                }
                if mwt != 0 && step & 1 != 0 {
                    let w = if nofl != 0 { (shifted >> 8) as u16 } else { pack(shifted) };
                    Self::set_ram_word(ram, addr, w);
                }
            }
            if adrl != 0 {
                adrs_reg = if shift == 3 { ((shifted >> 12) & 0xfff) as u32 } else { (inputs >> 16) as u32 };
            }
            if ewt != 0 {
                self.efreg[ewa] += shifted >> 8;
            }
        }
        self.dec = self.dec.wrapping_sub(1);
        self.mixs = [0; 16];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ring_buffer_float_round_trips_within_its_precision() {
        for v in [0, 1, -1, 1000, -1000, 0x12345, -0x54321, 0x7f_ffff, -0x80_0000] {
            let back = unpack(pack(v));
            let tol = (v.abs() >> 10).max(1);
            assert!((back - v).abs() <= tol * 2, "{v} came back as {back}");
        }
        assert_eq!(unpack(pack(0)), 0);
    }

    #[test]
    fn a_program_can_pass_an_input_to_an_effect_output_through_the_multiplier() {
        let mut d = Dsp::new();
        d.coef[0] = 0x4000; // Y = COEF >> 3 = 0x800: one half in the 12-bit fraction (x * y >> 12)
        // step 0: X = the input MIXS[0] (IRA 0x20), Y = COEF[0] (YSEL 1), B zero: ACC = 0x10000 * 0x800 >> 12
        d.mpro[1] = 1 << 15 | 1 << 13 | 0x20 << 6;
        d.mpro[2] = 1 << 1;
        // step 1: write what the shifter shows (the ACC step 0 left) to EFREG[2]
        d.mpro[5] = 0x20 << 6;
        d.mpro[6] = 1 << 12 | 2 << 8 | 1 << 1;
        d.start();
        d.mixs[0] = 0x1000;
        let mut ram = vec![0u8; 0x100];
        d.step(&mut ram);
        assert_eq!(d.efreg[2], 0x80, "0x8000 >> 8");
        assert_eq!(d.mixs[0], 0, "the mix inputs are cleared after the sample");
    }

    #[test]
    fn a_stopped_dsp_does_nothing_and_the_last_step_is_found() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x100];
        d.mixs[1] = 5;
        d.step(&mut ram);
        assert_eq!(d.mixs[1], 5);
        d.mpro[4 * 9 + 2] = 1;
        d.start();
        assert_eq!(d.last_step, 10);
    }

    #[test]
    fn memory_is_read_and_written_on_odd_steps_only() {
        let mut d = Dsp::new();
        let mut ram = vec![0u8; 0x4000];
        d.rbl = 0x400;
        d.madrs[0] = 4;
        // step 1 (odd): MWT with NOFL (raw 16 bits): write SHIFTED >> 8 at word 4 + DEC
        // step 0 loads ACC through X*Y: input 0 (MEMS[0]) * COEF 0x8000>>3
        d.mems[0] = 0x10000;
        d.coef[0] = 0x4000; // Y = 0x800: a positive 13-bit value (0x1000 would be negative)
        d.mpro[0] = 0;
        d.mpro[1] = 1 << 15 | 1 << 13; // X = MEMS[0], Y = coef
        d.mpro[2] = 1 << 1; // ZERO B
        d.mpro[4] = 0;
        d.mpro[5] = 0;
        d.mpro[6] = 1 << 14 | 1 << 1 | 1 << 0; // MWT, ZERO, BSEL; (acc stays: B = 0, X*Y with X from TEMP 0)
        d.mpro[7] = 1 << 15; // NOFL
        d.start();
        d.step(&mut ram);
        // ACC after step 0 = 0x10000 * 0x800 >> 12 = 0x8000; the shifter shows the ACC from before the step it is in,
        // so step 1 writes 0x8000 >> 8
        let w = u16::from_be_bytes([ram[8], ram[9]]);
        assert_eq!(w, 0x80);
    }
}
