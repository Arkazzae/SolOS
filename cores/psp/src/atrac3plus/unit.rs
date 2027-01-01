//! A channel unit's parameters, read from the bitstream: word lengths, scale factors and code tables for the
//! quant units, the quantised spectrum, the stereo flags, window shapes, gain control points, the tones and
//! the noise. Each is coded in one of four modes, the second channel of a stereo unit mostly relative to the
//! first.

use super::bits::{Bits, Vlc, tables};
use super::tables::*;
use super::{FRAME_SAMPLES, SUBBANDS};

pub(super) const POWER_COMPENSATION_OFF: u8 = 15;

#[derive(Debug)]
pub(super) struct InvalidData(pub(super) &'static str);

type Result<T = ()> = std::result::Result<T, InvalidData>;

fn check(condition: bool, what: &'static str) -> Result {
    if condition { Ok(()) } else { Err(InvalidData(what)) }
}

fn sign_extend(value: i32, bits: u32) -> i32 {
    let shift = 32 - bits;
    (value << shift) >> shift
}

/// The gain control points of one subband: up to seven levels and their locations.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Gain {
    pub(super) points: usize,
    pub(super) level: [i32; 7],
    pub(super) location: [i32; 7],
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Envelope {
    pub(super) has_start: bool,
    pub(super) has_stop: bool,
    pub(super) start: i32,
    pub(super) stop: i32,
}

/// The tones of one subband: the envelope sent for the next frame, the one in effect, and which of the
/// unit's waves are theirs.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Tones {
    pub(super) pending: Envelope,
    pub(super) current: Envelope,
    pub(super) count: usize,
    pub(super) start: usize,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Wave {
    pub(super) frequency: i32,
    pub(super) amplitude_sf: i32,
    pub(super) amplitude_index: i32,
    pub(super) phase: i32,
}

/// A unit's sine waves for one frame.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct WaveSynth {
    pub(super) present: bool,
    pub(super) amplitude_mode: bool,
    pub(super) bands: usize,
    pub(super) sharing: [bool; SUBBANDS],
    pub(super) master: [bool; SUBBANDS],
    pub(super) invert_phase: [bool; SUBBANDS],
    pub(super) index: usize,
    #[serde(with = "serde_big_array::BigArray")]
    pub(super) waves: [Wave; 48],
}

impl Default for WaveSynth {
    fn default() -> Self {
        Self {
            present: false,
            amplitude_mode: false,
            bands: 0,
            sharing: [false; SUBBANDS],
            master: [false; SUBBANDS],
            invert_phase: [false; SUBBANDS],
            index: 0,
            waves: [Wave::default(); 48],
        }
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Channel {
    coded_values: usize,
    fill_mode: i32,
    split_point: i32,
    table_type: usize,
    pub(super) wordlen: [i32; 32],
    pub(super) sf_index: [i32; 32],
    table_index: [i32; 32],
    #[serde(with = "serde_big_array::BigArray")]
    pub(super) spectrum: [i16; FRAME_SAMPLES],
    pub(super) power_levels: [u8; 5],
    pub(super) window: [bool; SUBBANDS],
    pub(super) window_prev: [bool; SUBBANDS],
    pub(super) gain: [Gain; SUBBANDS],
    pub(super) gain_prev: [Gain; SUBBANDS],
    gain_subbands: usize,
    pub(super) tones: [Tones; SUBBANDS],
    pub(super) tones_prev: [Tones; SUBBANDS],
}

impl Channel {
    fn new() -> Self {
        Self {
            coded_values: 0,
            fill_mode: 0,
            split_point: 0,
            table_type: 0,
            wordlen: [0; 32],
            sf_index: [0; 32],
            table_index: [0; 32],
            spectrum: [0; FRAME_SAMPLES],
            power_levels: [POWER_COMPENSATION_OFF; 5],
            window: [false; SUBBANDS],
            window_prev: [false; SUBBANDS],
            gain: [Gain::default(); SUBBANDS],
            gain_prev: [Gain::default(); SUBBANDS],
            gain_subbands: 0,
            tones: [Tones::default(); SUBBANDS],
            tones_prev: [Tones::default(); SUBBANDS],
        }
    }
}

/// One channel unit (mono or stereo) and what it keeps from frame to frame.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Unit {
    pub(super) stereo: bool,
    quant_units: usize,
    pub(super) subbands: usize,
    pub(super) used_quant_units: usize,
    pub(super) coded_subbands: usize,
    pub(super) mute: bool,
    full_table: bool,
    pub(super) swap_channels: [bool; SUBBANDS],
    pub(super) negate: [bool; SUBBANDS],
    pub(super) channels: [Channel; 2],
    pub(super) waves: WaveSynth,
    pub(super) waves_prev: WaveSynth,
}

impl Unit {
    pub(super) fn new(stereo: bool) -> Self {
        Self {
            stereo,
            quant_units: 0,
            subbands: 0,
            used_quant_units: 0,
            coded_subbands: 0,
            mute: false,
            full_table: false,
            swap_channels: [false; SUBBANDS],
            negate: [false; SUBBANDS],
            channels: [Channel::new(), Channel::new()],
            waves: WaveSynth::default(),
            waves_prev: WaveSynth::default(),
        }
    }

