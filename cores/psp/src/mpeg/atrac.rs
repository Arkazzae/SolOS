//! Independent framing of PSP ATRAC3+ sound frames in private-stream-1 PES.
//! The four transport bytes are channel/padding/BE continuation count; each
//! sound frame has 0FD0/config/reserved[4], followed by one raw codec block.
//! Format facts cross-checked against actual authored PMF bytes and FFmpeg's
//! upstream PMF proposal; no parser implementation is ported.
use super::demux::PesPacket;
use std::collections::VecDeque;
const MAX_UNITS: usize = 32;
const MAX_FRAME: usize = 0x840;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AtracError {
    Invalid(&'static str),
    Unsupported(&'static str),
    Capacity,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Config {
    pub sample_rate: u32,
    pub channels: u16,
    pub block_align: u32,
    pub word: u16,
}
impl Config {
    pub fn from_header(header: &[u8]) -> Result<Self, AtracError> {
        if header.len() < 8 || header[..2] != [0x0f, 0xd0] {
            return Err(AtracError::Invalid("sound-frame sync/header"));
        }
        let word = u16::from_be_bytes([header[2], header[3]]);
        let sample_rate = [32000, 44100, 48000, 88200, 96000, 0, 0, 0][(word >> 13) as usize];
        let channels = (word >> 10) & 7;
        let block_align = u32::from(word & 1023) * 8 + 8;
        if sample_rate == 0 || channels == 0 {
            return Err(AtracError::Invalid("sound-frame configuration"));
        }
        if channels > 2 || block_align as usize + 8 > MAX_FRAME {
            return Err(AtracError::Unsupported("ATRAC3+ channel/frame dimensions"));
        }
        Ok(Self {
            sample_rate,
            channels,
            block_align,
            word,
        })
    }
    pub fn extradata(self) -> Vec<u8> {
        let w = self.word.to_be_bytes();
        vec![1, 0, w[0], w[1], 0, 0, 0, 0, 0, 0, 0, 0]
    }
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AccessUnit {
    pub framed: Vec<u8>,
    pub config: Config,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub source_start: u64,
    pub source_end: u64,
}
impl AccessUnit {
    pub fn raw(&self) -> &[u8] {
        &self.framed[8..]
    }
}
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Assembler {
    pending: Vec<u8>,
    source_start: Option<u64>,
    source_end: u64,
    pts: Option<i64>,
    dts: Option<i64>,
    skip: usize,
    ended: bool,
    ready: VecDeque<AccessUnit>,
    checks: Vec<(usize, usize)>,
}
impl Assembler {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
    pub fn has_ready(&self) -> bool {
        !self.ready.is_empty()
    }
    pub fn pop(&mut self) -> Option<AccessUnit> {
        self.ready.pop_front()
    }
    pub fn buffered_bytes(&self) -> usize {
        self.pending.len() + self.ready.iter().map(|u| u.framed.len()).sum::<usize>()
    }
    pub fn release_before(&self) -> Option<u64> {
        self.source_start
            .into_iter()
            .chain(self.ready.iter().map(|u| u.source_start))
            .min()
    }
    pub fn ended(&self) -> bool {
        self.ended
    }
    /// Drops an incomplete last frame, for a stream that ends inside one: it never becomes an AU.
    pub fn drop_tail(&mut self) {
        self.pending.clear();
        self.checks.clear();
        self.skip = 0;
        (self.source_start, self.pts, self.dts) = (None, None, None);
    }
    pub fn finish(&self) -> Result<(), AtracError> {
        if !self.pending.is_empty() || self.skip != 0 {
            Err(AtracError::Invalid("truncated final ATRAC3+ sound frame"))
        } else {
            Ok(())
        }
    }
    pub fn push(&mut self, packet: PesPacket, channel: u8) -> Result<(), AtracError> {
        let mut next = self.clone();
        next.append(packet, channel)?;
        *self = next;
        Ok(())
    }
    fn append(&mut self, packet: PesPacket, channel: u8) -> Result<(), AtracError> {
        if packet.stream_id != 0xbd
            || packet.payload.len() < 4
            || packet.payload[0] != channel
            || packet.payload[1] != 0
        {
            return Err(AtracError::Invalid("private-stream audio transport header"));
        }
        let remaining = usize::from(u16::from_be_bytes([packet.payload[2], packet.payload[3]]));
        let mut data = &packet.payload[4..];
        if remaining == 0xffff {
            // The stream's end marker after an incomplete frame: the tail is no frame (Silent Hill:
            // Shattered Memories), as at the end of the stream.
            if self.finish().is_err() {
                self.drop_tail();
            }
            // What follows the marker in its packet is not audio (Silent Hill: Shattered Memories has more there).
            self.ended = true;
            return Ok(());
        }
        // Audio after a marker starts a new run of frames: the marker ends a segment of the stream, and
        // Silent Hill: Origins' opening movie goes on after one.
        self.ended = false;
        let partial = self.pending.len();
        if self.skip != 0 {
            if remaining != self.skip {
                return Err(AtracError::Invalid("seek continuation count"));
            }
        } else if partial == 0 {
            self.skip = remaining;
        }
        let count = self.skip.min(data.len());
        self.skip -= count;
        data = &data[count..];
        let mut stamp = Some((packet.pts, packet.dts));
        if partial != 0 {
            if self.checks.len() >= 16 {
                return Err(AtracError::Capacity);
            }
            self.checks.push((partial, remaining));
        }
        if partial >= 8 {
            let config = Config::from_header(&self.pending)?;
            self.verify_continuations(8 + config.block_align as usize)?;
        }
        while !data.is_empty() {
            if self.pending.is_empty() {
                self.source_start = Some(packet.source_start);
                (self.pts, self.dts) = stamp.take().unwrap_or((None, None));
            }
            self.source_end = packet.source_end;
            let need = if self.pending.len() < 8 {
                8 - self.pending.len()
            } else {
                let config = Config::from_header(&self.pending)?;
                8 + config.block_align as usize - self.pending.len()
            };
            let n = need.min(data.len());
            self.pending.extend_from_slice(&data[..n]);
            data = &data[n..];
            if self.pending.len() < 8 {
                continue;
            }
            let config = Config::from_header(&self.pending)?;
            let total = 8 + config.block_align as usize;
            self.verify_continuations(total)?;
            if self.pending.len() == total {
                if self.ready.len() >= MAX_UNITS {
                    return Err(AtracError::Capacity);
                }
                self.ready.push_back(AccessUnit {
                    framed: std::mem::take(&mut self.pending),
                    config,
                    pts: self.pts.take(),
                    dts: self.dts.take(),
                    source_start: self.source_start.take().unwrap(),
                    source_end: self.source_end,
                });
            }
        }
        if self
            .checks
            .iter()
            .any(|&(before, claimed)| before + claimed > MAX_FRAME)
        {
            return Err(AtracError::Invalid("oversized continuation count"));
        }
        Ok(())
    }
    fn verify_continuations(&mut self, total: usize) -> Result<(), AtracError> {
        if self
            .checks
            .iter()
            .any(|&(before, claimed)| total.checked_sub(before) != Some(claimed))
        {
            return Err(AtracError::Invalid("audio continuation count"));
        }
        self.checks.clear();
        Ok(())
    }
}
