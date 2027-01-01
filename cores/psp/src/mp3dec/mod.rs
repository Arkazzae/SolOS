//! MPEG audio Layer III (sceMp3's music: Gran Turismo, Silent Hill: Shattered Memories): our decoder, of a
//! frame into 1152 (MPEG-1) or 576 (MPEG-2 and 2.5) samples a channel. It follows minimp3 (CC0), its tables
//! (tables.rs) generated from it: side info, the bit reservoir, scale factors, Huffman-coded spectra,
//! mid/side and intensity stereo, short-block reordering, antialias, the 36- and 12-point IMDCTs, and the
//! 32-band polyphase synthesis.

// The constants are minimp3's, written as it writes them.
#![allow(clippy::needless_range_loop, clippy::excessive_precision)]

mod tables;

use crate::mpeg::decoder::{AudioFrame, Decoder, DecoderError, EncodedAu, Receive, SubmitStatus};
use std::collections::VecDeque;
use tables::*;

const RESERVOIR: usize = 511;
const SHORT_BLOCK: u8 = 2;
const STOP_BLOCK: u8 = 3;
/// minimp3's dequantiser output scale and the largest scale factor exponent it allows for.
const MAX_SCFI: i32 = 44;

fn invalid(what: &str) -> DecoderError {
    DecoderError::InvalidData(format!("MP3: {what}"))
}

/// A frame's bits, most significant first; reads past the end give zeros.
struct Bits<'a> {
    data: &'a [u8],
    position: usize,
    limit: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, position: 0, limit: data.len() * 8 }
    }

    /// The next 32 bits, left-aligned (zeros past the data).
    fn cache(&self) -> u32 {
        let byte = self.position / 8;
        let mut word = 0u64;
        for i in 0..5 {
            word = word << 8 | u64::from(self.data.get(byte + i).copied().unwrap_or(0));
        }
        (word << (24 + self.position % 8) >> 32) as u32
    }

    fn peek(&self, count: u32) -> u32 {
        if count == 0 { 0 } else { self.cache() >> (32 - count) }
    }

    fn skip(&mut self, count: u32) {
        self.position += count as usize;
    }

    fn read(&mut self, count: u32) -> u32 {
        if self.position + count as usize > self.limit {
            self.position += count as usize;
            return 0;
        }
        let value = self.peek(count);
        self.skip(count);
        value
    }
}

/// The parts of the 4-byte frame header the decoder uses.
#[derive(Clone, Copy, Debug)]
struct Header([u8; 4]);

impl Header {
    fn valid(h: &[u8]) -> bool {
        h.len() >= 4
            && h[0] == 0xff
            && ((h[1] & 0xf0) == 0xf0 || (h[1] & 0xfe) == 0xe2)
            && (h[1] >> 1 & 3) != 0
            && (h[2] >> 4) != 15
            && (h[2] >> 2 & 3) != 3
    }
    fn mono(&self) -> bool {
        self.0[3] & 0xc0 == 0xc0
    }
    fn ms_stereo(&self) -> bool {
        self.0[3] & 0xe0 == 0x60
    }
    fn i_stereo(&self) -> bool {
        self.0[3] & 0x10 != 0
    }
    fn mpeg1(&self) -> bool {
        self.0[1] & 0x8 != 0
    }
    fn not_mpeg25(&self) -> bool {
        self.0[1] & 0x10 != 0
    }
    fn layer(&self) -> u8 {
        self.0[1] >> 1 & 3
    }
    fn crc(&self) -> bool {
        self.0[1] & 1 == 0
    }
    fn sample_rate_index(&self) -> usize {
        usize::from(self.0[2] >> 2 & 3)
    }
    /// The sample rate index among the nine rates (MPEG-1, 2 and 2.5 times three).
    fn my_sample_rate(&self) -> usize {
        self.sample_rate_index() + usize::from((self.0[1] >> 3 & 1) + (self.0[1] >> 4 & 1)) * 3
    }
    fn sample_rate(&self) -> u32 {
        [44100, 48000, 32000][self.sample_rate_index()] >> u32::from(!self.mpeg1()) >> u32::from(!self.not_mpeg25())
    }
    fn bitrate_kbps(&self) -> u32 {
        const HALFRATE: [[[u8; 15]; 3]; 2] = [
            [
                [0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 72, 80],
                [0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64, 72, 80],
                [0, 16, 24, 28, 32, 40, 48, 56, 64, 72, 80, 88, 96, 112, 128],
            ],
            [
                [0, 16, 20, 24, 28, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160],
                [0, 16, 24, 28, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192],
                [0, 16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224],
            ],
        ];
        2 * u32::from(HALFRATE[usize::from(self.mpeg1())][usize::from(self.layer()) - 1][usize::from(self.0[2] >> 4)])
    }
    /// Samples a channel: 1152, or 576 for MPEG-2 and 2.5 Layer III.
    fn samples(&self) -> usize {
        if self.0[1] & 14 == 2 { 576 } else { 1152 }
    }
    fn frame_bytes(&self) -> usize {
        (self.samples() as u32 * self.bitrate_kbps() * 125 / self.sample_rate()) as usize + usize::from(self.0[2] & 2 != 0)
    }
}

