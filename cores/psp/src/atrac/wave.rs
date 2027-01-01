//! Bounded RIFF/WAVE metadata interpretation, independent of a host demuxer.
//! The PSP accepts a data chunk larger than the initially supplied bytes and
//! ignores the RIFF declared size; actual chunk/header reads remain bounded.
use crate::mpeg::decoder::{Codec, DecoderConfig};

pub const HEADER_LIMIT: usize = 1024 * 1024;
pub const READ_SMALL: u32 = 0x8063_0011;
pub const UNKNOWN_FORMAT: u32 = 0x8063_0006;
pub const BAD_DATA: u32 = 0x8063_0008;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Info {
    pub codec: Codec,
    pub channels: u16,
    pub rate: u32,
    pub block: u32,
    pub extra: Vec<u8>,
    pub data_offset: u32,
    pub data_size: u32,
    pub frame_samples: u32,
    pub priming: u32,
    pub play_samples: u32,
    pub loop_points: Option<(u32, u32)>,
}
impl Info {
    pub fn decoder_config(&self) -> DecoderConfig {
        DecoderConfig {
            codec: self.codec,
            extradata: self.extra.clone(),
            channels: Some(self.channels),
            sample_rate: Some(self.rate),
            block_align: Some(self.block),
            max_width: 0,
            max_height: 0,
        }
    }
    pub fn file_end(&self) -> u32 {
        self.data_offset + self.data_size
    }
    pub fn validate(&self) -> Result<(), Error> {
        if self.codec == Codec::Atrac3 {
            let mode = u16::from_le_bytes([self.extra[6], self.extra[7]]);
            if ![(384, 0), (304, 0), (192, 1), (192, 0), (152, 0)].contains(&(self.block, mode)) {
                return Err(Error::Psp(BAD_DATA));
            }
        }
        let total = (self.data_size / self.block)
            .checked_mul(self.frame_samples)
            .ok_or(Error::Psp(BAD_DATA))?;
        if self.play_samples == 0
            || self
                .priming
                .checked_add(self.play_samples)
                .ok_or(Error::Psp(BAD_DATA))?
                > total
        {
            return Err(Error::Psp(BAD_DATA));
        }
        if self
            .loop_points
            .is_some_and(|(_, end)| (end as i32) >= 0 && end >= self.play_samples)
        {
            return Err(Error::Psp(BAD_DATA));
        }
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Psp(u32),
    Limit,
}

struct Reader<'a> {
    bytes: &'a [u8],
    available: usize,
}
impl Reader<'_> {
    fn get(&self, at: usize, size: usize) -> Result<&[u8], Error> {
        let end = at as u64 + size as u64;
        if end > self.available as u64 {
            return Err(Error::Psp(READ_SMALL));
        }
        self.bytes.get(at..end as usize).ok_or(Error::Limit)
    }
    fn word(&self, at: usize) -> Result<u32, Error> {
        Ok(u32::from_le_bytes(self.get(at, 4)?.try_into().unwrap()))
    }
}

