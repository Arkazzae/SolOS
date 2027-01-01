//! Word FIFOs and tag formats for the hardware SIF0/SIF1 DMA link.
//!
//! SIF0 carries IOP -> EE and SIF1 carries EE -> IOP. This module transports
//! words only: it does not answer SIF commands or provide firmware/RPC services.
//! Sources used for independent implementation:
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/Sif.h>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/Sif0.cpp>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/Sif1.cpp>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifman/src/sifman.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/ee/dma/include/dma_tags.h>
//!
//! The bounded 128-word capacity follows PCSX2's functional FIFO model; this
//! does not claim measured hardware arbitration latency or FIFO timing.

pub const FIFO_WORDS: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SifError {
    FifoFull { available: usize, requested: usize },
    FifoEmpty { available: usize, requested: usize },
    InvalidTail { valid_words: u8 },
    MissingHistory { available: usize, required: usize },
    InvalidDestinationTag { id: u8 },
}

impl std::fmt::Display for SifError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SIF error: {self:?}")
    }
}
impl std::error::Error for SifError {}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Fifo {
    #[serde(with = "serde_big_array::BigArray")]
    words: [u32; FIFO_WORDS],
    read: usize,
    write: usize,
    len: usize,
    // Consumed cells retain the previous full quadword needed by SIF0's
    // short-packet tail latch. Track validity separately from queue occupancy.
    history: usize,
}

impl Default for Fifo {
    fn default() -> Self {
        Self::new()
    }
}