/// One granule's side info for one channel.
#[derive(Clone, Copy, Debug, Default)]
struct Granule {
    /// Which band table (long, short, mixed) and its sample-rate row.
    bands: (u8, usize),
    part_23_length: u32,
    big_values: u32,
    scalefac_compress: u32,
    global_gain: u32,
    block_type: u8,
    mixed: bool,
    long_bands: usize,
    short_bands: usize,
    table_select: [u8; 3],
    region_count: [u8; 3],
    subblock_gain: [u8; 3],
    preflag: bool,
    scalefac_scale: u8,
    count1_table: bool,
    scfsi: u32,
}

impl Granule {
    fn band_table(&self) -> &'static [u8] {
        match self.bands.0 {
            0 => &SCF_LONG[self.bands.1],
            1 => &SCF_SHORT[self.bands.1],
            _ => &SCF_MIXED[self.bands.1],
        }
    }
}

fn side_info(bits: &mut Bits, header: &Header, granules: &mut [Granule; 4]) -> Result<usize, DecoderError> {
    let rate = header.my_sample_rate();
    let rate = rate - usize::from(rate != 0);
    let mut count = if header.mono() { 1 } else { 2 };
    let (main_data_begin, mut scfsi);
    if header.mpeg1() {
        count *= 2;
        main_data_begin = bits.read(9) as usize;
        scfsi = bits.read(7 + count as u32);
    } else {
        main_data_begin = (bits.read(8 + count as u32) >> count) as usize;
        scfsi = 0;
    }
    let mut part_23_sum = 0;
    let channels = if header.mono() { 1 } else { 2 };
    for (index, g) in granules.iter_mut().take(count).enumerate() {
        if header.mono() {
            scfsi <<= 4;
        }
        *g = Granule::default();
        g.part_23_length = bits.read(12);
        part_23_sum += g.part_23_length as usize;
        g.big_values = bits.read(9);
        if g.big_values > 288 {
            return Err(invalid("big values"));
        }
        g.global_gain = bits.read(8);
        g.scalefac_compress = bits.read(if header.mpeg1() { 4 } else { 9 });
        g.bands = (0, rate);
        g.long_bands = 22;
        let tables;
        if bits.read(1) != 0 {
            g.block_type = bits.read(2) as u8;
            if g.block_type == 0 {
                return Err(invalid("block type"));
            }
            g.mixed = bits.read(1) != 0;
            g.region_count = [7, 255, 0];
            if g.block_type == SHORT_BLOCK {
                scfsi &= 0x0f0f;
                if !g.mixed {
                    g.region_count[0] = 8;
                    g.bands = (1, rate);
                    g.long_bands = 0;
                    g.short_bands = 39;
                } else {
                    g.bands = (2, rate);
                    g.long_bands = if header.mpeg1() { 8 } else { 6 };
                    g.short_bands = 30;
                }
            }
            tables = bits.read(10) << 5;
            for gain in &mut g.subblock_gain {
                *gain = bits.read(3) as u8;
            }
        } else {
            tables = bits.read(15);
            g.region_count = [bits.read(4) as u8, bits.read(3) as u8, 255];
        }
        g.table_select = [(tables >> 10) as u8, (tables >> 5 & 31) as u8, (tables & 31) as u8];
        g.preflag = if header.mpeg1() { bits.read(1) != 0 } else { g.scalefac_compress >= 500 };
        g.scalefac_scale = bits.read(1) as u8;
        g.count1_table = bits.read(1) != 0;
        // Only the second granule shares scale factors with the first.
        g.scfsi = if index < channels { 0 } else { scfsi >> 12 & 15 };
        scfsi <<= 4;
    }
    if bits.position > bits.limit {
        return Err(invalid("side info past the frame"));
    }
    if part_23_sum + bits.position > bits.limit + main_data_begin * 8 {
        return Err(invalid("main data size"));
    }
    Ok(main_data_begin)
}

/// y * 2^(-exp/4) in steps minimp3 takes (at most 2^-30 at a time).
fn ldexp_q2(mut y: f32, mut exp: i32) -> f32 {
    loop {
        let e = exp.min(120);
        y *= EXPFRAC[(e & 3) as usize] * ((1i64 << 30) >> (e >> 2)) as f32;
        exp -= e;
        if exp <= 0 {
            return y;
        }
    }
}

fn read_scalefactors(scf: &mut [u8], ist_pos: &mut [u8], sizes: &[u8; 4], counts: &[u8], bits: &mut Bits, mut scfsi: i32) {
    let mut at = 0;
    for i in 0..4 {
        let count = usize::from(counts[i]);
        if count == 0 {
            break;
        }
        if scfsi & 8 != 0 {
            scf[at..at + count].copy_from_slice(&ist_pos[at..at + count]);
        } else {
            let width = u32::from(sizes[i]);
            if width == 0 {
                scf[at..at + count].fill(0);
                ist_pos[at..at + count].fill(0);
            } else {
                let max = if scfsi < 0 { (1i32 << width) - 1 } else { -1 };
                for k in 0..count {
                    let s = bits.read(width) as i32;
                    ist_pos[at + k] = if s == max { 0xff } else { s as u8 };
                    scf[at + k] = s as u8;
                }
            }
        }
        at += count;
        scfsi *= 2;
    }
    scf[at..at + 3].fill(0);
}

