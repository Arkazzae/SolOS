//! Cartridge and application handoff. The MARS header contains SDRAM offsets
//! for the transfer, then absolute SH-2 addresses for the entry points and VBRs.
use savestate::state;
use std::sync::Arc;

pub const SDRAM: usize = 0x40000;

#[derive(Clone)]
pub struct Cart {
    pub image: Arc<[u8]>,
    pub id: u64,
    pub version: u8,
    pub ram: Vec<u8>,
    start: u32,
    stride: u32,
    pub control: u8,
}

state!(Cart { ram, control });

pub fn fingerprint(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

impl Cart {
    pub fn parse(image: &[u8]) -> Result<Self, String> {
        if !(0x802..=0x400000).contains(&image.len())
            || image.len() & 1 != 0
            || (!image[0x100..0x110].windows(3).any(|s| s == b"32X")
                && &image[0x3c0..0x3c4] != b"MARS")
        {
            return Err("expected a raw 32X cartridge up to 4 MiB".into());
        }
        let long = |i| u32::from_be_bytes(image[i..i + 4].try_into().unwrap());
        let src = long(0x3d4);
        let dst = long(0x3d8);
        let len = long(0x3dc);
        if (src | dst | len) & 3 != 0
            || src.saturating_add(len) > image.len() as u32
            || dst.saturating_add(len) > SDRAM as u32
        {
            return Err("invalid 32X ROM to SDRAM transfer".into());
        }
        for i in [0x3e0, 0x3e4] {
            let pc = long(i);
            let phys = pc & !0x20000000;
            let in_rom = phys.wrapping_sub(0x02000000) < image.len() as u32;
            let in_ram = phys.wrapping_sub(0x06000000) < SDRAM as u32;
            if pc & 1 != 0 || !(in_ram || in_rom) || long(i + 8) & 3 != 0 {
                return Err("invalid 32X SH-2 entry or vector address".into());
            }
        }
        let (start, stride, size) = if &image[0x1b0..0x1b2] == b"RA" {
            let (start, end) = (long(0x1b4), long(0x1b8));
            if start >= end || end >= 0x400000 {
                return Err("expected parallel 32X save RAM".into());
            }
            let stride = if start & 1 == end & 1 { 2 } else { 1 };
            let size = (end - start) / stride + 1;
            if size > 0x20000 {
                return Err("32X save RAM exceeds 128 KiB".into());
            }
            (start, stride, size as usize)
        } else {
            (0, 1, 0)
        };
        let codes = &image[0x1f0..0x200];
        let version = if codes.contains(&b'U') || codes.contains(&b'F') || codes.contains(&b'4') {
            0x80
        } else if codes.contains(&b'E') || codes.contains(&b'8') {
            0xc0
        } else if codes.contains(&b'J') || codes.contains(&b'1') {
            0
        } else {
            0x80
        };
        Ok(Self {
            id: fingerprint(image),
            image: image.into(),
            version,
            start,
            stride,
            ram: vec![0xff; size],
            control: u8::from(size != 0 && start as usize >= image.len()),
        })
    }

    pub fn pal(&self) -> bool {
        self.version == 0xc0
    }

    pub fn long(&self, at: usize) -> u32 {
        u32::from_be_bytes(self.image[at..at + 4].try_into().unwrap())
    }

    pub fn copy_program(&self, sdram: &mut [u8]) {
        let src = self.long(0x3d4) as usize;
        let dst = self.long(0x3d8) as usize;
        let len = self.long(0x3dc) as usize;
        sdram[dst..dst + len].copy_from_slice(&self.image[src..src + len]);
    }

    fn ram_index(&self, addr: u32) -> Option<usize> {
        let offset = addr.wrapping_sub(self.start);
        let i = (offset / self.stride) as usize;
        (self.control & 1 != 0 && offset.is_multiple_of(self.stride) && i < self.ram.len())
            .then_some(i)
    }

    pub fn read(&self, addr: u32) -> u8 {
        if let Some(i) = self.ram_index(addr) {
            self.ram[i]
        } else {
            self.image.get(addr as usize).copied().unwrap_or(0xff)
        }
    }

    pub fn write(&mut self, addr: u32, data: u8) {
        if self.control & 2 == 0
            && let Some(i) = self.ram_index(addr)
        {
            self.ram[i] = data;
        }
    }
}
