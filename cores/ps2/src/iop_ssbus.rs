//! IOP subsystem-bus configuration registers, independent of peripheral state.
//!
//! The two nine-word banks are identified by the public SDK's MMIO structures
//! and the names in PCSX2's IopHw.h. The SDK's ssbusc register documentation
//! supplies the writable fields and its Get/Set functions exercise readback:
//! <https://github.com/ps2dev/ps2sdk/blob/master/common/include/iop_mmio_hwport.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/ssbusc/include/ssbusc.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/ssbusc/src/ssbusc.c>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/IopHw.h>
//!
//! This is an explicit functional profile: reset values are zero, not a
//! hardware capture. Configuration readback and byte strobes are modeled;
//! bus timing, external WAIT, DMA bus width, address-error detection and
//! programmable peripheral decoding are not. Base-address words retain all
//! 32 bits as written by SDK clients; they do not redirect normal RAM accesses.
//! In particular, storing SPU/DEV9 bases does not create those devices or turn
//! unknown device accesses into RAM/zero/ready responses. Their accesses must
//! remain unsupported in the bus until a real device decoder is implemented.
//!
//! RAM_SIZE (1060), SBUS control (1450), and INTC/DMAC are separate devices.

pub const SPD_ADDR: u32 = 0x1f80_1000;
pub const PIO_ADDR: u32 = 0x1f80_1004;
pub const SPD_DELAY: u32 = 0x1f80_1008;
pub const DEV1_DELAY: u32 = 0x1f80_100c;
pub const ROM_DELAY: u32 = 0x1f80_1010;
pub const SPU_DELAY: u32 = 0x1f80_1014;
pub const DEV5_DELAY: u32 = 0x1f80_1018;
pub const PIO_DELAY: u32 = 0x1f80_101c;
pub const COM_DELAY: u32 = 0x1f80_1020;
pub const DEV1_ADDR: u32 = 0x1f80_1400;
pub const SPU_ADDR: u32 = 0x1f80_1404;
pub const DEV5_ADDR: u32 = 0x1f80_1408;
pub const SPU1_ADDR: u32 = 0x1f80_140c;
pub const DEV9_ADDR3: u32 = 0x1f80_1410;
pub const SPU1_DELAY: u32 = 0x1f80_1414;
pub const DEV9_DELAY2: u32 = 0x1f80_1418;
pub const DEV9_DELAY3: u32 = 0x1f80_141c;
pub const DEV9_DELAY1: u32 = 0x1f80_1420;

pub const REGISTER_COUNT: usize = 18;
pub const DELAY_WRITABLE: u32 = 0xef1f_ffff;
pub const COMMON_WRITABLE: u32 = 0x0003_ffff;
const ADDRESS_ERROR: u32 = 1 << 28;

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SsbBus {
    registers: [u32; REGISTER_COUNT],
}

#[derive(Clone, Copy)]
enum Kind {
    Base,
    Delay,
    Common,
}

fn register(address: u32) -> Option<(usize, Kind)> {
    if address & 3 != 0 {
        return None;
    }
    let index = match address {
        SPD_ADDR..=COM_DELAY => ((address - SPD_ADDR) / 4) as usize,
        DEV1_ADDR..=DEV9_DELAY1 => 9 + ((address - DEV1_ADDR) / 4) as usize,
        _ => return None,
    };
    let kind = match index {
        0 | 1 | 9..=13 => Kind::Base,
        8 => Kind::Common,
        _ => Kind::Delay,
    };
    Some((index, kind))
}

impl SsbBus {
    /// Physical aligned word addresses only. Segment translation and access
    /// alignment belong to the IOP bus, not this register bank.
    pub fn read(&self, address: u32) -> Option<u32> {
        register(address).map(|(index, _)| self.registers[index])
    }

    /// `mask` selects individual *bits*, as in a normal masked register write;
    /// it is not the IOP bus's four-bit byte-lane encoding. Unknown/unaligned
    /// addresses return false without mutating any state. A known zero mask
    /// is a successful write with no effects.
    pub fn write_masked(&mut self, address: u32, value: u32, mask: u32) -> bool {
        let Some((index, kind)) = register(address) else {
            return false;
        };
        let writable = match kind {
            Kind::Base => u32::MAX,
            Kind::Delay => DELAY_WRITABLE,
            Kind::Common => COMMON_WRITABLE,
        } & mask;
        let old = self.registers[index];
        let mut next = (old & !writable) | (value & writable);
        if matches!(kind, Kind::Delay) {
            // ADER is a W1C latch, not a writable status bit. This functional
            // model has no producer for this not-yet-understood hardware fault;
            // a configuration write must never invent an address error.
            next &= !(value & mask & ADDRESS_ERROR);
        }
        self.registers[index] = next;
        true
    }
}
