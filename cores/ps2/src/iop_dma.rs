//! IOP DMA register bank and bounded SIF0/SIF1 word transport.
//! Source references (independent implementation, no incorporated emulator code):
//! <https://psi-rockin.github.io/ps2tek/index.html#iopdma>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/intrman/src/intrman.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifman/src/sifman.c>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/Sif0.cpp>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/Sif1.cpp>
//!
//! Transfer completion and tag-IQE interrupts are separate. IRQ gating follows
//! the register description and SDK intrman (master enable is in DICR1), rather
//! than PCSX2's unconditional SIF completion IRQ workaround. The undocumented
//! non-quadword SIF1 count cases are rejected before consuming a tag.
//! IRQ-only chain continuation follows ps2tek and SDK sifman's independent
//! INT_I/END attributes. PCSX2 and DobieStation also terminate on IRQ; no direct
//! hardware capture currently settles that disagreement. END always terminates.
use crate::sif::IopTag;
use crate::{Memory, MemoryError};

const START: u32 = 1 << 24;
const DMA_IRQ: u32 = 1 << 3;
const RAM_LIMIT: u32 = 0x0080_0000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Channel {
    pub madr: u32,
    pub bcr: u32,
    pub chcr: u32,
    pub tadr: u32,
    remaining: u32,
    tag_active: bool,
    tag_irq: bool,
    tag_end: bool,
    tail: u8,
    sio2_block_words: u32,
    sio2_batch: u64,
    spu2_block_words: u32,
    spu2_mode: u8,
}

