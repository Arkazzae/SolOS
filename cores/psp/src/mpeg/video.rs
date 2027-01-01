use super::avc::VideoInfo;
use super::decoder::{Decoder, DecoderConfig, EncodedAu, Receive, SubmitStatus, VideoFrame};
use super::*;
use std::collections::VecDeque;

const NOT_COMPLETED: u32 = 0x80618001;
const MAX_FRAMES: usize = 8;
const MAX_INVALID_REPORTS: usize = 16;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Session {
    decoder: Box<dyn Decoder>,
    info: VideoInfo,
    frames: VecDeque<VideoFrame>,
    draining: bool,
    drained: bool,
    poisoned: bool,
    clock: Option<i64>,
    invalid_data: bool,
    interlaced: bool,
    /// Pictures held back before one is given out: the PSP keeps one decoded picture of a stream that
    /// reorders (B-frames) until a later call, and none of a stream decoded in display order.
    delay: usize,
}
impl Session {
    fn pump(&mut self) -> Result<(), MpegError> {
        let mut invalid_reports = 0;
        while self.frames.len() < MAX_FRAMES {
            let received = match self.decoder.receive() {
                Ok(received) => received,
                Err(DecoderError::InvalidData(_)) => {
                    self.invalid_data = true;
                    invalid_reports += 1;
                    if invalid_reports == MAX_INVALID_REPORTS {
                        return Err(MpegError::Unsupported(
                            "AVC invalid-data recovery made no bounded progress",
                        ));
                    }
                    continue;
                }
                Err(error) => return Err(MpegError::Decoder(error)),
            };
            match received {
                Receive::Video(frame) => {
                    super::csc::validate(&frame, self.info)?;
                    self.frames.push_back(frame);
                }
                Receive::NeedInput => return Ok(()),
                Receive::Drained => {
                    self.drained = true;
                    return Ok(());
                }
                Receive::Audio(_) => {
                    return Err(MpegError::Unsupported(
                        "audio frame returned by AVC decoder",
                    ));
                }
            }
        }
        Ok(())
    }
    fn send(&mut self, bound: &BoundAu) -> Result<(), MpegError> {
        if self.poisoned {
            return Err(MpegError::Unsupported(
                "AVC session requires reset after backend failure",
            ));
        }
        if self.draining {
            // New input after DecodeStop drained the decoder, as Silent Hill: Shattered Memories puts more
            // data and decodes on: the PSP takes it, so the decoder starts again as after a flush.
            self.decoder.reset().map_err(MpegError::Decoder)?;
            (self.draining, self.drained) = (false, false);
        }
        let pts = bound.unit.pts.map(|pts| unwrap_time(pts, self.clock));
        let dts = bound
            .unit
            .dts
            .map(|dts| unwrap_time(dts, pts.or(self.clock)));
        for _ in 0..16 {
            match self
                .decoder
                .submit(EncodedAu {
                    bytes: &bound.unit.bytes,
                    id: bound.id,
                    pts,
                    dts,
                })
                .map_err(MpegError::Decoder)?
            {
                SubmitStatus::Accepted => {
                    self.clock = dts.or(pts).or(self.clock);
                    return Ok(());
                }
                SubmitStatus::NeedOutput => {
                    let count = self.frames.len();
                    self.pump()?;
                    if self.frames.len() == count {
                        return Err(MpegError::Unsupported(
                            "decoder backpressure made no progress",
                        ));
                    }
                }
            }
        }
        Err(MpegError::Unsupported("decoder backpressure limit"))
    }
}
fn unwrap_time(value: i64, reference: Option<i64>) -> i64 {
    let Some(reference) = reference else {
        return value;
    };
    let modulo = 1i64 << 33;
    reference + ((value - reference + modulo / 2).rem_euclid(modulo) - modulo / 2)
}

