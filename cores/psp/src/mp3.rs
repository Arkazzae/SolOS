//! sceMp3, the MP3 player library (libmp3.prx, utility module AV_MP3). A game reserves a handle with a
//! stream buffer and a PCM buffer, adds its file's bytes to the stream buffer's two halves as the
//! library asks, and each Decode gives one MP3 frame as 16-bit stereo PCM in the PCM buffer's halves in
//! turn. Frames are found here from their headers; decoding them comes through `DecoderFactory`
//! (`Codec::Mp3`): the core's own Layer III decoder, `mp3dec`, in `codecs::Codecs`.
//!
//! NIDs: PSPSDK's pspmp3.h. Behaviour cross-check: PPSSPP's sceMp3.cpp and its AuCtx
//! (Core/HW/SimpleAudioDec.cpp), from pspautotests audio/mp3; the stream model here is the crate's own.

use crate::mpeg::decoder::{Codec, Decoder, DecoderConfig, DecoderError, DecoderFactory, EncodedAu, Receive, SubmitStatus};
use crate::{Cpu, Import, Memory, MemoryError};
use std::collections::BTreeMap;
use std::fmt;

const INVALID_HANDLE: u32 = 0x8067_1001;
const BAD_ADDR: u32 = 0x8067_1002;
const BAD_SIZE: u32 = 0x8067_1003;
const UNRESERVED_HANDLE: u32 = 0x8067_1102;
const NOT_YET_INIT_HANDLE: u32 = 0x8067_1103;
const NO_RESOURCE: u32 = 0x8067_1201;
const BAD_RESET_FRAME: u32 = 0x8067_1501;
const INVALID_POINTER: u32 = 0x8000_0103;
const INVALID_DATA: u32 = 0x807f_00fd;
const HANDLES: u32 = 2;
/// The stream buffer starts with the library's work area (31 bytes more than the largest layer III frame);
/// the game's bytes go into the two halves after it.
const WORK_AREA: u32 = 0x5c0;
const STREAM_MINIMUM: u32 = 8192;
const PCM_MINIMUM: u32 = 9216;
/// How far into the stream data Init looks for a frame header.
const HEADER_SEARCH: u32 = 1440;

const RESERVE: u32 = 0x07ec_321a;
const NOTIFY_ADD: u32 = 0x0db1_49f4;
const RESET: u32 = 0x2a36_8661;
const SUM_DECODED: u32 = 0x354d_27ea;
const INIT_RESOURCE: u32 = 0x3575_0070;
const TERM_RESOURCE: u32 = 0x3c2f_a058;
const SET_LOOP: u32 = 0x3cef_484f;
const INIT: u32 = 0x44e0_7129;
const END_ENTRY: u32 = 0x732b_042a;
const CHANNELS: u32 = 0x7f69_6782;
const BIT_RATE: u32 = 0x8767_7e40;
const MAX_OUTPUT: u32 = 0x87c2_63d1;
const START_ENTRY: u32 = 0x8ab8_1558;
const SAMPLING_RATE: u32 = 0x8f45_0998;
const INFO_TO_ADD: u32 = 0xa703_fe0f;
const DECODE: u32 = 0xd021_c0fb;
const CHECK_NEEDED: u32 = 0xd0a5_6296;
const GET_LOOP: u32 = 0xd8f5_4a51;
const RELEASE: u32 = 0xf547_8233;
const MPEG_VERSION: u32 = 0xae6d_2027;
const FRAME_COUNT: u32 = 0x3548_aec8;
const RESET_TO_FRAME: u32 = 0x0840_e808;

#[derive(Debug)]
pub enum Mp3Error {
    Memory(MemoryError),
    Decoder(DecoderError),
}
impl From<MemoryError> for Mp3Error {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}
impl From<DecoderError> for Mp3Error {
    fn from(error: DecoderError) -> Self {
        Self::Decoder(error)
    }
}
impl fmt::Display for Mp3Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::Decoder(error) => write!(f, "MP3: {error}"),
        }
    }
}
impl std::error::Error for Mp3Error {}