    pub(super) fn channel_count(&self) -> usize {
        if self.stereo { 2 } else { 1 }
    }

    /// Reads the unit's parameters for this frame.
    pub(super) fn decode(&mut self, bits: &mut Bits) -> Result {
        self.quant_units = bits.read(5) as usize + 1;
        check(!(29..32).contains(&self.quant_units), "number of quant units")?;
        self.mute = bits.bit();
        self.decode_wordlen(bits)?;
        self.subbands = usize::from(QU_TO_SUBBAND[self.quant_units - 1]) + 1;
        self.coded_subbands =
            if self.used_quant_units > 0 { usize::from(QU_TO_SUBBAND[self.used_quant_units - 1]) + 1 } else { 0 };
        self.decode_scale_factors(bits)?;
        self.decode_code_tables(bits)?;
        self.decode_spectrum(bits);
        if self.stereo {
            subband_flags(bits, &mut self.swap_channels, self.coded_subbands);
            subband_flags(bits, &mut self.negate, self.coded_subbands);
        }
        for ch in 0..self.channel_count() {
            let subbands = self.subbands;
            subband_flags(bits, &mut self.channels[ch].window, subbands);
        }
        self.decode_gain(bits)?;
        self.decode_tones(bits)?;
        // Global noise: read but not used by the synthesis.
        if bits.bit() {
            bits.skip(8);
        }
        check(!bits.overrun(), "frame shorter than its unit")
    }

    /// After a frame: the current window shapes, gain points and tones become the previous ones.
    pub(super) fn advance(&mut self) {
        for channel in &mut self.channels {
            std::mem::swap(&mut channel.window, &mut channel.window_prev);
            std::mem::swap(&mut channel.gain, &mut channel.gain_prev);
            std::mem::swap(&mut channel.tones, &mut channel.tones_prev);
        }
        std::mem::swap(&mut self.waves, &mut self.waves_prev);
    }

    fn coded_units(&mut self, bits: &mut Bits, ch: usize) -> Result {
        let quant_units = self.quant_units;
        let channel = &mut self.channels[ch];
        channel.fill_mode = bits.read(2);
        if channel.fill_mode == 0 {
            channel.coded_values = quant_units;
        } else {
            channel.coded_values = bits.read(5) as usize;
            check(channel.coded_values <= quant_units, "number of transmitted units")?;
            if channel.fill_mode == 3 {
                channel.split_point = bits.read(2) + ((ch as i32) << 1) + 1;
            }
        }
        Ok(())
    }

