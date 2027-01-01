//! Host codec interface. Inputs/outputs are bytes and samples, never host paths.
//! Timestamps use the MPEG 90 kHz clock; absent timestamps remain absent.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Codec {
    H264,
    Atrac3,
    Atrac3Plus,
    /// MPEG audio (sceMp3): one frame a packet.
    Mp3,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodecCapabilities {
    pub h264: bool,
    pub atrac3: bool,
    pub atrac3_plus: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DecoderConfig {
    pub codec: Codec,
    pub extradata: Vec<u8>,
    pub channels: Option<u16>,
    pub sample_rate: Option<u32>,
    pub block_align: Option<u32>,
    pub max_width: u32,
    pub max_height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodedAu<'a> {
    pub bytes: &'a [u8],
    pub id: u64,
    pub pts: Option<i64>,
    pub dts: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitStatus {
    Accepted,
    /// The packet was not consumed: receive output before submitting it again.
    NeedOutput,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Crop {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorMatrix {
    #[default]
    Unspecified,
    Bt601,
    Bt709,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorRange {
    #[default]
    Unspecified,
    Limited,
    Full,
}

/// Planar 8-bit YUV 4:2:0, with owned storage and nonnegative byte strides.
/// Crop values count pixels excluded at the corresponding coded-frame edge.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub planes: [Vec<u8>; 3],
    pub strides: [usize; 3],
    pub crop: Crop,
    pub matrix: ColorMatrix,
    pub range: ColorRange,
    pub pts: Option<i64>,
}

/// Real signed 16-bit interleaved samples at the original decoded sample rate.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AudioFrame {
    pub samples: Vec<i16>,
    pub channels: u16,
    pub sample_rate: u32,
    pub pts: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Receive {
    NeedInput,
    Drained,
    Video(VideoFrame),
    Audio(AudioFrame),
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum DecoderError {
    Unavailable(Codec),
    Unsupported(#[serde(skip, default = "unsupported_reason")] &'static str),
    InvalidData(String),
    Failure(String),
}
impl fmt::Display for DecoderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(codec) => write!(f, "no host decoder for {codec:?}"),
            Self::Unsupported(message) => write!(f, "unsupported host decoding: {message}"),
            Self::InvalidData(message) => write!(f, "invalid compressed data: {message}"),
            Self::Failure(message) => write!(f, "host decoder failed: {message}"),
        }
    }
}
impl std::error::Error for DecoderError {}

fn unsupported_reason() -> &'static str {
    "unsupported media in restored session"
}

pub trait Decoder: fmt::Debug {
    /// Built-in decoders retain prediction history, queued output and drain state.
    fn checkpoint(&self) -> Option<crate::codecs::Checkpoint<'_>> {
        None
    }
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError>;
    fn receive(&mut self) -> Result<Receive, DecoderError>;
    fn begin_drain(&mut self) -> Result<(), DecoderError>;
    fn reset(&mut self) -> Result<(), DecoderError>;
}

pub trait DecoderFactory: fmt::Debug {
    fn capabilities(&self) -> CodecCapabilities;
    fn open(&mut self, config: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError>;
    /// Whether its H.264 decoders give pictures in display order themselves, holding back what a stream's
    /// reordering needs, as the PSP's decoder does; otherwise (a picture out for each access unit) the
    /// video session holds one picture of a reordering stream back itself.
    fn h264_reorders(&self) -> bool {
        false
    }
}