/// An MPEG audio frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Header {
    /// The version bits: 3 MPEG-1, 2 MPEG-2, 0 MPEG-2.5.
    pub version: u32,
    /// The layer bits: 1 layer III, 2 layer II, 3 layer I.
    pub layer: u32,
    /// kbit/s.
    pub bitrate: u32,
    pub rate: u32,
    pub channels: u16,
    pub padding: bool,
}

impl Header {
    /// The header in a frame's first four bytes (big endian), if they are one.
    pub fn parse(bytes: [u8; 4]) -> Option<Header> {
        let word = u32::from_be_bytes(bytes);
        if word >> 21 != 0x7ff {
            return None;
        }
        let version = (word >> 19) & 3;
        let layer = (word >> 17) & 3;
        if version == 1 || layer == 0 {
            return None;
        }
        let rate = match (version, (word >> 10) & 3) {
            (_, 3) => return None,
            (3, index) => [44100, 48000, 32000][index as usize],
            (2, index) => [22050, 24000, 16000][index as usize],
            (_, index) => [11025, 12000, 8000][index as usize],
        };
        let index = ((word >> 12) & 15) as usize;
        let bitrate = match (version, layer) {
            (3, 3) => [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448, 0][index],
            (3, 2) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 0][index],
            (3, _) => [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0][index],
            (_, 3) => [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 0][index],
            _ => [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0][index],
        };
        if bitrate == 0 {
            // Free format (0) and the forbidden index (15) are not frames the PSP plays.
            return None;
        }
        let channels = if (word >> 6) & 3 == 3 { 1 } else { 2 };
        Some(Header { version, layer, bitrate, rate, channels, padding: word & 0x200 != 0 })
    }

    /// Samples a channel in a frame.
    pub fn samples(&self) -> u32 {
        match (self.layer, self.version) {
            (3, _) => 384,
            (2, _) | (_, 3) => 1152,
            _ => 576,
        }
    }

    /// The frame's length in bytes, its header included.
    pub fn frame_bytes(&self) -> u32 {
        let padding = u32::from(self.padding);
        if self.layer == 3 {
            return (12 * self.bitrate * 1000 / self.rate + padding) * 4;
        }
        self.samples() / 8 * self.bitrate * 1000 / self.rate + padding
    }
}