impl Fifo {
    pub fn new() -> Self {
        Self {
            words: [0; FIFO_WORDS],
            read: 0,
            write: 0,
            len: 0,
            history: 0,
        }
    }
    pub fn len(&self) -> usize {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn free(&self) -> usize {
        FIFO_WORDS - self.len
    }
    pub fn can_write(&self, words: usize) -> bool {
        words <= self.free()
    }

    /// Append a whole transaction, or leave queue and latch history unchanged.
    pub fn write(&mut self, source: &[u32]) -> Result<(), SifError> {
        if !self.can_write(source.len()) {
            return Err(SifError::FifoFull {
                available: self.free(),
                requested: source.len(),
            });
        }
        for &word in source {
            self.words[self.write] = word;
            self.write = (self.write + 1) % FIFO_WORDS;
        }
        self.len += source.len();
        self.history = self.history.saturating_add(source.len()).min(FIFO_WORDS);
        Ok(())
    }

    /// Consume a whole transaction, or leave both destination and FIFO intact.
    pub fn read(&mut self, destination: &mut [u32]) -> Result<(), SifError> {
        if destination.len() > self.len {
            return Err(SifError::FifoEmpty {
                available: self.len,
                requested: destination.len(),
            });
        }
        for word in destination.iter_mut() {
            *word = self.words[self.read];
            self.read = (self.read + 1) % FIFO_WORDS;
        }
        self.len -= destination.len();
        Ok(())
    }
    pub fn push(&mut self, source: &[u32]) -> Result<(), SifError> {
        self.write(source)
    }
    pub fn pop(&mut self, destination: &mut [u32]) -> Result<(), SifError> {
        self.read(destination)
    }
    pub fn push_word(&mut self, word: u32) -> Result<(), SifError> {
        self.write(&[word])
    }
    pub fn pop_word(&mut self) -> Option<u32> {
        let mut word = [0];
        self.read(&mut word).ok()?;
        Some(word[0])
    }
    pub fn peek(&self, index: usize) -> Option<u32> {
        (index < self.len).then(|| self.words[(self.read + index) % FIFO_WORDS])
    }

    pub fn push_quad(&mut self, value: u128) -> Result<(), SifError> {
        self.write(&std::array::from_fn::<_, 4, _>(|lane| {
            (value >> (lane * 32)) as u32
        }))
    }
    pub fn peek_quad(&self) -> Option<u128> {
        if self.len < 4 {
            return None;
        }
        Some((0..4).fold(0, |quad, lane| {
            quad | u128::from(self.words[(self.read + lane) % FIFO_WORDS]) << (lane * 32)
        }))
    }
    pub fn pop_quad(&mut self) -> Option<u128> {
        let quad = self.peek_quad()?;
        let mut words = [0; 4];
        self.read(&mut words).ok()?;
        Some(quad)
    }

    /// Complete a SIF0 IOP payload whose final quadword has 1..3 real words.
    /// Missing words come from the corresponding lanes of the previous full
    /// transmitted quadword. This is the hardware-captured behavior documented
    /// in PCSX2 Sif.h; padding is not zero and is not additional source RAM.
    ///
    /// Call after the packet's real words, before another header is appended.
    /// The initial full quadword can be the forwarded EE destination tag plus
    /// the next IOP tag's first two words. Reads do not discard this history.
    pub fn pad_iop_tail(&mut self, valid_words: u8) -> Result<(), SifError> {
        if !(1..=3).contains(&valid_words) {
            return Err(SifError::InvalidTail { valid_words });
        }
        let valid = usize::from(valid_words);
        let missing = 4 - valid;
        if missing > self.free() {
            return Err(SifError::FifoFull {
                available: self.free(),
                requested: missing,
            });
        }
        let required = 4 + valid;
        if self.history < required {
            return Err(SifError::MissingHistory {
                available: self.history,
                required,
            });
        }
        let previous = (self.write + FIFO_WORDS - required) % FIFO_WORDS;
        let mut padding = [0; 3];
        for (index, word) in padding.iter_mut().enumerate().take(missing) {
            *word = self.words[(previous + valid + index) % FIFO_WORDS];
        }
        self.write(&padding[..missing])
    }

    pub fn clear(&mut self) {
        self.words.fill(0);
        self.read = 0;
        self.write = 0;
        self.len = 0;
        self.history = 0;
    }
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Sif {
    /// 0=SIF0 IOP -> EE; 1=SIF1 EE -> IOP.
    pub fifo: [Fifo; 2],
}
impl Sif {
    pub fn new() -> Self {
        Self::default()
    }
}

/// First two words of an IOP DMA chain tag, both for the SIF0 source tag in
/// IOP RAM and the SIF1 destination tag received through the FIFO. Address and
/// count are different fields: EE QWC must not be used as an IOP word count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IopTag {
    pub address: u32,
    pub words: u32,
    pub irq: bool,
    pub end: bool,
}
impl IopTag {
    pub fn decode(words: [u32; 2]) -> Self {
        Self {
            address: words[0] & 0x00ff_ffff,
            words: words[1] & 0x00ff_ffff,
            irq: words[0] & 0x4000_0000 != 0,
            end: words[0] & 0x8000_0000 != 0,
        }
    }
}

/// EE DMAC tag layout. The upper 64 bits of a source-chain qword are tag data
/// (TTE), separate from this header. SIF0's destination chain consumes a full
/// qword from the link but interprets only its first two words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EeTag {
    pub qwc: u16,
    pub id: u8,
    pub irq: bool,
    pub address: u32,
    pub scratchpad: bool,
    pub pce: u8,
    /// The original low word, preserving reserved/control bits for CHCR.TAG.
    pub header: u32,
}
impl EeTag {
    pub fn decode(value: u128) -> Self {
        let header = value as u32;
        Self {
            qwc: header as u16,
            id: ((header >> 28) & 7) as u8,
            irq: header & 0x8000_0000 != 0,
            address: (value >> 32) as u32 & 0x7fff_ffff,
            scratchpad: value & (1 << 63) != 0,
            pce: ((header >> 26) & 3) as u8,
            header,
        }
    }
    pub fn decode_destination(value: u128) -> Result<Self, SifError> {
        let tag = Self::decode(value);
        if matches!(tag.id, 0 | 1 | 7) {
            Ok(tag)
        } else {
            Err(SifError::InvalidDestinationTag { id: tag.id })
        }
    }
}
