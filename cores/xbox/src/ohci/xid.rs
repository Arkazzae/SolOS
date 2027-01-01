//! A full-speed Xbox gamepad and its three-port USB hub. The XID device
//! occupies downstream port 1. Both accessory slots are empty.
//! Wire layout and device descriptors: xboxdevwiki.net/Xbox_Input_Devices
//! (23-0819B). Hub class requests follow USB 1.1 chapter 11.

use super::{CCS, CSC, PES, PPS, PRS, PRSC, PSS};

/// Xbox digital buttons, pressures and signed thumbstick coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pad {
    /// Bits 0..7: up, down, left, right, Start, Back, left and right stick clicks.
    pub buttons: u16,
    /// A, B, X, Y, black, white, left trigger, right trigger.
    pub analog: [u8; 8],
    /// X positive right, Y positive up.
    pub left: [i16; 2],
    pub right: [i16; 2],
}

impl Pad {
    fn report(self) -> [u8; 20] {
        let mut data = [0; 20];
        data[1] = 20;
        data[2] = self.buttons as u8;
        data[4..12].copy_from_slice(&self.analog);
        for (pair, axis) in data[12..]
            .chunks_exact_mut(2)
            .zip(self.left.into_iter().chain(self.right))
        {
            pair.copy_from_slice(&axis.to_le_bytes());
        }
        data
    }
}

