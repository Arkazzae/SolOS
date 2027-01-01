//! The CPU's I/O port space: the devices the title reaches with IN/OUT.
//!
//! So far the MCPX's ACPI GPIO block at 0x80c0 (PMBASE 0x8000 + 0xc0, 26
//! byte registers, xemu's acpi_xbox.c layout): pin 0 reads the TV encoder's
//! field signal in bit 5, which alternates with each refresh of the 60 Hz
//! picture in virtual time (its interlaced field), and register 0x16 selects the aspect
//! ratio (5 is widescreen). Written values are kept; other pins read 0. Any
//! other port stops the run with its number.

pub const GPIO_BASE: u16 = 0x80c0;
pub const GPIO_LEN: u16 = 26;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Port { port: u16, size: u32, write: bool },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Port { port, size, write } => write!(
                f,
                "I/O port {port:#06x} {}-bit {} is not implemented",
                size * 8,
                if *write { "write" } else { "read" }
            ),
        }
    }
}

impl std::error::Error for Error {}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Ports {
    gpio: [u8; GPIO_LEN as usize],
    now_100ns: u64,
}

impl Ports {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_time(&mut self, now_100ns: u64) {
        self.now_100ns = now_100ns;
    }

    /// The aspect ratio the title selected: widescreen when GPIO 0x16 is 5.
    pub fn widescreen(&self) -> bool {
        self.gpio[0x16] == 5
    }

    fn gpio(port: u16, size: u32) -> Option<usize> {
        let offset = port.checked_sub(GPIO_BASE)?;
        (size == 1 && offset < GPIO_LEN).then_some(usize::from(offset))
    }

    pub fn read(&mut self, port: u16, size: u32) -> Result<u32, Error> {
        match Self::gpio(port, size) {
            Some(0) => Ok(((crate::nv2a::refreshes(self.now_100ns) & 1) as u32) << 5),
            Some(_) => Ok(0),
            None => Err(Error::Port {
                port,
                size,
                write: false,
            }),
        }
    }

    pub fn write(&mut self, port: u16, size: u32, value: u32) -> Result<(), Error> {
        match Self::gpio(port, size) {
            Some(offset) => {
                self.gpio[offset] = value as u8;
                Ok(())
            }
            None => Err(Error::Port {
                port,
                size,
                write: true,
            }),
        }
    }
}