fn decode_scalefactors(header: &Header, ist_pos: &mut [u8; 39], bits: &mut Bits, g: &Granule, scf: &mut [f32; 40], ch: usize) {
    let partition_set = usize::from(g.short_bands != 0) + usize::from(g.long_bands == 0);
    let mut partition_offset = 0;
    let mut sizes = [0u8; 4];
    let mut scfsi = g.scfsi as i32;
    let scf_shift = u32::from(g.scalefac_scale) + 1;
    if header.mpeg1() {
        let part = SCFC_DECODE[g.scalefac_compress as usize];
        sizes = [part >> 2, part >> 2, part & 3, part & 3];
    } else {
        let ist = usize::from(header.i_stereo() && ch == 1);
        let mut sfc = (g.scalefac_compress >> ist) as i32;
        let mut k = ist * 3 * 4;
        while sfc >= 0 {
            let mut product = 1i32;
            for i in (0..4).rev() {
                sizes[i] = (sfc / product % i32::from(MOD[k + i])) as u8;
                product *= i32::from(MOD[k + i]);
            }
            sfc -= product;
            k += 4;
        }
        partition_offset = k;
        scfsi = -16;
    }
    let partitions = &SCF_PARTITIONS[partition_set][partition_offset..];
    let mut iscf = [0u8; 40];
    read_scalefactors(&mut iscf, ist_pos, &sizes, partitions, bits, scfsi);
    let mut iscf: Vec<i32> = iscf.iter().map(|&v| i32::from(v)).collect();
    if g.short_bands > 0 {
        let shift = 3 - scf_shift as i32;
        for i in (0..g.short_bands).step_by(3) {
            for k in 0..3 {
                iscf[g.long_bands + i + k] += i32::from(g.subblock_gain[k]) << shift;
            }
        }
    } else if g.preflag {
        for i in 0..10 {
            iscf[11 + i] += i32::from(PREAMP[i]);
        }
    }
    let gain_exp = g.global_gain as i32 - 4 - 210 - if header.ms_stereo() { 2 } else { 0 };
    let gain = ldexp_q2((1i32 << (MAX_SCFI / 4)) as f32, MAX_SCFI - gain_exp);
    for i in 0..g.long_bands + g.short_bands {
        scf[i] = ldexp_q2(gain, iscf[i] << scf_shift);
    }
}

fn pow_43(mut x: i32) -> f32 {
    if x < 129 {
        return POW43[(16 + x) as usize];
    }
    let mut mult = 256.0;
    if x < 1024 {
        mult = 16.0;
        x <<= 3;
    }
    let sign = (2 * x) & 64;
    let frac = ((x & 63) - sign) as f32 / ((x & !63) + sign) as f32;
    POW43[(16 + ((x + sign) >> 6)) as usize] * (1.0 + frac * ((4.0 / 3.0) + frac * (2.0 / 9.0))) * mult
}

/// One granule's Huffman-coded spectrum, scaled band by band, up to `limit` bits.
fn huffman(dst: &mut [f32; 576], bits: &mut Bits, g: &Granule, scf: &[f32; 40], limit: usize) {
    let sfb = g.band_table();
    let (mut band, mut scale_index, mut out) = (0usize, 0usize, 0usize);
    let mut one = 0f32;
    let mut big = g.big_values as i32;
    let mut region = 0;
    while big > 0 {
        let table = usize::from(g.table_select[region]);
        let mut regions = i32::from(g.region_count[region]);
        region += 1;
        let codebook = &TABS[TABINDEX[table] as usize..];
        let linbits = u32::from(LINBITS[table]);
        loop {
            let pairs_in_band = i32::from(sfb[band]) / 2;
            band += 1;
            let mut pairs = big.min(pairs_in_band);
            one = scf[scale_index];
            scale_index += 1;
            while pairs > 0 {
                let mut width = 5u32;
                let mut leaf = i32::from(codebook[bits.peek(width) as usize]);
                while leaf < 0 {
                    bits.skip(width);
                    width = (leaf & 7) as u32;
                    leaf = i32::from(codebook[(bits.peek(width) as i32 - (leaf >> 3)) as usize]);
                }
                bits.skip((leaf >> 8) as u32);
                for _ in 0..2 {
                    let mut lsb = leaf & 0x0f;
                    if linbits > 0 && lsb == 15 {
                        lsb += bits.peek(linbits) as i32;
                        bits.skip(linbits);
                        let negative = bits.peek(1) == 1;
                        dst[out] = one * pow_43(lsb) * if negative { -1.0 } else { 1.0 };
                    } else {
                        let negative = bits.peek(1) == 1;
                        dst[out] = POW43[(16 + lsb - if negative { 16 } else { 0 }) as usize] * one;
                    }
                    bits.skip(u32::from(lsb != 0));
                    out += 1;
                    leaf >>= 4;
                }
                pairs -= 1;
            }
            big -= pairs_in_band;
            if big <= 0 {
                break;
            }
            regions -= 1;
            if regions < 0 {
                break;
            }
        }
    }
    // Quadruples of -1, 0 and 1 until the granule's bits run out.
    let mut pairs_left = 1 - big;
    let codebook: &[u8] = if g.count1_table { &TAB33 } else { &TAB32 };
    'quads: loop {
        let cache = bits.cache();
        let mut leaf = codebook[(cache >> 28) as usize];
        if leaf & 8 == 0 {
            let index = usize::from(leaf >> 3) + ((cache << 4) >> (32 - u32::from(leaf & 3))) as usize;
            leaf = codebook[index];
        }
        bits.skip(u32::from(leaf & 7));
        if bits.position > limit {
            break;
        }
        for half in 0..2 {
            pairs_left -= 1;
            if pairs_left == 0 {
                pairs_left = i32::from(sfb[band]) / 2;
                band += 1;
                if pairs_left == 0 {
                    break 'quads;
                }
                one = scf[scale_index];
                scale_index += 1;
            }
            for s in half * 2..half * 2 + 2 {
                if leaf & (128 >> s) != 0 {
                    let negative = bits.peek(1) == 1;
                    if out + s < 576 {
                        dst[out + s] = if negative { -one } else { one };
                    }
                    bits.skip(1);
                }
            }
        }
        out += 4;
        if out >= 576 {
            break;
        }
    }
    bits.position = limit;
}