impl State {
    pub(super) fn get_avc_au(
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
        else {
            return Ok(ILLEGAL_STREAM);
        };
        if stream.kind != 0 {
            return Ok(ILLEGAL_STREAM);
        }
        if stream.skip_copy {
            return Err(MpegError::Unsupported("AVC skip-copy AU extraction"));
        }
        if !self.contexts[&address].es.contains(&original.es_buffer) {
            return Ok(INVALID);
        }
        if self.contexts[&address]
            .aus
            .contains_key(&original.es_buffer)
        {
            return Ok(ALREADY_USED);
        }
        let channel = stream.channel as u8;
        // A zero callback return is only temporary starvation. A PS end code, the
        // validated PSMF byte limit, or (with no limit) a long starvation ends input.
        let eof = self.input_ended(address);
        let context = self.contexts.get_mut(&address).unwrap();
        let discontinuity = context.avc_discontinuity & (1u16 << channel) != 0;
        context.avc_discontinuity &= !(1u16 << channel);
        let assembler = context.avc.entry(channel).or_insert_with(|| {
            let mut assembler = avc::Assembler::default();
            if discontinuity {
                assembler.reset();
            }
            assembler
        });
        while !assembler.has_ready() {
            if let Some(packet) = context.demux.take(0xe0 + channel) {
                assembler.push(packet)?;
            } else {
                if context.demux.ended() || (eof && context.demux.at_packet_boundary()) {
                    assembler.finish()?;
                }
                break;
            }
        }
        let Some(unit) = assembler.pop() else {
            let context = self.contexts.get_mut(&address).unwrap();
            context.starved = context.starved.saturating_add(1);
            self.release(address);
            return Ok(NOT_COMPLETED);
        };
        let next_id = self
            .next_au
            .checked_add(1)
            .ok_or(MpegError::Unsupported("AU identifier exhaustion"))?;
        Au {
            pts: unit.pts,
            dts: unit.dts,
            es_buffer: original.es_buffer,
            size: unit.bytes.len() as u32,
        }
        .write(memory, a[2])
        .unwrap();
        if a[3] != 0 {
            memory.write_u32(a[3], 1).unwrap();
        }
        context.aus.insert(
            original.es_buffer,
            BoundAu {
                id: next_id,
                channel,
                unit,
                submitted: false,
            },
        );
        self.next_au = next_id;
        self.aus_extracted = self.aus_extracted.wrapping_add(1);
        self.release(address);
        Ok(0)
    }
}

