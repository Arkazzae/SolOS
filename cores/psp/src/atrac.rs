//! Stateful ATRAC3/ATRAC3+ HLE; codec work is supplied through DecoderFactory.
//!
//! ABI: PSP SDK src/atrac3/pspatrac3.h. Resource behavior uses PSP hardware
//! captures, not a successful Reinit placeholder:
//! https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/audio/atrac/ids.expected
use crate::mpeg::decoder::{Codec, CodecCapabilities, DecoderError, DecoderFactory};
#[path = "atrac/stream.rs"]
mod stream;
#[path = "atrac/wave.rs"]
mod wave;
use crate::{Cpu, Import, Memory, MemoryError};
use std::fmt;
use stream::Stream;

const BUSY: u32 = 0x8000_0021;
const NO_MEMORY: u32 = 0x8000_0022;
const NO_ID: u32 = 0x8063_0003;
const BAD_CODEC: u32 = 0x8063_0004;
const BAD_ID: u32 = 0x8063_0005;

#[derive(Debug)]
pub enum AtracError {
    Memory(MemoryError),
    Decoder(DecoderError),
    Unsupported(&'static str),
}
impl From<MemoryError> for AtracError {
    fn from(error: MemoryError) -> Self {
        Self::Memory(error)
    }
}
impl From<DecoderError> for AtracError {
    fn from(error: DecoderError) -> Self {
        Self::Decoder(error)
    }
}
impl fmt::Display for AtracError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => error.fmt(f),
            Self::Decoder(error) => error.fmt(f),
            Self::Unsupported(reason) => write!(f, "unsupported ATRAC behavior: {reason}"),
        }
    }
}
impl std::error::Error for AtracError {}