/// The first frame header in `bytes`: its offset and the header.
fn find_header(bytes: &[u8]) -> Option<(usize, Header)> {
    bytes.windows(4).enumerate().find_map(|(at, word)| Some((at, Header::parse(word.try_into().unwrap())?)))
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Handle {
    start: i64,
    end: i64,
    stream: u32,
    stream_size: u32,
    pcm: u32,
    pcm_size: u32,
    /// The file position of the next bytes the game adds.
    read: i64,
    /// Bytes added and not yet decoded.
    available: i64,
    /// A copy of those bytes, as the library keeps them in its work area.
    source: Vec<u8>,
    sum: u32,
    /// Loops still to play; negative for ever, as a handle starts.
    loop_num: i32,
    info: Option<Header>,
    frames: u32,
    decoder: Option<Box<dyn Decoder>>,
    packet: u64,
    next_half: u32,
}

impl Handle {
    fn half(&self) -> i64 {
        i64::from(self.stream_size.saturating_sub(WORK_AREA) / 2)
    }

    /// The bytes the game may add now. The stream is double buffered: the game writes up to the end of
    /// the half after the one being decoded, so a half opens only once decoding is past its end.
    fn bytes_needed(&self) -> i64 {
        let half = self.half();
        if self.read >= self.end || half == 0 {
            return 0;
        }
        let written = self.read - self.start;
        let consumed = written - self.available;
        ((consumed.div_euclid(half) + 2) * half - written).max(0)
    }

    /// Where in the stream area the game's next bytes go: the halves in turn.
    fn write_offset(&self) -> u32 {
        match self.half() * 2 {
            0 => 0,
            size => (self.read - self.start).rem_euclid(size) as u32,
        }
    }

    fn ended(&self) -> bool {
        self.read - self.available >= self.end
    }

    fn rewind(&mut self, read: i64) -> Result<(), DecoderError> {
        self.read = read;
        self.available = 0;
        self.source.clear();
        if let Some(decoder) = &mut self.decoder {
            decoder.reset()?;
        }
        Ok(())
    }

    /// Decodes the frame at the head of the stream data: its stereo samples, if a whole frame is there.
    fn decode_frame(&mut self) -> Result<Option<Vec<i16>>, Mp3Error> {
        let Some((at, header)) = find_header(&self.source) else {
            return Ok(None);
        };
        let length = header.frame_bytes() as usize;
        if self.source.len() < at + length {
            return Ok(None);
        }
        let decoder = self.decoder.as_mut().ok_or(DecoderError::Unavailable(Codec::Mp3))?;
        let au = EncodedAu { bytes: &self.source[at..at + length], id: self.packet, pts: None, dts: None };
        let mut samples = Vec::new();
        if decoder.submit(au)? == SubmitStatus::Accepted {
            while let Receive::Audio(frame) = decoder.receive()? {
                if frame.channels == 1 {
                    samples.extend(frame.samples.iter().flat_map(|&sample| [sample, sample]));
                } else {
                    samples.extend(frame.samples);
                }
            }
        }
        self.packet += 1;
        self.source.drain(..at + length);
        self.available -= (at + length) as i64;
        Ok(Some(samples))
    }

    /// One Decode: a frame into the next PCM half, or that half of silence while the data is behind, or
    /// nothing at the stream's end. A loop rewinds in the call that decodes the last frame.
    fn decode(&mut self, out_pointer: u32, memory: &mut Memory) -> Result<u32, Mp3Error> {
        let half = self.pcm_size / 2;
        let out = self.pcm + self.next_half * half;
        memory.check_range(out, half as usize)?;
        if out_pointer != 0 {
            memory.write_u32(out_pointer, out)?;
        }
        let mut bytes = Vec::new();
        if !self.ended() && !self.source.is_empty() {
            match self.decode_frame()? {
                Some(samples) => {
                    self.sum += (samples.len() / 2) as u32;
                    bytes = samples.iter().take(half as usize / 2).flat_map(|sample| sample.to_le_bytes()).collect();
                }
                // What is left cannot make a frame once the whole file is in.
                None if self.read >= self.end => {
                    self.available -= self.source.len() as i64;
                    self.source.clear();
                }
                None => {}
            }
        }
        let ended = self.ended();
        if ended && self.loop_num != 0 {
            self.sum = 0;
            self.rewind(self.start)?;
            if self.loop_num > 0 {
                self.loop_num -= 1;
            }
        }
        let produced = if bytes.is_empty() && !ended { half } else { bytes.len() as u32 };
        bytes.resize(half as usize, 0);
        memory.load(out, &bytes)?;
        self.next_half ^= 1;
        Ok(produced)
    }
}

/// The library's resource and its two handles.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Mp3 {
    #[serde(skip)]
    pub(crate) factory: Option<Box<dyn DecoderFactory>>,
    resource: bool,
    handles: BTreeMap<u32, Handle>,
}

/// Which error a call on a handle that is not there, or not set up, gives.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Needs {
    /// A reserved handle with a stream: UNRESERVED_HANDLE otherwise.
    Stream,
    /// An initialized one: NOT_YET_INIT_HANDLE otherwise.
    Init,
    /// Init for a handle with a stream; a low-level one answers 0.
    Info,
}

impl Mp3 {
    pub fn new() -> Self {
        Self::default()
    }

    /// The host's codecs, for the handles initialized from now on.
    pub fn attach_decoder(&mut self, factory: Box<dyn DecoderFactory>) {
        self.factory = Some(factory);
    }

    pub fn supports(import: &Import) -> bool {
        import.library == "sceMp3"
            && matches!(
                import.nid,
                RESERVE
                    | NOTIFY_ADD
                    | RESET
                    | SUM_DECODED
                    | INIT_RESOURCE
                    | TERM_RESOURCE
                    | SET_LOOP
                    | INIT
                    | END_ENTRY
                    | CHANNELS
                    | BIT_RATE
                    | MAX_OUTPUT
                    | START_ENTRY
                    | SAMPLING_RATE
                    | INFO_TO_ADD
                    | DECODE
                    | CHECK_NEEDED
                    | GET_LOOP
                    | RELEASE
                    | MPEG_VERSION
                    | FRAME_COUNT
                    | RESET_TO_FRAME
            )
    }

