//! Synchronous user DMAC copies over the core's coherent memory.
//!
//! ABI: https://github.com/pspdev/pspsdk/blob/c3da4314d783ac26323e5cdaf8163ac369c2089d/src/dmac/pspdmac.h
//! NID: https://github.com/pspdev/pspsdk/blob/c3da4314d783ac26323e5cdaf8163ac369c2089d/src/dmac/sceDmac.S
//! Hardware results establish zero-length precedence, null-pointer errors,
//! unaligned lengths and actual copying. The test comments note same-pointer
//! copies crash; hazardous overlap is deliberately an explicit diagnostic.
//! https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/dmac/dmactest.c
//! https://github.com/hrydgard/pspautotests/blob/f573fe8c9122a8ff5db4f030d74557bed644b4e0/tests/dmac/dmactest.expected
//!
//! Transfers complete synchronously before returning. DMA timing/contention,
//! cache incoherence, channel APIs and TryMemcpy are not modeled or advertised.

use super::{Kernel, KernelError};
use crate::{Cpu, Import, Memory, MemoryError};

const INVALID_SIZE: u32 = 0x8000_0104;
const INVALID_POINTER: u32 = 0x8000_0103;

// Borrowed slices expose physical backing identity without unsafe access or
// duplicating Memory's cached/uncached and translated-VRAM mapping. Memory owns
// fixed backing buffers, which remain stable through validation and copying.
fn backing_spans(
    memory: &Memory,
    address: u32,
    len: usize,
) -> Result<Vec<(usize, usize)>, MemoryError> {
    if let Ok(bytes) = memory.read(address, len) {
        let start = bytes.as_ptr() as usize;
        return Ok(vec![(start, start + len)]);
    }
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut offset = 0;
    while offset < len {
        // Every current VRAM layout preserves the low five address bits.
        let current = address + offset as u32;
        let count = (32 - (current as usize & 31)).min(len - offset);
        let bytes = memory.read(current, count)?;
        let start = bytes.as_ptr() as usize;
        if let Some(last) = spans.last_mut()
            && last.1 == start
        {
            last.1 += count;
        } else {
            spans.push((start, start + count));
        }
        offset += count;
    }
    spans.sort_unstable();
    Ok(spans)
}

fn overlaps(memory: &Memory, dst: u32, src: u32, len: usize) -> Result<bool, MemoryError> {
    let a = backing_spans(memory, dst, len)?;
    let b = backing_spans(memory, src, len)?;
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].0 < b[j].1 && b[j].0 < a[i].1 {
            return Ok(true);
        }
        if a[i].1 <= b[j].0 {
            i += 1;
        } else {
            j += 1;
        }
    }
    Ok(false)
}

impl Kernel {
    pub(crate) fn dmac_supports(import: &Import) -> bool {
        import.library == "sceDmac" && import.nid == 0x617f_3fe6
    }

    pub(crate) fn dmac_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        if !Self::dmac_supports(import) {
            return Err(KernelError::State("unsupported user DMAC operation"));
        }
        let (dst, src, len) = (cpu.r[4], cpu.r[5], cpu.r[6] as usize);
        if len == 0 {
            return Ok(INVALID_SIZE);
        }
        if memory.check_range(dst, len).is_err() || memory.check_range(src, len).is_err() {
            return Ok(INVALID_POINTER);
        }
        if overlaps(memory, dst, src, len)? {
            return Err(KernelError::State(
                "overlapping user DMAC copy is unsupported",
            ));
        }
        let bytes = memory.read_copy(src, len)?;
        memory.load(dst, &bytes)?;
        Ok(0)
    }
}