#[derive(Debug)]
enum CallError {
    Guest(u32),
    Host(AtracError),
}
type CallResult<T> = Result<T, CallError>;
impl From<MemoryError> for CallError {
    fn from(error: MemoryError) -> Self {
        Self::Host(AtracError::Memory(error))
    }
}
impl From<DecoderError> for CallError {
    fn from(error: DecoderError) -> Self {
        Self::Host(AtracError::Decoder(error))
    }
}
impl From<wave::Error> for CallError {
    fn from(error: wave::Error) -> Self {
        match error {
            wave::Error::Psp(code) => Self::Guest(code),
            wave::Error::Limit => Self::Host(AtracError::Unsupported(
                "RIFF metadata exceeds bounded header/record limit",
            )),
        }
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct Slot {
    codec: Option<Codec>,
    allocated: bool,
    stream: Option<Stream>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Atrac {
    slots: [Slot; 6],
    #[serde(skip)]
    pub(crate) factory: Option<Box<dyn DecoderFactory>>,
}

impl Default for Atrac {
    fn default() -> Self {
        Self::new()
    }
}

impl Atrac {
    pub fn new() -> Self {
        let mut result = Self {
            slots: std::array::from_fn(|_| Slot::default()),
            factory: None,
        };
        assert_eq!(result.reinit(2, 2), 0);
        result
    }

    pub fn attach_decoder(&mut self, factory: Box<dyn DecoderFactory>) -> Result<(), AtracError> {
        if self.slots.iter().any(|slot| slot.allocated) {
            return Err(AtracError::Unsupported(
                "replace decoder factory while ATRAC IDs are open",
            ));
        }
        self.factory = Some(factory);
        Ok(())
    }

    pub fn decoder_capabilities(&self) -> Option<CodecCapabilities> {
        self.factory.as_ref().map(|factory| factory.capabilities())
    }

    pub fn supports(import: &Import) -> bool {
        import.library == "sceAtrac3plus"
            && matches!(
                import.nid,
                0x132f_1eca
                    | 0x780f_88d1
                    | 0x61eb_33f5
                    | 0x0e2a_73ab
                    | 0x3f6e_26b5
                    | 0x7a20_e7af
                    | 0x0fae_370e
                    | 0x6a8c_3cd5
                    | 0x9ae8_49a7
                    | 0x5d26_8707
                    | 0x7db3_1251
                    | 0xe23e_3a35
                    | 0xa2bb_a8be
                    | 0x3166_8baa
                    | 0xd6a5_f2f7
                    | 0x36fa_abfb
                    | 0xa554_a158
                    | 0xfaa4_f89b
                    | 0x8681_20b5
                    | 0xb3b5_d042
                    | 0x644e_5607
                    | 0xca3c_a3d2
                    | 0x83e8_5ea0
                    | 0x83bf_7afd
                    | 0xeca3_2a99
            )
    }

    fn reinit(&mut self, at3: i32, plus: i32) -> u32 {
        if self.slots.iter().any(|slot| slot.allocated) {
            return BUSY;
        }
        // Hardware clears the old configuration before filling the new pool.
        // A request exceeding capacity keeps the prefix that fitted and returns
        // NO_MEMORY; preserving the old configuration here is incorrect.
        self.slots = std::array::from_fn(|_| Slot::default());
        let count = at3.wrapping_add(plus);
        let mut units = 6;
        for index in 0..count.max(0) as usize {
            let codec = if (index as i32) < plus {
                Codec::Atrac3Plus
            } else {
                Codec::Atrac3
            };
            let cost = if codec == Codec::Atrac3Plus { 2 } else { 1 };
            if units < cost || index == self.slots.len() {
                return NO_MEMORY;
            }
            units -= cost;
            self.slots[index].codec = Some(codec);
        }
        0
    }

    fn get_id(&mut self, code: u32) -> u32 {
        let codec = match code {
            0x1000 => Codec::Atrac3Plus,
            0x1001 => Codec::Atrac3,
            _ => return BAD_CODEC,
        };
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.codec == Some(codec) && !slot.allocated {
                slot.allocated = true;
                return index as u32;
            }
        }
        NO_ID
    }

    fn slot(&mut self, id: u32) -> Result<&mut Slot, u32> {
        self.slots
            .get_mut(id as usize)
            .filter(|slot| slot.allocated)
            .ok_or(BAD_ID)
    }

    fn ready(&self, id: u32) -> CallResult<&Stream> {
        let slot = self
            .slots
            .get(id as usize)
            .filter(|slot| slot.allocated)
            .ok_or(CallError::Guest(BAD_ID))?;
        slot.stream.as_ref().ok_or(CallError::Guest(0x8063_0010))
    }

    fn ready_mut(&mut self, id: u32) -> CallResult<&mut Stream> {
        let slot = self
            .slots
            .get_mut(id as usize)
            .filter(|slot| slot.allocated)
            .ok_or(CallError::Guest(BAD_ID))?;
        slot.stream.as_mut().ok_or(CallError::Guest(0x8063_0010))
    }

    fn header(memory: &Memory, buffer: u32, read: u32, capacity: u32) -> CallResult<wave::Info> {
        if read > capacity {
            return Err(CallError::Guest(0x8063_0013));
        }
        if read < 12 {
            return Err(CallError::Guest(wave::READ_SMALL));
        }
        memory.check_range(buffer, capacity as usize)?;
        let bytes = memory.read_copy(buffer, (read as usize).min(wave::HEADER_LIMIT))?;
        Ok(wave::parse(&bytes, read)?)
    }

    fn install(
        &mut self,
        id: u32,
        info: wave::Info,
        buffer: u32,
        read: u32,
        capacity: u32,
        memory: &mut Memory,
    ) -> CallResult<()> {
        let slot = self
            .slots
            .get(id as usize)
            .filter(|slot| slot.allocated)
            .ok_or(CallError::Guest(BAD_ID))?;
        if slot.codec != Some(info.codec) {
            return Err(CallError::Guest(0x8063_0007));
        }
        info.validate()?;
        let codec = info.codec;
        let factory = self
            .factory
            .as_mut()
            .ok_or(CallError::Host(AtracError::Decoder(
                DecoderError::Unavailable(codec),
            )))?;
        let stream = Stream::new(info, buffer, read, capacity, factory.as_mut())?;
        // Like firmware, valid metadata is installed before codec priming.
        // A genuine codec failure may therefore leave an initialized stream;
        // do not force the old state back into place on an existing ID.
        self.slots[id as usize].stream = Some(stream);
        let stream = self.ready_mut(id)?;
        stream.prime(memory)?;
        stream.initialize_ring_tail(memory)?;
        Ok(())
    }

    fn set_data(
        &mut self,
        id: Option<u32>,
        buffer: u32,
        read: u32,
        capacity: u32,
        memory: &mut Memory,
    ) -> CallResult<u32> {
        if let Some(id) = id {
            self.slot(id).map_err(CallError::Guest)?;
        }
        let info = Self::header(memory, buffer, read, capacity)?;
        let allocated = id.is_none();
        let id = if let Some(id) = id {
            id
        } else {
            let id = self.get_id(if info.codec == Codec::Atrac3 {
                0x1001
            } else {
                0x1000
            });
            if id >= 6 {
                return Err(CallError::Guest(id));
            }
            id
        };
        if let Err(error) = self.install(id, info, buffer, read, capacity, memory) {
            if allocated {
                self.slots[id as usize].stream = None;
                self.slots[id as usize].allocated = false;
            }
            return Err(error);
        }
        Ok(if allocated { id } else { 0 })
    }

    fn word_pointer(memory: &Memory, address: u32) -> CallResult<()> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            }
            .into());
        }
        memory.check_range(address, 4)?;
        Ok(())
    }

    fn write_words(memory: &mut Memory, outputs: &[(u32, u32)]) -> CallResult<()> {
        for &(address, _) in outputs {
            Self::word_pointer(memory, address)?;
        }
        for &(address, value) in outputs {
            memory.write_u32(address, value)?;
        }
        Ok(())
    }

    fn pcm_overlaps_results(
        memory: &Memory,
        pcm: u32,
        bytes: usize,
        results: [u32; 3],
    ) -> CallResult<bool> {
        // Borrowed slices identify actual backing storage, including all RAM
        // aliases and translated VRAM views. Compare those spans without
        // dereferencing host pointers or duplicating Memory's address mapping.
        let mut words = [0; 3];
        for (word, address) in words.iter_mut().zip(results) {
            *word = memory.read(address, 4)?.as_ptr() as usize;
        }
        let mut offset = 0;
        while offset < bytes {
            let address = pcm + offset as u32;
            // Memory guarantees a contiguous mapping within each 32-byte
            // group; a PCM buffer itself can cross translated VRAM groups.
            let length = (bytes - offset).min(32 - (address & 31) as usize);
            let first = memory.read(address, length)?.as_ptr() as usize;
            if words
                .iter()
                .any(|&word| word < first + length && word + 4 > first)
            {
                return Ok(true);
            }
            offset += length;
        }
        Ok(false)
    }

    fn decode_data(&mut self, cpu: &Cpu, memory: &mut Memory) -> CallResult<u32> {
        let id = cpu.r[4];
        let stream = self.ready(id)?;
        let pcm = cpu.r[5];
        if pcm & 1 != 0 {
            return Err(CallError::Guest(0x8063_0014));
        }
        // PSP EABI passes eight integer arguments in r4..r11; argument5
        // is r8. Primary ATRAC decode.prx call sites at0x44c/0x684 load
        // r8 before calling the6A8C3CD5 import stub, not sp+16.
        let remaining = cpu.r[8];
        let count = cpu.r[6];
        let end = cpu.r[7];
        Self::word_pointer(memory, count)?;
        Self::word_pointer(memory, end)?;
        let eos = stream.next_samples() == 0;
        if !eos {
            Self::word_pointer(memory, remaining)?;
        }
        let bytes = stream.next_samples() as usize * usize::from(stream.output_channels) * 2;
        if pcm != 0 && bytes != 0 {
            memory.check_range(pcm, bytes)?;
            if Self::pcm_overlaps_results(memory, pcm, bytes, [count, end, remaining])? {
                return Err(CallError::Host(AtracError::Unsupported(
                    "PCM and result-pointer aliasing",
                )));
            }
        }
        match self.ready_mut(id)?.decode(memory) {
            Ok((samples, frames, finished)) => {
                if pcm != 0 {
                    let bytes: Vec<_> = samples.into_iter().flat_map(i16::to_le_bytes).collect();
                    memory.load(pcm, &bytes)?;
                }
                let remain = self.ready(id)?.remaining() as u32;
                Self::write_words(
                    memory,
                    &[
                        (count, frames),
                        (end, u32::from(finished)),
                        (remaining, remain),
                    ],
                )?;
                Ok(0)
            }
            Err(CallError::Guest(code)) => {
                Self::write_words(memory, &[(count, 0), (end, u32::from(code == 0x8063_0024))])?;
                Err(CallError::Guest(code))
            }
            Err(error) => Err(error),
        }
    }

    fn operation(&mut self, import: &Import, cpu: &Cpu, memory: &mut Memory) -> CallResult<u32> {
        let a = cpu.r[4];
        let b = cpu.r[5];
        let c = cpu.r[6];
        let d = cpu.r[7];
        match import.nid {
            0x132f_1eca => Ok(self.reinit(a as i32, b as i32)),
            0x780f_88d1 => Ok(self.get_id(a)),
            0x61eb_33f5 => {
                let slot = self.slot(a).map_err(CallError::Guest)?;
                slot.stream = None;
                slot.allocated = false;
                Ok(0)
            }
            0x0e2a_73ab => self.set_data(Some(a), b, c, c, memory),
            0x3f6e_26b5 => self.set_data(Some(a), b, c, d, memory),
            0x7a20_e7af => self.set_data(None, a, b, b, memory),
            0x0fae_370e => self.set_data(None, a, b, c, memory),
            0x6a8c_3cd5 => self.decode_data(cpu, memory),
            0x7db3_1251 => {
                self.ready_mut(a)?.add(b)?;
                Ok(0)
            }
            0x5d26_8707 => {
                let (pointer, available, position) = self.ready(a)?.write_info();
                Self::write_words(memory, &[(b, pointer), (c, available), (d, position)])?;
                Ok(0)
            }
            0x644e_5607 => {
                self.ready_mut(a)?.reset(b, c, d, memory)?;
                Ok(0)
            }
            // GetBufferInfoForResetting(id, sample, info): the first buffer's four words, then the second's,
            // which is never written to.
            0xca3c_a3d2 => {
                let [pointer, writable, minimum, offset] = self.ready(a)?.reset_info(b)?;
                let second = [(c + 16, self.ready(a)?.buffer), (c + 20, 0), (c + 24, 0), (c + 28, 0)];
                let first = [(c, pointer), (c + 4, writable), (c + 8, minimum), (c + 12, offset)];
                Self::write_words(memory, &[first, second].concat())?;
                Ok(0)
            }
            0xa2bb_a8be => {
                let info = &self.ready(a)?.info;
                let (start, end) = info.loop_points.unwrap_or((u32::MAX, u32::MAX));
                Self::write_words(memory, &[(b, info.play_samples - 1), (c, start), (d, end)])?;
                Ok(0)
            }
            0xfaa4_f89b => {
                let stream = self.ready(a)?;
                let status = stream.loop_pending();
                Self::write_words(
                    memory,
                    &[(b, stream.loop_num as u32), (c, u32::from(status))],
                )?;
                Ok(0)
            }
            0x8681_20b5 => {
                let stream = self.ready_mut(a)?;
                if !stream.loop_pending() {
                    return Err(CallError::Guest(0x8063_0021));
                }
                stream.set_loop_num(b as i32)?;
                Ok(0)
            }
            // IsSecondBufferNeeded: a streamed loop with data after its end needs one, set or not.
            0xeca3_2a99 => Ok(u32::from(self.ready(a)?.trailer)),
            // GetSecondBufferInfo: where the data after the loop starts in the file, and its length.
            0x83e8_5ea0 => match self.ready(a)?.second_buffer_info() {
                Some((offset, size)) => {
                    Self::write_words(memory, &[(b, offset), (c, size)])?;
                    Ok(0)
                }
                None => {
                    Self::write_words(memory, &[(b, 0), (c, 0)])?;
                    Err(CallError::Guest(0x8063_0022))
                }
            },
            0x83bf_7afd => {
                self.ready_mut(a)?.set_second(b, c).map_err(CallError::Guest)?;
                Ok(0)
            }
            _ => {
                let stream = self.ready(a)?;
                let value = match import.nid {
                    0x9ae8_49a7 => stream.remaining() as u32,
                    0x3166_8baa => u32::from(stream.info.channels),
                    0xb3b5_d042 => {
                        if !stream.channels_known {
                            return Err(CallError::Host(AtracError::Unsupported(
                                "output-channel query before the first codec frame",
                            )));
                        }
                        u32::from(stream.output_channels)
                    }
                    0xd6a5_f2f7 => stream.info.frame_samples,
                    0x36fa_abfb => stream.next_samples(),
                    0xe23e_3a35 => {
                        // A physical ring wrap is not EOF. Hardware stream.expected
                        // keeps this query successful at curFileOff=0x7eb0 with
                        // capacity=0x8000 and fileDataEnd=0xb508.
                        if stream.position >= stream.info.play_samples
                            || stream.info.file_end().saturating_sub(stream.file_cursor)
                                < stream.info.block
                        {
                            return Err(CallError::Guest(0x8063_0024));
                        }
                        stream.position
                    }
                    0xa554_a158 => {
                        let bitrate = stream.info.block.wrapping_mul(352800) / 1000;
                        if stream.info.codec == Codec::Atrac3Plus {
                            ((bitrate >> 11) + 8) & !15
                        } else {
                            (bitrate + 511) >> 10
                        }
                    }
                    _ => {
                        return Err(CallError::Host(AtracError::Unsupported(
                            "unimplemented import",
                        )));
                    }
                };
                Self::write_words(memory, &[(b, value)])?;
                Ok(0)
            }
        }
    }

    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
    ) -> Result<u32, AtracError> {
        if !Self::supports(import) {
            return Err(AtracError::Unsupported("unimplemented import"));
        }
        match self.operation(import, cpu, memory) {
            Ok(value) | Err(CallError::Guest(value)) => Ok(value),
            Err(CallError::Host(error)) => Err(error),
        }
    }
}