    fn decode_wordlen(&mut self, bits: &mut Bits) -> Result {
        let t = tables();
        for ch in 0..self.channel_count() {
            self.channels[ch].wordlen = [0; 32];
            self.channels[ch].fill_mode = 0;
            let reference = self.channels[0].wordlen;
            let mut weight = 0;
            match bits.read(2) {
                0 => {
                    for i in 0..self.quant_units {
                        self.channels[ch].wordlen[i] = bits.read(3);
                    }
                }
                1 if ch > 0 => {
                    self.coded_units(bits, ch)?;
                    let channel = &mut self.channels[ch];
                    if channel.coded_values > 0 {
                        let vlc = &t.wordlen[bits.read(2) as usize];
                        for i in 0..channel.coded_values {
                            channel.wordlen[i] = (reference[i] + bits.vlc(vlc)) & 7;
                        }
                    }
                }
                1 => {
                    weight = bits.read(2);
                    self.coded_units(bits, ch)?;
                    let channel = &mut self.channels[ch];
                    if channel.coded_values > 0 {
                        let position = bits.read(5) as usize;
                        check(position <= channel.coded_values, "word length position")?;
                        let delta_bits = bits.read(2) as u32;
                        let minimum = bits.read(3);
                        for i in 0..position {
                            channel.wordlen[i] = bits.read(3);
                        }
                        for i in position..channel.coded_values {
                            channel.wordlen[i] = (minimum + bits.read(delta_bits)) & 7;
                        }
                    }
                }
                2 => {
                    self.coded_units(bits, ch)?;
                    let channel = &mut self.channels[ch];
                    if ch > 0 && channel.coded_values > 0 {
                        let vlc = &t.wordlen[bits.read(2) as usize];
                        channel.wordlen[0] = (reference[0] + bits.vlc(vlc)) & 7;
                        for i in 1..channel.coded_values {
                            let difference = reference[i] - reference[i - 1];
                            channel.wordlen[i] = (channel.wordlen[i - 1] + difference + bits.vlc(vlc)) & 7;
                        }
                    } else if channel.coded_values > 0 {
                        let flag = bits.bit();
                        let vlc = &t.wordlen[bits.read(1) as usize];
                        let start = bits.read(3);
                        let shape = &WL_SHAPES[start as usize * 16 + bits.read(4) as usize];
                        unpack_shape(start, shape, &mut channel.wordlen, channel.coded_values);
                        if !flag {
                            for i in 0..channel.coded_values {
                                channel.wordlen[i] = (channel.wordlen[i] + bits.vlc(vlc)) & 7;
                            }
                        } else {
                            let pairs = channel.coded_values & !1;
                            for i in (0..pairs).step_by(2) {
                                if !bits.bit() {
                                    channel.wordlen[i] = (channel.wordlen[i] + bits.vlc(vlc)) & 7;
                                    channel.wordlen[i + 1] = (channel.wordlen[i + 1] + bits.vlc(vlc)) & 7;
                                }
                            }
                            if channel.coded_values & 1 == 1 {
                                channel.wordlen[pairs] = (channel.wordlen[pairs] + bits.vlc(vlc)) & 7;
                            }
                        }
                    }
                }
                _ => {
                    weight = bits.read(2);
                    self.coded_units(bits, ch)?;
                    let channel = &mut self.channels[ch];
                    if channel.coded_values > 0 {
                        let vlc = &t.wordlen[bits.read(2) as usize];
                        channel.wordlen[0] = bits.read(3);
                        for i in 1..channel.coded_values {
                            channel.wordlen[i] = (channel.wordlen[i - 1] + bits.vlc(vlc)) & 7;
                        }
                    }
                }
            }
            let quant_units = self.quant_units;
            let channel = &mut self.channels[ch];
            if channel.fill_mode == 2 {
                for i in channel.coded_values..quant_units {
                    channel.wordlen[i] = if ch > 0 { i32::from(bits.bit()) } else { 1 };
                }
            } else if channel.fill_mode == 3 {
                let end = if ch > 0 {
                    channel.coded_values as i32 + channel.split_point
                } else {
                    quant_units as i32 - channel.split_point
                };
                for i in channel.coded_values..(end.max(0) as usize).min(32) {
                    channel.wordlen[i] = 1;
                }
            }
            if weight > 0 {
                let weights = &WL_WEIGHTS[ch * 3 + weight as usize - 1];
                for i in 0..quant_units {
                    channel.wordlen[i] += i32::from(weights[i]);
                    check((0..=7).contains(&channel.wordlen[i]), "word length")?;
                }
            }
        }
        // The quant units with a spectrum end at the last one either channel codes.
        let channels = self.channel_count();
        self.used_quant_units = (0..self.quant_units)
            .rev()
            .find(|&i| (0..channels).any(|ch| self.channels[ch].wordlen[i] != 0))
            .map_or(0, |i| i + 1);
        Ok(())
    }

    fn decode_scale_factors(&mut self, bits: &mut Bits) -> Result {
        if self.used_quant_units == 0 {
            return Ok(());
        }
        let t = tables();
        let used = self.used_quant_units;
        for ch in 0..self.channel_count() {
            self.channels[ch].sf_index = [0; 32];
            let reference = self.channels[0].sf_index;
            let channel = &mut self.channels[ch];
            let mut weight = 0;
            match bits.read(2) {
                0 => {
                    for i in 0..used {
                        channel.sf_index[i] = bits.read(6);
                    }
                }
                1 if ch > 0 => {
                    let vlc = &t.scale_factor[bits.read(2) as usize];
                    for i in 0..used {
                        channel.sf_index[i] = (reference[i] + bits.vlc(vlc)) & 0x3f;
                    }
                }
                1 => {
                    weight = bits.read(2);
                    if weight == 3 {
                        unpack_sf_shape(bits, &mut channel.sf_index, used);
                        let long_values = bits.read(5) as usize;
                        let delta_bits = bits.read(2) as u32;
                        let minimum = bits.read(4) - 7;
                        for i in 0..long_values.min(32) {
                            channel.sf_index[i] = (channel.sf_index[i] + bits.read(4) - 7) & 0x3f;
                        }
                        for i in long_values..used {
                            channel.sf_index[i] = (channel.sf_index[i] + minimum + bits.read(delta_bits)) & 0x3f;
                        }
                    } else {
                        let long_values = bits.read(5) as usize;
                        let delta_bits = bits.read(3) as u32;
                        let minimum = bits.read(6);
                        check(long_values <= used && delta_bits != 7, "scale factor coding")?;
                        for i in 0..long_values {
                            channel.sf_index[i] = bits.read(6);
                        }
                        for i in long_values..used {
                            channel.sf_index[i] = (minimum + bits.read(delta_bits)) & 0x3f;
                        }
                    }
                }
                2 if ch > 0 => {
                    let vlc = &t.scale_factor[bits.read(2) as usize];
                    channel.sf_index[0] = (reference[0] + bits.vlc(vlc)) & 0x3f;
                    for i in 1..used {
                        let difference = reference[i] - reference[i - 1];
                        channel.sf_index[i] = (channel.sf_index[i - 1] + difference + bits.vlc(vlc)) & 0x3f;
                    }
                }
                2 => {
                    let vlc = &t.scale_factor[bits.read(2) as usize + 4];
                    unpack_sf_shape(bits, &mut channel.sf_index, used);
                    for i in 0..used {
                        channel.sf_index[i] = (channel.sf_index[i] + sign_extend(bits.vlc(vlc), 4)) & 0x3f;
                    }
                }
                _ if ch > 0 => channel.sf_index[..used].copy_from_slice(&reference[..used]),
                _ => {
                    weight = bits.read(2);
                    let select = bits.read(2) as usize;
                    if weight == 3 {
                        let vlc = &t.scale_factor[select + 4];
                        unpack_sf_shape(bits, &mut channel.sf_index, used);
                        let mut difference = (bits.read(4) + 56) & 0x3f;
                        channel.sf_index[0] = (channel.sf_index[0] + difference) & 0x3f;
                        for i in 1..used {
                            difference = (difference + sign_extend(bits.vlc(vlc), 4)) & 0x3f;
                            channel.sf_index[i] = (difference + channel.sf_index[i]) & 0x3f;
                        }
                    } else {
                        let vlc = &t.scale_factor[select];
                        channel.sf_index[0] = bits.read(6);
                        for i in 1..used {
                            channel.sf_index[i] = (channel.sf_index[i - 1] + bits.vlc(vlc)) & 0x3f;
                        }
                    }
                }
            }
            if weight == 1 || weight == 2 {
                let weights = &SF_WEIGHTS[weight as usize - 1];
                for i in 0..used {
                    channel.sf_index[i] -= i32::from(weights[i]);
                    check((0..=63).contains(&channel.sf_index[i]), "scale factor")?;
                }
            }
        }
        Ok(())
    }