    /// The handle a call names, or the error the PSP gives for it.
    fn handle(&mut self, id: u32, needs: Needs) -> Result<&mut Handle, u32> {
        let missing = match needs {
            _ if id >= HANDLES => INVALID_HANDLE,
            Needs::Stream => UNRESERVED_HANDLE,
            Needs::Init | Needs::Info => NOT_YET_INIT_HANDLE,
        };
        let handle = self.handles.get_mut(&id).ok_or(missing)?;
        match needs {
            Needs::Stream if handle.stream == 0 => Err(UNRESERVED_HANDLE),
            Needs::Init if handle.info.is_none() || handle.stream == 0 => Err(NOT_YET_INIT_HANDLE),
            Needs::Info if handle.info.is_none() => Err(NOT_YET_INIT_HANDLE),
            _ => Ok(handle),
        }
    }

    fn reserve(&mut self, pointer: u32, memory: &Memory) -> Result<u32, Mp3Error> {
        if !self.resource || self.handles.len() as u32 >= HANDLES {
            return Ok(NO_RESOURCE);
        }
        let mut words = [0; 8];
        if pointer != 0 {
            if memory.check_range(pointer, 32).is_err() {
                return Ok(INVALID_POINTER);
            }
            for (index, word) in words.iter_mut().enumerate() {
                *word = memory.read_u32(pointer + index as u32 * 4)?;
            }
        }
        let wide = |low: u32, high: u32| (u64::from(high) << 32 | u64::from(low)) as i64;
        let [start, end] = [wide(words[0], words[1]), wide(words[2], words[3])];
        let [stream, stream_size, pcm, pcm_size] = [words[4], words[5], words[6], words[7]];
        if pointer != 0 {
            if start >= end {
                return Ok(BAD_SIZE);
            }
            if stream == 0 || pcm == 0 {
                return Ok(BAD_ADDR);
            }
            if stream_size < STREAM_MINIMUM || pcm_size < PCM_MINIMUM {
                return Ok(BAD_SIZE);
            }
        }
        let id = (0..HANDLES).find(|id| !self.handles.contains_key(id)).unwrap();
        self.handles.insert(
            id,
            Handle {
                start,
                end,
                stream,
                stream_size,
                pcm,
                pcm_size,
                read: start,
                available: 0,
                source: Vec::new(),
                sum: 0,
                loop_num: -1,
                info: None,
                frames: 0,
                decoder: None,
                packet: 0,
                next_half: 0,
            },
        );
        Ok(id)
    }

    /// Init: the first frame header in the stream data gives the format.
    fn init(&mut self, id: u32, memory: &Memory) -> Result<u32, Mp3Error> {
        let handle = match self.handle(id, Needs::Stream) {
            Ok(handle) => handle,
            Err(code) => return Ok(code),
        };
        let area = handle.stream + WORK_AREA;
        let length = HEADER_SEARCH.min(handle.stream_size - WORK_AREA) as usize;
        let Some((_, header)) = find_header(&memory.read_copy(area, length)?) else {
            return Ok(INVALID_DATA);
        };
        let bytes_per_second = u64::from(header.samples() / 8 * header.bitrate * 1000);
        let total = u64::from((handle.end as u32).wrapping_sub(handle.start as u32));
        handle.frames = (total * u64::from(header.rate) / bytes_per_second) as u32;
        handle.info = Some(header);
        let config = DecoderConfig {
            codec: Codec::Mp3,
            extradata: Vec::new(),
            channels: Some(header.channels),
            sample_rate: Some(header.rate),
            block_align: None,
            max_width: 0,
            max_height: 0,
        };
        let factory = self.factory.as_mut().ok_or(DecoderError::Unavailable(Codec::Mp3))?;
        let decoder = factory.open(config)?;
        self.handles.get_mut(&id).unwrap().decoder = Some(decoder);
        Ok(0)
    }

