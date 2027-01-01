//! The MCPX's first USB host controller (USB0, OHCI 1.0) at 0xfed00000,
//! interrupt level 1, with its root hub of four ports.
//!
//! Registers follow the OpenHCI 1.0a specification, chapter 7: reset values,
//! the functional states, write-one-to-clear status, the enable/disable pair,
//! the root hub's port commands. With nothing plugged in every port reads
//! disconnected and powered (no power switching), the state of a console
//! with no pad. While operational the controller starts a frame every
//! millisecond of virtual time: HcFmNumber and the HCCA frame number advance
//! and Start of Frame is signalled. General TDs carry control and interrupt
//! packets for a gamepad and its hub. Scheduling is at frame boundaries:
//! no sub-frame timing, bandwidth arbitration or isochronous TDs.

mod xid;
pub use xid::Pad;

// Front panel ports 1,2,3,4 are wired to USB0 ports 3,4,1,2 (xboxdevwiki.net/USB).
const PAD_PORT: usize = 2;

pub const MMIO_BASE: u32 = 0xfed0_0000;
pub const MMIO_SIZE: u32 = 0x1000;
pub const PORTS: usize = 4;
/// One frame: 1 ms in 100 ns units.
const FRAME_100NS: u64 = 10_000;

pub mod reg {
    pub const REVISION: u32 = 0x00;
    pub const CONTROL: u32 = 0x04;
    pub const COMMAND_STATUS: u32 = 0x08;
    pub const INTERRUPT_STATUS: u32 = 0x0c;
    pub const INTERRUPT_ENABLE: u32 = 0x10;
    pub const INTERRUPT_DISABLE: u32 = 0x14;
    pub const HCCA: u32 = 0x18;
    pub const PERIOD_CURRENT_ED: u32 = 0x1c;
    pub const CONTROL_HEAD_ED: u32 = 0x20;
    pub const CONTROL_CURRENT_ED: u32 = 0x24;
    pub const BULK_HEAD_ED: u32 = 0x28;
    pub const BULK_CURRENT_ED: u32 = 0x2c;
    pub const DONE_HEAD: u32 = 0x30;
    pub const FM_INTERVAL: u32 = 0x34;
    pub const FM_REMAINING: u32 = 0x38;
    pub const FM_NUMBER: u32 = 0x3c;
    pub const PERIODIC_START: u32 = 0x40;
    pub const LS_THRESHOLD: u32 = 0x44;
    pub const RH_DESCRIPTOR_A: u32 = 0x48;
    pub const RH_DESCRIPTOR_B: u32 = 0x4c;
    pub const RH_STATUS: u32 = 0x50;
    pub const RH_PORT_STATUS: u32 = 0x54;
}

/// HcInterruptStatus/Enable bits.
pub const SO: u32 = 1;
pub const WDH: u32 = 1 << 1;
pub const SF: u32 = 1 << 2;
pub const RD: u32 = 1 << 3;
pub const UE: u32 = 1 << 4;
pub const FNO: u32 = 1 << 5;
pub const RHSC: u32 = 1 << 6;
pub const OC: u32 = 1 << 30;
pub const MIE: u32 = 1 << 31;
const INTERRUPTS: u32 = SO | WDH | SF | RD | UE | FNO | RHSC | OC;

/// HcControl's HostControllerFunctionalState.
pub const RESET: u32 = 0;
pub const RESUME: u32 = 1;
pub const OPERATIONAL: u32 = 2;
pub const SUSPEND: u32 = 3;