fn midside(left: &mut [f32], right: &mut [f32], n: usize) {
    for i in 0..n {
        let (a, b) = (left[i], right[i]);
        left[i] = a + b;
        right[i] = a - b;
    }
}

/// The highest band of each of the three short windows (or of all) where the right channel has sound.
fn stereo_top_band(right: &[f32], sfb: &[u8], bands: usize) -> [i32; 3] {
    let mut max = [-1i32; 3];
    let mut at = 0;
    for i in 0..bands {
        let size = usize::from(sfb[i]);
        if right[at..at + size].iter().any(|&v| v != 0.0) {
            max[i % 3] = i as i32;
        }
        at += size;
    }
    max
}

fn intensity_stereo(grbuf: &mut [[f32; 576]; 2], ist_pos: &mut [u8; 39], granules: &[Granule], header: &Header) {
    let g = &granules[0];
    let bands = g.long_bands + g.short_bands;
    let blocks = if g.short_bands > 0 { 3 } else { 1 };
    let sfb = g.band_table();
    let mut max = stereo_top_band(&grbuf[1], sfb, bands);
    if g.long_bands > 0 {
        let top = max[0].max(max[1]).max(max[2]);
        max = [top; 3];
    }
    for i in 0..blocks {
        let default = if header.mpeg1() { 3 } else { 0 };
        let top = bands - blocks + i;
        let previous = top as i32 - blocks as i32;
        ist_pos[top] = if max[i] >= previous { default } else { ist_pos[previous as usize] };
    }
    let mpeg2_shift = granules[1].scalefac_compress & 1;
    let max_pos = if header.mpeg1() { 7 } else { 64 };
    let (left, right) = grbuf.split_at_mut(1);
    let (left, right) = (&mut left[0], &mut right[0]);
    let mut at = 0;
    let mut i = 0;
    while i < sfb.len() && sfb[i] != 0 {
        let size = usize::from(sfb[i]);
        let position = u32::from(ist_pos[i]);
        if i as i32 > max[i % 3] && position < max_pos {
            let s: f32 = if header.ms_stereo() { std::f32::consts::SQRT_2 } else { 1.0 };
            let (kl, kr) = if header.mpeg1() {
                (PAN[2 * position as usize], PAN[2 * position as usize + 1])
            } else {
                let k = ldexp_q2(1.0, ((position + 1) >> 1 << mpeg2_shift) as i32);
                if position & 1 == 1 { (k, 1.0) } else { (1.0, k) }
            };
            let (kl, kr) = (kl * s, kr * s);
            for j in at..at + size {
                right[j] = left[j] * kr;
                left[j] *= kl;
            }
        } else if header.ms_stereo() {
            midside(&mut left[at..], &mut right[at..], size);
        }
        at += size;
        i += 1;
    }
}

/// Short blocks' lines from window order to frequency order.
fn reorder(grbuf: &mut [f32], sfb: &[u8]) {
    let mut scratch = Vec::with_capacity(576);
    let mut src = 0;
    for chunk in sfb.chunks(3) {
        let len = usize::from(chunk[0]);
        if len == 0 {
            break;
        }
        for i in 0..len {
            scratch.push(grbuf[src + i]);
            scratch.push(grbuf[src + len + i]);
            scratch.push(grbuf[src + 2 * len + i]);
        }
        src += 3 * len;
    }
    grbuf[..scratch.len()].copy_from_slice(&scratch);
}

fn antialias(grbuf: &mut [f32], bands: i32) {
    for band in 0..bands.max(0) as usize {
        let b = band * 18;
        for i in 0..8 {
            let (u, d) = (grbuf[b + 18 + i], grbuf[b + 17 - i]);
            grbuf[b + 18 + i] = u * AA[0][i] - d * AA[1][i];
            grbuf[b + 17 - i] = u * AA[1][i] + d * AA[0][i];
        }
    }
}

