//! Functional IOP cache arrays, independent of CPU thread contexts.
//!
//! The I-cache has 256 direct-mapped, 16-byte lines with four word-valid bits.
//! KSEG1 fetches bypass it; RAM/ROM writes and DMA do not snoop it. Isolation
//! accesses address the arrays by index, not by a successful ordinary tag hit.
//!
//! Sources: PS2SDK `iop/system/loadcore/src/loadcore.c` FlushIcache/FlushDcache
//! (C04 over 4 KiB, C4 over 1 KiB), and the cache test captures documented at
//! <https://psx-spx.consoledev.net/dev/ps1/system/memorycontrol/>. LSI's L64360
//! manual, chapter 14, confirms the BIU register and IsC/TAG/RAM meanings, but
//! describes another CW33300 integration, not the PS2's cache geometry.
//!
//! The 1 KiB data-array/tag diagnostic model follows the SDK flush extent; its
//! tag layout is an explicit functional model, not a PS2 hardware capture.
//! Its data SRAM is the existing IOP scratchpad. Ordinary tagged D-cache mode,
//! isolated LOCK/INV, mixed selections and single-bank diagnostic selections
//! remain unsupported. Bus timing, write buffers and undefined tag-read upper
//! bits are not modeled. Native firmware can use scratchpad mode (RAM | DS).

use crate::iop::Unsupported;

pub(crate) const I_ENABLE: u32 = 0xc00;
pub(crate) const D_ENABLE: u32 = 0xc0;
pub(crate) const TAG: u32 = 4;
pub(crate) const RAM: u32 = 8;

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Tag {
    page: u32,
    valid: u8,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
struct Line {
    tag: Tag,
    words: [u32; 4],
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct IopCache {
    #[serde(with = "serde_big_array::BigArray")]
    instruction: [Line; 256],
    #[serde(with = "serde_big_array::BigArray")]
    data_tags: [Tag; 64],
}

impl Default for IopCache {
    fn default() -> Self {
        Self {
            instruction: [Line::default(); 256],
            data_tags: [Tag::default(); 64],
        }
    }
}

impl IopCache {
    pub(crate) fn invalidate_instruction_cache(&mut self) {
        for line in &mut self.instruction {
            line.tag = Tag::default();
        }
    }

    pub(crate) fn unsupported(
        control: u32,
        address: u32,
        isolated: bool,
        operation: u8,
    ) -> Option<Unsupported> {
        // The BIU register itself is an internal port, outside cache isolation.
        if address & !3 == 0xfffe_0130 {
            return None;
        }
        let i = control & I_ENABLE;
        let d = control & D_ENABLE;
        let unsupported = if isolated {
            control & 3 != 0
                || !matches!((i, d), (I_ENABLE, 0) | (0, D_ENABLE))
                // Only full-word TAG transactions have an established contract.
                || control & TAG != 0 && !matches!(operation, 0x23 | 0x2b)
        } else if operation == 0 {
            // IS1 is also the documented legacy instruction-cache enable.
            cached_memory(address) && (i == 0x400 || i != 0 && control & 0x300 >= 0x200)
        } else {
            // Scratchpad RAM mode does not cache ordinary data loads. There is
            // no invented functional behavior for tagged normal D-cache mode.
            d != 0 && control & RAM == 0 && cached_memory(address)
        };
        unsupported.then_some(Unsupported::CacheControl { control, operation })
    }

    pub(crate) fn instruction_hit(&self, address: u32) -> Option<u32> {
        let line = &self.instruction[((address >> 4) & 255) as usize];
        let word = (address >> 2) & 3;
        (line.tag.page == address & !0xfff && line.tag.valid & (1 << word) != 0)
            .then_some(line.words[word as usize])
    }

    pub(crate) fn fill(&mut self, address: u32, words: &[u32]) {
        let line = &mut self.instruction[((address >> 4) & 255) as usize];
        if line.tag.page != address & !0xfff {
            line.tag = Tag {
                page: address & !0xfff,
                valid: 0,
            };
        }
        let first = ((address >> 2) & 3) as usize;
        for (offset, value) in words.iter().copied().enumerate() {
            line.words[first + offset] = value;
            line.tag.valid |= 1 << (first + offset);
        }
    }

    pub(crate) fn isolated_read(&self, address: u32, control: u32, data: u32) -> u32 {
        let (tag, word, page_mask) = if control & I_ENABLE != 0 {
            let line = &self.instruction[((address >> 4) & 255) as usize];
            (line.tag, line.words[((address >> 2) & 3) as usize], !0xfff)
        } else {
            (self.data_tags[((address >> 4) & 63) as usize], data, !0x3ff)
        };
        if control & TAG != 0 {
            // Upper bits on physical silicon are undefined/test-data leakage.
            u32::from(tag.valid) | u32::from(tag.page == address & page_mask) << 4
        } else {
            word
        }
    }

    pub(crate) fn isolated_write(&mut self, address: u32, value: u32, mask: u32, control: u32) {
        let i = control & I_ENABLE != 0;
        let tag = if i {
            &mut self.instruction[((address >> 4) & 255) as usize].tag
        } else {
            &mut self.data_tags[((address >> 4) & 63) as usize]
        };
        if control & TAG != 0 {
            *tag = Tag {
                page: address & if i { !0xfff } else { !0x3ff },
                valid: value as u8 & 15,
            };
        } else if i {
            let word = &mut self.instruction[((address >> 4) & 255) as usize].words
                [((address >> 2) & 3) as usize];
            *word = *word & !mask | value & mask;
        }
    }
}

/// Data cacheability is known for RAM and ROM. Device registers are bus ports.
pub(crate) fn cached_memory(virtual_address: u32) -> bool {
    let physical = match virtual_address {
        0xa000_0000..=0xbfff_ffff => return false,
        0x8000_0000..=0x9fff_ffff => virtual_address & 0x1fff_ffff,
        _ => virtual_address,
    };
    matches!(physical, 0..=0x007f_ffff | 0x1fc0_0000..=0x1fff_ffff)
}