impl Mpeg {
    pub(super) fn reset_video(
        &mut self,
        context: u32,
        channel: Option<u8>,
        reset_transport: bool,
    ) -> Result<(), MpegError> {
        for ((owner, stream), session) in &mut self.sessions {
            if *owner == context && channel.is_none_or(|channel| channel == *stream) {
                session.poisoned = true;
                session.decoder.reset().map_err(MpegError::Decoder)?;
                session.frames.clear();
                session.draining = false;
                session.drained = false;
                session.poisoned = false;
                session.clock = None;
                session.invalid_data = false;
            }
        }
        if let Some(context) = self.state.contexts.get_mut(&context) {
            if reset_transport {
                context.avc_discontinuity |= channel.map_or(u16::MAX, |channel| 1u16 << channel);
                for (&stream, assembler) in &mut context.avc {
                    if channel.is_none_or(|channel| channel == stream) {
                        assembler.reset();
                    }
                }
                context
                    .aus
                    .retain(|_, au| channel.is_some_and(|channel| channel != au.channel));
            } else {
                // AvcDecodeFlush resets codec state, not MPEG transport. A PES
                // boundary can lie inside a NAL; dropping that pending prefix
                // while retaining demux packets corrupts the next genuine AU.
                // Preserve prepared but unsubmitted guest input. Accepted input
                // is retired on explicit reset; it is never silently replayed.
                context.aus.retain(|_, au| {
                    channel.is_some_and(|channel| channel != au.channel) || !au.submitted
                });
            }
        }
        self.state.release(context);
        Ok(())
    }
    fn ensure_session(
        &mut self,
        address: u32,
        channel: u8,
        info: VideoInfo,
        interlaced: bool,
        delay: usize,
    ) -> Result<(), MpegError> {
        if let Some(session) = self.sessions.get(&(address, channel)) {
            if session.info != info || session.interlaced != interlaced {
                return Err(MpegError::Unsupported(
                    "in-stream AVC resolution/crop change",
                ));
            }
            return Ok(());
        }
        let factory = self
            .factory
            .as_mut()
            .ok_or(MpegError::Decoder(DecoderError::Unavailable(Codec::H264)))?;
        if !factory.capabilities().h264 {
            return Err(MpegError::Decoder(DecoderError::Unavailable(Codec::H264)));
        }
        let decoder = factory
            .open(DecoderConfig {
                codec: Codec::H264,
                extradata: Vec::new(),
                channels: None,
                sample_rate: None,
                block_align: None,
                max_width: 720,
                max_height: 576,
            })
            .map_err(MpegError::Decoder)?;
        self.sessions.insert(
            (address, channel),
            Session {
                decoder,
                info,
                frames: VecDeque::new(),
                draining: false,
                drained: false,
                poisoned: false,
                clock: None,
                invalid_data: false,
                interlaced,
                delay,
            },
        );
        Ok(())
    }
    pub(super) fn video_call(
        &mut self,
        nid: u32,
        a: [u32; 8],
        memory: &mut Memory,
    ) -> Result<MpegCall, MpegError> {
        let address = match self.state.context_address(a[0], memory) {
            Ok(address) => address,
            Err(error) => return Ok(MpegCall::value(error)),
        };
        if nid == 0x4571cc64 {
            self.reset_video(address, None, false)?;
            return Ok(MpegCall::value(0));
        }
        if self
            .factory
            .as_ref()
            .is_none_or(|factory| !factory.capabilities().h264)
        {
            return Err(MpegError::Decoder(DecoderError::Unavailable(Codec::H264)));
        }
        let ycbcr = matches!(nid, 0xf0eb1125 | 0xf2930c9c);
        let stop = matches!(nid, 0x740fccd1 | 0xf2930c9c);
        let (bound, channel, info, holder, status, stride, au) = if stop {
            let Some((&(_, channel), session)) = self
                .sessions
                .iter()
                .find(|((context, _), _)| *context == address)
            else {
                return Ok(MpegCall::value(NOT_INITIALIZED));
            };
            if ycbcr {
                (None, channel, session.info, a[1], a[2], 0, None)
            } else {
                (None, channel, session.info, a[2], a[3], a[1], None)
            }
        } else {
            let record = match Au::read(memory, a[1]) {
                Ok(record) => record,
                Err(error) => return Ok(MpegCall::value(error)),
            };
            let Some(bound) = self.state.contexts[&address]
                .aus
                .get(&record.es_buffer)
                .cloned()
            else {
                return Ok(MpegCall::value(INVALID));
            };
            if record.size != bound.unit.bytes.len() as u32
                || record.pts != bound.unit.pts
                || record.dts != bound.unit.dts
            {
                return Ok(MpegCall::value(INVALID));
            }
            (
                Some(bound.clone()),
                bound.channel,
                bound.unit.info,
                if ycbcr { a[2] } else { a[3] },
                if ycbcr { a[3] } else { a[4] },
                if ycbcr { 0 } else { a[2] },
                Some((a[1], record)),
            )
        };
        if !pointer(memory, holder, 4)
            || !pointer(memory, status, 4)
            || (!ycbcr && (stride < info.visible_width() || stride > 2048))
            || ranges_overlap(holder, 4, status, 4)
            || au.is_some_and(|(pointer, _)| {
                ranges_overlap(pointer, AU_SIZE as u32, holder, 4)
                    || ranges_overlap(pointer, AU_SIZE as u32, status, 4)
            })
        {
            return Ok(MpegCall::value(POINTER));
        }
        if ycbcr
            && [(holder, 4), (status, 4)]
                .into_iter()
                .chain(au.map(|(pointer, _)| (pointer, AU_SIZE as u32)))
                .any(|(pointer, len)| {
                    ranges_overlap(pointer, len, a[0], 4)
                        || ranges_overlap(pointer, len, address, self.state.context_size(address))
                })
        {
            return Ok(MpegCall::value(POINTER));
        }
        let destination = memory.read_u32(holder).unwrap();
        let mode = self.state.contexts[&address].pixel_format;
        let bpp = if mode == 3 { 4 } else { 2 };
        let width = info.visible_width();
        let height = info.visible_height();
        let interlaced = bound.as_ref().map_or_else(
            || self.sessions[&(address, channel)].interlaced,
            |bound| bound.unit.interlaced,
        );
        if ycbcr && interlaced {
            return Err(MpegError::Unsupported("YCbCr field/MBAFF picture layout"));
        }
        let banks = if ycbcr {
            let mut protected = vec![(a[0], 4), (address, self.state.context_size(address)), (holder, 4), (status, 4)];
            if let Some((au, _)) = au {
                protected.push((au, AU_SIZE as u32));
            }
            let Some(banks) = super::ycbcr::Banks::validate(
                memory,
                destination,
                info.width,
                info.height,
                &protected,
            )?
            else {
                return Ok(MpegCall::value(POINTER));
            };
            Some(banks)
        } else {
            None
        };
        if !ycbcr {
            let extent = (height - 1)
                .checked_mul(stride)
                .and_then(|n| n.checked_add(width))
                .and_then(|n| n.checked_mul(bpp));
            let Some(extent) = extent else {
                return Ok(MpegCall::value(POINTER));
            };
            if destination == 0
                || memory.check_range(destination, extent as usize).is_err()
                || ranges_overlap(destination, extent, holder, 4)
                || ranges_overlap(destination, extent, status, 4)
                || au.is_some_and(|(pointer, _)| {
                    ranges_overlap(destination, extent, pointer, AU_SIZE as u32)
                })
            {
                return Ok(MpegCall::value(POINTER));
            }
        }
        // The first unit carries the stream's SPS: a stream in display order (Killzone: Liberation's
        // movies) gives its first picture with its first unit, as FFmpeg and PPSSPP give it.
        let low_delay = bound.as_ref().and_then(|bound| super::avc::sps_low_delay(&bound.unit.bytes));
        // A decoder that reorders holds back what the stream needs itself (the PSP's one picture).
        let reorders = self.factory.as_ref().is_some_and(|factory| factory.h264_reorders());
        let delay = usize::from(low_delay != Some(true) && !reorders);
        self.ensure_session(address, channel, info, interlaced, delay)?;
        let session = self.sessions.get_mut(&(address, channel)).unwrap();
        if session.poisoned {
            return Err(MpegError::Unsupported(
                "AVC session requires reset after backend failure",
            ));
        }
        let operation = (|| -> Result<(), MpegError> {
            session.pump()?;
            if let Some(bound) = &bound {
                if !bound.submitted {
                    session.send(bound)?;
                    self.state
                        .contexts
                        .get_mut(&address)
                        .unwrap()
                        .aus
                        .get_mut(&au.unwrap().1.es_buffer)
                        .unwrap()
                        .submitted = true;
                    self.state.aus_submitted = self.state.aus_submitted.wrapping_add(1);
                }
            } else if !session.draining {
                session.decoder.begin_drain().map_err(MpegError::Decoder)?;
                session.draining = true;
            }
            session.pump()?;
            Ok(())
        })();
        let invalid_data = matches!(
            operation,
            Err(MpegError::Decoder(DecoderError::InvalidData(_)))
        );
        if invalid_data || (operation.is_ok() && session.invalid_data) {
            // The original MPEG wrapper forwards Videocodec errors, clears
            // AU.size, and leaves the picture-status/output memory untouched.
            // Host malformed-bitstream errors use the functional AVC error
            // 0x80628001. This is not a bit-exact PSP codec-error classifier.
            // A bounded pre-pump defers malformed-frame reports until this
            // call has attempted its actual input. Otherwise an old delayed
            // error could discard a new AU without ever submitting it. Valid
            // decoded pictures stay queued for a later successful call.
            // Retire the attempted unit even if its submit was rejected.
            session.invalid_data = false;
            if let Some((pointer, mut record)) = au {
                record.size = 0;
                record.write(memory, pointer).unwrap();
                self.state
                    .contexts
                    .get_mut(&address)
                    .unwrap()
                    .aus
                    .remove(&record.es_buffer);
            }
            self.state.release(address);
            return Ok(MpegCall::value(0x80628001));
        }
        if operation.is_err() {
            session.poisoned = true;
            return operation.map(|_| MpegCall::value(0));
        }
        // PSP's ordinary video path retains one real decoded picture of a reordering stream until a
        // later call/Stop. This measured pipeline delay gives 189+1 for the 190-picture hardware
        // fixture; it never manufactures a picture.
        let ready = if stop {
            !session.frames.is_empty()
        } else {
            session.frames.len() > session.delay
        };
        if ready {
            let frame = session.frames.front().unwrap();
            super::csc::validate(frame, info)?;
            if let Some(banks) = banks {
                banks.write(memory, frame)?;
                self.state.ycbcr_frames_written = self.state.ycbcr_frames_written.wrapping_add(1);
            } else {
                let rgb = super::csc::rgb(frame, mode)?;
                let row_bytes = (width * bpp) as usize;
                for row in 0..height as usize {
                    memory
                        .load(
                            destination + row as u32 * stride * bpp,
                            &rgb[row * row_bytes..(row + 1) * row_bytes],
                        )
                        .unwrap();
                }
            }
            session.frames.pop_front();
            self.state.frames_written = self.state.frames_written.wrapping_add(1);
        }
        if let Some((pointer, mut record)) = au {
            record.size = 0;
            record.write(memory, pointer).unwrap();
            self.state
                .contexts
                .get_mut(&address)
                .unwrap()
                .aus
                .remove(&record.es_buffer);
        }
        memory.write_u32(status, u32::from(ready)).unwrap();
        self.state.release(address);
        Ok(MpegCall::value(0))
    }
}