fn dct3_9(y: &mut [f32; 9]) {
    let (mut s0, mut s2, mut s4, mut s6, mut s8) = (y[0], y[2], y[4], y[6], y[8]);
    let mut t0 = s0 + s6 * 0.5;
    s0 -= s6;
    let mut t4 = (s4 + s2) * 0.93969262;
    let mut t2 = (s8 + s2) * 0.76604444;
    s6 = (s4 - s8) * 0.17364818;
    s4 += s8 - s2;
    s2 = s0 - s4 * 0.5;
    y[4] = s4 + s0;
    s8 = t0 - t2 + s6;
    s0 = t0 - t4 + t2;
    s4 = t0 + t4 - s6;
    let (mut s1, mut s3, mut s5, mut s7) = (y[1], y[3], y[5], y[7]);
    s3 *= 0.86602540;
    t0 = (s5 + s1) * 0.98480775;
    t4 = (s5 - s7) * 0.34202014;
    t2 = (s1 + s7) * 0.64278761;
    s1 = (s1 - s5 - s7) * 0.86602540;
    s5 = t0 - s3 - t2;
    s7 = t4 - s3 - t0;
    s3 = t4 + s3 - t2;
    y[0] = s4 - s7;
    y[1] = s2 + s1;
    y[2] = s0 - s3;
    y[3] = s8 + s5;
    y[5] = s8 - s5;
    y[6] = s0 + s3;
    y[7] = s2 - s1;
    y[8] = s4 + s7;
}

fn imdct36(grbuf: &mut [f32], overlap: &mut [f32], window: &[f32; 18], bands: usize) {
    for j in 0..bands {
        let (g, o) = (&mut grbuf[j * 18..j * 18 + 18], &mut overlap[j * 9..j * 9 + 9]);
        let mut co = [0f32; 9];
        let mut si = [0f32; 9];
        co[0] = -g[0];
        si[0] = g[17];
        for i in 0..4 {
            si[8 - 2 * i] = g[4 * i + 1] - g[4 * i + 2];
            co[1 + 2 * i] = g[4 * i + 1] + g[4 * i + 2];
            si[7 - 2 * i] = g[4 * i + 4] - g[4 * i + 3];
            co[2 + 2 * i] = -(g[4 * i + 3] + g[4 * i + 4]);
        }
        dct3_9(&mut co);
        dct3_9(&mut si);
        for k in [1, 3, 5, 7] {
            si[k] = -si[k];
        }
        for i in 0..9 {
            let previous = o[i];
            let sum = co[i] * TWID9[9 + i] + si[i] * TWID9[i];
            o[i] = co[i] * TWID9[i] - si[i] * TWID9[9 + i];
            g[i] = previous * window[i] - sum * window[9 + i];
            g[17 - i] = previous * window[9 + i] + sum * window[i];
        }
    }
}

fn idct3(x0: f32, x1: f32, x2: f32) -> [f32; 3] {
    let m1 = x1 * 0.86602540;
    let a1 = x0 - x2 * 0.5;
    [a1 + m1, x0 + x2, a1 - m1]
}

fn imdct12(x: &[f32], dst: &mut [f32], overlap: &mut [f32]) {
    let co = idct3(-x[0], x[6] + x[3], x[12] + x[9]);
    let mut si = idct3(x[15], x[12] - x[9], x[6] - x[3]);
    si[1] = -si[1];
    for i in 0..3 {
        let previous = overlap[i];
        let sum = co[i] * TWID3[3 + i] + si[i] * TWID3[i];
        overlap[i] = co[i] * TWID3[i] - si[i] * TWID3[3 + i];
        dst[i] = previous * TWID3[2 - i] - sum * TWID3[5 - i];
        dst[5 - i] = previous * TWID3[5 - i] + sum * TWID3[2 - i];
    }
}

fn imdct_short(grbuf: &mut [f32], overlap: &mut [f32], bands: usize) {
    for b in 0..bands {
        let g = &mut grbuf[b * 18..b * 18 + 18];
        let o = &mut overlap[b * 9..b * 9 + 9];
        let tmp: [f32; 18] = g.try_into().unwrap();
        g[..6].copy_from_slice(&o[..6]);
        let (first, rest) = o.split_at_mut(6);
        imdct12(&tmp, &mut g[6..12], rest);
        imdct12(&tmp[1..], &mut g[12..18], rest);
        let mut out = [0f32; 6];
        imdct12(&tmp[2..], &mut out, rest);
        first.copy_from_slice(&out);
    }
}

fn imdct_granule(grbuf: &mut [f32], overlap: &mut [f32], block_type: u8, long_bands: usize) {
    if long_bands > 0 {
        imdct36(grbuf, overlap, &MDCT_WINDOW[0], long_bands);
    }
    let (g, o) = (&mut grbuf[18 * long_bands..], &mut overlap[9 * long_bands..]);
    if block_type == SHORT_BLOCK {
        imdct_short(g, o, 32 - long_bands);
    } else {
        imdct36(g, o, &MDCT_WINDOW[usize::from(block_type == STOP_BLOCK)], 32 - long_bands);
    }
}

fn change_sign(grbuf: &mut [f32]) {
    for b in (0..32).step_by(2) {
        let base = 18 + b * 18;
        for i in (1..18).step_by(2) {
            grbuf[base + i] = -grbuf[base + i];
        }
    }
}