    fn decode_code_tables(&mut self, bits: &mut Bits) -> Result {
        if self.used_quant_units == 0 {
            return Ok(());
        }
        let t = tables();
        self.full_table = bits.bit();
        let mask = if self.full_table { 7 } else { 3 };
        let used = self.used_quant_units;
        for ch in 0..self.channel_count() {
            self.channels[ch].table_index = [0; 32];
            let reference_wordlen = self.channels[0].wordlen;
            let reference_table = self.channels[0].table_index;
            let full = self.full_table;
            let channel = &mut self.channels[ch];
            channel.table_type = usize::from(bits.bit());
            let mode = bits.read(2);
            if mode == 3 && ch == 0 {
                continue;
            }
            let count = if bits.bit() {
                let count = bits.read(5) as usize;
                check(count <= used, "number of code table values")?;
                count
            } else {
                used
            };
            let (vlc, delta): (&Vlc, &Vlc) = match (mode, full) {
                (1, true) | (2, true) => (&t.code_table[1], &t.code_table[2]),
                (3, true) => (&t.code_table[3], &t.code_table[3]),
                _ => (&t.code_table[0], &t.code_table[0]),
            };
            let mut prediction = 0;
            for i in 0..count {
                if channel.wordlen[i] != 0 {
                    channel.table_index[i] = match mode {
                        0 => bits.read(u32::from(full) + 2),
                        1 => bits.vlc(vlc),
                        2 => {
                            let value =
                                if i == 0 { bits.vlc(vlc) } else { (prediction + bits.vlc(delta)) & mask };
                            prediction = value;
                            value
                        }
                        _ => (reference_table[i] + bits.vlc(vlc)) & mask,
                    };
                } else if ch > 0 && reference_wordlen[i] != 0 {
                    // The clone-the-master flag.
                    channel.table_index[i] = i32::from(bits.bit());
                }
            }
        }
        Ok(())
    }

    fn decode_spectrum(&mut self, bits: &mut Bits) {
        let t = tables();
        for ch in 0..self.channel_count() {
            let (first, rest) = self.channels.split_at_mut(1);
            let (channel, master) = if ch == 0 { (&mut first[0], None) } else { (&mut rest[0], Some(&first[0])) };
            channel.spectrum = [0; FRAME_SAMPLES];
            channel.power_levels = [POWER_COMPENSATION_OFF; 5];
            for qu in 0..self.used_quant_units {
                let start = usize::from(QU_TO_SPEC_POS[qu]);
                let count = usize::from(QU_TO_SPEC_POS[qu + 1]) - start;
                let wordlen = channel.wordlen[qu];
                let mut table = channel.table_index[qu] as usize;
                if wordlen > 0 {
                    let wordlen = wordlen as usize;
                    if !self.full_table {
                        table = usize::from(CT_RESTRICTED_TO_FULL[channel.table_type * 7 + wordlen - 1][table]);
                    }
                    let index = (channel.table_type * 8 + table) * 7 + wordlen - 1;
                    let codes = &t.spectra_codes[t.spectra[index]];
                    quant_unit_spectrum(bits, &SPECTRA_TABS[index], codes, &mut channel.spectrum[start..start + count]);
                } else if let Some(master) = master.filter(|m| m.wordlen[qu] != 0 && table == 0) {
                    // Copied from the first channel.
                    channel.spectrum[start..start + count].copy_from_slice(&master.spectrum[start..start + count]);
                    channel.wordlen[qu] = master.wordlen[qu];
                }
            }
            // Power compensation levels follow when more than the lowest two quant units (0-351 Hz) are coded.
            if self.used_quant_units > 2 {
                let groups = usize::from(SUBBAND_TO_NUM_POWGRPS[self.coded_subbands - 1]);
                for level in &mut channel.power_levels[..groups] {
                    *level = bits.read(4) as u8;
                }
            }
        }
    }

