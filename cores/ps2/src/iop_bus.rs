//! IOP views of shared RAM, firmware and the SIF flag registers. Unimplemented
//! peripheral addresses are explicit bus errors, never fabricated ready bits.
use crate::iop::{Bus, Unsupported};
use crate::iop_cache::{D_ENABLE, I_ENABLE, IopCache, TAG, cached_memory};
use crate::{Memory, MemoryError};

const SPU2_BASE: u32 = 0x1f90_0000;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct IopHardware {
    pub interrupt_status: u32,
    pub interrupt_mask: u32,
    pub interrupt_control: u32,
    #[serde(skip)]
    pub last_error: Option<MemoryError>,
    pub dma: crate::iop_dma::IopDma,
    pub sio2: crate::iop_sio2::Sio2,
    pub ssbus: crate::iop_ssbus::SsbBus,
    pub timers: crate::iop_timers::IopTimers,
    ram_size: u32,
    cache_control: u32,
    sbus_control: u32,
    cache: IopCache,
}

impl IopHardware {
    /// Explicit native BIOS FlushIcache operation. It clears every instruction
    /// tag/valid field, retaining data SRAM, BIU configuration and data-cache
    /// state. Ordinary host/RAM/DMA writes intentionally do not call this.
    pub fn invalidate_instruction_cache(&mut self) {
        self.cache.invalidate_instruction_cache();
    }
}