impl Channel {
    fn valid_sif_mode(&self, index: usize) -> bool {
        let mode = (self.chcr >> 9) & 3;
        self.chcr & 2 == 0
            && self.chcr & 1 == u32::from(index == 9)
            && if index == 9 {
                mode == 3
            } else {
                matches!(mode, 1 | 3)
            }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IopDma {
    pub channels: [Channel; 13],
    priority: [u32; 3],
    interrupt: [u32; 2],
    enable: u32,
    interrupt_control: u32,
}
impl Default for IopDma {
    fn default() -> Self {
        Self {
            channels: [Channel::default(); 13],
            priority: [0x0777_7777, 0x0777_7777, 0],
            interrupt: [0; 2],
            enable: 0,
            interrupt_control: 0,
        }
    }
}

fn channel_register(address: u32) -> Option<(usize, u32)> {
    match address {
        0x1f80_1080..=0x1f80_10ef => Some((((address - 0x1f80_1080) / 16) as usize, address & 15)),
        0x1f80_1500..=0x1f80_155f => {
            Some((7 + ((address - 0x1f80_1500) / 16) as usize, address & 15))
        }
        _ => None,
    }
}
impl IopDma {
    pub fn remaining(&self, channel: usize) -> u32 {
        self.channels[channel].remaining
    }
    pub fn read(&self, address: u32) -> Option<u32> {
        if let Some((index, register)) = channel_register(address) {
            let c = self.channels[index];
            return match register {
                0 => Some(c.madr),
                4 => Some(c.bcr),
                8 => Some(c.chcr),
                12 => Some(c.tadr),
                _ => None,
            };
        }
        match address {
            0x1f80_10f0 => Some(self.priority[0]),
            0x1f80_1570 => Some(self.priority[1]),
            0x1f80_15f0 => Some(self.priority[2]), // USB priority bank, initialized by SDK dmacman.
            0x1f80_10f4 => Some(self.interrupt[0] | (u32::from(self.master_irq()) << 31)),
            0x1f80_1574 => Some(self.interrupt[1]),
            0x1f80_1578 => Some(self.enable),
            0x1f80_157c => Some(self.interrupt_control),
            _ => None,
        }
    }
    /// Byte enables are applied directly, so a halfword write to DICR's W1C
    /// flags never reads and accidentally acknowledges unrelated flags.
    pub fn write(&mut self, address: u32, value: u32, mask: u32) -> bool {
        let merge = |old: u32| (old & !mask) | (value & mask);
        if let Some((index, register)) = channel_register(address) {
            let c = &mut self.channels[index];
            match register {
                0 => c.madr = merge(c.madr) & 0x00ff_ffff,
                4 => c.bcr = merge(c.bcr),
                8 => {
                    let old = c.chcr;
                    c.chcr = merge(old);
                    if c.chcr & START == 0 || old & START == 0 {
                        c.remaining = 0;
                        c.tag_active = false;
                        c.tag_irq = false;
                        c.tag_end = false;
                        c.tail = 0;
                        c.sio2_block_words = 0;
                        c.sio2_batch = 0;
                        c.spu2_block_words = 0;
                        c.spu2_mode = 0;
                    }
                }
                12 => c.tadr = merge(c.tadr) & 0x00ff_ffff,
                _ => return false,
            }
            return true;
        }
        match address {
            0x1f80_10f0 => self.priority[0] = merge(self.priority[0]),
            0x1f80_1570 => self.priority[1] = merge(self.priority[1]),
            0x1f80_15f0 => self.priority[2] = merge(self.priority[2]),
            0x1f80_10f4 | 0x1f80_1574 => {
                let bank = usize::from(address == 0x1f80_1574);
                let controls = if bank == 0 { 0x00ff_807f } else { 0x003f_0610 };
                let flags = if bank == 0 { 0x7f00_0000 } else { 0x3f00_0000 };
                let old = self.interrupt[bank];
                self.interrupt[bank] = (old & flags & !(value & mask)) | (merge(old) & controls);
            }
            0x1f80_1578 => self.enable = merge(self.enable) & 1,
            0x1f80_157c => self.interrupt_control = merge(self.interrupt_control) & 3,
            _ => return false,
        }
        true
    }
    pub(crate) fn enabled(&self, index: usize) -> bool {
        self.enable & 1 != 0
            && self.channels[index].chcr & START != 0
            && self.priority[usize::from(index >= 7)] & (8 << ((index % 7) * 4)) != 0
    }
    fn priority(&self, index: usize) -> u32 {
        (self.priority[usize::from(index >= 7)] >> ((index % 7) * 4)) & 7
    }
    fn master_irq(&self) -> bool {
        self.interrupt[0] & 0x8000 != 0
            || self.interrupt_control & 1 != 0
                && self.interrupt[0] & (1 << 23) != 0
                && (self.interrupt[0] & 0x7f00_0000 != 0 || self.interrupt[1] & 0x3f00_0000 != 0)
    }
    pub fn irq(&self) -> bool {
        self.master_irq() && self.interrupt_control & 2 == 0
    }
    fn event(&mut self, index: usize, tag: bool) {
        let bank = usize::from(index >= 7);
        let bit = index % 7;
        let enabled = if tag {
            self.interrupt[1] & (1 << index) != 0
        } else {
            self.interrupt[bank] & (1 << (16 + bit)) != 0
        };
        if enabled {
            self.interrupt[bank] |= 1 << (24 + bit);
        }
    }
    fn finish_tag(&mut self, index: usize) {
        let c = self.channels[index];
        if c.tag_irq {
            self.event(index, true);
        }
        if c.tag_end {
            self.channels[index].chcr &= !START;
            self.event(index, false);
        }
        self.channels[index].tag_active = false;
        self.channels[index].remaining = 0;
    }
}

impl Memory {
    fn prepare_iop_spu2_dma(&mut self, index: usize) -> Result<(), MemoryError> {
        let c = self.iop_hardware.dma.channels[index];
        let core = usize::from(index == 7);
        let address = if index == 4 { 0x1f80_10c8 } else { 0x1f80_1508 };
        let error = |reason| MemoryError::Device { address, reason };
        let mode = (c.chcr >> 9) & 3;
        if c.chcr & 2 != 0 || c.chcr & 0x100 != 0 || mode > 1 {
            return Err(error(
                "unsupported SPU2 DMA decrement, chopping or chain mode",
            ));
        }
        if c.tag_active {
            let geometry_matches = if mode == 0 {
                c.bcr & 0xffff == c.remaining & 0xffff
            } else {
                c.bcr & 0xffff == c.spu2_block_words & 0xffff
                    && c.bcr >> 16 == c.remaining.div_ceil(c.spu2_block_words) & 0xffff
            };
            if c.spu2_mode != mode as u8 || !geometry_matches {
                return Err(error("SPU2 DMA block geometry changed during transfer"));
            }
            return Ok(());
        }
        let block_words = match c.bcr & 0xffff {
            0 => 65536,
            words => words,
        };
        let blocks = if mode == 0 {
            1
        } else {
            match c.bcr >> 16 {
                0 => 65536,
                blocks => blocks,
            }
        };
        let total = block_words
            .checked_mul(blocks)
            .ok_or_else(|| error("SPU2 DMA word count overflow"))?;
        Self::iop_dma_range(c.madr, total)?;
        self.spu2
            .begin_dma(
                core,
                if c.chcr & 1 != 0 {
                    crate::spu2::Direction::ToSpu
                } else {
                    crate::spu2::Direction::FromSpu
                },
                total,
            )
            .map_err(|cause| error(cause.reason()))?;
        let active = &mut self.iop_hardware.dma.channels[index];
        active.remaining = total;
        active.tag_active = true;
        active.spu2_block_words = block_words;
        active.spu2_mode = mode as u8;
        Ok(())
    }
    /// Configure only enabled audio requests before charging elapsed clocks.
    /// This does not read payload, retire words or publish completion.
    pub(crate) fn prepare_iop_spu2_requests(&mut self) -> Result<(), MemoryError> {
        for index in [4, 7] {
            if self.iop_hardware.dma.enabled(index)
                && let Err(error) = self.prepare_iop_spu2_dma(index)
            {
                self.record_iop_dma_fault(error);
                return Err(error);
            }
        }
        Ok(())
    }
    fn record_iop_dma_fault(&mut self, error: MemoryError) {
        if matches!(
            error,
            MemoryError::Unaligned { .. }
                | MemoryError::Device {
                    reason: "IOP DMA address outside RAM",
                    ..
                }
        ) {
            self.iop_hardware.dma.interrupt[0] |= 0x8000;
        }
        self.iop_hardware.last_error = Some(error);
        self.refresh_iop_dma_irq();
    }
    fn iop_spu2_dma_quantum(&mut self, index: usize) -> Result<bool, MemoryError> {
        self.prepare_iop_spu2_dma(index)?;
        let core = usize::from(index == 7);
        let c = self.iop_hardware.dma.channels[index];
        let address = if index == 4 { 0x1f80_10c8 } else { 0x1f80_1508 };
        let error = |cause: crate::spu2::Error| MemoryError::Device {
            address,
            reason: cause.reason(),
        };
        // One word is accepted only after the sound-device clock grants it.
        // Source bytes stay live in IOP RAM until that acceptance boundary.
        Self::iop_dma_range(c.madr, 1)?;
        if c.chcr & 1 != 0 {
            if !self
                .spu2
                .dma_ready(core, crate::spu2::Direction::ToSpu)
                .map_err(error)?
            {
                return Ok(false);
            }
            let word = self.iop_dma_read_word(c.madr)?;
            if !self.spu2.dma_write_word(core, word).map_err(error)? {
                return Ok(false);
            }
        } else {
            let Some(word) = self.spu2.dma_read_word(core).map_err(error)? else {
                return Ok(false);
            };
            self.write_u32(0x1c00_0000 | (c.madr & 0x1f_ffff), word)?;
        }
        let active = &mut self.iop_hardware.dma.channels[index];
        active.madr = c.madr.wrapping_add(4) & 0xff_ffff;
        active.remaining -= 1;
        active.bcr = if active.spu2_mode == 0 {
            (c.bcr & 0xffff_0000) | (active.remaining & 0xffff)
        } else {
            (c.bcr & 0xffff) | ((active.remaining.div_ceil(active.spu2_block_words) & 0xffff) << 16)
        };
        if active.remaining == 0 {
            if !self.spu2.dma_complete(core) {
                return Err(MemoryError::Device {
                    address,
                    reason: "SPU2 and DMAC disagree about completed word count",
                });
            }
            active.chcr &= !START;
            active.tag_active = false;
            self.iop_hardware.dma.event(index, false);
            self.spu2.cancel_dma(core);
        }
        self.refresh_iop_spu2_irq();
        Ok(true)
    }
    fn iop_sio2_dma_quantum(&mut self, index: usize) -> Result<bool, MemoryError> {
        let c = self.iop_hardware.dma.channels[index];
        let address = if index == 11 {
            0x1f80_1548
        } else {
            0x1f80_1558
        };
        let error = |reason| MemoryError::Device { address, reason };
        let expected = if index == 11 {
            0x0100_0201
        } else {
            0x4100_0200
        };
        if c.chcr != expected {
            return Err(error("unsupported SIO2 DMA direction or channel mode"));
        }
        let block_words = c.bcr & 0xffff;
        if c.tag_active && c.sio2_batch != self.iop_hardware.sio2.batch_id() {
            return Err(error("SIO2 reset during an active DMA request"));
        }
        if c.tag_active
            && (block_words == 0
                || block_words != c.sio2_block_words
                || c.bcr >> 16 != c.remaining.div_ceil(block_words))
        {
            return Err(error("SIO2 DMA block geometry changed during transfer"));
        }
        if !c.tag_active {
            let blocks = c.bcr >> 16;
            if block_words == 0 || blocks == 0 {
                return Err(error("SIO2 zero DMA block size/count is not implemented"));
            }
            let total = block_words
                .checked_mul(blocks)
                .ok_or_else(|| error("SIO2 DMA word count overflow"))?;
            if index == 11 {
                Self::iop_dma_range(c.madr, total)?;
                self.iop_hardware
                    .sio2
                    .configure_dma(block_words * 4, blocks)
                    .map_err(|e| error(e.reason()))?;
            } else {
                if !self
                    .iop_hardware
                    .sio2
                    .validate_output_dma(block_words * 4, blocks)
                    .map_err(|e| error(e.reason()))?
                    || self.iop_hardware.sio2.peek_dma_word().is_none()
                {
                    return Ok(false);
                }
                Self::iop_dma_range(c.madr, total)?;
            }
            self.iop_hardware.dma.channels[index].remaining = total;
            self.iop_hardware.dma.channels[index].sio2_block_words = block_words;
            self.iop_hardware.dma.channels[index].sio2_batch = self.iop_hardware.sio2.batch_id();
            self.iop_hardware.dma.channels[index].tag_active = true;
        }
        let c = self.iop_hardware.dma.channels[index];
        if index == 11 {
            let word = self.iop_dma_read_word(c.madr)?;
            if !self.iop_hardware.sio2.push_dma_word(word) {
                return Ok(false);
            }
            self.iop_hardware.sio2.advance(4);
        } else {
            let Some(word) = self.iop_hardware.sio2.peek_dma_word() else {
                return Ok(false);
            };
            // Validate and commit memory before removing response bytes.
            Self::iop_dma_range(c.madr, 1)?;
            self.write_u32(0x1c00_0000 | (c.madr & 0x1f_ffff), word)?;
            self.iop_hardware.sio2.consume_dma_word();
        }
        let channel = &mut self.iop_hardware.dma.channels[index];
        channel.madr = (channel.madr + 4) & 0xff_ffff;
        channel.remaining -= 1;
        // The low half retains block size; the high half retires whole blocks.
        channel.bcr = block_words | (channel.remaining.div_ceil(block_words) << 16);
        if channel.remaining == 0 {
            channel.chcr &= !START;
            channel.tag_active = false;
            self.iop_hardware.dma.event(index, false);
        }
        Ok(true)
    }
    pub(crate) fn refresh_iop_dma_irq(&mut self) {
        if self.iop_hardware.dma.irq() {
            self.iop_hardware.interrupt_status |= DMA_IRQ;
        }
    }
    fn iop_dma_range(address: u32, words: u32) -> Result<(), MemoryError> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            });
        }
        let bytes = words.checked_mul(4).ok_or(MemoryError::Device {
            address,
            reason: "IOP DMA word count overflow",
        })?;
        if address >= RAM_LIMIT || bytes > RAM_LIMIT - address {
            return Err(MemoryError::Device {
                address,
                reason: "IOP DMA address outside RAM",
            });
        }
        Ok(())
    }
    fn iop_dma_read_word(&self, address: u32) -> Result<u32, MemoryError> {
        Self::iop_dma_range(address, 1)?;
        self.read_u32(0x1c00_0000 | (address & 0x1f_ffff))
    }
    fn iop_dma_quantum(&mut self, index: usize) -> Result<bool, MemoryError> {
        let c = self.iop_hardware.dma.channels[index];
        if !c.valid_sif_mode(index) {
            return Err(MemoryError::Device {
                address: if index == 9 { 0x1f80_1528 } else { 0x1f80_1538 },
                reason: "unsupported IOP SIF DMA channel mode",
            });
        }
        if !c.tag_active {
            let tag = if index == 9 {
                let header = c.chcr & 0x100 != 0;
                Self::iop_dma_range(c.tadr, if header { 6 } else { 2 })?;
                if header && !self.sif.fifo[0].can_write(4) {
                    return Ok(false);
                }
                let tag = IopTag::decode([
                    self.iop_dma_read_word(c.tadr)?,
                    self.iop_dma_read_word(c.tadr + 4)?,
                ]);
                if tag.words != 0 {
                    Self::iop_dma_range(tag.address, tag.words)?;
                }
                if header {
                    let data = std::array::from_fn::<_, 4, _>(|i| {
                        self.iop_dma_read_word(c.tadr + 8 + i as u32 * 4).unwrap()
                    });
                    self.sif.fifo[0]
                        .write(&data)
                        .map_err(|_| MemoryError::Device {
                            address: c.tadr,
                            reason: "IOP SIF0 tag FIFO overflow",
                        })?;
                }
                self.iop_hardware.dma.channels[index].tadr =
                    (c.tadr + if header { 16 } else { 8 }) & 0xff_ffff;
                tag
            } else {
                let Some(quad) = self.sif.fifo[1].peek_quad() else {
                    return Ok(false);
                };
                let tag = IopTag::decode([quad as u32, (quad >> 32) as u32]);
                if tag.words & 3 != 0 {
                    return Err(MemoryError::Device {
                        address: 0x1f80_1538,
                        reason: "non-quadword SIF1 destination count requires hardware verification",
                    });
                }
                if tag.words != 0 {
                    Self::iop_dma_range(tag.address, tag.words)?;
                }
                self.sif.fifo[1].pop_quad();
                tag
            };
            let channel = &mut self.iop_hardware.dma.channels[index];
            channel.madr = tag.address;
            channel.remaining = tag.words;
            channel.tag_active = true;
            channel.tag_irq = tag.irq;
            channel.tag_end = tag.end;
            channel.tail = (tag.words & 3) as u8;
            if tag.words == 0 {
                self.iop_hardware.dma.finish_tag(index);
            }
            return Ok(true);
        }
        let n = c.remaining.min(4) as usize;
        if index == 9 {
            let padding = if c.remaining == n as u32 && c.tail != 0 {
                usize::from(4 - c.tail)
            } else {
                0
            };
            if !self.sif.fifo[0].can_write(n + padding) {
                return Ok(false);
            }
            Self::iop_dma_range(c.madr, n as u32)?;
            let words = std::array::from_fn::<_, 4, _>(|i| {
                if i < n {
                    self.iop_dma_read_word(c.madr + i as u32 * 4).unwrap()
                } else {
                    0
                }
            });
            if padding == 0 {
                self.sif.fifo[0]
                    .write(&words[..n])
                    .map_err(|_| MemoryError::Device {
                        address: c.madr,
                        reason: "IOP SIF0 payload FIFO overflow",
                    })?;
            } else {
                let mut fifo = self.sif.fifo[0].clone();
                fifo.write(&words[..n]).map_err(|_| MemoryError::Device {
                    address: c.madr,
                    reason: "IOP SIF0 payload FIFO overflow",
                })?;
                fifo.pad_iop_tail(c.tail).map_err(|_| MemoryError::Device {
                    address: c.madr,
                    reason: "IOP SIF0 tail has no previous full quadword latch",
                })?;
                self.sif.fifo[0] = fifo;
            }
        } else {
            if self.sif.fifo[1].len() < n {
                return Ok(false);
            }
            Self::iop_dma_range(c.madr, n as u32)?;
            let mut words = [0; 4];
            self.sif.fifo[1]
                .read(&mut words[..n])
                .map_err(|_| MemoryError::Device {
                    address: c.madr,
                    reason: "IOP SIF1 payload FIFO underflow",
                })?;
            for (i, word) in words.iter().enumerate().take(n) {
                self.write_u32(0x1c00_0000 | ((c.madr + i as u32 * 4) & 0x1f_ffff), *word)?;
            }
        }
        let channel = &mut self.iop_hardware.dma.channels[index];
        channel.madr = (c.madr + n as u32 * 4) & 0xff_ffff;
        channel.remaining -= n as u32;
        if channel.remaining == 0 {
            self.iop_hardware.dma.finish_tag(index);
        }
        Ok(true)
    }

    /// At most budget transactions: one tag or up to four real payload words.
    /// Empty/full FIFOs and disabled channels preserve STR and all cursors.
    pub(crate) fn advance_iop_dma(&mut self, budget: u32) -> Result<(), MemoryError> {
        // PIO serial work is independent of the DMA global enable.
        self.iop_hardware.sio2.advance(budget);
        self.refresh_iop_sio2_irq();
        self.refresh_iop_dma_irq();
        if self.iop_hardware.dma.enable & 1 == 0 {
            return Ok(());
        }
        for index in 0..13 {
            if !matches!(index, 4 | 7 | 9..=12) && self.iop_hardware.dma.enabled(index) {
                return Err(MemoryError::Device {
                    address: 0x1f80_1080,
                    reason: "IOP DMA peripheral channel is not implemented",
                });
            }
        }
        // DPCR and STR cannot be programmed during this pump. Sort only
        // competing channels once, preserving SIF10-before-SIF9 for ties.
        // SIF1 has no producer on this side of the bus. The permanently
        // armed receiver cannot advance until the EE sends another tag.
        let dma = &self.iop_hardware.dma;
        let mut order = [0; 6];
        let mut active = 0;
        for index in [10, 9, 11, 12, 4, 7] {
            if !dma.enabled(index) {
                continue;
            }
            if index == 10
                && self.sif.fifo[1].is_empty()
                && !dma.channels[10].tag_active
                && dma.channels[10].valid_sif_mode(10)
            {
                continue;
            }
            order[active] = index;
            active += 1;
        }
        if active == 0 {
            return Ok(());
        }
        let order = &mut order[..active];
        if active > 1 {
            order.sort_by_key(|&index| dma.priority(index));
        }
        for _ in 0..budget {
            let mut progress = false;
            for &index in order.iter() {
                if self.iop_hardware.dma.channels[index].chcr & START == 0 {
                    continue;
                }
                let quantum = if matches!(index, 4 | 7) {
                    self.iop_spu2_dma_quantum(index)
                } else if index >= 11 {
                    self.iop_sio2_dma_quantum(index)
                } else {
                    self.iop_dma_quantum(index)
                };
                match quantum {
                    Ok(true) => {
                        progress = true;
                        break;
                    }
                    Ok(false) => {}
                    Err(error) => {
                        self.record_iop_dma_fault(error);
                        return Err(error);
                    }
                }
            }
            self.refresh_iop_sio2_irq();
            self.refresh_iop_dma_irq();
            if !progress {
                break;
            }
        }
        Ok(())
    }
}