/// The 32-band DCT before the synthesis window, in place over a granule's 18 time slots.
fn dct_ii(grbuf: &mut [f32], n: usize) {
    for k in 0..n {
        let mut t = [[0f32; 8]; 4];
        for i in 0..8 {
            let x0 = grbuf[k + i * 18];
            let x1 = grbuf[k + (15 - i) * 18];
            let x2 = grbuf[k + (16 + i) * 18];
            let x3 = grbuf[k + (31 - i) * 18];
            let t0 = x0 + x3;
            let t1 = x1 + x2;
            let t2 = (x1 - x2) * SEC[3 * i];
            let t3 = (x0 - x3) * SEC[3 * i + 1];
            t[0][i] = t0 + t1;
            t[1][i] = (t0 - t1) * SEC[3 * i + 2];
            t[2][i] = t3 + t2;
            t[3][i] = (t3 - t2) * SEC[3 * i + 2];
        }
        for x in &mut t {
            let (mut x0, mut x1, mut x2, mut x3, mut x4, mut x5, mut x6, mut x7) =
                (x[0], x[1], x[2], x[3], x[4], x[5], x[6], x[7]);
            let mut xt = x0 - x7;
            x0 += x7;
            x7 = x1 - x6;
            x1 += x6;
            x6 = x2 - x5;
            x2 += x5;
            x5 = x3 - x4;
            x3 += x4;
            x4 = x0 - x3;
            x0 += x3;
            x3 = x1 - x2;
            x1 += x2;
            x[0] = x0 + x1;
            x[4] = (x0 - x1) * 0.70710677;
            x5 += x6;
            x6 = (x6 + x7) * 0.70710677;
            x7 += xt;
            x3 = (x3 + x4) * 0.70710677;
            x5 -= x7 * 0.198912367;
            x7 += x5 * 0.382683432;
            x5 -= x7 * 0.198912367;
            x0 = xt - x6;
            xt += x6;
            x[1] = (xt + x7) * 0.50979561;
            x[2] = (x4 + x3) * 0.54119611;
            x[3] = (x0 - x5) * 0.60134488;
            x[5] = (x0 + x5) * 0.89997619;
            x[6] = (x4 - x3) * 1.30656302;
            x[7] = (xt - x7) * 2.56291556;
        }
        let mut y = k;
        for i in 0..7 {
            grbuf[y] = t[0][i];
            grbuf[y + 18] = t[2][i] + t[3][i] + t[3][i + 1];
            grbuf[y + 36] = t[1][i] + t[1][i + 1];
            grbuf[y + 54] = t[2][i + 1] + t[3][i] + t[3][i + 1];
            y += 72;
        }
        grbuf[y] = t[0][7];
        grbuf[y + 18] = t[2][7] + t[3][7];
        grbuf[y + 36] = t[1][7];
        grbuf[y + 54] = t[3][7];
    }
}

/// A sample in 16-bit units to the output's float in [-1, 1].
fn scale(sample: f32) -> f32 {
    sample * (1.0 / 32768.0)
}

fn synth_pair(pcm: &mut [f32], at: usize, step: usize, z: &[f32], zi: usize) {
    let z = |i: isize| z[(zi as isize + i) as usize];
    let mut a = (z(14 * 64) - z(0)) * 29.0;
    a += (z(64) + z(13 * 64)) * 213.0;
    a += (z(12 * 64) - z(2 * 64)) * 459.0;
    a += (z(3 * 64) + z(11 * 64)) * 2037.0;
    a += (z(10 * 64) - z(4 * 64)) * 5153.0;
    a += (z(5 * 64) + z(9 * 64)) * 6574.0;
    a += (z(8 * 64) - z(6 * 64)) * 37489.0;
    a += z(7 * 64) * 75038.0;
    pcm[at] = scale(a);
    let z2 = |i: isize| z(i + 2);
    let mut b = z2(14 * 64) * 104.0;
    b += z2(12 * 64) * 1567.0;
    b += z2(10 * 64) * 9727.0;
    b += z2(8 * 64) * 64019.0;
    b += z2(6 * 64) * -9975.0;
    b += z2(4 * 64) * -45.0;
    b += z2(2 * 64) * 146.0;
    b += z2(0) * -5.0;
    pcm[at + 16 * step] = scale(b);
}

