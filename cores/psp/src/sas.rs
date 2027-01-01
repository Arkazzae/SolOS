//! Stateful SAS voice mixing into guest PCM buffers, without a host audio sink.
//!
//! ABI and validation: PSPSDK src/sascore/pspsascore.h and sceSasCore.S;
//! measured reference vectors: pspautotests tests/audio/sascore at f573fe8.
//! This is an independent implementation of those public facts, not a port
//! of another emulator. The six integer envelope curves reproduce the tested
//! PSP height vectors. Standard VAG predictors 0..4 produce real PCM; malformed
//! or unsupported encodings stop explicitly. Reverb is a functional independent
//! delay/comb/all-pass network with real send processing and persistent tails;
//! its presets and parameter timing are not bit-exact PSP impulse responses.
//! Noise has a deterministic functional clocked feedback model, not measured
//! PSP sample/phase equivalence; other wave generators and ATRAC are unsupported.
//!
//! Functional limits: interpolation is linear, not the PSP's exact resampler;
//! VAG prediction rounding/clipped history and loop-history behavior are not
//! verified at every LSB. Source bytes are read live when consumed (one sample
//! of lookahead, one decoded VAG block), not through ME DMA/cache timing. The
//! opaque 3616-byte guest core is reserved/validated, while internal mixer
//! state lives here; undocumented native driver structure access is not ABI.
//! A render uses a cloned core and bounded temporary buffers, committing only
//! after all requested input/output memory has been validated and processed.

#[path = "sas/adpcm.rs"]
mod adpcm;
#[path = "sas/envelope.rs"]
mod envelope;
#[path = "sas/noise.rs"]
mod noise;
#[path = "sas/reverb.rs"]
mod reverb;

use crate::{Cpu, Import, Memory, MemoryError};
use adpcm::Decoder;
use envelope::{Envelope, MAX_HEIGHT};
use noise::Noise;
use reverb::Reverb;
use std::{collections::BTreeMap, fmt};