    fn decode_gain(&mut self, bits: &mut Bits) -> Result {
        for ch in 0..self.channel_count() {
            self.channels[ch].gain = [Gain::default(); SUBBANDS];
            if !bits.bit() {
                self.channels[ch].gain_subbands = 0;
                continue;
            }
            let coded = bits.read(4) as usize + 1;
            self.channels[ch].gain_subbands = if bits.bit() { bits.read(4) as usize + 1 } else { coded };
            self.gain_points(bits, ch, coded)?;
            self.gain_levels(bits, ch, coded)?;
            self.gain_locations(bits, ch, coded)?;
            let channel = &mut self.channels[ch];
            for sb in coded..channel.gain_subbands {
                channel.gain[sb] = channel.gain[sb - 1];
            }
        }
        Ok(())
    }

    fn gain_points(&mut self, bits: &mut Bits, ch: usize, coded: usize) -> Result {
        let t = tables();
        let reference = self.channels[0].gain;
        let gain = &mut self.channels[ch].gain;
        match bits.read(2) {
            0 => (0..coded).for_each(|i| gain[i].points = bits.read(3) as usize),
            1 => (0..coded).for_each(|i| gain[i].points = bits.vlc(&t.gain[0]) as usize),
            2 if ch > 0 => {
                for i in 0..coded {
                    gain[i].points = ((reference[i].points as i32 + bits.vlc(&t.gain[1])) & 7) as usize;
                }
            }
            2 => {
                gain[0].points = bits.vlc(&t.gain[0]) as usize;
                for i in 1..coded {
                    gain[i].points = ((gain[i - 1].points as i32 + bits.vlc(&t.gain[1])) & 7) as usize;
                }
            }
            _ if ch > 0 => (0..coded).for_each(|i| gain[i].points = reference[i].points),
            _ => {
                let delta_bits = bits.read(2) as u32;
                let minimum = bits.read(3);
                for item in &mut gain[..coded] {
                    let points = minimum + bits.read(delta_bits);
                    check(points <= 7, "number of gain points")?;
                    item.points = points as usize;
                }
            }
        }
        Ok(())
    }

    fn gain_levels(&mut self, bits: &mut Bits, ch: usize, coded: usize) -> Result {
        let t = tables();
        let reference = self.channels[0].gain;
        let gain = &mut self.channels[ch].gain;
        // Delta to the previous level, the first from its own code.
        let previous_delta = |bits: &mut Bits, gain: &mut Gain| {
            if gain.points > 0 {
                gain.level[0] = bits.vlc(&t.gain[2]);
            }
            for i in 1..gain.points {
                gain.level[i] = (gain.level[i - 1] + bits.vlc(&t.gain[3])) & 0xf;
            }
        };
        let clone = |gain: &mut Gain, reference: &Gain| {
            for i in 0..gain.points {
                gain.level[i] = if i >= reference.points { 7 } else { reference.level[i] };
            }
        };
        match bits.read(2) {
            0 => {
                for g in &mut gain[..coded] {
                    for i in 0..g.points {
                        g.level[i] = bits.read(4);
                    }
                }
            }
            1 if ch > 0 => {
                for sb in 0..coded {
                    for i in 0..gain[sb].points {
                        let prediction = if i >= reference[sb].points { 7 } else { reference[sb].level[i] };
                        gain[sb].level[i] = (prediction + bits.vlc(&t.gain[5])) & 0xf;
                    }
                }
            }
            1 => (0..coded).for_each(|sb| previous_delta(bits, &mut gain[sb])),
            2 if ch > 0 => {
                for sb in 0..coded {
                    if gain[sb].points > 0 {
                        if bits.bit() {
                            previous_delta(bits, &mut gain[sb]);
                        } else {
                            clone(&mut gain[sb], &reference[sb]);
                        }
                    }
                }
            }
            2 => {
                previous_delta(bits, &mut gain[0]);
                for sb in 1..coded {
                    for i in 0..gain[sb].points {
                        let prediction = if i >= gain[sb - 1].points { 7 } else { gain[sb - 1].level[i] };
                        gain[sb].level[i] = (prediction + bits.vlc(&t.gain[4])) & 0xf;
                    }
                }
            }
            _ if ch > 0 => (0..coded).for_each(|sb| clone(&mut gain[sb], &reference[sb])),
            _ => {
                let delta_bits = bits.read(2) as u32;
                let minimum = bits.read(4);
                for g in &mut gain[..coded] {
                    for i in 0..g.points {
                        g.level[i] = minimum + bits.read(delta_bits);
                        check(g.level[i] <= 15, "gain level")?;
                    }
                }
            }
        }
        Ok(())
    }