/// Two output time slots of 32 samples each from a granule's DCT, through the synthesis window over the
/// history `lins` (minimp3's mp3d_synth): `x` is the first channel's slot, `pcm` interleaved with `channels`.
fn synth(grbuf: &[f32; 1152], x: usize, pcm: &mut [f32], out: usize, channels: usize, lins: &mut [f32], base: usize) {
    let right = x + 576 * (channels - 1);
    let zlin = base + 15 * 64;
    let (left_out, right_out) = (out, out + channels - 1);
    lins[zlin + 4 * 15] = grbuf[x + 18 * 16];
    lins[zlin + 4 * 15 + 1] = grbuf[right + 18 * 16];
    lins[zlin + 4 * 15 + 2] = grbuf[x];
    lins[zlin + 4 * 15 + 3] = grbuf[right];
    lins[zlin + 4 * 31] = grbuf[x + 1 + 18 * 16];
    lins[zlin + 4 * 31 + 1] = grbuf[right + 1 + 18 * 16];
    lins[zlin + 4 * 31 + 2] = grbuf[x + 1];
    lins[zlin + 4 * 31 + 3] = grbuf[right + 1];
    synth_pair(pcm, right_out, channels, lins, base + 4 * 15 + 1);
    synth_pair(pcm, right_out + 32 * channels, channels, lins, base + 4 * 15 + 64 + 1);
    synth_pair(pcm, left_out, channels, lins, base + 4 * 15);
    synth_pair(pcm, left_out + 32 * channels, channels, lins, base + 4 * 15 + 64);
    let mut w = 0;
    for i in (0..15).rev() {
        let at = |offset: isize| (zlin as isize + offset) as usize;
        let src = 18 * (31 - i);
        lins[at(4 * i as isize)] = grbuf[x + src];
        lins[at(4 * i as isize + 1)] = grbuf[right + src];
        lins[at(4 * i as isize + 2)] = grbuf[x + 1 + src];
        lins[at(4 * i as isize + 3)] = grbuf[right + 1 + src];
        lins[at(4 * (i as isize + 16))] = grbuf[x + 1 + 18 * (1 + i)];
        lins[at(4 * (i as isize + 16) + 1)] = grbuf[right + 1 + 18 * (1 + i)];
        lins[at(4 * (i as isize - 16) + 2)] = grbuf[x + 18 * (1 + i)];
        lins[at(4 * (i as isize - 16) + 3)] = grbuf[right + 18 * (1 + i)];
        let (mut a, mut b) = ([0f32; 4], [0f32; 4]);
        for k in 0..8isize {
            let (w0, w1) = (WIN[w], WIN[w + 1]);
            w += 2;
            let vz = at(4 * i as isize - k * 64);
            let vy = at(4 * i as isize - (15 - k) * 64);
            for j in 0..4 {
                let (z, y) = (lins[vz + j], lins[vy + j]);
                let (bb, aa) = (z * w1 + y * w0, if k % 2 == 1 { y * w1 - z * w0 } else { z * w0 - y * w1 });
                if k == 0 {
                    b[j] = bb;
                    a[j] = aa;
                } else {
                    b[j] += bb;
                    a[j] += aa;
                }
            }
        }
        pcm[right_out + (15 - i) * channels] = scale(a[1]);
        pcm[right_out + (17 + i) * channels] = scale(b[1]);
        pcm[left_out + (15 - i) * channels] = scale(a[0]);
        pcm[left_out + (17 + i) * channels] = scale(b[0]);
        pcm[right_out + (47 - i) * channels] = scale(a[3]);
        pcm[right_out + (49 + i) * channels] = scale(b[3]);
        pcm[left_out + (47 - i) * channels] = scale(a[2]);
        pcm[left_out + (49 + i) * channels] = scale(b[2]);
    }
}

/// The length in bytes of the frame whose header starts `bytes`, if it is a valid MPEG audio header with a
/// bitrate (not free format).
pub fn frame_length(bytes: &[u8]) -> Option<usize> {
    if !Header::valid(bytes) {
        return None;
    }
    let header = Header(bytes[..4].try_into().unwrap());
    (header.layer() != 3 && header.bitrate_kbps() != 0).then(|| header.frame_bytes())
}

/// The decoder of one stream: the bit reservoir, the IMDCT overlap and the synthesis history.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Mp3 {
    reservoir: Vec<u8>,
    #[serde(with = "crate::snapshot::rows")]
    overlap: [[f32; 288]; 2],
    #[serde(with = "serde_big_array::BigArray")]
    qmf: [f32; 15 * 64],
}

impl Default for Mp3 {
    fn default() -> Self {
        Self::new()
    }
}

impl Mp3 {
    pub fn new() -> Self {
        Self { reservoir: Vec::new(), overlap: [[0.0; 288]; 2], qmf: [0.0; 15 * 64] }
    }