/// HcRhPortStatus bits (read) and change bits (write one to clear).
const CCS: u32 = 1;
const PES: u32 = 1 << 1;
const PSS: u32 = 1 << 2;
const PRS: u32 = 1 << 4;
const PRSC: u32 = PRS << 16;
const PPS: u32 = 1 << 8;
const CSC: u32 = 1 << 16;
const PORT_CHANGES: u32 = 0x1f << 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Register {
        offset: u32,
        write: bool,
    },
    /// Unsupported, malformed or cyclic endpoint list.
    Transfer {
        ed: u32,
    },
    Ram {
        address: u32,
    },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Register { offset, write } => {
                write!(
                    f,
                    "OHCI register {offset:#x} {}",
                    if *write { "write" } else { "read" }
                )
            }
            Self::Transfer { ed } => {
                write!(
                    f,
                    "unsupported or invalid OHCI transfer at endpoint {ed:#010x}"
                )
            }
            Self::Ram { address } => write!(f, "OHCI DMA outside RAM at {address:#010x}"),
        }
    }
}

impl std::error::Error for Error {}

/// The controller's DMA view: physical RAM only.
pub trait Ram {
    fn read32(&mut self, address: u32) -> Result<u32, Error>;
    fn write16(&mut self, address: u32, value: u16) -> Result<(), Error>;

    fn write32(&mut self, address: u32, value: u32) -> Result<(), Error> {
        self.write16(address, value as u16)?;
        self.write16(address + 2, (value >> 16) as u16)
    }

    fn read8(&mut self, address: u32) -> Result<u8, Error> {
        Ok((self.read32(address & !3)? >> ((address & 3) * 8)) as u8)
    }