    fn gain_locations(&mut self, bits: &mut Bits, ch: usize, coded: usize) -> Result {
        let t = tables();
        let reference = self.channels[0].gain;
        let gain = &mut self.channels[ch].gain;
        // Direct: five bits, or after a location past 15, the few bits that can still follow it.
        let direct = |bits: &mut Bits, g: &mut Gain, i: usize| {
            g.location[i] = if i == 0 || g.location[i - 1] < 15 {
                bits.read(5)
            } else if g.location[i - 1] >= 30 {
                31
            } else {
                let delta_bits = (30 - g.location[i - 1]).ilog2() + 1;
                g.location[i - 1] + bits.read(delta_bits) + 1
            };
        };
        // The first direct, the rest deltas from a table chosen by whether the level rises.
        let previous_delta = |bits: &mut Bits, g: &mut Gain| {
            if g.points > 0 {
                g.location[0] = bits.read(5);
                for i in 1..g.points {
                    let table = if g.level[i] <= g.level[i - 1] { &t.gain[7] } else { &t.gain[9] };
                    g.location[i] = g.location[i - 1] + bits.vlc(table);
                }
            }
        };
        match bits.read(2) {
            0 => {
                for g in &mut gain[..coded] {
                    for i in 0..g.points {
                        direct(bits, g, i);
                    }
                }
            }
            1 if ch > 0 => {
                for sb in 0..coded {
                    let (g, r) = (&mut gain[sb], &reference[sb]);
                    if g.points == 0 {
                        continue;
                    }
                    let prediction = if r.points > 0 { r.location[0] } else { 0 };
                    g.location[0] = (prediction + bits.vlc(&t.gain[10])) & 0x1f;
                    for i in 1..g.points {
                        let beyond = i >= r.points;
                        if g.level[i] > g.level[i - 1] {
                            if beyond {
                                g.location[i] = g.location[i - 1] + bits.vlc(&t.gain[9]);
                            } else if bits.bit() {
                                direct(bits, g, i);
                            } else {
                                g.location[i] = r.location[i];
                            }
                        } else {
                            let delta = bits.vlc(if beyond { &t.gain[7] } else { &t.gain[10] });
                            g.location[i] =
                                if beyond { g.location[i - 1] + delta } else { (r.location[i] + delta) & 0x1f };
                        }
                    }
                }
            }
            1 => (0..coded).for_each(|sb| previous_delta(bits, &mut gain[sb])),
            2 if ch > 0 => {
                for sb in 0..coded {
                    let (g, r) = (&mut gain[sb], &reference[sb]);
                    if g.points == 0 {
                        continue;
                    }
                    if g.points > r.points || bits.bit() {
                        previous_delta(bits, g);
                    } else {
                        g.location[..g.points].copy_from_slice(&r.location[..g.points]);
                    }
                }
            }
            2 => {
                for i in 0..gain[0].points {
                    direct(bits, &mut gain[0], i);
                }
                for sb in 1..coded {
                    if gain[sb].points == 0 {
                        continue;
                    }
                    let before = gain[sb - 1];
                    let g = &mut gain[sb];
                    let prediction = if before.points > 0 { before.location[0] } else { 0 };
                    g.location[0] = (prediction + bits.vlc(&t.gain[6])) & 0x1f;
                    for i in 1..g.points {
                        let beyond = i >= before.points;
                        let table = usize::from(g.level[i] > g.level[i - 1]) * 2 + usize::from(beyond) + 6;
                        let delta = bits.vlc(&t.gain[table]);
                        g.location[i] =
                            if beyond { g.location[i - 1] + delta } else { (before.location[i] + delta) & 0x1f };
                    }
                }
            }
            _ if ch > 0 => {
                for sb in 0..coded {
                    for i in 0..gain[sb].points {
                        if i >= reference[sb].points {
                            direct(bits, &mut gain[sb], i);
                        } else {
                            gain[sb].location[i] = reference[sb].location[i];
                        }
                    }
                }
            }
            _ => {
                let delta_bits = bits.read(2) as u32 + 1;
                let minimum = bits.read(5);
                for g in &mut gain[..coded] {
                    for i in 0..g.points {
                        g.location[i] = minimum + i as i32 + bits.read(delta_bits);
                    }
                }
            }
        }
        for g in &gain[..coded] {
            for i in 0..g.points {
                check(
                    (0..=31).contains(&g.location[i]) && (i == 0 || g.location[i] > g.location[i - 1]),
                    "gain location",
                )?;
            }
        }
        Ok(())
    }

