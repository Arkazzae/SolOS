//! Stateful PSP signed 16-bit PCM output with a deterministic virtual clock.
//!
//! ABI/NIDs: <https://github.com/pspdev/pspsdk/tree/master/src/audio>.
//! Queue limits and validation cross-check:
//! <https://github.com/hrydgard/ppsspp/blob/master/docs/sceAudio.md>.
//!
//! This functional implementation snapshots raw PCM once when a call is
//! accepted. Real PSP DMA reads live guest memory in 64-frame blocks. Output
//! here uses a 48 kHz stereo stream and nearest-neighbor rate conversion;
//! DMA startup latency and sub-block wake timing are not reproduced.

use crate::{Cpu, Import, Memory};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;

pub const OUTPUT_RATE: u32 = 48_000;
pub const OUTPUT_CAPACITY: usize = OUTPUT_RATE as usize;
const CHANNELS: usize = 8;
const SOURCE: usize = CHANNELS;
const MAX_TOKENS: usize = 64;
const BUSY: u32 = 0x8026_0002;
const INVALID_CHANNEL: u32 = 0x8026_0003;
const NO_CHANNEL: u32 = 0x8026_0005;
const INVALID_SIZE: u32 = 0x8026_0006;
const INVALID_FORMAT: u32 = 0x8026_0007;
const NOT_RESERVED: u32 = 0x8026_0008;
const NOT_INITIALIZED: u32 = 0x8026_0001;
const INVALID_FREQUENCY: u32 = 0x8026_000a;
const INVALID_VOLUME: u32 = 0x8026_000b;
const SRC_RESERVED: u32 = 0x8026_8002;
const BAD_ADDRESS: u32 = 0x8002_00d3;
const CANNOT_WAIT: u32 = 0x8002_01a7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioError {
    UnsupportedImport { library: String, nid: u32 },
}
impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedImport { library, nid } => {
                write!(f, "unsupported audio import {library} {nid:#010x}")
            }
        }
    }
}
impl std::error::Error for AudioError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioCall {
    pub value: u32,
    pub wait_until: Option<u64>,
    /// Retry the import after waking. A token completes the original call;
    /// retrying never captures or submits its accepted buffer twice.
    pub retry: bool,
}
impl AudioCall {
    fn done(value: u32) -> Self {
        Self {
            value,
            wait_until: None,
            retry: false,
        }
    }
    fn wait(value: u32, deadline: u64) -> Self {
        Self {
            value,
            wait_until: Some(deadline),
            retry: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioStats {
    pub submitted_frames: u64,
    pub rendered_frames: u64,
    pub clipped_frames: u64,
    pub dropped_host_frames: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
struct Key {
    thread: u32,
    stub: u32,
    nid: u32,
    return_address: u32,
    resource: u32,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Buffer {
    frames: Vec<[i16; 2]>,
    position: usize,
    phase: u64,
}
impl Buffer {
    fn remaining(&self) -> usize {
        self.frames.len() - self.position
    }
    fn output_frames_left(&self, rate: u32) -> u64 {
        (self.remaining() as u64 * u64::from(OUTPUT_RATE) - self.phase).div_ceil(u64::from(rate))
    }
    fn sample(&mut self, rate: u32) -> [i16; 2] {
        let sample = self.frames[self.position];
        self.phase += u64::from(rate);
        self.position += (self.phase / u64::from(OUTPUT_RATE)) as usize;
        self.phase %= u64::from(OUTPUT_RATE);
        sample
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Channel {
    reserved: bool,
    count: u32,
    mono: bool,
    volume: [i32; 2],
    playing: Option<Buffer>,
    pending: Option<Key>,
    // A null output sets RestLen without a playing buffer. RestLength is zero.
    null_remaining: u32,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Src {
    reserved: bool,
    count: u32,
    rate: u32,
    volume: i32,
    buffers: VecDeque<Buffer>,
    waiters: VecDeque<Key>,
    completion: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Token {
    channel: usize,
    ready: bool,
    value: u32,
    buffer: Option<Buffer>,
    volume: [i32; 2],
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Audio {
    channels: [Channel; CHANNELS],
    src: Src,
    tokens: BTreeMap<Key, Token>,
    frequency: u32,
    frame: u64,
    now: u64,
    pcm: VecDeque<[i16; 2]>,
    stats: AudioStats,
}
impl Default for Audio {
    fn default() -> Self {
        Self::new()
    }
}

impl Audio {
    pub fn new() -> Self {
        Self {
            channels: std::array::from_fn(|_| Channel::default()),
            src: Src::default(),
            tokens: BTreeMap::new(),
            frequency: 44_100,
            frame: 0,
            now: 0,
            pcm: VecDeque::new(),
            stats: AudioStats::default(),
        }
    }
    pub fn supports(import: &Import) -> bool {
        import.library == "sceAudio"
            && matches!(
                import.nid,
                0x8c10_09b2
                    | 0x136c_af51
                    | 0xe2d5_6b2d
                    | 0x13f5_92bc
                    | 0x5ec8_1c55
                    | 0x6fc4_6853
                    | 0xe9d9_7901
                    | 0xb011_922f
                    | 0xcb2e_439e
                    | 0x95fd_0c2d
                    | 0xb7e1_d8e7
                    | 0xa2be_aa6c
                    | 0x0156_2ba3
                    | 0x2d53_f36e
                    | 0x4319_6845
                    | 0x63f2_889c
                    | 0x647c_ef33
                    | 0x3855_3111
                    | 0x5c37_c0ae
                    | 0xe072_7056
            )
    }
    pub fn frequency(&self) -> u32 {
        self.frequency
    }
    pub fn stats(&self) -> AudioStats {
        self.stats
    }
    pub fn available_frames(&self) -> usize {
        self.pcm.len()
    }
    pub fn drain_pcm(&mut self, max_frames: usize) -> Vec<[i16; 2]> {
        self.pcm.drain(..max_frames.min(self.pcm.len())).collect()
    }

    /// Move forward in virtual microseconds. Host capture retains the newest
    /// second when undrained; dropped frames remain visible in statistics.
    pub fn advance(&mut self, now: u64) {
        self.now = self.now.max(now);
        let target = (u128::from(self.now) * u128::from(OUTPUT_RATE) / 1_000_000) as u64;
        while self.frame < target {
            if !self
                .channels
                .iter()
                .any(|channel| channel.playing.is_some())
                && self.src.buffers.is_empty()
            {
                self.silence(target - self.frame);
                self.frame = target;
                break;
            }
            let mut mix = [0i64; 2];
            for index in 0..CHANNELS {
                let channel = &mut self.channels[index];
                if let Some(buffer) = &mut channel.playing {
                    let sample = buffer.sample(self.frequency);
                    for side in 0..2 {
                        mix[side] +=
                            (i64::from(sample[side]) * i64::from(channel.volume[side])) >> 15;
                    }
                    if buffer.position >= buffer.frames.len() {
                        channel.playing = None;
                        if let Some(key) = channel.pending.take()
                            && let Some(token) = self.tokens.get_mut(&key)
                        {
                            channel.playing = token.buffer.take();
                            change_volume(&mut channel.volume, token.volume);
                            channel.null_remaining = if channel.playing.is_none() {
                                token.value
                            } else {
                                0
                            };
                            token.ready = true;
                        }
                    }
                }
            }
            let rate = if self.src.rate == 0 {
                self.frequency
            } else {
                self.src.rate
            };
            if let Some(buffer) = self.src.buffers.front_mut() {
                let sample = buffer.sample(rate);
                for side in 0..2 {
                    mix[side] += (i64::from(sample[side]) * i64::from(self.src.volume)) >> 15;
                }
                if buffer.position >= buffer.frames.len() {
                    self.src.buffers.pop_front();
                    if let Some(key) = self.src.waiters.pop_front() {
                        if let Some(token) = self.tokens.get_mut(&key) {
                            token.ready = true;
                        }
                    } else {
                        self.src.completion = true;
                    }
                }
            }
            if mix
                .iter()
                .any(|value| *value < i64::from(i16::MIN) || *value > i64::from(i16::MAX))
            {
                self.stats.clipped_frames += 1;
            }
            self.push(
                mix.map(|value| value.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16),
            );
            self.frame += 1;
        }
    }
    fn push(&mut self, sample: [i16; 2]) {
        if self.pcm.len() == OUTPUT_CAPACITY {
            self.pcm.pop_front();
            self.stats.dropped_host_frames += 1;
        }
        self.pcm.push_back(sample);
        self.stats.rendered_frames += 1;
    }
    fn silence(&mut self, frames: u64) {
        if frames >= OUTPUT_CAPACITY as u64 {
            self.stats.dropped_host_frames = self
                .stats
                .dropped_host_frames
                .saturating_add(self.pcm.len() as u64 + frames - OUTPUT_CAPACITY as u64);
            self.stats.rendered_frames = self.stats.rendered_frames.saturating_add(frames);
            self.pcm.clear();
            self.pcm.resize(OUTPUT_CAPACITY, [0; 2]);
        } else {
            for _ in 0..frames {
                self.push([0; 2]);
            }
        }
    }
    fn deadline(&self, channel: usize, key: Option<Key>) -> u64 {
        let frames = if channel == SOURCE {
            let rate = if self.src.rate == 0 {
                self.frequency
            } else {
                self.src.rate
            };
            let count = key
                .and_then(|key| self.src.waiters.iter().position(|waiter| *waiter == key))
                .map_or(1, |index| index + 1);
            self.src
                .buffers
                .iter()
                .take(count)
                .map(|buffer| buffer.output_frames_left(rate))
                .sum()
        } else {
            self.channels[channel]
                .playing
                .as_ref()
                .map_or(0, |buffer| buffer.output_frames_left(self.frequency))
        };
        let frame = u128::from(self.frame) + u128::from(frames);
        ((frame * 1_000_000).div_ceil(u128::from(OUTPUT_RATE))).min(u128::from(u64::MAX)) as u64
    }
    pub fn cancel_thread(&mut self, thread: u32) {
        for channel in &mut self.channels {
            if channel.pending.is_some_and(|key| key.thread == thread) {
                channel.pending = None;
            }
        }
        self.src.waiters.retain(|key| key.thread != thread);
        self.tokens.retain(|key, _| key.thread != thread);
    }
    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &Memory,
        now: u64,
        thread: u32,
    ) -> Result<AudioCall, AudioError> {
        self.invoke_with_wait_allowed(import, cpu, memory, now, thread, true)
    }
    pub fn invoke_with_wait_allowed(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &Memory,
        now: u64,
        thread: u32,
        wait_allowed: bool,
    ) -> Result<AudioCall, AudioError> {
        if !Self::supports(import) {
            return Err(AudioError::UnsupportedImport {
                library: import.library.clone(),
                nid: import.nid,
            });
        }
        self.advance(now);
        let key = Key {
            thread,
            stub: import.stub,
            nid: import.nid,
            return_address: cpu.r[31],
            resource: if matches!(
                import.nid,
                0x8c10_09b2 | 0x136c_af51 | 0xe2d5_6b2d | 0x13f5_92bc
            ) {
                cpu.r[4]
            } else {
                SOURCE as u32
            },
        };
        if let Some(token) = self.tokens.get(&key) {
            if token.ready {
                let value = token.value;
                self.tokens.remove(&key);
                return Ok(AudioCall::done(value));
            }
            return Ok(if wait_allowed {
                AudioCall::wait(token.value, self.deadline(token.channel, Some(key)))
            } else {
                AudioCall::done(CANNOT_WAIT)
            });
        }
        let a = &cpu.r[4..10];
        let result = match import.nid {
            0x5ec8_1c55 => self.reserve(a[0] as i32, a[1], a[2]),
            0x6fc4_6853 => match self.channels.get_mut(a[0] as usize) {
                None => INVALID_CHANNEL,
                Some(c) if !c.reserved => NOT_RESERVED,
                Some(c) if c.pending.is_some() => BUSY,
                Some(c) => {
                    c.reserved = false;
                    c.count = 0;
                    0
                }
            },
            0xe9d9_7901 | 0xb011_922f => match self.channels.get(a[0] as usize) {
                None => INVALID_CHANNEL,
                Some(c) => {
                    let remaining = c.playing.as_ref().map_or(
                        if import.nid == 0xe9d9_7901 {
                            c.null_remaining
                        } else {
                            0
                        },
                        |buffer| {
                            (buffer.remaining().div_ceil(64) * 64).min(buffer.frames.len()) as u32
                        },
                    );
                    remaining + if c.pending.is_some() { c.count } else { 0 }
                }
            },
            0xcb2e_439e => match self.channels.get_mut(a[0] as usize) {
                None => INVALID_CHANNEL,
                Some(_) if !normal_count(a[1]) => INVALID_SIZE,
                Some(c) if c.pending.is_some() => BUSY,
                Some(c) if !c.reserved => NOT_INITIALIZED,
                Some(c) => {
                    c.count = a[1];
                    0
                }
            },
            0x95fd_0c2d => match self.channels.get_mut(a[0] as usize) {
                None => INVALID_CHANNEL,
                Some(c) if c.pending.is_some() || c.playing.is_some() => BUSY,
                Some(c) if !c.reserved => NOT_RESERVED,
                Some(_) if !matches!(a[1], 0 | 0x10) => INVALID_FORMAT,
                Some(c) => {
                    c.mono = a[1] != 0;
                    0
                }
            },
            0xb7e1_d8e7 => {
                if a[1] as i32 > 0xffff || a[2] as i32 > 0xffff {
                    INVALID_VOLUME
                } else if let Some(c) = self.channels.get_mut(a[0] as usize) {
                    change_volume(&mut c.volume, [a[1] as i32, a[2] as i32]);
                    0
                } else {
                    INVALID_CHANNEL
                }
            }
            0xa2be_aa6c => {
                if matches!(a[0], 44_100 | 48_000) {
                    self.frequency = a[0];
                    0
                } else {
                    INVALID_FREQUENCY
                }
            }
            0x8c10_09b2 | 0x136c_af51 | 0xe2d5_6b2d | 0x13f5_92bc => {
                let panned = matches!(import.nid, 0xe2d5_6b2d | 0x13f5_92bc);
                let blocking = matches!(import.nid, 0x136c_af51 | 0x13f5_92bc);
                let volumes = [a[1] as i32, if panned { a[2] as i32 } else { a[1] as i32 }];
                let invalid_volume = if import.nid == 0x13f5_92bc {
                    (a[1] | a[2]) > 0xffff
                } else {
                    volumes.iter().any(|volume| *volume > 0xffff)
                };
                if invalid_volume {
                    INVALID_VOLUME
                } else {
                    return Ok(self.output_normal(
                        key,
                        volumes,
                        if panned { a[3] } else { a[2] },
                        blocking,
                        wait_allowed,
                        memory,
                    ));
                }
            }
            0x0156_2ba3 | 0x3855_3111 => {
                let src = import.nid == 0x3855_3111;
                let count = a[0] & 0x7fff_ffff;
                let rate = if src { a[1] } else { 44_100 };
                if src && a[2] == 4 {
                    0x8000_0003
                } else if src && a[2] != 2 || !(17..=4111).contains(&count) {
                    0x8000_0104
                } else if !src_rate(rate) {
                    INVALID_FREQUENCY
                } else if self.src.reserved {
                    SRC_RESERVED
                } else {
                    self.src = Src {
                        reserved: true,
                        count,
                        rate,
                        ..Src::default()
                    };
                    0
                }
            }
            0x4319_6845 | 0x5c37_c0ae => {
                if !self.src.reserved {
                    NOT_RESERVED
                } else if !self.src.buffers.is_empty() {
                    SRC_RESERVED
                } else {
                    self.src = Src::default();
                    0
                }
            }
            0x63f2_889c => {
                if !(17..=4111).contains(&a[0]) {
                    INVALID_SIZE
                } else if !self.src.reserved {
                    NOT_RESERVED
                } else {
                    self.src.count = a[0];
                    0
                }
            }
            0x647c_ef33 => {
                if self.src.reserved {
                    self.src.buffers.len() as u32 * self.src.count
                } else {
                    NOT_RESERVED
                }
            }
            0x2d53_f36e | 0xe072_7056 => {
                if a[0] > 0xfffff {
                    INVALID_VOLUME
                } else {
                    return Ok(self.output_src(key, a[0] as i32, a[1], wait_allowed, memory));
                }
            }
            _ => unreachable!(),
        };
        Ok(AudioCall::done(result))
    }
    fn reserve(&mut self, channel: i32, count: u32, format: u32) -> u32 {
        let channel = if channel < 0 {
            let Some(index) = self
                .channels
                .iter()
                .rposition(|c| !c.reserved && c.playing.is_none())
            else {
                return NO_CHANNEL;
            };
            index
        } else {
            channel as usize
        };
        let Some(c) = self.channels.get_mut(channel) else {
            return INVALID_CHANNEL;
        };
        if c.reserved {
            return INVALID_CHANNEL;
        }
        if !normal_count(count) {
            return INVALID_SIZE;
        }
        if !matches!(format, 0 | 0x10) {
            return INVALID_FORMAT;
        }
        c.reserved = true;
        c.count = count;
        c.mono = format != 0;
        c.volume = [0; 2];
        channel as u32
    }
    fn output_normal(
        &mut self,
        key: Key,
        volumes: [i32; 2],
        address: u32,
        blocking: bool,
        allowed: bool,
        memory: &Memory,
    ) -> AudioCall {
        let channel = key.resource;
        let Some(c) = self.channels.get(channel as usize) else {
            return AudioCall::done(INVALID_CHANNEL);
        };
        if !c.reserved {
            return AudioCall::done(NOT_INITIALIZED);
        }
        let busy = c.playing.is_some();
        if busy && (!blocking || c.pending.is_some() || self.tokens.len() == MAX_TOKENS) {
            return AudioCall::done(BUSY);
        }
        if busy && !allowed {
            return AudioCall::done(CANNOT_WAIT);
        }
        let buffer = match capture(memory, address, c.count, c.mono) {
            Ok(buffer) => buffer,
            Err(error) => return AudioCall::done(error),
        };
        let count = c.count;
        let mut volume = c.volume;
        change_volume(&mut volume, volumes);
        self.stats.submitted_frames += if buffer.is_some() {
            u64::from(count)
        } else {
            0
        };
        let c = &mut self.channels[channel as usize];
        if busy {
            c.pending = Some(key);
            self.tokens.insert(
                key,
                Token {
                    channel: channel as usize,
                    ready: false,
                    value: count,
                    buffer,
                    volume: volumes,
                },
            );
            AudioCall::wait(count, self.deadline(channel as usize, Some(key)))
        } else {
            c.playing = buffer;
            c.null_remaining = if c.playing.is_none() { count } else { 0 };
            c.volume = volume;
            AudioCall::done(count)
        }
    }
    fn output_src(
        &mut self,
        key: Key,
        volume: i32,
        address: u32,
        allowed: bool,
        memory: &Memory,
    ) -> AudioCall {
        if !self.src.reserved {
            return AudioCall::done(NOT_RESERVED);
        }
        if self.src.buffers.len() == 2 || self.tokens.len() == MAX_TOKENS {
            return AudioCall::done(BUSY);
        }
        if address == 0 && self.src.buffers.is_empty() {
            return AudioCall::done(0);
        }
        let immediate = self.src.completion || (address != 0 && self.src.buffers.is_empty());
        if !immediate && !allowed {
            return AudioCall::done(CANNOT_WAIT);
        }
        // Every parked caller needs a future descriptor retirement. Refuse
        // extra null-buffer waiters rather than producing a past deadline.
        if !immediate
            && self.src.waiters.len() >= self.src.buffers.len() + usize::from(address != 0)
        {
            return AudioCall::done(BUSY);
        }
        let buffer = match capture(memory, address, self.src.count, false) {
            Ok(buffer) => buffer,
            Err(error) => return AudioCall::done(error),
        };
        let value = if let Some(buffer) = buffer {
            self.src.buffers.push_back(buffer);
            self.src.volume = volume;
            self.stats.submitted_frames += u64::from(self.src.count);
            self.src.count
        } else {
            0
        };
        if immediate {
            self.src.completion = false;
            AudioCall::done(value)
        } else {
            self.src.waiters.push_back(key);
            self.tokens.insert(
                key,
                Token {
                    channel: SOURCE,
                    ready: false,
                    value,
                    buffer: None,
                    volume: [0; 2],
                },
            );
            AudioCall::wait(value, self.deadline(SOURCE, Some(key)))
        }
    }
}

fn normal_count(count: u32) -> bool {
    (64..=65472).contains(&count) && count & 63 == 0
}
fn src_rate(rate: u32) -> bool {
    matches!(
        rate,
        0 | 8_000 | 11_025 | 12_000 | 16_000 | 22_050 | 24_000 | 32_000 | 44_100 | 48_000
    )
}
fn change_volume(current: &mut [i32; 2], requested: [i32; 2]) {
    for (current, requested) in current.iter_mut().zip(requested) {
        if requested >= 0 {
            *current = requested;
        }
    }
}
fn capture(memory: &Memory, address: u32, count: u32, mono: bool) -> Result<Option<Buffer>, u32> {
    if address == 0 {
        return Ok(None);
    }
    if address & 1 != 0 {
        return Err(BAD_ADDRESS);
    }
    let width = if mono { 2 } else { 4 };
    let bytes = memory
        .read_copy(address, count as usize * width)
        .map_err(|_| BAD_ADDRESS)?;
    let frames = bytes
        .chunks_exact(width)
        .map(|bytes| {
            let left = i16::from_le_bytes([bytes[0], bytes[1]]);
            [
                left,
                if mono {
                    left
                } else {
                    i16::from_le_bytes([bytes[2], bytes[3]])
                },
            ]
        })
        .collect();
    Ok(Some(Buffer {
        frames,
        position: 0,
        phase: 0,
    }))
}
