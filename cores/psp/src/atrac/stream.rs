use super::wave::Info;
use super::{AtracError, CallError, CallResult};
use crate::Memory;

/// Firmware's answer to a second buffer smaller than three blocks and the rest of the file.
const SIZE_TOO_SMALL: u32 = 0x8063_0011;
/// SetSecondBuffer on a stream that needs none.
const SECOND_BUFFER_NOT_NEEDED: u32 = 0x8063_0022;
const SECOND_BUFFER_NEEDED: u32 = 0x8063_0012;
const BAD_SAMPLE: u32 = 0x8063_0015;
const BAD_FIRST_RESET_SIZE: u32 = 0x8063_0016;
const BAD_SECOND_RESET_SIZE: u32 = 0x8063_0017;
use crate::mpeg::decoder::{
    AudioFrame, Decoder, DecoderError, DecoderFactory, EncodedAu, Receive, SubmitStatus,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Mode {
    Full,
    Halfway,
    Ring,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Stream {
    pub info: Info,
    pub mode: Mode,
    pub buffer: u32,
    pub capacity: u32,
    pub loaded: u32,
    pub file_cursor: u32,
    pub head: u32,
    pub buffered: u32,
    /// The file offset the game loads into the ring next: it wraps to the loop's first block while a
    /// streamed loop plays.
    pub fill: u32,
    /// How many times loading wrapped to the loop's start ahead of decoding.
    wraps: u32,
    pub position: u32,
    pub output_channels: u16,
    pub channels_known: bool,
    pub loop_num: i32,
    decoder: Box<dyn Decoder>,
    preroll: u32,
    packet_id: u64,
    drained: bool,
    /// A streamed loop that ends before the file's samples do (firmware's STREAMED_LOOP_WITH_TRAILER):
    /// the ring holds the file only up to the loop's end, and the game's second buffer the rest, which
    /// plays after the last pass.
    pub trailer: bool,
    /// The second buffer (address, bytes), once the game sets it.
    second: Option<(u32, u32)>,
    /// Where decoding is in the second buffer while it takes its whole blocks from there.
    second_cursor: Option<u32>,
}

impl Stream {
    pub fn new(
        info: Info,
        buffer: u32,
        read: u32,
        capacity: u32,
        factory: &mut dyn DecoderFactory,
    ) -> CallResult<Self> {
        let mode = if capacity < info.file_end() {
            Mode::Ring
        } else if read < info.file_end() {
            Mode::Halfway
        } else {
            Mode::Full
        };
        if mode == Mode::Ring && read.saturating_sub(info.data_offset) < info.block * 3 {
            return Err(CallError::Guest(0x8063_0011));
        }
        let decoder = factory.open(info.decoder_config())?;
        let output_channels = info.channels;
        let file_cursor = info.data_offset;
        let buffered = read.min(info.file_end()).saturating_sub(file_cursor);
        let fill = read.min(info.file_end());
        let preroll = info.priming / info.frame_samples;
        let trailer = mode == Mode::Ring
            && info.loop_points.is_some_and(|(start, end)| start < end && end < info.play_samples.saturating_sub(1));
        let mut stream = Self {
            info,
            mode,
            buffer,
            capacity,
            loaded: read,
            file_cursor,
            head: file_cursor,
            buffered,
            fill,
            wraps: 0,
            position: 0,
            output_channels,
            channels_known: false,
            loop_num: 0,
            decoder,
            preroll,
            packet_id: 0,
            drained: false,
            trailer,
            second: None,
            second_cursor: None,
        };
        if trailer && stream.fill >= stream.loop_end_offset() {
            // What was read after the loop's end is not kept: loading goes on from the loop's start.
            stream.buffered = stream.loop_end_offset() - stream.file_cursor;
            stream.fill = stream.history_start(info_loop_start(&stream)).0;
            stream.wraps = 1;
        }
        Ok(stream)
    }

    /// The file offset just after the block that holds the loop's last sample.
    fn loop_end_offset(&self) -> u32 {
        let (_, end) = self.info.loop_points.unwrap_or((0, 0));
        self.info.data_offset + ((self.info.priming + end) / self.info.frame_samples + 1) * self.info.block
    }

    /// Before a trailer: the loop's passes, whose loading wraps at the loop's end whatever the loop count.
    fn before_trailer(&self) -> bool {
        self.trailer && self.info.loop_points.is_some_and(|(_, end)| self.position <= end)
    }

    /// Where the file loaded into the ring ends for now.
    fn load_end(&self) -> u32 {
        if self.before_trailer() { self.loop_end_offset() } else { self.info.file_end() }
    }

    /// Where the trailer starts in the file and how long it is, for a stream with one.
    pub fn second_buffer_info(&self) -> Option<(u32, u32)> {
        self.trailer.then(|| (self.loop_end_offset(), self.info.file_end() - self.loop_end_offset()))
    }

    /// SetSecondBuffer: at least three blocks, or the whole trailer.
    pub fn set_second(&mut self, address: u32, size: u32) -> Result<(), u32> {
        let trailer = self.info.file_end().saturating_sub(self.loop_end_offset());
        if size < self.info.block * 3 && size < trailer {
            return Err(SIZE_TOO_SMALL);
        }
        if !self.trailer {
            return Err(SECOND_BUFFER_NOT_NEEDED);
        }
        self.second = Some((address, size));
        Ok(())
    }

    /// The second buffer's whole blocks not decoded yet, while decoding takes them.
    fn second_left(&self) -> u32 {
        match (self.second_cursor, self.second) {
            (Some(cursor), Some((_, size))) => size - size % self.info.block - cursor,
            _ => 0,
        }
    }

    fn ready_bytes(&self) -> u32 {
        if self.second_cursor.is_some() {
            self.second_left()
        } else if self.mode == Mode::Ring {
            self.buffered
        } else {
            self.loaded.saturating_sub(self.file_cursor)
        }
    }

    fn consume_block(&mut self) {
        self.file_cursor += self.info.block;
        if let Some(cursor) = self.second_cursor {
            self.second_cursor = Some(cursor + self.info.block);
            if self.second_left() < self.info.block {
                self.second_cursor = None;
            }
        } else if self.mode == Mode::Ring {
            self.buffered -= self.info.block;
            self.head += self.info.block;
            if self.head + self.info.block > self.capacity {
                self.head = 0;
            }
        } else {
            self.head = self.file_cursor;
        }
    }

    fn codec_error(error: DecoderError) -> CallError {
        match error {
            DecoderError::InvalidData(_) => CallError::Guest(0x8063_0002),
            other => CallError::Host(AtracError::Decoder(other)),
        }
    }

    fn one_frame(&mut self, memory: &Memory) -> CallResult<AudioFrame> {
        if self.ready_bytes() < self.info.block {
            return Err(CallError::Guest(0x8063_0023));
        }
        let address = match (self.second_cursor, self.second) {
            (Some(cursor), Some((second, _))) => second + cursor,
            _ if self.mode == Mode::Ring => self.buffer + self.head,
            _ => self.buffer + self.file_cursor,
        };
        let packet = memory.read_copy(address, self.info.block as usize)?;
        let mut frames = Vec::new();
        let mut accepted = false;
        for _ in 0..8 {
            match self
                .decoder
                .submit(EncodedAu {
                    bytes: &packet,
                    id: self.packet_id,
                    pts: None,
                    dts: None,
                })
                .map_err(Self::codec_error)?
            {
                SubmitStatus::Accepted => {
                    accepted = true;
                    break;
                }
                SubmitStatus::NeedOutput => {
                    match self.decoder.receive().map_err(Self::codec_error)? {
                        Receive::Audio(frame) => frames.push(frame),
                        _ => {
                            return Err(CallError::Host(AtracError::Unsupported(
                                "ATRAC backpressure without audio",
                            )));
                        }
                    }
                }
            }
        }
        if !accepted {
            return Err(CallError::Host(AtracError::Unsupported(
                "ATRAC submit backpressure limit",
            )));
        }
        for _ in 0..8 {
            match self.decoder.receive().map_err(Self::codec_error)? {
                Receive::NeedInput => break,
                Receive::Audio(frame) => frames.push(frame),
                _ => {
                    return Err(CallError::Host(AtracError::Unsupported(
                        "ATRAC decoder returned non-audio or early drain",
                    )));
                }
            }
        }
        if frames.len() != 1 {
            return Err(CallError::Host(AtracError::Unsupported(
                "ATRAC packet did not produce exactly one frame",
            )));
        }
        let frame = frames.pop().unwrap();
        if !(1..=2).contains(&frame.channels)
            || frame.channels > self.info.channels
            || frame.sample_rate != self.info.rate
            || frame.samples.len() != self.info.frame_samples as usize * usize::from(frame.channels)
        {
            return Err(CallError::Host(AtracError::Unsupported(
                "ATRAC frame dimensions/rate",
            )));
        }
        self.output_channels = frame.channels;
        self.channels_known = true;
        self.packet_id += 1;
        self.consume_block();
        Ok(frame)
    }

    pub fn prime(&mut self, memory: &Memory) -> CallResult<()> {
        while self.preroll != 0 {
            self.one_frame(memory)?;
            self.preroll -= 1;
        }
        Ok(())
    }

    /// Firmware wraps whole codec blocks. Any trailing fraction of the first
    /// physical span is copied to buffer offset0, including unread padding.
    /// This is a guest RAM effect, not an unbounded host-side stream copy.
    pub fn initialize_ring_tail(&self, memory: &mut Memory) -> CallResult<()> {
        if self.mode != Mode::Ring {
            return Ok(());
        }
        let end = self.info.data_offset
            + (self.capacity - self.info.data_offset) / self.info.block * self.info.block;
        let tail = self.capacity - end;
        if tail != 0 {
            let bytes = memory.read_copy(self.buffer + end, tail as usize)?;
            memory.load(self.buffer, &bytes)?;
        }
        Ok(())
    }

    pub fn next_samples(&self) -> u32 {
        if self.position >= self.info.play_samples {
            return 0;
        }
        let offset = (self.info.priming + self.position) % self.info.frame_samples;
        let count = (self.info.frame_samples - offset).min(self.info.play_samples - self.position);
        match self.looping() {
            Some((_, end)) if self.position <= end => count.min(end + 1 - self.position),
            _ => count,
        }
    }

    /// The loop (first and last sample) while there are loops left to play.
    fn looping(&self) -> Option<(u32, u32)> {
        let (start, end) = self.info.loop_points?;
        (self.loop_num != 0 && start < end && end < self.info.play_samples).then_some((start, end))
    }

    /// Plays the loop `count` more times after the current pass, or for ever when negative.
    pub fn set_loop_num(&mut self, count: i32) -> CallResult<()> {
        self.loop_num = count;
        if self.mode == Mode::Ring && self.looping().is_some() && self.fill >= self.info.file_end() {
            self.fill = self.history_start(self.info.loop_points.unwrap().0).0;
            self.wraps += 1;
        }
        Ok(())
    }

    /// Where decoding `sample` starts: the file offset of the first of the one or two blocks of history the
    /// codec needs, and how many those are.
    fn history_start(&self, sample: u32) -> (u32, u32) {
        let raw = self.info.priming + sample;
        let delay = if self.info.codec == crate::mpeg::decoder::Codec::Atrac3 { 69 } else { 368 };
        let target = raw / self.info.frame_samples;
        let history = if raw % self.info.frame_samples < delay { 2 } else { 1 }.min(target);
        (self.info.data_offset + (target - history) * self.info.block, history)
    }

    /// A streamed loop's turn: the rest of the file in the ring is dropped, its loading goes on from the
    /// loop's first block, and decoding takes that block and its history from the ring next.
    fn loop_ring(&mut self, start: u32) -> CallResult<()> {
        let (offset, history) = self.history_start(start);
        let pass_end = if self.trailer { self.loop_end_offset() } else { self.info.file_end() };
        let rest = pass_end.saturating_sub(self.file_cursor);
        for _ in 0..rest.min(self.buffered) / self.info.block {
            self.buffered -= self.info.block;
            self.head += self.info.block;
            if self.head + self.info.block > self.capacity {
                self.head = 0;
            }
        }
        if self.wraps == 0 {
            // The rest of the file was never loaded: loading goes straight to the loop.
            self.fill = offset;
        } else {
            self.wraps -= 1;
        }
        self.decoder.reset()?;
        self.file_cursor = offset;
        self.position = start;
        self.packet_id = u64::from((offset - self.info.data_offset) / self.info.block);
        self.preroll = history;
        self.drained = false;
        Ok(())
    }

    pub fn loop_pending(&self) -> bool {
        self.info.loop_points.is_some_and(|(_, end)| {
            self.loop_num != 0
                || end.wrapping_add(self.info.priming) >= self.info.priming + self.position
        })
    }

    pub fn remaining(&self) -> i32 {
        match self.mode {
            Mode::Full => -1,
            Mode::Halfway => {
                (self.ready_bytes() / self.info.block).saturating_sub(self.preroll) as i32
            }
            Mode::Ring => {
                let bytes = self.buffered + self.second_left();
                if self.looping().is_none()
                    && !self.before_trailer()
                    && bytes >= self.info.file_end() - self.file_cursor
                {
                    -2
                } else {
                    (bytes / self.info.block).saturating_sub(self.preroll) as i32
                }
            }
        }
    }

    pub fn write_info(&self) -> (u32, u32, u32) {
        match self.mode {
            Mode::Full => (self.buffer, 0, 0),
            Mode::Halfway => (
                self.buffer + self.loaded,
                self.capacity - self.loaded,
                self.loaded,
            ),
            Mode::Ring => {
                let end =
                    self.head + (self.capacity - self.head) / self.info.block * self.info.block;
                let sum = self.head + self.buffered;
                let (tail, free) = if sum < end {
                    (sum, end - sum)
                } else {
                    (sum - end, end.saturating_sub(self.buffered))
                };
                let file_position = self.fill;
                let remaining = self.load_end().saturating_sub(file_position);
                (
                    self.buffer + tail,
                    free.min(remaining),
                    if remaining == 0 { 0 } else { file_position },
                )
            }
        }
    }

    pub fn add(&mut self, count: u32) -> CallResult<()> {
        if self.mode == Mode::Full {
            return Err(CallError::Guest(0x8063_0009));
        }
        let remaining = if self.mode == Mode::Halfway {
            self.info.file_end() - self.loaded
        } else {
            self.write_info().1
        };
        if count > remaining {
            return Err(CallError::Guest(0x8063_0018));
        }
        if self.mode == Mode::Halfway {
            self.loaded += count;
            if self.loaded == self.info.file_end() {
                self.mode = Mode::Full;
            }
        } else {
            self.buffered += count;
            self.fill += count;
            if self.fill >= self.load_end() && (self.before_trailer() || self.looping().is_some()) {
                self.fill = self.history_start(info_loop_start(self)).0;
                self.wraps += 1;
            }
        }
        Ok(())
    }

    pub fn decode(&mut self, memory: &mut Memory) -> CallResult<(Vec<i16>, u32, bool)> {
        if self.position >= self.info.play_samples {
            return Err(CallError::Guest(0x8063_0024));
        }
        self.prime(memory)?;
        let count = self.next_samples();
        let offset = (self.info.priming + self.position) % self.info.frame_samples;
        let frame = self.one_frame(memory)?;
        let first = offset as usize * usize::from(frame.channels);
        let end = first + count as usize * usize::from(frame.channels);
        let samples = frame.samples[first..end].to_vec();
        let before = self.before_trailer();
        self.position += count;
        if let Some((start, end)) = self.looping()
            && self.position == end + 1
        {
            if self.loop_num > 0 {
                self.loop_num -= 1;
            }
            if self.mode == Mode::Ring {
                self.loop_ring(start)?;
            } else {
                self.seek(start)?;
            }
            return Ok((samples, count, false));
        }
        if before && !self.before_trailer() {
            self.enter_trailer(memory)?;
        }
        let ended = self.position >= self.info.play_samples;
        if ended && !self.drained {
            self.decoder.begin_drain()?;
            match self.decoder.receive()? {
                Receive::Drained => self.drained = true,
                _ => {
                    return Err(CallError::Host(AtracError::Unsupported(
                        "ATRAC delayed output during drain",
                    )));
                }
            }
        }
        Ok((samples, count, ended))
    }

    /// The last pass is over: the loop's data in the ring is dropped, and decoding takes the second buffer's
    /// whole blocks next, then the ring again from its start, where the second buffer's last partial block
    /// is copied for the game's loading to complete.
    fn enter_trailer(&mut self, memory: &mut Memory) -> CallResult<()> {
        let (address, size) = self.second.unwrap_or((0, 0));
        let fraction = (size % self.info.block).min(self.capacity);
        if fraction != 0 {
            let bytes = memory.read_copy(address + size - size % self.info.block, fraction as usize)?;
            memory.load(self.buffer, &bytes)?;
        }
        self.head = 0;
        self.buffered = fraction;
        self.fill = (self.file_cursor + size).min(self.info.file_end());
        self.wraps = 0;
        self.second_cursor = (size >= self.info.block).then_some(0);
        Ok(())
    }

    /// GetBufferInfoForResetting's first buffer for a seek to `sample`: where the game writes, how many bytes
    /// it may and must write, and the file offset they come from (the second buffer's is never needed: the
    /// loop is in a fixed place).
    pub fn reset_info(&self, sample: u32) -> CallResult<[u32; 4]> {
        if sample >= self.info.play_samples {
            return Err(CallError::Guest(BAD_SAMPLE));
        }
        if self.trailer && self.second.is_none() {
            return Err(CallError::Guest(SECOND_BUFFER_NEEDED));
        }
        let (offset, history) = self.history_start(sample);
        let block = self.info.block;
        Ok(match self.mode {
            Mode::Full => [self.buffer, 0, 0, 0],
            Mode::Halfway => {
                let needed = self.info.data_offset + ((self.info.priming + sample) / self.info.frame_samples + 1) * block;
                let loaded = self.loaded;
                [self.buffer + loaded, self.info.file_end() - loaded, needed.saturating_sub(loaded), loaded]
            }
            Mode::Ring => {
                let skip = (history + 1) * block;
                let ring = self.capacity / block * block;
                if !self.trailer {
                    [self.buffer, (self.info.file_end() - offset).min(ring), skip, offset]
                } else if self.info.loop_points.is_some_and(|(_, end)| sample <= end) {
                    let rest = self.loop_end_offset() - offset;
                    [self.buffer, rest.min(ring), skip.min(rest), offset]
                } else {
                    return Err(CallError::Host(AtracError::Unsupported("a streamed seek into a loop's trailer")));
                }
            }
        })
    }

    /// ResetPlayPosition: the game wrote what reset_info asked for, from the buffer's start when streaming.
    /// The loop count goes back to zero, and the history blocks are decoded at once.
    pub fn reset(&mut self, sample: u32, first_bytes: u32, second_bytes: u32, memory: &Memory) -> CallResult<()> {
        let [_, writable, minimum, _] = self.reset_info(sample)?;
        if first_bytes < minimum || first_bytes > writable {
            return Err(CallError::Guest(BAD_FIRST_RESET_SIZE));
        }
        if second_bytes != 0 {
            return Err(CallError::Guest(BAD_SECOND_RESET_SIZE));
        }
        self.loop_num = 0;
        match self.mode {
            Mode::Full => {}
            Mode::Halfway => {
                self.loaded += first_bytes;
                if self.loaded >= self.info.file_end() {
                    self.mode = Mode::Full;
                }
            }
            Mode::Ring => {
                let (offset, _) = self.history_start(sample);
                self.buffered = first_bytes;
                self.fill = offset + first_bytes;
                self.wraps = 0;
                self.second_cursor = None;
                if self.trailer && self.fill >= self.loop_end_offset() {
                    self.fill = self.history_start(info_loop_start(self)).0;
                    self.wraps = 1;
                }
            }
        }
        self.seek(sample)?;
        self.prime(memory)
    }

    /// Moves to `sample`, with the one or two blocks of history the codec needs queued for priming.
    fn seek(&mut self, sample: u32) -> CallResult<()> {
        let (file_position, history) = self.history_start(sample);
        let start = (file_position - self.info.data_offset) / self.info.block;
        if self.mode != Mode::Ring && self.loaded.saturating_sub(file_position) < history * self.info.block {
            return Err(CallError::Guest(0x8063_0023));
        }
        self.decoder.reset()?;
        self.file_cursor = file_position;
        self.head = if self.mode == Mode::Ring { 0 } else { file_position };
        self.position = sample;
        self.packet_id = u64::from(start);
        self.preroll = history;
        self.drained = false;
        Ok(())
    }
}

/// The loop's first sample, for a stream with loop points.
fn info_loop_start(stream: &Stream) -> u32 {
    stream.info.loop_points.map_or(0, |(start, _)| start)
}
