//! EE destination side of SIF0. SIF1 source mode uses the shared source-chain
//! engine in memory.rs. These transfers do not synthesize SIF commands or RPC.
use super::{Memory, MemoryError, SCRATCHPAD_BASE};
use crate::sif::EeTag;

impl Memory {
    pub(super) fn receive_sif_dma(&mut self, budget: u32) -> Result<(), MemoryError> {
        let error = |reason| MemoryError::Device {
            address: 0x1000_c000,
            reason,
        };
        let mode = (self.hardware.dma[5].chcr >> 2) & 3;
        if mode > 1 {
            return Err(error("SIF0 interleave mode is not implemented"));
        }
        for _ in 0..budget {
            let channel = self.hardware.dma[5];
            if channel.qwc != 0 {
                let Some(data) = self.sif.fifo[0].peek_quad() else {
                    return Ok(());
                };
                let destination = if channel.madr & 0x8000_0000 != 0 {
                    SCRATCHPAD_BASE | (channel.madr & 0x3ff0)
                } else {
                    channel.madr & 0x0fff_fff0
                };
                // Validate/write before consuming the link. A bus fault must
                // preserve FIFO contents and the outstanding QWC/MADR.
                self.write_u128(destination, data)?;
                self.sif.fifo[0].pop_quad();
                self.hardware.dma[5].madr = channel.madr.wrapping_add(16);
                self.hardware.dma[5].qwc -= 1;
                if self.hardware.dma[5].qwc == 0
                    && (self.hardware.dma_control >> 4) & 3 == 1
                    && (mode == 0 || (channel.chcr >> 28) & 7 == 0)
                {
                    self.hardware
                        .write(0x1000_e060, self.hardware.dma[5].madr)
                        .map_err(error)?;
                }
                if self.hardware.dma[5].qwc == 0 && (mode == 0 || self.dma_end[5]) {
                    self.hardware.dma_complete(5);
                    return Ok(());
                }
                continue;
            }
            if mode == 0 || self.dma_end[5] {
                self.hardware.dma_complete(5);
                return Ok(());
            }
            let Some(raw) = self.sif.fifo[0].peek_quad() else {
                return Ok(());
            };
            let tag = EeTag::decode_destination(raw)
                .map_err(|_| error("SIF0 received an invalid destination-chain tag"))?;
            if tag.pce != 0 {
                return Err(error(
                    "SIF0 tag priority-control effects are not implemented",
                ));
            }
            if tag.id == 0 && (self.hardware.dma_control >> 4) & 3 == 1 {
                self.hardware
                    .write(0x1000_e060, tag.address)
                    .map_err(error)?;
            }
            self.sif.fifo[0].pop_quad();
            let active = &mut self.hardware.dma[5];
            active.chcr = (active.chcr & 0xffff) | (tag.header & 0xffff_0000);
            active.madr = (tag.address & 0x0fff_fff0) | (u32::from(tag.scratchpad) << 31);
            active.qwc = u32::from(tag.qwc);
            self.dma_end[5] = tag.id == 7 || tag.irq && channel.chcr & 0x80 != 0;
        }
        Ok(())
    }
}