impl Memory {
    fn iop_spu2_read(&mut self, address: u32, width: u8) -> Result<Option<u32>, MemoryError> {
        if !(SPU2_BASE..SPU2_BASE + 0xc00).contains(&address) {
            return Ok(None);
        }
        let offset = (address - SPU2_BASE) & !1;
        let result = (|| {
            crate::spu2::Spu2::validate_register(offset)?;
            if width == 4 {
                crate::spu2::Spu2::validate_register(offset + 2)?;
            }
            let low = u32::from(self.spu2.read16(offset)?);
            Ok(if width == 4 {
                low | u32::from(self.spu2.read16(offset + 2)?) << 16
            } else if width == 1 {
                low >> ((address & 1) * 8) & 255
            } else {
                low
            })
        })();
        result.map(Some).map_err(|error: crate::spu2::Error| {
            let fault = MemoryError::Device {
                address,
                reason: error.reason(),
            };
            self.iop_hardware.last_error = Some(fault);
            fault
        })
    }
    fn iop_spu2_write(&mut self, address: u32, value: u32, mask: u32) -> Result<bool, MemoryError> {
        if !(SPU2_BASE..SPU2_BASE + 0xc00).contains(&address) {
            return Ok(false);
        }
        let offset = address - SPU2_BASE;
        let result = (|| {
            // Both selected 16-bit ports must accept the operation before a
            // wider CPU store mutates either one (including FIFO/Busy checks).
            for shift in [0, 16] {
                let lanes = (mask >> shift) as u16;
                if lanes != 0 {
                    self.spu2.validate_write16(
                        offset + shift / 8,
                        (value >> shift) as u16,
                        lanes,
                    )?;
                }
            }
            for shift in [0, 16] {
                let lanes = (mask >> shift) as u16;
                if lanes != 0 {
                    self.spu2
                        .write16(offset + shift / 8, (value >> shift) as u16, lanes)?;
                }
            }
            Ok(())
        })();
        result.map_err(|error: crate::spu2::Error| {
            let fault = MemoryError::Device {
                address,
                reason: error.reason(),
            };
            self.iop_hardware.last_error = Some(fault);
            fault
        })?;
        self.refresh_iop_spu2_irq();
        Ok(true)
    }
    fn iop_write_dma_register(&mut self, address: u32, value: u32, mask: u32) -> bool {
        let audio = match address {
            0x1f80_10c8 => Some((4, 0)),
            0x1f80_1508 => Some((7, 1)),
            _ => None,
        };
        let previously_running = audio.is_some_and(|(channel, _)| {
            self.iop_hardware.dma.channels[channel].chcr & (1 << 24) != 0
        });
        if !self.iop_hardware.dma.write(address, value, mask) {
            return false;
        }
        if let Some((channel, core)) = audio
            && (!previously_running
                || self.iop_hardware.dma.channels[channel].chcr & (1 << 24) == 0)
        {
            self.spu2.cancel_dma(core);
        }
        self.refresh_iop_dma_irq();
        true
    }
    pub(crate) fn refresh_iop_spu2_irq(&mut self) {
        if self.spu2.irq_pending() {
            self.iop_hardware.interrupt_status |= 1 << 9;
        }
    }
    pub(crate) fn refresh_iop_ohci_irq(&mut self) {
        if self.usb_enabled() && self.ohci.irq_pending() {
            self.iop_hardware.interrupt_status |= crate::ohci::IRQ;
        }
    }
    fn iop_ohci_read(&mut self, address: u32, width: u8) -> Result<Option<u32>, MemoryError> {
        if !(crate::ohci::BASE..crate::ohci::BASE + 0x100).contains(&address) {
            return Ok(None);
        }
        if width != 4 {
            return Err(MemoryError::Device {
                address,
                reason: "OHCI supports word register reads only",
            });
        }
        self.ohci
            .read(address - crate::ohci::BASE)
            .map(Some)
            .map_err(|error| MemoryError::Device {
                address,
                reason: error.reason(),
            })
    }
    fn iop_ohci_write(&mut self, address: u32, value: u32, mask: u32) -> Result<bool, MemoryError> {
        if !(crate::ohci::BASE..crate::ohci::BASE + 0x100).contains(&address) {
            return Ok(false);
        }
        if address == crate::ohci::BASE + 0x80 {
            // PS2 Linux and U-Boot explicitly write 1/0 here to enable/disable
            // USB, independently of OHCI HCR and the DPCR2.OHCI DMA gate.
            // Only those known control values are modeled; readback and other
            // bits remain unsupported rather than a catch-all register bank.
            if value & mask & !1 != 0 {
                let fault = MemoryError::Device {
                    address,
                    reason: "unknown PS2 USB enable control bits",
                };
                self.iop_hardware.last_error = Some(fault);
                return Err(fault);
            }
            if mask & 1 != 0 {
                self.set_usb_enabled(value & 1 != 0);
                self.refresh_iop_ohci_irq();
            }
            return Ok(true);
        }
        self.ohci
            .write_masked(address - crate::ohci::BASE, value, mask)
            .map_err(|error| {
                let fault = MemoryError::Device {
                    address,
                    reason: error.reason(),
                };
                self.iop_hardware.last_error = Some(fault);
                fault
            })?;
        self.refresh_iop_ohci_irq();
        Ok(true)
    }
    fn iop_sio2_read(&mut self, address: u32, width: u8) -> Result<Option<u32>, MemoryError> {
        let word_address = address & !3;
        if !(crate::iop_sio2::BASE..=crate::iop_sio2::BASE + 0x80).contains(&word_address) {
            return Ok(None);
        }
        // A FIFO is one byte wide. Reading a higher byte lane must not pop it.
        if word_address == crate::iop_sio2::BASE + 0x64 && address & 3 != 0 {
            return Ok(Some(0));
        }
        let Some(value) = self
            .iop_hardware
            .sio2
            .read_register(word_address - crate::iop_sio2::BASE)
        else {
            return Ok(None);
        };
        let mask = match width {
            1 => 0xff,
            2 => 0xffff,
            _ => u32::MAX,
        };
        Ok(Some((value >> ((address & 3) * 8)) & mask))
    }
    fn iop_sio2_write(&mut self, address: u32, value: u32, mask: u32) -> Result<bool, MemoryError> {
        if !(crate::iop_sio2::BASE..=crate::iop_sio2::BASE + 0x80).contains(&address) {
            return Ok(false);
        }
        self.iop_hardware
            .sio2
            .write_register(address - crate::iop_sio2::BASE, value, mask)
            .map_err(|error| MemoryError::Device {
                address,
                reason: error.reason(),
            })
    }
    pub(crate) fn refresh_iop_sio2_irq(&mut self) {
        let output_dma_armed = self.iop_hardware.dma.channels[12].chcr & (1 << 24) != 0;
        if self.iop_hardware.sio2.publish_interrupt(output_dma_armed) {
            self.iop_hardware.interrupt_status |= crate::iop_sio2::IRQ;
        }
    }
    fn iop_map(address: u32) -> Result<u32, MemoryError> {
        match address {
            0..=0x007f_ffff => Ok(0x1c00_0000 | (address & 0x1f_ffff)),
            0x1f80_0000..=0x1f80_03ff | 0x1fc0_0000..=0x1fff_ffff => Ok(address),
            _ => Err(MemoryError::Unmapped { address, len: 1 }),
        }
    }
    fn iop_read_register(&mut self, address: u32) -> Result<Option<u32>, MemoryError> {
        if let Some(value) = self.iop_spu2_read(address, 4)? {
            return Ok(Some(value));
        }
        if let Some(value) = self.iop_ohci_read(address, 4)? {
            return Ok(Some(value));
        }
        if let Some(value) = self.iop_hardware.timers.read(address, 4) {
            return Ok(Some(value));
        }
        if let Some(value) = self.iop_sio2_read(address, 4)? {
            return Ok(Some(value));
        }
        if let Some(value) = self.iop_hardware.dma.read(address) {
            return Ok(Some(value));
        }
        if let Some(value) = self.iop_hardware.ssbus.read(address) {
            return Ok(Some(value));
        }
        if let Some(value) = self.iop_read_intc(address) {
            return Ok(Some(value));
        }
        let value = match address {
            0x1f80_1060 => self.iop_hardware.ram_size,
            0x1f80_1450 => self.iop_hardware.sbus_control,
            0xfffe_0130 => self.iop_hardware.cache_control,
            0x1d00_0000..=0x1d00_0060 if address & 15 == 0 => self
                .hardware
                .read(0x1000_f200 + (address - 0x1d00_0000))
                .map_err(|reason| MemoryError::Device { address, reason })?,
            _ => return Ok(None),
        };
        Ok(Some(value))
    }
    fn iop_write_register(&mut self, address: u32, value: u32) -> Result<bool, MemoryError> {
        if self.iop_spu2_write(address, value, u32::MAX)? {
            return Ok(true);
        }
        if self.iop_ohci_write(address, value, u32::MAX)? {
            return Ok(true);
        }
        if self
            .iop_hardware
            .timers
            .write_masked(address, value, u32::MAX)
        {
            return Ok(true);
        }
        if self.iop_sio2_write(address, value, u32::MAX)? {
            return Ok(true);
        }
        if self
            .iop_hardware
            .ssbus
            .write_masked(address, value, u32::MAX)
        {
            return Ok(true);
        }
        if self.iop_write_biu_sbus(address, value, u32::MAX) {
            return Ok(true);
        }
        if self.iop_write_dma_register(address, value, u32::MAX) {
            return Ok(true);
        }
        if self.iop_write_intc(address, value, u32::MAX) {
            return Ok(true);
        }
        match address {
            0x1f80_1060 => self.iop_hardware.ram_size = value,
            0x1d00_0000..=0x1d00_0060 if address & 15 == 0 => self
                .hardware
                .sif_iop_write(((address - 0x1d00_0000) / 16) as usize, value)
                .map_err(|reason| MemoryError::Device { address, reason })?,
            _ => return Ok(false),
        }
        self.refresh_iop_dma_irq();
        Ok(true)
    }
    /// SDK names 1450 SBUS control; sceSifIntrMain pulses bit 1 to signal EE.
    /// Unknown bits retain R/W storage; no ready value, bit-0 side effect or
    /// bit-4 acknowledgement behavior is inferred from the cache flush code.
    /// https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifman/src/sifman.c
    fn iop_write_biu_sbus(&mut self, address: u32, value: u32, mask: u32) -> bool {
        let target = match address {
            0xfffe_0130 => &mut self.iop_hardware.cache_control,
            0x1f80_1450 => &mut self.iop_hardware.sbus_control,
            _ => return false,
        };
        *target = *target & !mask | value & mask;
        if address == 0x1f80_1450 && value & mask & 2 != 0 {
            self.hardware.intc_stat |= 2;
        }
        true
    }
    /// INTC shares its word state between the 16-bit and 32-bit ports. Reading
    /// either half of I_CTRL disables interrupts after capturing the old value.
    /// https://github.com/PCSX2/pcsx2/blob/master/pcsx2/ps2/Iop/IopHwRead.cpp
    fn iop_read_intc(&mut self, address: u32) -> Option<u32> {
        Some(match address {
            0x1f80_1070 => self.iop_hardware.interrupt_status,
            0x1f80_1074 => self.iop_hardware.interrupt_mask,
            0x1f80_1078 => {
                let value = self.iop_hardware.interrupt_control;
                self.iop_hardware.interrupt_control = 0;
                value
            }
            _ => return None,
        })
    }
    /// W0C acknowledgements affect only enabled byte lanes. Apply the strobe
    /// directly; a read/modify/write would invoke I_CTRL's read-disable effect.
    /// https://github.com/PCSX2/pcsx2/blob/master/pcsx2/ps2/Iop/IopHwWrite.cpp
    fn iop_write_intc(&mut self, address: u32, value: u32, mask: u32) -> bool {
        match address {
            0x1f80_1070 => self.iop_hardware.interrupt_status &= value | !mask,
            0x1f80_1074 => {
                self.iop_hardware.interrupt_mask =
                    (self.iop_hardware.interrupt_mask & !mask) | (value & mask)
            }
            0x1f80_1078 => {
                self.iop_hardware.interrupt_control =
                    ((self.iop_hardware.interrupt_control & !mask) | (value & mask)) & 1
            }
            _ => return false,
        }
        self.refresh_iop_dma_irq();
        true
    }
}

