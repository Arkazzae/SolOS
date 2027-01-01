//! Bounded MPEG-2 program-stream transport parsing. PES payloads are not
//! mislabeled as complete H.264 access units or decoded pictures.

use std::collections::VecDeque;
use std::fmt;

const MAX_BUFFERED: usize = 4 * 1024 * 1024;
const MAX_PACKETS: usize = 1024;
pub(super) const MAX_RING_PACKETS: u32 = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DemuxError {
    Invalid(&'static str),
    Unsupported(&'static str),
    Capacity,
}
impl fmt::Display for DemuxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid MPEG-PS: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported MPEG-PS: {message}"),
            Self::Capacity => f.write_str("MPEG-PS buffer limit exceeded"),
        }
    }
}
impl std::error::Error for DemuxError {}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PesPacket {
    pub stream_id: u8,
    pub payload: Vec<u8>,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    /// Source byte interval in the program stream, used for ring ownership.
    pub source_start: u64,
    pub source_end: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Demux {
    pending: Vec<u8>,
    pending_start: u64,
    queued: VecDeque<PesPacket>,
    queued_bytes: usize,
    parsed_packets: u64,
    ended: bool,
    max_packets: usize,
    max_buffered: usize,
}

impl Default for Demux {
    fn default() -> Self {
        Self {
            pending: Vec::new(),
            pending_start: 0,
            queued: VecDeque::new(),
            queued_bytes: 0,
            parsed_packets: 0,
            ended: false,
            max_packets: MAX_PACKETS,
            max_buffered: MAX_BUFFERED,
        }
    }
}

impl Demux {
    pub fn new() -> Self {
        Self::default()
    }
    /// MPEG contexts support legal rings beyond the generic transport's
    /// default 1024 records. Keep explicit global ceilings (4096 records,
    /// 8 MiB bytes) while admitting at least one PES record per ring packet.
    /// Dense synthetic PS with more records still has a checked metadata cap.
    pub fn for_ring(capacity: u32) -> Option<Self> {
        if capacity == 0 || capacity > MAX_RING_PACKETS {
            return None;
        }
        Some(Self {
            max_packets: MAX_PACKETS.max(capacity as usize),
            max_buffered: MAX_BUFFERED.max(capacity as usize * 2048),
            ..Self::default()
        })
    }
    pub fn buffered_bytes(&self) -> usize {
        self.pending.len() + self.queued_bytes
    }
    pub fn queued_packets(&self) -> usize {
        self.queued.len()
    }
    pub fn parsed_packets(&self) -> u64 {
        self.parsed_packets
    }
    pub fn flush_private(&mut self, channel: u8) {
        self.queued
            .retain(|p| p.stream_id != 0xbd || p.payload.first() != Some(&channel));
        self.queued_bytes = self.queued.iter().map(|p| p.payload.len()).sum();
    }
    pub fn take_private(&mut self, channel: u8) -> Option<PesPacket> {
        let index = self.queued.iter().position(|p| {
            p.stream_id == 0xbd && (p.payload.is_empty() || p.payload[0] == channel)
        })?;
        let packet = self.queued.remove(index)?;
        self.queued_bytes -= packet.payload.len();
        Some(packet)
    }
    pub fn at_packet_boundary(&self) -> bool {
        self.pending.is_empty()
    }
    pub fn ended(&self) -> bool {
        self.ended
    }
    /// Bytes before this offset have no remaining pending/queued references.
    pub fn release_before(&self) -> u64 {
        self.queued
            .iter()
            .map(|packet| packet.source_start)
            .min()
            .unwrap_or(self.pending_start)
    }
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), DemuxError> {
        if bytes.len() > self.max_buffered.saturating_sub(self.buffered_bytes()) {
            return Err(DemuxError::Capacity);
        }
        // A failed push leaves the demuxer as it was, without copying what it holds.
        let (pending, queued, queued_bytes, parsed, ended) =
            (self.pending.len(), self.queued.len(), self.queued_bytes, self.parsed_packets, self.ended);
        self.pending.extend_from_slice(bytes);
        let result = self.parse();
        if result.is_err() {
            self.pending.truncate(pending);
            self.queued.truncate(queued);
            (self.queued_bytes, self.parsed_packets, self.ended) = (queued_bytes, parsed, ended);
        }
        result
    }
    pub fn take(&mut self, stream_id: u8) -> Option<PesPacket> {
        let index = self
            .queued
            .iter()
            .position(|packet| packet.stream_id == stream_id)?;
        let packet = self.queued.remove(index)?;
        self.queued_bytes -= packet.payload.len();
        Some(packet)
    }
    pub fn flush_stream(&mut self, stream_id: u8) {
        self.queued.retain(|packet| packet.stream_id != stream_id);
        self.queued_bytes = self.queued.iter().map(|packet| packet.payload.len()).sum();
    }
    pub fn reset_at(&mut self, offset: u64) {
        *self = Self {
            pending_start: offset,
            max_packets: self.max_packets,
            max_buffered: self.max_buffered,
            ..Self::default()
        };
    }
    fn parse(&mut self) -> Result<(), DemuxError> {
        let mut consumed = 0;
        loop {
            let bytes = &self.pending[consumed..];
            if bytes.is_empty() {
                break;
            }
            if self.ended {
                if bytes.iter().any(|byte| !matches!(byte, 0 | 0xff)) {
                    return Err(DemuxError::Invalid("data after program end"));
                }
                consumed = self.pending.len();
                break;
            }
            if bytes.len() < 4 {
                break;
            }
            if bytes[..3] != [0, 0, 1] {
                return Err(DemuxError::Invalid("missing start code"));
            }
            let stream_id = bytes[3];
            if stream_id == 0xb9 {
                self.ended = true;
                consumed += 4;
                continue;
            }
            if stream_id == 0xba {
                if bytes.len() < 5 {
                    break;
                }
                if bytes[4] & 0xc0 != 0x40 {
                    return Err(DemuxError::Unsupported("MPEG-1 pack header"));
                }
                if bytes.len() < 14 {
                    break;
                }
                if bytes[4] & 4 == 0
                    || bytes[6] & 4 == 0
                    || bytes[8] & 4 == 0
                    || bytes[9] & 1 == 0
                    || bytes[12] & 3 != 3
                    || bytes[13] & 0xf8 != 0xf8
                {
                    return Err(DemuxError::Invalid("pack header marker"));
                }
                let length = 14 + usize::from(bytes[13] & 7);
                if bytes.len() < length {
                    break;
                }
                consumed += length;
                continue;
            }
            if bytes.len() < 6 {
                break;
            }
            let length = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
            if length == 0 && matches!(stream_id, 0xc0..=0xef | 0xbd) {
                return Err(DemuxError::Unsupported("unbounded PES length"));
            }
            let end = 6 + length;
            if bytes.len() < end {
                break;
            }
            if matches!(stream_id, 0xbb | 0xbc | 0xbe | 0xbf) {
                consumed += end;
                continue;
            }
            if !matches!(stream_id, 0xc0..=0xef | 0xbd) {
                return Err(DemuxError::Unsupported("program-stream packet type"));
            }
            if end < 9 || bytes[6] & 0xc0 != 0x80 {
                return Err(DemuxError::Invalid("PES header"));
            }
            if bytes[6] & 0x30 != 0 {
                return Err(DemuxError::Unsupported("scrambled PES payload"));
            }
            let payload_start = 9 + usize::from(bytes[8]);
            if payload_start > end {
                return Err(DemuxError::Invalid("PES header exceeds packet"));
            }
            let flags = bytes[7] >> 6;
            let (pts, dts) = match flags {
                0 => (None, None),
                2 if payload_start >= 14 => (Some(timestamp(&bytes[9..14], 2)?), None),
                3 if payload_start >= 19 => (
                    Some(timestamp(&bytes[9..14], 3)?),
                    Some(timestamp(&bytes[14..19], 1)?),
                ),
                _ => return Err(DemuxError::Invalid("PES timestamp flags/size")),
            };
            if self.queued.len() == self.max_packets {
                return Err(DemuxError::Capacity);
            }
            let start = self
                .pending_start
                .checked_add(consumed as u64)
                .ok_or(DemuxError::Capacity)?;
            let source_end = start.checked_add(end as u64).ok_or(DemuxError::Capacity)?;
            let payload = bytes[payload_start..end].to_vec();
            self.queued_bytes += payload.len();
            self.queued.push_back(PesPacket {
                stream_id,
                payload,
                pts,
                dts,
                source_start: start,
                source_end,
            });
            self.parsed_packets = self.parsed_packets.wrapping_add(1);
            consumed += end;
        }
        self.pending.drain(..consumed);
        self.pending_start = self
            .pending_start
            .checked_add(consumed as u64)
            .ok_or(DemuxError::Capacity)?;
        Ok(())
    }
}

fn timestamp(bytes: &[u8], prefix: u8) -> Result<i64, DemuxError> {
    if bytes[0] >> 4 != prefix || bytes[0] & 1 == 0 || bytes[2] & 1 == 0 || bytes[4] & 1 == 0 {
        return Err(DemuxError::Invalid("timestamp marker"));
    }
    Ok((i64::from(bytes[0] & 0x0e) << 29)
        | (i64::from(bytes[1]) << 22)
        | (i64::from(bytes[2] & 0xfe) << 14)
        | (i64::from(bytes[3]) << 7)
        | i64::from(bytes[4] >> 1))
}
