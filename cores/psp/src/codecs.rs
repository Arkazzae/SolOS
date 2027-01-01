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