    fn decode_tones(&mut self, bits: &mut Bits) -> Result {
        let t = tables();
        for ch in 0..self.channel_count() {
            self.channels[ch].tones = [Tones::default(); SUBBANDS];
        }
        self.waves.present = bits.bit();
        if !self.waves.present {
            return Ok(());
        }
        self.waves.waves = [Wave::default(); 48];
        self.waves.amplitude_mode = bits.bit();
        check(self.waves.amplitude_mode, "tone amplitude mode 0")?;
        self.waves.bands = bits.vlc(&t.tone[0]) as usize + 1;
        if self.stereo {
            let bands = self.waves.bands;
            subband_flags(bits, &mut self.waves.sharing, bands);
            subband_flags(bits, &mut self.waves.master, bands);
            subband_flags(bits, &mut self.waves.invert_phase, bands);
        }
        self.waves.index = 0;
        for ch in 0..self.channel_count() {
            let has: Vec<bool> = (0..self.waves.bands).map(|i| ch == 0 || !self.waves.sharing[i]).collect();
            self.tones_envelope(bits, ch, &has);
            self.tones_count(bits, ch, &has)?;
            self.tones_frequency(bits, ch, &has);
            self.tones_amplitude(bits, ch, &has);
            let channel = &self.channels[ch];
            for sb in 0..self.waves.bands {
                if has[sb] {
                    let start = channel.tones[sb].start;
                    for wave in &mut self.waves.waves[start..start + channel.tones[sb].count] {
                        wave.phase = bits.read(5);
                    }
                }
            }
        }
        if self.stereo {
            for i in 0..self.waves.bands {
                if self.waves.sharing[i] {
                    self.channels[1].tones[i] = self.channels[0].tones[i];
                }
                if self.waves.master[i] {
                    let first = self.channels[0].tones[i];
                    self.channels[0].tones[i] = self.channels[1].tones[i];
                    self.channels[1].tones[i] = first;
                }
            }
        }
        Ok(())
    }

    fn tones_envelope(&mut self, bits: &mut Bits, ch: usize, has: &[bool]) {
        let reference = self.channels[0].tones;
        let tones = &mut self.channels[ch].tones;
        if ch == 0 || !bits.bit() {
            for sb in (0..self.waves.bands).filter(|&sb| has[sb]) {
                let pending = &mut tones[sb].pending;
                pending.has_start = bits.bit();
                pending.start = if pending.has_start { bits.read(5) } else { -1 };
                pending.has_stop = bits.bit();
                pending.stop = if pending.has_stop { bits.read(5) } else { 32 };
            }
        } else {
            for sb in (0..self.waves.bands).filter(|&sb| has[sb]) {
                tones[sb].pending = reference[sb].pending;
            }
        }
    }

    fn tones_count(&mut self, bits: &mut Bits, ch: usize, has: &[bool]) -> Result {
        let t = tables();
        let reference = self.channels[0].tones;
        let bands = self.waves.bands;
        let tones = &mut self.channels[ch].tones;
        let mode = bits.read(ch as u32 + 1);
        for sb in (0..bands).filter(|&sb| has[sb]) {
            tones[sb].count = match mode {
                0 => bits.read(4) as usize,
                1 => bits.vlc(&t.tone[1]) as usize,
                2 => ((reference[sb].count as i32 + sign_extend(bits.vlc(&t.tone[2]), 3)) & 0xf) as usize,
                _ => reference[sb].count,
            };
        }
        for sb in (0..bands).filter(|&sb| has[sb]) {
            check(self.waves.index + tones[sb].count <= 48, "too many tones")?;
            tones[sb].start = self.waves.index;
            self.waves.index += tones[sb].count;
        }
        Ok(())
    }

    fn tones_frequency(&mut self, bits: &mut Bits, ch: usize, has: &[bool]) {
        let t = tables();
        let reference = self.channels[0].tones;
        let tones = self.channels[ch].tones;
        let waves = &mut self.waves.waves;
        if ch == 0 || !bits.bit() {
            for sb in (0..self.waves.bands).filter(|&sb| has[sb] && tones[sb].count > 0) {
                let (start, count) = (tones[sb].start, tones[sb].count);
                let wave = &mut waves[start..start + count];
                let descending = count > 1 && bits.bit();
                if descending {
                    wave[count - 1].frequency = bits.read(10);
                    for i in (0..count - 1).rev() {
                        let width = (wave[i + 1].frequency.max(1) as u32).ilog2() + 1;
                        wave[i].frequency = bits.read(if wave[i + 1].frequency == 0 { 1 } else { width });
                    }
                } else {
                    for i in 0..count {
                        wave[i].frequency = if i == 0 || wave[i - 1].frequency < 512 {
                            bits.read(10)
                        } else {
                            let width = ((1023 - wave[i - 1].frequency).max(1) as u32).ilog2() + 1;
                            bits.read(width) + 1024 - (1 << width)
                        };
                    }
                }
            }
        } else {
            for sb in (0..self.waves.bands).filter(|&sb| has[sb] && tones[sb].count > 0) {
                let r = reference[sb];
                for i in 0..tones[sb].count {
                    let delta = sign_extend(bits.vlc(&t.tone[6]), 8);
                    let prediction = if i < r.count {
                        waves[r.start + i].frequency
                    } else if r.count > 0 {
                        waves[r.start + r.count - 1].frequency
                    } else {
                        0
                    };
                    waves[tones[sb].start + i].frequency = (prediction + delta) & 0x3ff;
                }
            }
        }
    }