const HUB_DEVICE: &[u8] = &[
    18, 1, 0x10, 1, 9, 0, 0, 8, 0x5e, 4, 0x21, 2, 0, 1, 0, 0, 0, 1,
];
const HUB_CONFIG: &[u8] = &[
    9, 2, 25, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 1, 9, 0, 0, 0, 7, 5, 0x81, 3, 1, 0, 12,
];
// Compound, no power switching or overcurrent protection, port 1 captive.
const HUB_DESCRIPTOR: &[u8] = &[9, 0x29, 3, 0x16, 0, 1, 0, 2, 0xff];
const DEVICE: &[u8] = &[18, 1, 0x10, 1, 0, 0, 0, 64, 0x5e, 4, 2, 2, 0, 1, 0, 0, 0, 1];
const CONFIG: &[u8] = &[
    9, 2, 32, 0, 1, 1, 0, 0x80, 50, 9, 4, 0, 0, 2, 0x58, 0x42, 0, 0, 7, 5, 0x82, 3, 32, 0, 4, 7, 5,
    0x02, 3, 32, 0, 4,
];
const XID: &[u8] = &[
    16, 0x42, 0, 1, 1, 1, 20, 6, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    Setup,
    Out,
    In,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Error {
    Stall,
    Nak,
    NoDevice,
    Overrun,
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
enum Control {
    #[default]
    Idle,
    Read {
        remaining: Vec<u8>,
        input_report: bool,
    },
    Rumble,
    Status,
    Address(u8),
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Function {
    address: u8,
    configured: bool,
    control: Control,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Gamepad {
    pub input: Pad,
    pub rumble: [u16; 2],
    pub reports: u64,
    sent: Option<Pad>,
    hub: Function,
    xid: Function,
    port: u32,
    reset_frames: u8,
}

impl Default for Gamepad {
    fn default() -> Self {
        Self {
            input: Pad::default(),
            rumble: [0; 2],
            reports: 0,
            sent: None,
            hub: Function::default(),
            xid: Function::default(),
            port: PPS | CCS | CSC,
            reset_frames: 0,
        }
    }
}

impl Gamepad {
    pub fn reset(&mut self) {
        *self = Self {
            input: self.input,
            reports: self.reports,
            ..Self::default()
        };
    }

    pub fn tick(&mut self) {
        if self.reset_frames > 0 {
            self.reset_frames -= 1;
            if self.reset_frames == 0 {
                self.port = (self.port & !PRS) | PES | PRSC;
            }
        }
    }

    fn set_rumble(&mut self, data: &[u8]) -> Result<()> {
        let &[0, 6, a, b, c, d] = data else {
            return Err(Error::Stall);
        };
        self.rumble = [u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d])];
        Ok(())
    }

    pub fn packet(
        &mut self,
        address: u8,
        endpoint: u8,
        direction: Direction,
        data: &mut [u8],
    ) -> Result<usize> {
        let hub = address == self.hub.address;
        if !hub && (self.port & (PES | PSS | PRS) != PES || address != self.xid.address) {
            return Err(Error::NoDevice);
        }
        let function = if hub { &mut self.hub } else { &mut self.xid };
        if endpoint == 0 {
            return match direction {
                Direction::Setup => {
                    function.control = Control::Idle;
                    let control = self.setup(hub, data)?;
                    (if hub { &mut self.hub } else { &mut self.xid }).control = control;
                    Ok(data.len())
                }
                Direction::In => match &mut function.control {
                    Control::Address(address) => {
                        // The status packet still uses the old address.
                        function.address = *address;
                        function.control = Control::Idle;
                        Ok(0)
                    }
                    Control::Status => {
                        function.control = Control::Idle;
                        Ok(0)
                    }
                    Control::Read {
                        remaining,
                        input_report,
                    } => {
                        let count = data.len().min(remaining.len());
                        data[..count].copy_from_slice(&remaining[..count]);
                        remaining.drain(..count);
                        if *input_report && remaining.is_empty() && count != 0 {
                            self.reports += 1;
                        }
                        Ok(count)
                    }
                    _ => Err(Error::Stall),
                },
                Direction::Out => match function.control {
                    Control::Read { .. } if data.is_empty() => {
                        function.control = Control::Idle;
                        Ok(0)
                    }
                    Control::Rumble => {
                        self.set_rumble(data)?;
                        self.xid.control = Control::Status;
                        Ok(data.len())
                    }
                    _ => Err(Error::Stall),
                },
            };
        }
        if !function.configured {
            return Err(Error::Stall);
        }
        match (hub, endpoint, direction) {
            (true, 1, Direction::In) => {
                if self.port >> 16 == 0 {
                    return Err(Error::Nak);
                }
                *data.first_mut().ok_or(Error::Overrun)? = 2;
                Ok(1)
            }
            (false, 2, Direction::In) => {
                if self.sent == Some(self.input) {
                    return Err(Error::Nak);
                }
                data.get_mut(..20)
                    .ok_or(Error::Overrun)?
                    .copy_from_slice(&self.input.report());
                self.sent = Some(self.input);
                self.reports += 1;
                Ok(20)
            }
            (false, 2, Direction::Out) => {
                self.set_rumble(data)?;
                Ok(data.len())
            }
            _ => Err(Error::Stall),
        }
    }

    fn setup(&mut self, hub: bool, packet: &[u8]) -> Result<Control> {
        let &[kind, request, a, b, c, d, e, f] = packet else {
            return Err(Error::Stall);
        };
        let value = u16::from_le_bytes([a, b]);
        let index = u16::from_le_bytes([c, d]);
        let length = usize::from(u16::from_le_bytes([e, f]));
        let function = if hub { &mut self.hub } else { &mut self.xid };
        let read = |bytes: &[u8]| {
            Ok(Control::Read {
                remaining: bytes[..length.min(bytes.len())].to_vec(),
                input_report: !hub && kind == 0xa1 && request == 1,
            })
        };
        match (kind, request, value, index) {
            (0x80, 6, 0x100, 0) => read(if hub { HUB_DEVICE } else { DEVICE }),
            (0x80, 6, 0x200, 0) => read(if hub { HUB_CONFIG } else { CONFIG }),
            (0x80..=0x82, 0, 0, _) => read(&[0, 0]),
            (0, 5, 0..=127, 0) if length == 0 => Ok(Control::Address(value as u8)),
            (0, 9, 0..=1, 0) if length == 0 => {
                function.configured = value == 1;
                if !hub {
                    self.sent = None;
                }
                Ok(Control::Status)
            }
            (0x80, 8, 0, 0) => read(&[u8::from(function.configured)]),
            (0x81, 10, 0, 0) => read(&[0]),
            (1, 11, 0, 0) if length == 0 => Ok(Control::Status),
            (0xa0, 6, 0x2900, 0) if hub => read(HUB_DESCRIPTOR),
            (0xa0, 0, 0, 0) if hub => read(&[0; 4]),
            (0xa3, 0, 0, 1..=3) if hub => {
                read(&(if index == 1 { self.port } else { PPS }).to_le_bytes())
            }
            (0x23, 1 | 3, _, 1..=3) if hub && length == 0 => {
                match (request, value) {
                    (1 | 3, 8) => {} // Always powered.
                    (1, 16..=20) => {
                        if index == 1 {
                            self.port &= !(1 << value);
                        }
                    }
                    (1, 1) if index == 1 => self.port &= !PES,
                    (3, 2) if index == 1 => self.port |= PSS,
                    (1, 2) if index == 1 => self.port &= !PSS,
                    (3, 4) if index == 1 => {
                        self.port = (self.port & !(PES | PSS)) | PRS;
                        self.reset_frames = 10;
                        self.xid = Function::default();
                        self.sent = None;
                        self.rumble = [0; 2];
                    }
                    _ => return Err(Error::Stall),
                }
                Ok(Control::Status)
            }
            (0xc1, 6, 0x4200, 0) if !hub => read(XID),
            (0xc1, 1, 0x100, 0) if !hub => {
                let mut caps = [0xff; 20];
                caps[..4].copy_from_slice(&[0, 20, 0xff, 0]);
                read(&caps)
            }
            (0xc1, 1, 0x200, 0) if !hub => read(&[0, 6, 0xff, 0xff, 0xff, 0xff]),
            (0xa1, 1, 0x100, 0) if !hub && length <= 20 => read(&self.input.report()),
            (0x21, 9, 0x200, 0) if !hub && length == 6 => Ok(Control::Rumble),
            _ => Err(Error::Stall),
        }
    }
}