pub fn parse(bytes: &[u8], available: u32) -> Result<Info, Error> {
    let r = Reader {
        bytes,
        available: available as usize,
    };
    let mut cursor = 0_usize;
    // Multiple RIFF forms can precede WAVE. Unknown forms are skipped by their
    // declared size; WAVE's own RIFF size is deliberately not a data bound.
    loop {
        let header = r.get(cursor, 12)?;
        if &header[..4] != b"RIFF" {
            return Err(Error::Psp(UNKNOWN_FORMAT));
        }
        if &header[8..12] == b"WAVE" {
            cursor += 12;
            break;
        }
        let length = u32::from_le_bytes(header[4..8].try_into().unwrap());
        if length < 4 {
            return Err(Error::Psp(READ_SMALL));
        }
        let padded = length.checked_add(length & 1).ok_or(Error::Psp(BAD_DATA))?;
        let end = cursor as u64 + 8 + u64::from(padded);
        if end > u64::from(available) {
            return Err(Error::Psp(READ_SMALL));
        }
        cursor = end as usize;
    }
    let mut format = None;
    let mut fact = 0;
    let mut offset = 0;
    let mut loops = None;
    for _ in 0..4096 {
        let header = r.get(cursor, 8)?;
        let size = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let length = size as usize;
        let padded = size.checked_add(size & 1).ok_or(Error::Psp(BAD_DATA))? as usize;
        cursor += 8;
        match &header[..4] {
            b"fmt " => {
                if format.is_some() || length < 32 {
                    return Err(Error::Psp(UNKNOWN_FORMAT));
                }
                let payload = r.get(cursor, length)?;
                let u16_at = |i| u16::from_le_bytes([payload[i], payload[i + 1]]);
                let channels = u16_at(2);
                let rate = u32::from_le_bytes(payload[4..8].try_into().unwrap());
                let block = u32::from(u16_at(12));
                if !(1..=2).contains(&channels) || rate != 44100 || block == 0 {
                    return Err(Error::Psp(UNKNOWN_FORMAT));
                }
                let (codec, extra) = match u16_at(0) {
                    0x270 => {
                        if u16_at(18) != 1
                            || u16_at(24) != u16_at(26)
                            || u32::from_le_bytes(payload[28..32].try_into().unwrap()) != 1
                        {
                            return Err(Error::Psp(UNKNOWN_FORMAT));
                        }
                        (Codec::Atrac3, payload[18..32].to_vec())
                    }
                    0xfffe => {
                        const GUID: [u8; 16] = [
                            0xbf, 0xaa, 0x23, 0xe9, 0x58, 0xcb, 0x71, 0x44, 0xa1, 0x19, 0xff, 0xfa,
                            0x01, 0xe4, 0xce, 0x62,
                        ];
                        if length < 52
                            || payload[24..40] != GUID
                            || u16::from((payload[42] >> 2) & 7) != channels
                        {
                            return Err(Error::Psp(UNKNOWN_FORMAT));
                        }
                        (Codec::Atrac3Plus, payload[40..52].to_vec())
                    }
                    _ => return Err(Error::Psp(UNKNOWN_FORMAT)),
                };
                format = Some((codec, channels, rate, block, extra));
            }
            b"fact" => {
                if length < 4 {
                    return Err(Error::Psp(UNKNOWN_FORMAT));
                }
                r.get(cursor, length)?;
                fact = r.word(cursor)?;
                offset = if length >= 12 {
                    r.word(cursor + 8)?
                } else if length >= 8 {
                    r.word(cursor + 4)?
                } else {
                    0
                };
            }
            b"smpl" => {
                if loops.is_none() {
                    if length < 32 {
                        return Err(Error::Psp(UNKNOWN_FORMAT));
                    }
                    r.get(cursor, length)?;
                    if r.word(cursor + 28)? != 0 {
                        if length < 52 {
                            return Err(Error::Psp(UNKNOWN_FORMAT));
                        }
                        let start = r.word(cursor + 44)?;
                        let end = r.word(cursor + 48)?;
                        if start >= end {
                            return Err(Error::Psp(BAD_DATA));
                        }
                        loops = Some((start, end));
                    }
                }
            }
            b"data" => {
                let (codec, channels, rate, block, extra) =
                    format.ok_or(Error::Psp(UNKNOWN_FORMAT))?;
                let frame_samples = if codec == Codec::Atrac3 { 1024 } else { 2048 };
                let delay = if codec == Codec::Atrac3 { 69 } else { 368 };
                let normalized_offset = if offset == 0 { frame_samples } else { offset };
                let priming = normalized_offset
                    .checked_add(delay)
                    .ok_or(Error::Psp(BAD_DATA))?;
                let data_size = u32::try_from(padded).map_err(|_| Error::Psp(BAD_DATA))?;
                let total_samples = (data_size / block)
                    .checked_mul(frame_samples)
                    .ok_or(Error::Psp(BAD_DATA))?;
                let play_samples = if fact != 0 {
                    fact
                } else {
                    total_samples.saturating_sub(priming)
                };
                let data_offset = u32::try_from(cursor).map_err(|_| Error::Psp(BAD_DATA))?;
                data_offset
                    .checked_add(data_size)
                    .ok_or(Error::Psp(BAD_DATA))?;
                let loop_points = loops.map(|(start, end)| {
                    (
                        start.wrapping_sub(normalized_offset),
                        end.wrapping_sub(normalized_offset),
                    )
                });
                return Ok(Info {
                    codec,
                    channels,
                    rate,
                    block,
                    extra,
                    data_offset,
                    data_size,
                    frame_samples,
                    priming,
                    play_samples,
                    loop_points,
                });
            }
            _ => {
                if cursor as u64 + length as u64 > u64::from(available) {
                    return Err(Error::Psp(READ_SMALL));
                }
            }
        }
        let end = cursor as u64 + padded as u64;
        if end > u64::from(available) {
            return Err(Error::Psp(READ_SMALL));
        }
        cursor = end as usize;
    }
    Err(Error::Limit)
}
