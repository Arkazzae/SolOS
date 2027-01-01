//! Functional paired GetAtracAu/AtracDecode model. Guest ES mirrors the genuine
//! eight-byte sound header plus raw block; primary hardware mirroring/auSize is
//! not established. The unknown fourth GetAtracAu output is range checked but
//! preserved: actual FFT and primary player callers do not read it.
use super::*;
use decoder::{AudioFrame, Decoder, DecoderConfig, EncodedAu, Receive, SubmitStatus};
use std::collections::VecDeque;
const NO_DATA: u32 = 0x80618001;
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Session {
    decoder: Box<dyn Decoder>,
    config: atrac::Config,
    frames: VecDeque<AudioFrame>,
    poisoned: bool,
    draining: bool,
    drained: bool,
}
impl Session {
    fn pump(&mut self) -> Result<(), MpegError> {
        while self.frames.len() < 8 {
            match self.decoder.receive().map_err(MpegError::Decoder)? {
                Receive::Audio(f) => {
                    if f.channels != self.config.channels
                        || f.sample_rate != self.config.sample_rate
                        || f.samples.len() != 2048 * usize::from(f.channels)
                    {
                        return Err(MpegError::Unsupported("unexpected ATRAC3+ PCM dimensions"));
                    }
                    self.frames.push_back(f)
                }
                Receive::NeedInput => return Ok(()),
                Receive::Drained => {
                    self.drained = true;
                    return Ok(());
                }
                Receive::Video(_) => {
                    return Err(MpegError::Unsupported("video returned by audio decoder"));
                }
            }
        }
        Ok(())
    }
    fn send(&mut self, au: &BoundAudioAu) -> Result<(), MpegError> {
        if self.draining {
            return Err(MpegError::Unsupported(
                "ATRAC input after drain without reset",
            ));
        }
        for _ in 0..16 {
            match self
                .decoder
                .submit(EncodedAu {
                    bytes: au.unit.raw(),
                    id: au.id,
                    pts: au.unit.pts,
                    dts: au.unit.dts,
                })
                .map_err(MpegError::Decoder)?
            {
                SubmitStatus::Accepted => return Ok(()),
                SubmitStatus::NeedOutput => {
                    let n = self.frames.len();
                    self.pump()?;
                    if self.frames.len() == n {
                        return Err(MpegError::Unsupported(
                            "audio backpressure made no progress",
                        ));
                    }
                }
            }
        }
        Err(MpegError::Unsupported("audio backpressure bound"))
    }
}
impl State {
    pub(super) fn get_atrac_au(
        &mut self,
        address: u32,
        a: [u32; 8],
        memory: &mut Memory,
    ) -> Result<u32, MpegError> {
        if !pointer(memory, a[2], AU_SIZE)
            || (a[3] != 0
                && (!pointer(memory, a[3], 4) || ranges_overlap(a[2], AU_SIZE as u32, a[3], 4)))
        {
            return Ok(POINTER);
        }
        let original = Au::read(memory, a[2]).unwrap();
        let Some(stream) = self.contexts[&address]
            .streams
            .get(&(a[1] & 0x3fffffff))
            .copied()
            .filter(|s| s.kind == 1)
        else {
            return Ok(ILLEGAL_STREAM);
        };
        if stream.skip_copy {
            return Err(MpegError::Unsupported("ATRAC skip-copy AU extraction"));
        }
        let es = original.es_buffer;
        let es_key = es & 0x3fffffff;
        if !pointer(memory, es, 0x840)
            || ranges_overlap(es, 0x840, a[2], AU_SIZE as u32)
            || ranges_overlap(es, 0x840, address, self.context_size(address))
            || (a[3] != 0 && ranges_overlap(es, 0x840, a[3], 4))
        {
            return Ok(POINTER);
        }
        if self.contexts[&address].audio_aus.contains_key(&es_key) {
            return Ok(ALREADY_USED);
        }
        if self.contexts[&address].audio_aus.len() >= 32 {
            return Ok(NO_MEMORY);
        }
        let ring = self.contexts[&address].ring;
        if ranges_overlap(es, 0x840, ring, RING_SIZE as u32) {
            return Ok(POINTER);
        }
        let eof = self.input_ended(address);
        let channel = stream.channel as u8;
        let ctx = self.contexts.get_mut(&address).unwrap();
        let assembler = ctx.atrac.entry(channel).or_default();
        while !assembler.has_ready() {
            if let Some(packet) = ctx.demux.take_private(channel) {
                assembler.push(packet, channel)?;
            } else {
                if (ctx.demux.ended() || (eof && ctx.demux.at_packet_boundary())) && assembler.finish().is_err() {
                    // The stream ends inside a frame, as Patapon's movies do: the firmware plays what is
                    // whole and the incomplete tail is not a frame.
                    assembler.drop_tail();
                }
                break;
            }
        }
        let Some(unit) = assembler.pop() else {
            let context = self.contexts.get_mut(&address).unwrap();
            context.starved = context.starved.saturating_add(1);
            self.release(address);
            return Ok(NO_DATA);
        };
        let next = self
            .next_au
            .checked_add(1)
            .ok_or(MpegError::Unsupported("AU identifier exhaustion"))?;
        memory.load(es, &unit.framed).unwrap();
        Au {
            pts: unit.pts,
            dts: unit.dts,
            es_buffer: es,
            size: unit.framed.len() as u32,
        }
        .write(memory, a[2])
        .unwrap();
        ctx.audio_aus.insert(
            es_key,
            BoundAudioAu {
                id: next,
                channel,
                unit,
                submitted: false,
            },
        );
        self.next_au = next;
        self.audio_aus_extracted = self.audio_aus_extracted.wrapping_add(1);
        self.release(address);
        Ok(0)
    }
}
impl Mpeg {
    pub(super) fn reset_audio(
        &mut self,
        address: u32,
        channel: Option<u8>,
    ) -> Result<(), MpegError> {
        for (&(owner, ch), session) in &mut self.audio_sessions {
            if owner == address && channel.is_none_or(|c| c == ch) {
                session.poisoned = true;
                session.decoder.reset().map_err(MpegError::Decoder)?;
                session.frames.clear();
                session.draining = false;
                session.drained = false;
                session.poisoned = false;
            }
        }
        if let Some(ctx) = self.state.contexts.get_mut(&address) {
            for (&ch, a) in &mut ctx.atrac {
                if channel.is_none_or(|c| c == ch) {
                    a.reset();
                }
            }
            ctx.audio_aus
                .retain(|_, u| channel.is_some_and(|c| c != u.channel));
        }
        self.state.release(address);
        Ok(())
    }
    fn ensure_audio(
        &mut self,
        address: u32,
        channel: u8,
        config: atrac::Config,
    ) -> Result<(), MpegError> {
        if let Some(s) = self.audio_sessions.get(&(address, channel)) {
            if s.config != config {
                return Err(MpegError::Unsupported(
                    "in-stream ATRAC configuration change",
                ));
            }
            return Ok(());
        }
        if config.channels != 2 {
            return Err(MpegError::Unsupported(
                "MPEG mono PCM output layout not verified",
            ));
        }
        let f = self
            .factory
            .as_mut()
            .ok_or(MpegError::Decoder(DecoderError::Unavailable(
                Codec::Atrac3Plus,
            )))?;
        if !f.capabilities().atrac3_plus {
            return Err(MpegError::Decoder(DecoderError::Unavailable(
                Codec::Atrac3Plus,
            )));
        }
        let decoder = f
            .open(DecoderConfig {
                codec: Codec::Atrac3Plus,
                extradata: config.extradata(),
                channels: Some(config.channels),
                sample_rate: Some(config.sample_rate),
                block_align: Some(config.block_align),
                max_width: 0,
                max_height: 0,
            })
            .map_err(MpegError::Decoder)?;
        self.audio_sessions.insert(
            (address, channel),
            Session {
                decoder,
                config,
                frames: VecDeque::new(),
                poisoned: false,
                draining: false,
                drained: false,
            },
        );
        Ok(())
    }
    pub(super) fn audio_call(
        &mut self,
        a: [u32; 8],
        memory: &mut Memory,
    ) -> Result<MpegCall, MpegError> {
        let address = match self.state.context_address(a[0], memory) {
            Ok(a) => a,
            Err(e) => return Ok(MpegCall::value(e)),
        };
        if self
            .factory
            .as_ref()
            .is_none_or(|f| !f.capabilities().atrac3_plus)
        {
            return Err(MpegError::Decoder(DecoderError::Unavailable(
                Codec::Atrac3Plus,
            )));
        }
        let record = match Au::read(memory, a[1]) {
            Ok(a) => a,
            Err(e) => return Ok(MpegCall::value(e)),
        };
        let Some(bound) = self.state.contexts[&address]
            .audio_aus
            .get(&(record.es_buffer & 0x3fffffff))
            .cloned()
        else {
            return Ok(MpegCall::value(INVALID));
        };
        if a[3] > 1
            || record.size as usize != bound.unit.framed.len()
            || record.pts != bound.unit.pts
            || record.dts != bound.unit.dts
            || !memory
                .read_copy(record.es_buffer, record.size as usize)
                .is_ok_and(|bytes| bytes == bound.unit.framed)
        {
            return Ok(MpegCall::value(INVALID));
        }
        if !pointer(memory, a[2], 0x2000)
            || ranges_overlap(a[2], 0x2000, a[1], AU_SIZE as u32)
            || ranges_overlap(a[2], 0x2000, record.es_buffer, record.size)
            || ranges_overlap(a[2], 0x2000, address, self.state.context_size(address))
        {
            return Ok(MpegCall::value(POINTER));
        }
        // init is a first-use hint. Repeated1 must not reset transform history on
        // every AU; only explicit flush/reset or a new stream creates fresh history.
        self.ensure_audio(address, bound.channel, bound.unit.config)?;
        let session = self
            .audio_sessions
            .get_mut(&(address, bound.channel))
            .unwrap();
        if session.poisoned {
            return Err(MpegError::Unsupported(
                "audio session requires reset after backend failure",
            ));
        }
        let result = (|| -> Result<(), MpegError> {
            session.pump()?;
            if !bound.submitted {
                session.send(&bound)?;
                self.state
                    .contexts
                    .get_mut(&address)
                    .unwrap()
                    .audio_aus
                    .get_mut(&(record.es_buffer & 0x3fffffff))
                    .unwrap()
                    .submitted = true;
                self.state.audio_aus_submitted = self.state.audio_aus_submitted.wrapping_add(1);
            }
            session.pump()?;
            Ok(())
        })();
        if result.is_err() {
            session.poisoned = true;
            return result.map(|_| MpegCall::value(0));
        }
        let Some(frame) = session.frames.front() else {
            return Err(MpegError::Unsupported(
                "ATRAC decoder produced no immediate PCM block",
            ));
        };
        let pcm: Vec<_> = frame.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        memory.load(a[2], &pcm).unwrap();
        session.frames.pop_front();
        let mut consumed = record;
        consumed.size = 0;
        consumed.write(memory, a[1]).unwrap();
        self.state
            .contexts
            .get_mut(&address)
            .unwrap()
            .audio_aus
            .remove(&(record.es_buffer & 0x3fffffff));
        self.state.audio_frames_written = self.state.audio_frames_written.wrapping_add(1);
        self.state.release(address);
        Ok(MpegCall::value(0))
    }
    /// Explicit Rust/backend drain; this is not a fabricated PSP import or NID.
    /// Returns the number of genuine interleaved sample frames copied, or None.
    pub fn drain_atrac(
        &mut self,
        handle: u32,
        channel: u32,
        destination: u32,
        memory: &mut Memory,
    ) -> Result<Option<u32>, MpegError> {
        let address = self
            .state
            .context_address(handle, memory)
            .map_err(|_| MpegError::Unsupported("invalid MPEG drain handle"))?;
        if channel > 15 || !pointer(memory, destination, 0x2000) {
            return Err(MpegError::Unsupported(
                "invalid MPEG audio drain destination/channel",
            ));
        }
        if self.state.contexts[&address]
            .audio_aus
            .values()
            .any(|u| u.channel == channel as u8)
        {
            return Err(MpegError::Unsupported("drain with an unconsumed audio AU"));
        }
        let session = self
            .audio_sessions
            .get_mut(&(address, channel as u8))
            .ok_or(MpegError::Unsupported("missing ATRAC decoder session"))?;
        if session.poisoned {
            return Err(MpegError::Unsupported("poisoned ATRAC session"));
        }
        let operation = (|| -> Result<(), MpegError> {
            if !session.draining {
                session.decoder.begin_drain().map_err(MpegError::Decoder)?;
                session.draining = true;
            }
            session.pump()?;
            Ok(())
        })();
        if let Err(error) = operation {
            session.poisoned = true;
            return Err(error);
        }
        if let Some(frame) = session.frames.front() {
            let pcm: Vec<_> = frame.samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            memory.load(destination, &pcm).unwrap();
            let count = frame.samples.len() as u32 / u32::from(frame.channels);
            session.frames.pop_front();
            self.state.audio_frames_written = self.state.audio_frames_written.wrapping_add(1);
            Ok(Some(count))
        } else if session.drained {
            Ok(None)
        } else {
            Err(MpegError::Unsupported(
                "ATRAC drain did not produce PCM or EOF",
            ))
        }
    }
}