impl Bus for Memory {
    type Error = MemoryError;
    fn fetch32(&mut self, address: u32, cacheable: bool) -> Result<u32, Self::Error> {
        let control = self.iop_hardware.cache_control;
        if !cacheable || !cached_memory(address) || control & I_ENABLE == 0 {
            return Bus::read32(self, address);
        }
        if let Some(value) = self.iop_hardware.cache.instruction_hit(address) {
            return Ok(value);
        }
        let first = (address >> 2) & 3;
        let end = if first == 0 && control & 0x300 == 0 {
            2
        } else {
            4
        };
        let mut words = [0; 4];
        for offset in 0..end - first {
            words[offset as usize] = Bus::read32(self, address + offset * 4)?;
        }
        self.iop_hardware
            .cache
            .fill(address, &words[..(end - first) as usize]);
        Ok(words[0])
    }
    fn cache_unsupported(
        &self,
        address: u32,
        isolated: bool,
        operation: u8,
    ) -> Option<Unsupported> {
        IopCache::unsupported(
            self.iop_hardware.cache_control,
            address,
            isolated,
            operation,
        )
    }
    fn data_read(&mut self, address: u32, width: u8, isolated: bool) -> Result<u32, Self::Error> {
        if !isolated || address & !3 == 0xfffe_0130 {
            return match width {
                1 => Bus::read8(self, address).map(u32::from),
                2 => Bus::read16(self, address).map(u32::from),
                _ => Bus::read32(self, address),
            };
        }
        let control = self.iop_hardware.cache_control;
        let data = if control & D_ENABLE != 0 && control & TAG == 0 {
            self.read_u32(0x1f80_0000 | (address & 0x3fc))?
        } else {
            0
        };
        let word = self
            .iop_hardware
            .cache
            .isolated_read(address, control, data);
        Ok((word >> ((address & 3) * 8))
            & match width {
                1 => 255,
                2 => 0xffff,
                _ => u32::MAX,
            })
    }
    fn data_write(
        &mut self,
        address: u32,
        value: u32,
        enables: u8,
        isolated: bool,
        width: u8,
    ) -> Result<(), Self::Error> {
        if !isolated || address == 0xfffe_0130 {
            return match width {
                1 => {
                    let lane = enables.trailing_zeros();
                    Bus::write8(self, address + lane, (value >> (lane * 8)) as u8)
                }
                2 => {
                    let lane = enables.trailing_zeros();
                    Bus::write16(self, address + lane, (value >> (lane * 8)) as u16)
                }
                4 => Bus::write32(self, address, value),
                _ => Bus::write_masked32(self, address, value, enables),
            };
        }
        let mask = (0..4).fold(0, |mask, i| {
            mask | if enables & (1 << i) != 0 {
                255 << (i * 8)
            } else {
                0
            }
        });
        let control = self.iop_hardware.cache_control;
        if control & D_ENABLE != 0 && control & TAG == 0 {
            let scratch = 0x1f80_0000 | (address & 0x3fc);
            let previous = self.read_u32(scratch)?;
            self.write_u32(scratch, previous & !mask | value & mask)?;
        }
        self.iop_hardware
            .cache
            .isolated_write(address, value, mask, control);
        Ok(())
    }
    fn read8(&mut self, address: u32) -> Result<u8, Self::Error> {
        if let Some(value) = self.iop_spu2_read(address, 1)? {
            return Ok(value as u8);
        }
        if let Some(value) = self.iop_ohci_read(address, 1)? {
            return Ok(value as u8);
        }
        if let Some(value) = self.iop_hardware.timers.read(address, 1) {
            return Ok(value as u8);
        }
        if let Some(value) = self.iop_sio2_read(address, 1)? {
            return Ok(value as u8);
        }
        if let Some(value) = self.iop_hardware.ssbus.read(address & !3) {
            return Ok((value >> ((address & 3) * 8)) as u8);
        }
        if matches!(address & !3, 0xfffe_0130 | 0x1f80_1450) {
            return Ok(
                (self.iop_read_register(address & !3)?.unwrap() >> ((address & 3) * 8)) as u8,
            );
        }
        if let Some(value) = self.iop_hardware.dma.read(address & !3) {
            return Ok((value >> ((address & 3) * 8)) as u8);
        }
        self.read_u8(Self::iop_map(address)?)
    }
    fn read16(&mut self, address: u32) -> Result<u16, Self::Error> {
        if address & 1 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 2,
            });
        }
        if let Some(value) = self.iop_spu2_read(address, 2)? {
            return Ok(value as u16);
        }
        if let Some(value) = self.iop_ohci_read(address, 2)? {
            return Ok(value as u16);
        }
        if let Some(value) = self.iop_hardware.timers.read(address, 2) {
            return Ok(value as u16);
        }
        if let Some(value) = self.iop_sio2_read(address, 2)? {
            return Ok(value as u16);
        }
        if let Some(value) = self.iop_hardware.ssbus.read(address & !3) {
            return Ok((value >> ((address & 3) * 8)) as u16);
        }
        if matches!(address & !3, 0xfffe_0130 | 0x1f80_1450) {
            return Ok(
                (self.iop_read_register(address & !3)?.unwrap() >> ((address & 3) * 8)) as u16,
            );
        }
        if let Some(value) = self.iop_read_intc(address & !3) {
            return Ok((value >> ((address & 3) * 8)) as u16);
        }
        if let Some(value) = self.iop_hardware.dma.read(address & !3) {
            return Ok((value >> ((address & 3) * 8)) as u16);
        }
        self.read_u16(Self::iop_map(address)?)
    }
    fn read32(&mut self, address: u32) -> Result<u32, Self::Error> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            });
        }
        let result = match self.iop_read_register(address)? {
            Some(value) => Ok(value),
            None => self.read_u32(Self::iop_map(address)?),
        };
        if let Err(error) = result {
            self.iop_hardware.last_error = Some(error);
        }
        result
    }
    fn write8(&mut self, address: u32, value: u8) -> Result<(), Self::Error> {
        let shift = (address & 3) * 8;
        if self.iop_spu2_write(address & !3, u32::from(value) << shift, 255 << shift)? {
            return Ok(());
        }
        if self.iop_ohci_write(address & !3, u32::from(value) << shift, 255 << shift)? {
            return Ok(());
        }
        if self.iop_hardware.timers.write_masked(
            address & !3,
            u32::from(value) << shift,
            255 << shift,
        ) {
            return Ok(());
        }
        if self.iop_sio2_write(address & !3, u32::from(value) << shift, 255 << shift)? {
            return Ok(());
        }
        if self.iop_hardware.ssbus.write_masked(
            address & !3,
            u32::from(value) << shift,
            255 << shift,
        ) {
            return Ok(());
        }
        if self.iop_write_biu_sbus(address & !3, u32::from(value) << shift, 255 << shift) {
            return Ok(());
        }
        if self.iop_write_dma_register(address & !3, u32::from(value) << shift, 255 << shift) {
            return Ok(());
        }
        self.write_u8(Self::iop_map(address)?, value)
    }
    fn write16(&mut self, address: u32, value: u16) -> Result<(), Self::Error> {
        if address & 1 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 2,
            });
        }
        let shift = (address & 3) * 8;
        if self.iop_spu2_write(address & !3, u32::from(value) << shift, 0xffff << shift)? {
            return Ok(());
        }
        if self.iop_ohci_write(address & !3, u32::from(value) << shift, 0xffff << shift)? {
            return Ok(());
        }
        if self.iop_hardware.timers.write_masked(
            address & !3,
            u32::from(value) << shift,
            0xffff << shift,
        ) {
            return Ok(());
        }
        if self.iop_sio2_write(address & !3, u32::from(value) << shift, 0xffff << shift)? {
            return Ok(());
        }
        if self.iop_hardware.ssbus.write_masked(
            address & !3,
            u32::from(value) << shift,
            0xffff << shift,
        ) {
            return Ok(());
        }
        if self.iop_write_biu_sbus(address & !3, u32::from(value) << shift, 0xffff << shift) {
            return Ok(());
        }
        if self.iop_write_intc(address & !3, u32::from(value) << shift, 0xffff << shift) {
            return Ok(());
        }
        if self.iop_write_dma_register(address & !3, u32::from(value) << shift, 0xffff << shift) {
            return Ok(());
        }
        self.write_u16(Self::iop_map(address)?, value)
    }
    fn write32(&mut self, address: u32, value: u32) -> Result<(), Self::Error> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            });
        }
        if self.iop_write_register(address, value)? {
            Ok(())
        } else {
            self.write_u32(Self::iop_map(address)?, value)
        }
    }
    fn irq_pending(&self) -> bool {
        self.iop_hardware.interrupt_control & 1 != 0
            && self.iop_hardware.interrupt_status & self.iop_hardware.interrupt_mask != 0
    }
    fn write_masked32(&mut self, address: u32, value: u32, enables: u8) -> Result<(), Self::Error> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            });
        }
        let mask = (0..4).fold(0, |mask, i| {
            mask | if enables & (1 << i) != 0 {
                255 << (i * 8)
            } else {
                0
            }
        });
        if self.iop_spu2_write(address, value, mask)? {
            return Ok(());
        }
        if self.iop_ohci_write(address, value, mask)? {
            return Ok(());
        }
        if self.iop_hardware.timers.write_masked(address, value, mask) {
            return Ok(());
        }
        if self.iop_sio2_write(address, value, mask)? {
            return Ok(());
        }
        if self.iop_hardware.ssbus.write_masked(address, value, mask) {
            return Ok(());
        }
        if self.iop_write_biu_sbus(address, value, mask) {
            return Ok(());
        }
        if self.iop_write_intc(address, value, mask) {
            return Ok(());
        }
        if self.iop_write_dma_register(address, value, mask) {
            return Ok(());
        }
        let mapped = Self::iop_map(address)?;
        let mut bytes: [u8; 4] = self.read(mapped, 4)?.try_into().unwrap();
        for (i, byte) in bytes.iter_mut().enumerate() {
            if enables & (1 << i) != 0 {
                *byte = (value >> (i * 8)) as u8;
            }
        }
        self.load(mapped, &bytes)
    }
}
