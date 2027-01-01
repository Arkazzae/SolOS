//! The codecs the core has: its own ATRAC3plus, ATRAC3, MP3 and H.264 decoders.

use crate::atrac3::Atrac3Decoder;
use crate::atrac3plus::Atrac3plusDecoder;
use crate::h264::H264Decoder;
use crate::mp3dec::Mp3Decoder;
use crate::mpeg::decoder::{Codec, CodecCapabilities, Decoder, DecoderConfig, DecoderError, DecoderFactory};

#[derive(Clone, Copy, Debug, Default)]
pub struct Codecs;

impl DecoderFactory for Codecs {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities { h264: true, atrac3: true, atrac3_plus: true }
    }

    fn h264_reorders(&self) -> bool {
        true
    }

    fn open(&mut self, config: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        match config.codec {
            Codec::Atrac3Plus => {
                let channels = config.channels.ok_or(DecoderError::Unsupported("ATRAC3plus without a channel count"))?;
                Ok(Box::new(Atrac3plusDecoder::new(channels, config.sample_rate.unwrap_or(44100))?))
            }
            Codec::Atrac3 => {
                let channels = config.channels.ok_or(DecoderError::Unsupported("ATRAC3 without a channel count"))?;
                let block = config.block_align.ok_or(DecoderError::Unsupported("ATRAC3 without a block size"))?;
                let rate = config.sample_rate.unwrap_or(44100);
                Ok(Box::new(Atrac3Decoder::new(channels, block as usize, &config.extradata, rate)?))
            }
            Codec::H264 => Ok(Box::<H264Decoder>::default()),
            Codec::Mp3 => Ok(Box::new(Mp3Decoder::new(config.channels.unwrap_or(2), config.sample_rate.unwrap_or(44100)))),
        }
    }
}

use crate::mpeg::blank::{Black, Silence};
use serde::{Deserialize, Serialize};

/// The wire representation is the same when borrowing the decoder to save
/// and when constructing a new boxed decoder on restore.
#[derive(Serialize, Deserialize)]
pub enum Stream<A, P, M, H, S, B> {
    Atrac3(A),
    Atrac3plus(P),
    Mp3(M),
    H264(H),
    Silence(S),
    Black(B),
}

pub type Checkpoint<'a> = Stream<
    &'a Atrac3Decoder, &'a Atrac3plusDecoder, &'a Mp3Decoder, &'a H264Decoder, &'a Silence, &'a Black,
>;

type Restored = Stream<
    Box<Atrac3Decoder>, Box<Atrac3plusDecoder>, Box<Mp3Decoder>, Box<H264Decoder>, Box<Silence>, Box<Black>,
>;

impl Serialize for dyn Decoder {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.checkpoint().ok_or_else(|| serde::ser::Error::custom("external decoder has no snapshot"))?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Box<dyn Decoder> {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        Ok(match Restored::deserialize(de)? {
            Stream::Atrac3(d) => d,
            Stream::Atrac3plus(d) => d,
            Stream::Mp3(d) => d,
            Stream::H264(d) => d,
            Stream::Silence(d) => d,
            Stream::Black(d) => d,
        })
    }
}