    fn tones_amplitude(&mut self, bits: &mut Bits, ch: usize, has: &[bool]) {
        let t = tables();
        let reference = self.channels[0].tones;
        let tones = self.channels[ch].tones;
        let bands = self.waves.bands;
        let mode_all = self.waves.amplitude_mode;
        let waves = &mut self.waves.waves;
        // For the second channel: which of the first channel's waves each one follows (nearest in frequency).
        let mut follows = [-1i32; 48];
        if ch > 0 {
            for sb in (0..bands).filter(|&sb| has[sb] && tones[sb].count > 0) {
                let r = reference[sb];
                for j in 0..tones[sb].count {
                    let (mut nearest, mut best) = (0, 1024);
                    for i in 0..r.count {
                        let difference = (waves[tones[sb].start + j].frequency - waves[r.start + i].frequency).abs();
                        if difference < best {
                            best = difference;
                            nearest = i;
                        }
                    }
                    follows[tones[sb].start + j] = if best < 8 {
                        (nearest + r.start) as i32
                    } else if j < r.count {
                        (j + r.start) as i32
                    } else {
                        -1
                    };
                }
            }
        }
        let mode = bits.read(ch as u32 + 1);
        for sb in (0..bands).filter(|&sb| has[sb] && tones[sb].count > 0) {
            let (start, count) = (tones[sb].start, tones[sb].count);
            match mode {
                0 => {
                    let n = if mode_all { count } else { 1 };
                    for wave in &mut waves[start..start + n] {
                        wave.amplitude_sf = bits.read(6);
                    }
                }
                1 => {
                    if mode_all {
                        for wave in &mut waves[start..start + count] {
                            wave.amplitude_sf = bits.vlc(&t.tone[3]) + 20;
                        }
                    } else {
                        waves[start].amplitude_sf = bits.vlc(&t.tone[4]) + 24;
                    }
                }
                2 => {
                    for i in start..start + count {
                        let delta = sign_extend(bits.vlc(&t.tone[5]), 5);
                        let prediction = if follows[i] >= 0 { waves[follows[i] as usize].amplitude_sf } else { 34 };
                        waves[i].amplitude_sf = (prediction + delta) & 0x3f;
                    }
                }
                _ => {
                    for i in start..start + count {
                        waves[i].amplitude_sf =
                            if follows[i] >= 0 { waves[follows[i] as usize].amplitude_sf } else { 32 };
                    }
                }
            }
        }
    }
}

/// Subband flags: none, all, or one bit each.
fn subband_flags(bits: &mut Bits, flags: &mut [bool; SUBBANDS], count: usize) {
    *flags = [false; SUBBANDS];
    if bits.bit() {
        if bits.bit() {
            for flag in &mut flags[..count] {
                *flag = bits.bit();
            }
        } else {
            flags[..count].fill(true);
        }
    }
}

fn unpack_shape(start: i32, shape: &[i8; 9], out: &mut [i32; 32], count: usize) {
    if count > 0 {
        out[..3.min(count)].fill(start);
        for i in 3..count {
            out[i] = start - i32::from(shape[usize::from(QU_NUM_TO_SEG[i]) - 1]);
        }
    }
}

fn unpack_sf_shape(bits: &mut Bits, out: &mut [i32; 32], count: usize) {
    let start = bits.read(6);
    let shape = &SF_SHAPES[bits.read(6) as usize];
    unpack_shape(start, shape, out, count);
}

/// One quant unit's coefficients: groups of codes, each code one or more coefficients of `bits` bits,
/// signed, or as magnitudes with a sign bit after each non-zero one; a group may be skipped by a 0 bit.
fn quant_unit_spectrum(bits: &mut Bits, table: &[u8; 4], codes: &Vlc, out: &mut [i16]) {
    let (group, per_code, width, signed) =
        (usize::from(table[0]), usize::from(table[1]), u32::from(table[2]), table[3] != 0);
    let mut position = 0;
    while position < out.len() {
        if group == 1 || bits.bit() {
            for _ in 0..group {
                let mut value = bits.vlc(codes) as u32;
                for _ in 0..per_code {
                    let mut coefficient = (value & ((1 << width) - 1)) as i32;
                    if signed {
                        coefficient = sign_extend(coefficient, width);
                    } else if coefficient != 0 && bits.bit() {
                        coefficient = -coefficient;
                    }
                    if let Some(slot) = out.get_mut(position) {
                        *slot = coefficient as i16;
                    }
                    position += 1;
                    value >>= width;
                }
            }
        } else {
            position += group * per_code;
        }
    }
}