    fn write8(&mut self, address: u32, byte: u8) -> Result<(), Error> {
        let shift = (address & 1) * 8;
        let old = (self.read32(address & !3)? >> ((address & 2) * 8)) as u16;
        self.write16(
            address & !1,
            (old & !(0xff << shift)) | (u16::from(byte) << shift),
        )
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Ohci {
    control: u32,
    command_status: u32,
    interrupt_status: u32,
    interrupt_enable: u32,
    hcca: u32,
    control_head: u32,
    control_current: u32,
    bulk_head: u32,
    bulk_current: u32,
    done_head: u32,
    fm_interval: u32,
    fm_number: u32,
    periodic_start: u32,
    ls_threshold: u32,
    descriptor_a: u32,
    descriptor_b: u32,
    rh_status: u32,
    ports: [u32; PORTS],
    gamepad: Option<xid::Gamepad>,
    reset_frames: u8,
    done_delay: u8,
    /// Virtual time of the last frame start, in 100 ns.
    frame_time: Option<u64>,
}

impl Default for Ohci {
    fn default() -> Self {
        Self::new()
    }
}

impl Ohci {
    pub fn new() -> Self {
        Self {
            control: 0,
            command_status: 0,
            interrupt_status: 0,
            interrupt_enable: 0,
            hcca: 0,
            control_head: 0,
            control_current: 0,
            bulk_head: 0,
            bulk_current: 0,
            done_head: 0,
            fm_interval: 0x2edf,
            fm_number: 0,
            periodic_start: 0,
            ls_threshold: 0x628,
            // Four ports, no power switching (always powered), no overcurrent
            // protection reported, 2 ms power-on to power-good.
            descriptor_a: PORTS as u32 | (1 << 9) | (1 << 12) | (1 << 24),
            descriptor_b: 0,
            rh_status: 0,
            ports: [PPS; PORTS],
            gamepad: None,
            reset_frames: 0,
            done_delay: 7,
            frame_time: None,
        }
    }

    /// Plug a controller into front port 1, update its input or unplug it.
    pub fn set_pad(&mut self, pad: Option<Pad>) {
        if self.gamepad.is_some() != pad.is_some() {
            self.ports[PAD_PORT] = PPS | CSC | if pad.is_some() { CCS } else { 0 };
            self.interrupt_status |= RHSC;
            self.reset_frames = 0;
        }
        match pad {
            Some(input) => self.gamepad.get_or_insert_with(Default::default).input = input,
            None => self.gamepad = None,
        }
    }

    /// Left and right motor strengths from the latest XID output report.
    pub fn rumble(&self) -> [u16; 2] {
        self.gamepad.as_ref().map_or([0; 2], |pad| pad.rumble)
    }

    /// Number of XID input reports delivered since attachment.
    pub fn pad_reports(&self) -> u64 {
        self.gamepad.as_ref().map_or(0, |pad| pad.reports)
    }

    /// Next USB frame that can produce an interrupt while the CPU is idle.
    pub fn next_event(&self) -> Option<u64> {
        if self.functional_state() != OPERATIONAL || self.interrupt_enable & MIE == 0 {
            return None;
        }
        let pending = self.interrupt_enable & SF != 0
            || self.interrupt_enable & RHSC != 0 && self.reset_frames != 0
            || self.interrupt_enable & WDH != 0
                && (self.done_delay < 7
                    || self.command_status & 6 != 0
                    || self.control & (1 << 2) != 0 && self.gamepad.is_some());
        pending.then(|| self.frame_time.unwrap_or(0) + FRAME_100NS)
    }

    pub fn contains_address(address: u32) -> bool {
        (MMIO_BASE..MMIO_BASE + MMIO_SIZE).contains(&address)
    }

    pub fn functional_state(&self) -> u32 {
        (self.control >> 6) & 3
    }

    /// The interrupt line: an enabled status bit with the master enable.
    pub fn irq(&self) -> bool {
        self.interrupt_enable & MIE != 0
            && self.interrupt_status & self.interrupt_enable & INTERRUPTS != 0
    }

    pub fn frame_number(&self) -> u32 {
        self.fm_number
    }

    pub fn read32(&self, address: u32) -> Result<u32, Error> {
        let offset = address - MMIO_BASE;
        Ok(match offset {
            reg::REVISION => 0x10,
            reg::CONTROL => self.control,
            reg::COMMAND_STATUS => self.command_status,
            reg::INTERRUPT_STATUS => self.interrupt_status,
            reg::INTERRUPT_ENABLE | reg::INTERRUPT_DISABLE => self.interrupt_enable,
            reg::HCCA => self.hcca,
            reg::PERIOD_CURRENT_ED => 0,
            reg::CONTROL_HEAD_ED => self.control_head,
            reg::CONTROL_CURRENT_ED => self.control_current,
            reg::BULK_HEAD_ED => self.bulk_head,
            reg::BULK_CURRENT_ED => self.bulk_current,
            reg::DONE_HEAD => self.done_head,
            reg::FM_INTERVAL => self.fm_interval,
            // FrameRemaining toggle follows FrameIntervalToggle; a full frame.
            reg::FM_REMAINING => (self.fm_interval & 0x3fff) | (self.fm_interval & (1 << 31)),
            reg::FM_NUMBER => self.fm_number,
            reg::PERIODIC_START => self.periodic_start,
            reg::LS_THRESHOLD => self.ls_threshold,
            reg::RH_DESCRIPTOR_A => self.descriptor_a,
            reg::RH_DESCRIPTOR_B => self.descriptor_b,
            reg::RH_STATUS => self.rh_status,
            _ if (reg::RH_PORT_STATUS..reg::RH_PORT_STATUS + 4 * PORTS as u32)
                .contains(&offset)
                && offset.is_multiple_of(4) =>
            {
                self.ports[((offset - reg::RH_PORT_STATUS) / 4) as usize]
            }
            _ => {
                return Err(Error::Register {
                    offset,
                    write: false,
                });
            }
        })
    }

    pub fn write32(&mut self, address: u32, value: u32) -> Result<(), Error> {
        let offset = address - MMIO_BASE;
        match offset {
            reg::CONTROL => {
                let previous = self.functional_state();
                self.control = value & 0x7ff;
                if self.functional_state() != OPERATIONAL {
                    self.frame_time = None;
                } else if previous != OPERATIONAL {
                    // The first frame starts on the next time update.
                    self.frame_time = None;
                }
            }
            reg::COMMAND_STATUS => {
                if value & 1 != 0 {
                    // HostControllerReset: registers to their defaults, the
                    // controller left in UsbSuspend; the bit clears at once.
                    let ports = self.ports;
                    let gamepad = self.gamepad.take();
                    let reset_frames = self.reset_frames;
                    *self = Self::new();
                    self.gamepad = gamepad;
                    self.reset_frames = reset_frames;
                    if ports.iter().any(|port| port & PORT_CHANGES != 0) {
                        self.interrupt_status |= RHSC;
                    }
                    self.ports = ports;
                    self.control = SUSPEND << 6;
                }
                // CLF, BLF and OCR set; SOC is read-only.
                self.command_status |= value & 0xe;
            }
            reg::INTERRUPT_STATUS => self.interrupt_status &= !(value & INTERRUPTS),
            reg::INTERRUPT_ENABLE => self.interrupt_enable |= value & (INTERRUPTS | MIE),
            reg::INTERRUPT_DISABLE => self.interrupt_enable &= !(value & (INTERRUPTS | MIE)),
            reg::HCCA => self.hcca = value & !0xff,
            reg::CONTROL_HEAD_ED => self.control_head = value & !0xf,
            reg::CONTROL_CURRENT_ED => self.control_current = value & !0xf,
            reg::BULK_HEAD_ED => self.bulk_head = value & !0xf,
            reg::BULK_CURRENT_ED => self.bulk_current = value & !0xf,
            reg::FM_INTERVAL => self.fm_interval = value & 0xffff_3fff,
            reg::PERIODIC_START => self.periodic_start = value & 0x3fff,
            reg::LS_THRESHOLD => self.ls_threshold = value & 0xfff,
            reg::RH_DESCRIPTOR_A => {
                // NPS, NOCP, OCPM, PSM and POTPGT are writable; NDP is not.
                self.descriptor_a = (self.descriptor_a & 0xff) | (value & 0xff00_1f00);
            }
            reg::RH_DESCRIPTOR_B => self.descriptor_b = value,
            reg::RH_STATUS => {
                // DRWE set / CRWE clear; OCIC write-one-to-clear; LPS/LPSC
                // switch global power, which these ports do not have.
                if value & (1 << 15) != 0 {
                    self.rh_status |= 1 << 15;
                }
                if value & (1 << 31) != 0 {
                    self.rh_status &= !(1 << 15);
                }
                self.rh_status &= !(value & (1 << 17));
            }
            _ if (reg::RH_PORT_STATUS..reg::RH_PORT_STATUS + 4 * PORTS as u32)
                .contains(&offset)
                && offset.is_multiple_of(4) =>
            {
                let index = ((offset - reg::RH_PORT_STATUS) / 4) as usize;
                let port = &mut self.ports[index];
                *port &= !(value & PORT_CHANGES);
                // SetPortEnable, SetPortSuspend and SetPortReset on a port with
                // nothing connected set ConnectStatusChange instead (7.4.4).
                if value & 0b10110 != 0 && *port & CCS == 0 {
                    *port |= CSC;
                    self.interrupt_status |= RHSC;
                } else if *port & CCS != 0 {
                    if value & 1 != 0 {
                        *port &= !(PES | PSS);
                    }
                    if value & PES != 0 {
                        *port |= PES;
                    }
                    if value & PSS != 0 && *port & PES != 0 {
                        *port |= PSS;
                    }
                    if value & 8 != 0 && *port & PSS != 0 {
                        *port = (*port & !PSS) | (PSS << 16);
                        self.interrupt_status |= RHSC;
                    }
                    if value & PRS != 0 {
                        *port = (*port & !(PES | PSS)) | PRS;
                        self.reset_frames = 10;
                        if let Some(pad) = &mut self.gamepad {
                            pad.reset();
                        }
                    }
                }
            }
            reg::REVISION
            | reg::PERIOD_CURRENT_ED
            | reg::DONE_HEAD
            | reg::FM_REMAINING
            | reg::FM_NUMBER => {}
            _ => {
                return Err(Error::Register {
                    offset,
                    write: true,
                });
            }
        }
        Ok(())
    }

    /// Runs the frames virtual time has reached: each advances the frame
    /// number, writes it to the HCCA and signals Start of Frame, then walks
    /// the periodic, control and bulk lists.
    pub fn advance(&mut self, now_100ns: u64, ram: &mut impl Ram) -> Result<(), Error> {
        if self.functional_state() != OPERATIONAL {
            return Ok(());
        }
        let Some(mut last) = self.frame_time else {
            self.frame_time = Some(now_100ns);
            return self.start_frame(ram);
        };
        // At most a second's worth of frames per update.
        let mut frames = 0;
        while now_100ns >= last + FRAME_100NS && frames < 1000 {
            last += FRAME_100NS;
            frames += 1;
            self.start_frame(ram)?;
        }
        self.frame_time = Some(if frames == 1000 { now_100ns } else { last });
        Ok(())
    }

    fn start_frame(&mut self, ram: &mut impl Ram) -> Result<(), Error> {
        let previous = self.fm_number;
        self.fm_number = (self.fm_number + 1) & 0xffff;
        if (previous ^ self.fm_number) & 0x8000 != 0 {
            self.interrupt_status |= FNO;
        }
        if self.hcca != 0 {
            ram.write16(self.hcca + 0x80, self.fm_number as u16)?;
            ram.write16(self.hcca + 0x82, 0)?;
        }
        self.interrupt_status |= SF;
        if self.reset_frames != 0 {
            self.reset_frames -= 1;
            if self.reset_frames == 0 {
                let port = &mut self.ports[PAD_PORT];
                *port = (*port & !PRS) | PES | PRSC;
                self.interrupt_status |= RHSC;
            }
        }
        if let Some(pad) = &mut self.gamepad {
            pad.tick();
        }
        // The HCCA interrupt table selects periodic endpoints for this frame.
        if self.control & (1 << 2) != 0 && self.hcca != 0 {
            let head = ram.read32(self.hcca + 4 * (self.fm_number & 31))?;
            self.walk(head & !0xf, true, ram)?;
        }
        if self.control & (1 << 4) != 0 && self.command_status & 2 != 0 {
            if !self.walk(self.control_head, false, ram)? {
                self.command_status &= !2;
            }
        }
        if self.control & (1 << 5) != 0 && self.command_status & 4 != 0 {
            if !self.walk(self.bulk_head, false, ram)? {
                self.command_status &= !4;
            }
        }
        // OpenHCI 6.4.5: never overwrite the driver's unacknowledged done list.
        if self.done_delay == 0 && self.interrupt_status & WDH == 0 && self.hcca != 0 {
            let other = self.interrupt_status & self.interrupt_enable & INTERRUPTS != 0;
            ram.write32(self.hcca + 0x84, self.done_head | u32::from(other))?;
            self.interrupt_status |= WDH;
            self.done_head = 0;
            self.done_delay = 7;
        } else if (1..7).contains(&self.done_delay) {
            self.done_delay -= 1;
        }
        Ok(())
    }

    /// One packet per periodic endpoint. Control transfers can span several
    /// packets and TDs in a frame. NAK leaves the TD queued for a later poll.
    fn walk(&mut self, mut ed: u32, periodic: bool, ram: &mut impl Ram) -> Result<bool, Error> {
        let mut pending = false;
        for _ in 0..256 {
            if ed == 0 {
                return Ok(pending);
            }
            let flags = ram.read32(ed)?;
            let tail = ram.read32(ed + 4)? & !0xf;
            let mut head = ram.read32(ed + 8)?;
            let mut count = 0;
            while flags & (1 << 14) == 0 && head & 1 == 0 && head & !0xf != tail {
                if count == 256 || flags & (1 << 15) != 0 || head & !0xf == 0 {
                    return Err(Error::Transfer { ed });
                }
                count += 1;
                if !self.transfer(ed, flags, head, ram)? {
                    pending = true;
                    break;
                }
                if periodic {
                    break;
                }
                head = ram.read32(ed + 8)?;
            }
            ed = ram.read32(ed + 12)? & !0xf;
        }
        Err(Error::Transfer { ed })
    }

    /// Process one packet of a general TD (OpenHCI 4.3). HeadP's carry
    /// survives TD boundaries unless the new TD supplies an explicit toggle.
    fn transfer(
        &mut self,
        ed: u32,
        flags: u32,
        head: u32,
        ram: &mut impl Ram,
    ) -> Result<bool, Error> {
        use xid::Direction;
        let td = head & !0xf;
        let ctrl = ram.read32(td)?;
        let mut cbp = ram.read32(td + 4)?;
        let next = ram.read32(td + 8)? & !0xf;
        let end = ram.read32(td + 12)?;
        let mps = ((flags >> 16) & 0x7ff) as usize;
        if !(1..=64).contains(&mps) {
            return Err(Error::Transfer { ed });
        }
        let direction = match (flags >> 11) & 3 {
            1 => Direction::Out,
            2 => Direction::In,
            _ => match (ctrl >> 19) & 3 {
                0 => Direction::Setup,
                1 => Direction::Out,
                2 => Direction::In,
                _ => return Err(Error::Transfer { ed }),
            },
        };
        // A general TD names at most two, possibly discontiguous, pages.
        let remaining = if cbp == 0 {
            0
        } else if cbp >> 12 != end >> 12 {
            4096 - (cbp & 4095) + (end & 4095) + 1
        } else if cbp <= end {
            end - cbp + 1
        } else {
            return Err(Error::Transfer { ed });
        } as usize;
        let advance = |addr: u32| {
            if addr & 4095 == 4095 {
                end & !4095
            } else {
                addr + 1
            }
        };
        let mut buf = [0; 64];
        let packet = &mut buf[..mps.min(remaining)];
        if direction != Direction::In {
            let mut addr = cbp;
            for byte in packet.iter_mut() {
                *byte = ram.read8(addr)?;
                addr = advance(addr);
            }
        }
        let address = (flags & 127) as u8;
        let endpoint = ((flags >> 7) & 15) as u8;
        let enabled = self.ports[PAD_PORT] & (PES | PRS | PSS) == PES;
        let result = self
            .gamepad
            .as_mut()
            .filter(|_| enabled)
            .ok_or(xid::Error::NoDevice)
            .and_then(|pad| pad.packet(address, endpoint, direction, packet));

        let mut carry = head & 2;
        let mut updated = ctrl & 0x03ff_ffff;
        let cc = match result {
            Err(xid::Error::Nak) => return Ok(false),
            Err(xid::Error::Stall) => 4,
            Err(xid::Error::NoDevice) => {
                let errors = ((ctrl >> 26) & 3) + 1;
                if errors < 3 {
                    ram.write32(td, updated | (errors << 26) | (5 << 28))?;
                    return Ok(false);
                }
                updated |= 3 << 26;
                5
            }
            Err(xid::Error::Overrun) => 8,
            Ok(count) => {
                for &byte in &packet[..count] {
                    if direction == Direction::In {
                        ram.write8(cbp, byte)?;
                    }
                    cbp = advance(cbp);
                }
                carry = if ctrl & (1 << 25) != 0 {
                    (ctrl >> 23) & 2
                } else {
                    carry
                } ^ 2;
                updated = (ctrl & 0x00ff_ffff) | ((carry | 4) << 23);
                if count == remaining {
                    cbp = 0;
                }
                ram.write32(td + 4, cbp)?;
                if cbp != 0 && count == mps {
                    ram.write32(td, updated)?;
                    ram.write32(ed + 8, td | carry)?;
                    return Ok(true);
                }
                if cbp != 0 && ctrl & (1 << 18) == 0 {
                    9
                } else {
                    0
                }
            }
        };
        // Retire to the front of the done queue and halt the ED on error.
        ram.write32(td, updated | (cc << 28))?;
        ram.write32(td + 8, self.done_head)?;
        ram.write32(ed + 8, next | carry | u32::from(cc != 0))?;
        self.done_head = td;
        // An error must reach the driver even if this intermediate TD
        // specified no interrupt (e.g. short configuration descriptor).
        self.done_delay = if cc == 0 {
            self.done_delay.min(((ctrl >> 21) & 7) as u8)
        } else {
            0
        };
        Ok(true)
    }
}