    fn write_words(memory: &mut Memory, words: &[(u32, u32)]) -> Result<(), MemoryError> {
        for &(address, value) in words {
            if address != 0 && memory.check_range(address, 4).is_ok() {
                memory.write_u32(address, value)?;
            }
        }
        Ok(())
    }

    pub fn invoke(&mut self, import: &Import, cpu: &Cpu, memory: &mut Memory) -> Result<u32, Mp3Error> {
        let a: [u32; 4] = cpu.r[4..8].try_into().unwrap();
        let id = a[0];
        macro_rules! handle {
            ($needs:expr) => {
                match self.handle(id, $needs) {
                    Ok(handle) => handle,
                    Err(code) => return Ok(code),
                }
            };
        }
        Ok(match import.nid {
            INIT_RESOURCE => {
                self.resource = true;
                0
            }
            TERM_RESOURCE => {
                if self.resource {
                    self.handles.clear();
                    self.resource = false;
                }
                0
            }
            START_ENTRY | END_ENTRY => 0,
            RESERVE => self.reserve(a[0], memory)?,
            RELEASE => {
                if self.handles.remove(&id).is_none() && id >= HANDLES {
                    INVALID_HANDLE
                } else {
                    0
                }
            }
            INIT => self.init(id, memory)?,
            DECODE => handle!(Needs::Init).decode(a[1], memory)?,
            RESET => {
                let handle = handle!(Needs::Init);
                handle.sum = 0;
                handle.rewind(handle.start)?;
                0
            }
            RESET_TO_FRAME => {
                let handle = handle!(Needs::Init);
                if a[1] >= handle.frames {
                    return Ok(BAD_RESET_FRAME);
                }
                let header = handle.info.unwrap();
                let bytes_per_second = i64::from(header.samples() / 8 * header.bitrate * 1000);
                let offset = i64::from(a[1]) * bytes_per_second / i64::from(header.rate);
                // The PSP seeks a byte early for any frame but the first.
                handle.rewind(handle.start + offset - i64::from(a[1] != 0))?;
                handle.sum = a[1] * header.samples();
                0
            }
            CHECK_NEEDED => u32::from(handle!(Needs::Stream).bytes_needed() > 0),
            INFO_TO_ADD => {
                let handle = handle!(Needs::Stream);
                let needed = handle.bytes_needed();
                let words = if needed != 0 {
                    [handle.stream + WORK_AREA + handle.write_offset(), needed as u32, handle.read as u32]
                } else {
                    [0; 3]
                };
                Self::write_words(memory, &[(a[1], words[0]), (a[2], words[1]), (a[3], words[2])])?;
                0
            }
            NOTIFY_ADD => {
                let handle = handle!(Needs::Stream);
                let size = a[1] as i32;
                let offset = handle.write_offset();
                handle.read += i64::from(size);
                handle.available += i64::from(size);
                if size > 0 && WORK_AREA + offset + size as u32 <= handle.stream_size {
                    let bytes = memory.read_copy(handle.stream + WORK_AREA + offset, size as usize)?;
                    handle.source.extend(bytes);
                }
                0
            }
            SUM_DECODED => handle!(Needs::Stream).sum,
            SET_LOOP => {
                handle!(Needs::Stream).loop_num = (a[1] as i32).max(-1);
                0
            }
            GET_LOOP => handle!(Needs::Stream).loop_num as u32,
            CHANNELS | BIT_RATE | SAMPLING_RATE | MAX_OUTPUT => {
                let handle = handle!(Needs::Info);
                let header = handle.info.unwrap();
                match import.nid {
                    _ if handle.stream == 0 => 0,
                    CHANNELS => u32::from(header.channels),
                    BIT_RATE => header.bitrate,
                    SAMPLING_RATE => header.rate,
                    _ => header.samples(),
                }
            }
            MPEG_VERSION => {
                let handle = handle!(Needs::Stream);
                match handle.info {
                    // The PSP gives this error for a handle not yet initialized.
                    None => UNRESERVED_HANDLE,
                    Some(header) => header.version,
                }
            }
            FRAME_COUNT => handle!(Needs::Init).frames,
            _ => unreachable!(),
        })
    }
}