pub const CORE_SIZE: usize = 3616;
pub const SAMPLE_RATE: u32 = 44_100;
const MAX_CORES: usize = 16;
const ADDRESS: u32 = 0x8042_0005;
const VOICE: u32 = 0x8042_0010;
const STATE: u32 = 0x8042_0016;
const NOT_INITIALIZED: u32 = 0x8042_0100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SasError {
    UnsupportedImport { library: String, nid: u32 },
    UnsupportedFeature(&'static str),
    UnsupportedAdpcm { predictor: u8, shift: u8 },
}
impl fmt::Display for SasError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedImport { library, nid } => {
                write!(f, "unsupported SAS import {library} {nid:#010x}")
            }
            Self::UnsupportedFeature(feature) => write!(f, "unsupported SAS feature: {feature}"),
            Self::UnsupportedAdpcm { predictor, shift } => write!(
                f,
                "unsupported SAS ADPCM predictor {predictor}, shift {shift}"
            ),
        }
    }
}
impl std::error::Error for SasError {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SasStats {
    pub render_calls: u64,
    pub rendered_frames: u64,
    pub clipped_samples: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Source {
    #[default]
    None,
    Pcm {
        address: u32,
        samples: u32,
        loop_start: Option<u32>,
    },
    Vag {
        address: u32,
        bytes: u32,
        looping: bool,
    },
    Noise {
        frequency: u8,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Stream {
    cursor: u32,
    decoder: Decoder,
    block: [i16; 28],
    block_index: usize,
    block_flags: u8,
    loop_start: u32,
    vag_lead: bool,
    primed: bool,
    current: Option<i16>,
    next: Option<i16>,
    fraction: u32,
}
impl Default for Stream {
    fn default() -> Self {
        Self {
            cursor: 0,
            decoder: Decoder::new(),
            block: [0; 28],
            block_index: 28,
            block_flags: 0,
            loop_start: 0,
            vag_lead: true,
            primed: false,
            current: None,
            next: None,
            fraction: 0,
        }
    }
}

enum RenderError {
    Address,
    Unsupported(SasError),
}
impl From<MemoryError> for RenderError {
    fn from(_: MemoryError) -> Self {
        Self::Address
    }
}

impl Stream {
    fn rewind(&mut self) {
        self.cursor = 0;
        self.decoder.reset();
        self.block_index = 28;
        self.block_flags = 0;
        self.loop_start = 0;
        self.vag_lead = true;
        self.primed = false;
        self.current = None;
        self.next = None;
        self.fraction = 0;
    }
    fn sample(&mut self, source: Source, memory: &Memory) -> Result<Option<i16>, RenderError> {
        match source {
            Source::None => Ok(None),
            Source::Noise { .. } => unreachable!("noise is clocked directly by the mixer"),
            Source::Pcm {
                address,
                samples,
                loop_start,
            } => {
                if self.cursor >= samples {
                    if let Some(loop_start) = loop_start {
                        self.cursor = loop_start;
                    } else {
                        return Ok(None);
                    }
                }
                let address = address
                    .checked_add(self.cursor * 2)
                    .ok_or(RenderError::Address)?;
                let mut bytes = [0; 2];
                memory.read_into(address, &mut bytes)?;
                self.cursor += 1;
                Ok(Some(i16::from_le_bytes(bytes)))
            }
            Source::Vag {
                address,
                bytes,
                looping,
            } => {
                if self.vag_lead {
                    self.vag_lead = false;
                    return Ok(Some(0));
                }
                if self.block_index == 28 {
                    if self.block_flags & 1 != 0 {
                        if looping && self.block_flags == 3 {
                            self.cursor = self.loop_start;
                        } else {
                            return Ok(None);
                        }
                    }
                    if self.cursor >= bytes {
                        return Ok(None);
                    }
                    let address = address
                        .checked_add(self.cursor)
                        .ok_or(RenderError::Address)?;
                    let mut block = [0; 16];
                    memory.read_into(address, &mut block)?;
                    let decoded = self.decoder.decode_block(&block).map_err(|_| {
                        RenderError::Unsupported(SasError::UnsupportedAdpcm {
                            predictor: block[0] >> 4,
                            shift: block[0] & 15,
                        })
                    })?;
                    if block[1] & 4 != 0 && block[1] & 1 == 0 {
                        self.loop_start = self.cursor;
                    }
                    self.block = decoded;
                    self.block_flags = block[1];
                    self.cursor = self.cursor.checked_add(16).ok_or(RenderError::Address)?;
                    self.block_index = 0;
                }
                let sample = self.block[self.block_index];
                self.block_index += 1;
                Ok(Some(sample))
            }
        }
    }
    fn interpolated(
        &mut self,
        source: Source,
        memory: &Memory,
    ) -> Result<Option<i16>, RenderError> {
        if !self.primed {
            self.current = self.sample(source, memory)?;
            self.next = self.sample(source, memory)?;
            self.primed = true;
        }
        Ok(self.current.map(|current| {
            let next = i32::from(self.next.unwrap_or(0));
            (i32::from(current) + (((next - i32::from(current)) * self.fraction as i32) >> 12))
                as i16
        }))
    }
    fn advance(&mut self, source: Source, pitch: u32, memory: &Memory) -> Result<(), RenderError> {
        self.fraction += pitch;
        while self.fraction >= 0x1000 {
            self.fraction -= 0x1000;
            self.current = self.next;
            self.next = self.sample(source, memory)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct VoiceState {
    source: Source,
    stream: Stream,
    noise: Noise,
    envelope: Envelope,
    pitch: u32,
    volume: [i32; 4],
    keyed: bool,
    playing: bool,
    paused: bool,
    startup: u32,
}
impl Default for VoiceState {
    fn default() -> Self {
        Self {
            source: Source::None,
            stream: Stream::default(),
            noise: Noise::default(),
            envelope: Envelope::default(),
            pitch: 0x1000,
            volume: [0x1000; 4],
            keyed: false,
            playing: false,
            paused: false,
            startup: 0,
        }
    }
}
impl VoiceState {
    fn stop(&mut self) {
        self.playing = false;
        self.keyed = false;
        self.envelope.stop();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Core {
    grain: u32,
    max_voices: u32,
    output_mode: u32,
    voices: [VoiceState; 32],
    end_flags: u32,
    dry: bool,
    wet: bool,
    effect_volume: [u32; 2],
    effect_delay: u32,
    effect_feedback: u32,
    reverb: Reverb,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sas {
    cores: BTreeMap<u32, Core>,
    stats: SasStats,
}

impl Sas {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn stats(&self) -> SasStats {
        self.stats
    }
    pub fn supports(import: &Import) -> bool {
        import.library == "sceSasCore"
            && matches!(
                import.nid,
                0x4277_8a9f
                    | 0xa358_9d81
                    | 0x50a1_4dfc
                    | 0x68a4_6b95
                    | 0x440c_a7d8
                    | 0xad84_d37f
                    | 0x9994_4089
                    | 0x019b_25eb
                    | 0x9ec3_676a
                    | 0x5f95_29f6
                    | 0x74ae_582a
                    | 0xcbcd_4f79
                    | 0xa0cf_2fa4
                    | 0x76f0_1aca
                    | 0xf983_b186
                    | 0xd5a2_29c9
                    | 0x33d4_ab37
                    | 0x267a_6dd2
                    | 0x2c8e_6ab3
                    | 0x787d_04d5
                    | 0xbd11_b7c2
                    | 0xd1e0_a01e
                    | 0xe175_ef66
                    | 0xe855_bf76
                    | 0x07f5_8c24
                    | 0xe1cd_9561
                    | 0xb766_0a23
            )
    }
    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
    ) -> Result<u32, SasError> {
        if !Self::supports(import) {
            return Err(SasError::UnsupportedImport {
                library: import.library.clone(),
                nid: import.nid,
            });
        }
        let a: [u32; 8] = cpu.r[4..12].try_into().unwrap();
        if a[0] == 0 || a[0] & 63 != 0 || memory.check_range(a[0], CORE_SIZE).is_err() {
            return Ok(ADDRESS);
        }
        let key = a[0] & 0x3fff_ffff;
        if import.nid == 0x4277_8a9f {
            if !valid_grain(a[1]) {
                return Ok(0x8042_0001);
            }
            if !(1..=32).contains(&a[2]) {
                return Ok(0x8042_0002);
            }
            if a[3] > 1 {
                return Ok(0x8042_0003);
            }
            if a[4] != SAMPLE_RATE {
                return Ok(0x8042_0004);
            }
            if self.cores.len() == MAX_CORES && !self.cores.contains_key(&key) {
                return Ok(0x8042_0030);
            }
            self.cores.insert(
                key,
                Core {
                    grain: a[1],
                    max_voices: a[2],
                    output_mode: a[3],
                    voices: std::array::from_fn(|_| VoiceState::default()),
                    end_flags: u32::MAX,
                    dry: true,
                    wet: false,
                    effect_volume: [0; 2],
                    effect_delay: 0,
                    effect_feedback: 0,
                    reverb: Reverb::default(),
                },
            );
            return Ok(0);
        }
        let Some(core) = self.cores.get_mut(&key) else {
            return Ok(NOT_INITIALIZED);
        };
        match import.nid {
            0xa358_9d81 | 0x50a1_4dfc => {
                if import.nid == 0x50a1_4dfc && core.output_mode != 0 {
                    return Ok(0x8000_0004);
                }
                if import.nid == 0x50a1_4dfc && (a[2] > 0x1000 || a[3] > 0x1000) {
                    return Ok(0x8042_0018);
                }
                let channels = if core.output_mode == 0 { 2 } else { 4 };
                let size = core.grain as usize * channels * 2;
                if memory.check_range(a[1], size).is_err() {
                    return Ok(ADDRESS);
                }
                let mut next = core.clone();
                let mixed = match next.render(memory) {
                    Ok(mixed) => mixed,
                    Err(RenderError::Address) => return Ok(ADDRESS),
                    Err(RenderError::Unsupported(error)) => return Err(error),
                };
                let previous = if import.nid == 0x50a1_4dfc {
                    match memory.read_copy(a[1], size) {
                        Ok(bytes) => Some(bytes),
                        Err(_) => return Ok(ADDRESS),
                    }
                } else {
                    None
                };
                let mut output = vec![0; size];
                let mut clipped = 0;
                for (frame, sample) in mixed.iter().enumerate() {
                    for (channel, value) in sample.iter().enumerate().take(channels) {
                        let index = if channels == 2 {
                            frame * 2 + channel
                        } else {
                            channel * mixed.len() + frame
                        };
                        let old = previous.as_ref().map_or(0, |bytes| {
                            (i64::from(i16::from_le_bytes([
                                bytes[index * 2],
                                bytes[index * 2 + 1],
                            ])) * i64::from(a[2 + channel]))
                                >> 12
                        });
                        let sum = value + old;
                        let clamped = sum.clamp(i64::from(i16::MIN), i64::from(i16::MAX));
                        clipped += u64::from(sum != clamped);
                        output[index * 2..index * 2 + 2]
                            .copy_from_slice(&(clamped as i16).to_le_bytes());
                    }
                }
                if memory.load(a[1], &output).is_err() {
                    return Ok(ADDRESS);
                }
                *core = next;
                self.stats.render_calls = self.stats.render_calls.wrapping_add(1);
                self.stats.rendered_frames = self
                    .stats
                    .rendered_frames
                    .wrapping_add(u64::from(core.grain));
                self.stats.clipped_samples = self.stats.clipped_samples.wrapping_add(clipped);
                return Ok(0);
            }
            0xbd11_b7c2 => return Ok(core.grain),
            0xd1e0_a01e => {
                if !valid_grain(a[1]) {
                    return Ok(0x8042_0001);
                }
                core.grain = a[1];
            }
            0xe175_ef66 => return Ok(core.output_mode),
            0xe855_bf76 => {
                if a[1] > 1 {
                    return Ok(0x8042_0003);
                }
                core.output_mode = a[1];
            }
            0x68a4_6b95 => return Ok(core.end_flags),
            0x2c8e_6ab3 => {
                return Ok(core
                    .voices
                    .iter()
                    .enumerate()
                    .fold(0, |mask, (i, voice)| mask | (u32::from(voice.paused) << i)));
            }
            0x787d_04d5 => {
                for (i, voice) in core.voices.iter_mut().enumerate() {
                    if a[1] & (1 << i) != 0 {
                        voice.paused = a[2] != 0;
                    }
                }
            }
            0x07f5_8c24 => {
                let bytes: Vec<u8> = core
                    .voices
                    .iter()
                    .flat_map(|voice| voice.envelope.height.to_le_bytes())
                    .collect();
                if memory.load(a[1], &bytes).is_err() {
                    return Ok(ADDRESS);
                }
            }
            0x33d4_ab37 => {
                if a[1] != u32::MAX && a[1] > 8 {
                    return Ok(0x8042_0020);
                }
                core.reverb.set_type(a[1] as i32);
            }
            0xf983_b186 => {
                core.dry = a[1] != 0;
                core.wet = a[2] != 0;
            }
            0xd5a2_29c9 => {
                if a[1] > 0x1000 || a[2] > 0x1000 {
                    return Ok(0x8042_0023);
                }
                core.effect_volume = [a[1], a[2]];
            }
            0x267a_6dd2 => {
                if a[1] > 128 {
                    return Ok(0x8042_0022);
                }
                if a[2] > 128 {
                    return Ok(0x8042_0021);
                }
                core.effect_delay = a[1];
                core.effect_feedback = a[2];
            }
            _ => {
                if a[1] >= 32 {
                    return Ok(VOICE);
                }
                let voice = &mut core.voices[a[1] as usize];
                match import.nid {
                    0xb766_0a23 => {
                        if a[2] > 63 {
                            return Ok(0x8042_0011);
                        }
                        if !matches!(voice.source, Source::Noise { .. }) {
                            voice.noise = Noise::default();
                        }
                        voice.source = Source::Noise {
                            frequency: a[2] as u8,
                        };
                    }
                    0xe1cd_9561 => {
                        if !(1..=65536).contains(&a[3]) {
                            return Ok(0x8042_001a);
                        }
                        if a[4] as i32 >= a[3] as i32 {
                            return Ok(0x8042_0015);
                        }
                        voice.source = Source::Pcm {
                            address: a[2],
                            samples: a[3],
                            loop_start: (a[4] as i32 >= 0).then_some(a[4]),
                        };
                        voice.stream.rewind();
                    }
                    0x9994_4089 => {
                        if a[3] == 0 || a[3] & 15 != 0 {
                            return Ok(0x8042_0014);
                        }
                        if a[4] > 1 {
                            return Ok(0x8042_0015);
                        }
                        voice.source = Source::Vag {
                            address: a[2],
                            bytes: a[3],
                            looping: a[4] != 0,
                        };
                        voice.stream.rewind();
                    }
                    0xad84_d37f => {
                        if a[2] > 0x4000 {
                            return Ok(0x8042_0012);
                        }
                        voice.pitch = a[2];
                    }
                    0x440c_a7d8 => {
                        let volume: [i32; 4] = std::array::from_fn(|i| a[2 + i] as i32);
                        if volume.iter().any(|v| !(-0x1000..=0x1000).contains(v)) {
                            return Ok(0x8042_0018);
                        }
                        voice.volume = volume;
                    }
                    0x76f0_1aca => {
                        if voice.keyed || voice.paused {
                            return Ok(STATE);
                        }
                        voice.keyed = true;
                        voice.playing = true;
                        voice.startup = 32;
                        voice.stream.rewind();
                        voice.envelope.key_on();
                        voice.noise = Noise::default();
                    }
                    0xa0cf_2fa4 => {
                        if !voice.keyed || voice.paused {
                            return Ok(STATE);
                        }
                        voice.keyed = false;
                        voice.envelope.key_off();
                    }
                    0x019b_25eb => {
                        if !voice.envelope.set_rates(a[2], [a[3], a[4], a[5], a[6]]) {
                            return Ok(0x8042_0019);
                        }
                    }
                    0x9ec3_676a => {
                        if !voice.envelope.set_modes(a[2], [a[3], a[4], a[5], a[6]]) {
                            return Ok(0x8042_0013);
                        }
                    }
                    0xcbcd_4f79 => {
                        if !voice.envelope.set_simple(a[2], a[3]) {
                            return Ok(0x8042_0013);
                        }
                    }
                    0x5f95_29f6 => {
                        if a[2] > MAX_HEIGHT {
                            return Ok(0x8042_0019);
                        }
                        voice.envelope.level = a[2];
                    }
                    0x74ae_582a => return Ok(voice.envelope.height),
                    _ => unreachable!(),
                }
            }
        }
        Ok(0)
    }
}

fn valid_grain(grain: u32) -> bool {
    (64..=2048).contains(&grain) && grain & 63 == 0
}

impl Core {
    fn render(&mut self, memory: &Memory) -> Result<Vec<[i64; 4]>, RenderError> {
        let mut mixed = vec![[0; 4]; self.grain as usize];
        for voice in self.voices.iter_mut().take(self.max_voices as usize) {
            if !voice.playing || voice.paused {
                continue;
            }
            for sample in &mut mixed {
                if !voice.playing {
                    break;
                }
                if voice.startup != 0 {
                    voice.startup -= 1;
                    continue;
                }
                let is_noise = matches!(voice.source, Source::Noise { .. });
                let value = if let Source::Noise { frequency } = voice.source {
                    Some(voice.noise.sample(frequency))
                } else {
                    voice.stream.interpolated(voice.source, memory)?
                };
                let Some(value) = value else {
                    voice.stop();
                    break;
                };
                let value = (i64::from(value) * i64::from(voice.envelope.height)) >> 30;
                for (channel, out) in sample.iter_mut().enumerate() {
                    *out += (value * i64::from(voice.volume[channel])) >> 12;
                }
                let ended = voice.envelope.step();
                if !is_noise {
                    voice.stream.advance(voice.source, voice.pitch, memory)?;
                }
                if ended || (!is_noise && voice.stream.current.is_none()) {
                    voice.stop();
                }
            }
        }
        for sample in &mut mixed {
            // Sends feed the effect independently of dry/wet output muting.
            // Muting wet still advances its tail. Multichannel mode exports
            // the four original planes; the functional effect clock continues.
            let wet = self.reverb.process(
                [sample[2], sample[3]],
                self.effect_delay,
                self.effect_feedback,
            );
            if self.output_mode == 0 {
                for channel in 0..2 {
                    sample[channel] = if self.dry { sample[channel] } else { 0 };
                    if self.wet {
                        sample[channel] += (i64::from(wet[channel])
                            * i64::from(self.effect_volume[channel]))
                            >> 12;
                    }
                }
            }
        }
        self.end_flags = self.voices.iter().enumerate().fold(0, |flags, (i, voice)| {
            flags | (u32::from(!voice.playing) << i)
        });
        Ok(mixed)
    }
}
