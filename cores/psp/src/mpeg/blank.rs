//! Stand-in codecs for a host without real ones: ATRAC3, ATRAC3plus and MP3 decode to silence and H.264 to
//! a black picture, one frame for each block or access unit, with the sizes and timestamps a real
//! decoder would give. Games then run on through their music and movies, silent and dark, instead
//! of stopping at the first one. They go once the core has its own decoders.

use super::avc::{VideoInfo, sps_info};
use super::decoder::{
    AudioFrame, Codec, CodecCapabilities, ColorMatrix, ColorRange, Crop, Decoder, DecoderConfig, DecoderError,
    DecoderFactory, EncodedAu, Receive, SubmitStatus, VideoFrame,
};
use std::collections::VecDeque;

/// Opens a [`Silence`] for ATRAC and MP3 and a [`Black`] for H.264.
#[derive(Clone, Copy, Debug, Default)]
pub struct Blank;
impl DecoderFactory for Blank {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities { h264: true, atrac3: true, atrac3_plus: true }
    }
    fn open(&mut self, config: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        Ok(match config.codec {
            Codec::H264 => Box::new(Black::default()),
            codec => Box::new(Silence::new(codec, &config)?),
        })
    }
}

/// One frame of silence for each ATRAC block or MP3 frame: 1024 samples a channel for ATRAC3, 2048 for
/// ATRAC3plus, 1152 for MPEG-1 layer III and 576 for MPEG-2 and 2.5 (their rates are under 32 kHz).
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Silence {
    samples: usize,
    channels: u16,
    rate: u32,
    queue: VecDeque<Option<i64>>,
    draining: bool,
}
impl Silence {
    fn new(codec: Codec, config: &DecoderConfig) -> Result<Silence, DecoderError> {
        let channels = config.channels.ok_or(DecoderError::Unsupported("audio without a channel count"))?;
        if !(1..=2).contains(&channels) {
            return Err(DecoderError::Unsupported("audio channel count"));
        }
        let rate = config.sample_rate.unwrap_or(44100);
        let samples = match codec {
            Codec::Atrac3 => 1024,
            Codec::Mp3 if rate >= 32000 => 1152,
            Codec::Mp3 => 576,
            _ => 2048,
        };
        Ok(Silence { samples, channels, rate, queue: VecDeque::new(), draining: false })
    }
}
impl Decoder for Silence {
    fn checkpoint(&self) -> Option<crate::codecs::Checkpoint<'_>> {
        Some(crate::codecs::Checkpoint::Silence(self))
    }

    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        if self.queue.len() >= 8 {
            return Ok(SubmitStatus::NeedOutput);
        }
        self.queue.push_back(au.pts);
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        Ok(match self.queue.pop_front() {
            Some(pts) => Receive::Audio(AudioFrame {
                samples: vec![0; self.samples * self.channels as usize],
                channels: self.channels,
                sample_rate: self.rate,
                pts,
            }),
            None if self.draining => Receive::Drained,
            None => Receive::NeedInput,
        })
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.draining = true;
        Ok(())
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.queue.clear();
        self.draining = false;
        Ok(())
    }
}

/// One black picture for each H.264 access unit, at the size of the stream's sequence parameter set. A
/// picture before any SPS is corrupt data, reported when it is received, as a real decoder does.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Black {
    info: Option<VideoInfo>,
    queue: VecDeque<Option<Option<i64>>>,
    draining: bool,
}
impl Decoder for Black {
    fn checkpoint(&self) -> Option<crate::codecs::Checkpoint<'_>> {
        Some(crate::codecs::Checkpoint::Black(self))
    }

    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        if self.queue.len() >= 8 {
            return Ok(SubmitStatus::NeedOutput);
        }
        if let Some(info) = sps_info(au.bytes) {
            self.info = Some(info);
        }
        self.queue.push_back(self.info.map(|_| au.pts));
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        let Some(queued) = self.queue.pop_front() else {
            return Ok(if self.draining { Receive::Drained } else { Receive::NeedInput });
        };
        let (Some(pts), Some(info)) = (queued, self.info) else {
            return Err(DecoderError::InvalidData("H.264 picture before its sequence parameter set".into()));
        };
        let (width, height) = (info.width as usize, info.height as usize);
        let chroma = (width / 2) * (height / 2);
        Ok(Receive::Video(VideoFrame {
            width: info.width,
            height: info.height,
            planes: [vec![16; width * height], vec![128; chroma], vec![128; chroma]],
            strides: [width, width / 2, width / 2],
            crop: Crop { left: info.crop_left, top: info.crop_top, right: info.crop_right, bottom: info.crop_bottom },
            matrix: ColorMatrix::Bt601,
            range: ColorRange::Limited,
            pts,
        }))
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.draining = true;
        Ok(())
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.queue.clear();
        self.draining = false;
        Ok(())
    }
}
