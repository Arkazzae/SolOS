//! CABAC's arithmetic decoding engine (9.3.1.2 and 9.3.3.2): the contexts' probability states, decisions,
//! bypass bins and the terminating bin.

use super::tables::{CABAC_INIT_I, CABAC_INIT_P, RANGE_LPS, TRANS_LPS};

pub(super) const CONTEXTS: usize = 460;

pub(super) struct Cabac<'a> {
    data: &'a [u8],
    /// The next byte to read.
    position: usize,
    range: u32,
    /// codIOffset << 7, with the lookahead bits below it: `-bits_needed - 1` of the 7 are read.
    value: u32,
    /// From -8 to -1: once it reaches 0 another byte is needed.
    bits_needed: i32,
    /// Each context's pStateIdx << 1 | valMPS.
    states: [u8; CONTEXTS],
}

impl<'a> Cabac<'a> {
    /// The contexts initialised for a slice (9.3.1.1) and the engine started at byte `position` of `data`,
    /// the first byte of the slice data (after cabac_alignment_one_bits).
    pub(super) fn new(data: &'a [u8], position: usize, intra: bool, cabac_init_idc: usize, qp: i32) -> Self {
        let table = if intra { &CABAC_INIT_I } else { &CABAC_INIT_P[cabac_init_idc] };
        let mut states = [0; CONTEXTS];
        for (state, &[m, n]) in states.iter_mut().zip(table.iter()) {
            let pre = ((i32::from(m) * qp.clamp(0, 51)) >> 4) + i32::from(n);
            let pre = pre.clamp(1, 126);
            *state = if pre <= 63 { ((63 - pre) << 1) as u8 } else { (((pre - 64) << 1) | 1) as u8 };
        }
        let mut cabac = Self { data, position, range: 0, value: 0, bits_needed: 0, states };
        cabac.start();
        cabac
    }

    /// 9.3.1.2: the decoding engine's initialisation, also after an I_PCM macroblock's samples: codIOffset
    /// is the next 9 bits, kept here with 7 more read ahead.
    fn start(&mut self) {
        self.range = 510;
        self.value = self.byte() << 8 | self.byte();
        self.bits_needed = -8;
    }

    fn byte(&mut self) -> u32 {
        let byte = self.data.get(self.position).copied().unwrap_or(0);
        self.position += 1;
        u32::from(byte)
    }

    /// Whether the engine has read past the end of the slice data (a damaged slice).
    pub(super) fn overrun(&self) -> bool {
        self.position > self.data.len() + 2
    }

    /// One more bit into codIOffset.
    fn shift(&mut self) {
        self.value <<= 1;
        self.bits_needed += 1;
        if self.bits_needed == 0 {
            self.bits_needed = -8;
            self.value |= self.byte();
        }
    }

    pub(super) fn decision(&mut self, context: usize) -> u32 {
        let state = self.states[context];
        let (p, mps) = (usize::from(state >> 1), u32::from(state & 1));
        let lps = u32::from(RANGE_LPS[p][(self.range >> 6 & 3) as usize]);
        self.range -= lps;
        let scaled = self.range << 7;
        if self.value < scaled {
            self.states[context] = ((p + 1).min(62) << 1) as u8 | mps as u8;
            // At most one bit of renormalisation after the most probable symbol.
            if self.range < 256 {
                self.range <<= 1;
                self.shift();
            }
            mps
        } else {
            let mps = if p == 0 { 1 - mps } else { mps };
            self.states[context] = (TRANS_LPS[p] << 1) | mps as u8;
            let bits = lps.leading_zeros() - 23;
            self.value = (self.value - scaled) << bits;
            self.range = lps << bits;
            self.bits_needed += bits as i32;
            if self.bits_needed >= 0 {
                self.value |= self.byte() << self.bits_needed;
                self.bits_needed -= 8;
            }
            1 - u32::from(state & 1)
        }
    }

    pub(super) fn bypass(&mut self) -> u32 {
        self.shift();
        let scaled = self.range << 7;
        if self.value >= scaled {
            self.value -= scaled;
            1
        } else {
            0
        }
    }

    pub(super) fn terminate(&mut self) -> bool {
        self.range -= 2;
        if self.value >= self.range << 7 {
            return true;
        }
        if self.range < 256 {
            self.range <<= 1;
            self.shift();
        }
        false
    }

    /// An I_PCM macroblock's samples, which follow the terminating bin of its mb_type byte-aligned: the
    /// engine has used the bits up to its lookahead (9.3.1.2), so they start at the next byte it would
    /// read; the engine starts again after them.
    pub(super) fn pcm_samples(&mut self, count: usize) -> Option<&'a [u8]> {
        let start = self.position;
        let samples = self.data.get(start..start + count)?;
        self.position = start + count;
        self.start();
        Some(samples)
    }
}