    /// Decodes one Layer III frame (its header first) into interleaved samples in [-1, 1], with its channel
    /// count and sample rate. A frame whose main data begins before the reservoir holds is silent.
    pub fn decode_frame(&mut self, frame: &[u8]) -> Result<(Vec<f32>, u16, u32), DecoderError> {
        if !Header::valid(frame) {
            return Err(invalid("frame header"));
        }
        let header = Header(frame[..4].try_into().unwrap());
        if header.layer() != 1 {
            return Err(DecoderError::Unsupported("MPEG audio layers I and II"));
        }
        let length = header.frame_bytes();
        if header.bitrate_kbps() == 0 || frame.len() < length {
            return Err(invalid("free format or a short frame"));
        }
        let channels = if header.mono() { 1 } else { 2 };
        let samples = header.samples();
        let mut pcm = vec![0f32; samples * channels];
        let mut bits = Bits::new(&frame[4..length]);
        if header.crc() {
            bits.skip(16);
        }
        let mut granules = [Granule::default(); 4];
        let main_data_begin = side_info(&mut bits, &header, &mut granules)?;
        let side_end = bits.position / 8;
        // The main data: the reservoir's last bytes, then the rest of this frame.
        let have = self.reservoir.len().min(main_data_begin);
        let mut main = self.reservoir[self.reservoir.len() - have..].to_vec();
        main.extend_from_slice(&frame[4 + side_end..length]);
        let complete = self.reservoir.len() >= main_data_begin;
        let mut main_bits = Bits::new(&main);
        if complete {
            let granule_count = if header.mpeg1() { 2 } else { 1 };
            // The scale factors as read, which the second granule may share and intensity stereo reads.
            let mut ist_pos = [[0u8; 39]; 2];
            for gr in 0..granule_count {
                let mut grbuf = [[0f32; 576]; 2];
                let info = &granules[gr * channels..gr * channels + channels];
                for ch in 0..channels {
                    let limit = main_bits.position + info[ch].part_23_length as usize;
                    let mut scf = [0f32; 40];
                    decode_scalefactors(&header, &mut ist_pos[ch], &mut main_bits, &info[ch], &mut scf, ch);
                    huffman(&mut grbuf[ch], &mut main_bits, &info[ch], &scf, limit);
                }
                if channels == 2 && header.i_stereo() {
                    intensity_stereo(&mut grbuf, &mut ist_pos[1], info, &header);
                } else if channels == 2 && header.ms_stereo() {
                    let (left, right) = grbuf.split_at_mut(1);
                    midside(&mut left[0], &mut right[0], 576);
                }
                let mut joined = [0f32; 1152];
                for ch in 0..channels {
                    let g = &info[ch];
                    let long_bands = (if g.mixed { 2 } else { 0 }) << usize::from(header.my_sample_rate() == 2);
                    let mut aa_bands = 31;
                    if g.short_bands > 0 {
                        aa_bands = long_bands as i32 - 1;
                        reorder(&mut grbuf[ch][long_bands * 18..], &g.band_table()[g.long_bands..]);
                    }
                    antialias(&mut grbuf[ch], aa_bands);
                    imdct_granule(&mut grbuf[ch], &mut self.overlap[ch], g.block_type, long_bands);
                    change_sign(&mut grbuf[ch]);
                    joined[ch * 576..ch * 576 + 576].copy_from_slice(&grbuf[ch]);
                }
                // The synthesis over both channels' DCTs (minimp3's mp3d_synth_granule).
                for ch in 0..channels {
                    dct_ii(&mut joined[ch * 576..ch * 576 + 576], 18);
                }
                let mut lins = vec![0f32; 33 * 64];
                lins[..15 * 64].copy_from_slice(&self.qmf);
                let out = &mut pcm[gr * 576 * channels..(gr + 1) * 576 * channels];
                for i in (0..18).step_by(2) {
                    synth(&joined, i, out, 32 * channels * i, channels, &mut lins, i * 64);
                }
                if channels == 1 {
                    for i in (0..15 * 64).step_by(2) {
                        self.qmf[i] = lins[18 * 64 + i];
                    }
                } else {
                    self.qmf.copy_from_slice(&lins[18 * 64..18 * 64 + 15 * 64]);
                }
            }
        }
        // What is left of the main data after this frame's granules (all of it when they could not be
        // decoded) feeds the next frames.
        let used = if complete { main_bits.position.div_ceil(8).min(main.len()) } else { 0 };
        let mut keep = main[used..].to_vec();
        if keep.len() > RESERVOIR {
            keep.drain(..keep.len() - RESERVOIR);
        }
        self.reservoir = keep;
        Ok((pcm, channels as u16, header.sample_rate()))
    }
}

/// [`Mp3`] behind the host codec interface: one frame in, its samples out as signed 16-bit interleaved.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Mp3Decoder {
    decoder: Mp3,
    ready: VecDeque<AudioFrame>,
    draining: bool,
    /// The stream's channels and rate, for the silence of a frame whose header this decoder cannot read.
    channels: u16,
    sample_rate: u32,
}

impl Mp3Decoder {
    pub fn new(channels: u16, sample_rate: u32) -> Self {
        Self { decoder: Mp3::new(), ready: VecDeque::new(), draining: false, channels, sample_rate }
    }
}

impl Decoder for Mp3Decoder {
    fn checkpoint(&self) -> Option<crate::codecs::Checkpoint<'_>> {
        Some(crate::codecs::Checkpoint::Mp3(self))
    }

    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        if self.ready.len() >= 8 {
            return Ok(SubmitStatus::NeedOutput);
        }
        let frame = match self.decoder.decode_frame(au.bytes) {
            Ok((samples, channels, sample_rate)) => {
                let samples = samples.iter().map(|v| (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16).collect();
                AudioFrame { samples, channels, sample_rate, pts: au.pts }
            }
            // A frame that cannot be decoded (a layer other than III, damaged, or a header only sceMp3
            // takes) plays as silence and, as in minimp3, starts the stream's state over.
            Err(_) => {
                self.decoder = Mp3::new();
                let (samples, channels, sample_rate) = if Header::valid(au.bytes) {
                    let header = Header(au.bytes[..4].try_into().unwrap());
                    let samples = if header.layer() == 3 { 384 } else { header.samples() };
                    (samples, if header.mono() { 1 } else { 2 }, header.sample_rate())
                } else {
                    (1152, self.channels, self.sample_rate)
                };
                AudioFrame { samples: vec![0; samples * usize::from(channels)], channels, sample_rate, pts: au.pts }
            }
        };
        self.ready.push_back(frame);
        Ok(SubmitStatus::Accepted)
    }

    fn receive(&mut self) -> Result<Receive, DecoderError> {
        Ok(match self.ready.pop_front() {
            Some(frame) => Receive::Audio(frame),
            None if self.draining => Receive::Drained,
            None => Receive::NeedInput,
        })
    }

    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.draining = true;
        Ok(())
    }

    fn reset(&mut self) -> Result<(), DecoderError> {
        *self = Self::new(self.channels, self.sample_rate);
        Ok(())
    }
}
