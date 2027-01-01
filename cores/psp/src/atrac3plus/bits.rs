//! Reading a frame most significant bit first, and the format's canonical Huffman codes.

use std::sync::OnceLock;

/// A frame's bits, first bit the top of the first byte. Past the end it reads zeros and counts them, so a
/// frame cut short shows as `overrun`.
pub(crate) struct Bits<'a> {
    data: &'a [u8],
    position: usize,
}

impl<'a> Bits<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0 }
    }

    pub(crate) fn left(&self) -> isize {
        (self.data.len() * 8) as isize - self.position as isize
    }

    pub(super) fn overrun(&self) -> bool {
        self.left() < 0
    }

    /// The next `count` bits (at most 25) without consuming them.
    pub(super) fn peek(&self, count: u32) -> u32 {
        let mut value = 0u32;
        for i in 0..count as usize {
            let bit = self.position + i;
            let byte = self.data.get(bit / 8).copied().unwrap_or(0);
            value = value << 1 | u32::from(byte >> (7 - bit % 8) & 1);
        }
        value
    }

    pub(super) fn skip(&mut self, count: u32) {
        self.position += count as usize;
    }

    /// `count` bits as an unsigned number; none reads 0.
    pub(crate) fn read(&mut self, count: u32) -> i32 {
        let value = self.peek(count);
        self.skip(count);
        value as i32
    }

    pub(crate) fn bit(&mut self) -> bool {
        self.read(1) != 0
    }

    pub(crate) fn vlc(&mut self, table: &Vlc) -> i32 {
        let (symbol, length) = table.entries[self.peek(table.bits) as usize];
        self.skip(u32::from(length.max(1)));
        i32::from(symbol)
    }

    /// `count` bits as a two's complement number.
    pub(crate) fn signed(&mut self, count: u32) -> i32 {
        if count == 0 {
            return 0;
        }
        let value = self.read(count);
        (value << (32 - count)) >> (32 - count)
    }
}

/// A canonical Huffman code: for each length from 1 to 12 bits, how many codes have it, the codes counting
/// up from zero in that order, each for the next symbol of its list. Decoded by one lookup of its longest
/// length.
pub(crate) struct Vlc {
    bits: u32,
    entries: Vec<(i16, u8)>,
}

impl Vlc {
    pub(super) fn new(counts: &[u8], symbols: &[u8]) -> Self {
        let lengths: Vec<u8> =
            counts.iter().enumerate().flat_map(|(i, &n)| std::iter::repeat_n(i as u8 + 1, usize::from(n))).collect();
        let symbols: Vec<i16> = symbols.iter().map(|&s| i16::from(s)).collect();
        Self::from_lengths(&lengths, &symbols)
    }

    /// Codes for the given lengths, each the next one counting up from zero as a 32-bit left-aligned number
    /// (FFmpeg's "init from lengths"), each for the symbol beside it.
    pub(crate) fn from_lengths(lengths: &[u8], symbols: &[i16]) -> Self {
        let bits = u32::from(*lengths.iter().max().expect("a code table has codes"));
        let mut entries = vec![(0, 0); 1 << bits];
        let mut code = 0u64;
        for (&length, &symbol) in lengths.iter().zip(symbols) {
            let length = u32::from(length);
            // Every lookup value starting with the code decodes to its symbol.
            let first = (code >> (32 - bits)) as usize;
            for entry in &mut entries[first..first + (1 << (bits - length))] {
                *entry = (symbol, length as u8);
            }
            code += 1 << (32 - length);
        }
        Self { bits, entries }
    }
}

/// The format's code tables, built once: word lengths, code-table indexes, scale factors, the spectra
/// (some reusing another's codes), gain data and tones.
pub(super) struct Tables {
    pub(super) wordlen: Vec<Vlc>,
    pub(super) code_table: Vec<Vlc>,
    pub(super) scale_factor: Vec<Vlc>,
    /// By table index; a reused table points at the one it reuses.
    pub(super) spectra: Vec<usize>,
    pub(super) spectra_codes: Vec<Vlc>,
    pub(super) gain: Vec<Vlc>,
    pub(super) tone: Vec<Vlc>,
}

pub(super) fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        use super::tables::*;
        fn take<'a>(symbols: &mut &'a [u8], counts: &[u8]) -> &'a [u8] {
            let count: usize = counts.iter().map(|&n| usize::from(n)).sum();
            let (taken, rest) = symbols.split_at(count);
            *symbols = rest;
            taken
        }
        let (mut wordlen, mut code_table) = (Vec::new(), Vec::new());
        let mut symbols: &[u8] = &WL_CT_XLATS;
        for i in 0..4 {
            wordlen.push(Vlc::new(&WL_CBS[i], take(&mut symbols, &WL_CBS[i])));
            code_table.push(Vlc::new(&CT_CBS[i], take(&mut symbols, &CT_CBS[i])));
        }
        let mut symbols: &[u8] = &SF_XLATS;
        let scale_factor = SF_CBS.iter().map(|counts| Vlc::new(counts, take(&mut symbols, counts))).collect();
        let mut symbols: &[u8] = &SPECTRA_XLATS;
        let (mut spectra, mut spectra_codes) = (Vec::new(), Vec::new());
        for counts in &SPECTRA_CBS {
            if counts[0] < 0 {
                // A negative first count names the table whose codes this one reuses.
                spectra.push(spectra[usize::from(counts[0].unsigned_abs())]);
            } else {
                let counts: Vec<u8> = counts.iter().map(|&n| n as u8).collect();
                spectra.push(spectra_codes.len());
                spectra_codes.push(Vlc::new(&counts, take(&mut symbols, &counts)));
            }
        }
        let mut symbols: &[u8] = &GAIN_XLATS;
        let gain = GAIN_CBS.iter().map(|counts| Vlc::new(counts, take(&mut symbols, counts))).collect();
        let mut symbols: &[u8] = &TONE_XLATS;
        let tone = TONE_CBS.iter().map(|counts| Vlc::new(counts, take(&mut symbols, counts))).collect();
        Tables { wordlen, code_table, scale_factor, spectra, spectra_codes, gain, tone }
    })
}
