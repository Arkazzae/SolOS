pub fn rom(program: &[u8]) -> Vec<u8> {
    let mut rom = vec![0; 0x8000];
    rom[..program.len()].copy_from_slice(program);
    rom[0x7fc0..0x7fd5].copy_from_slice(b"SOL SNES TEST        ");
    rom[0x7fd5] = 0x20;
    rom[0x7fd6] = 2;
    rom[0x7fd7] = 5;
    rom[0x7fd8] = 3;
    rom[0x7fdc..0x7fe0].copy_from_slice(&[0xcb, 0xed, 0x34, 0x12]);
    rom[0x7ffc..0x7ffe].copy_from_slice(&0x8000u16.to_le_bytes());
    rom
}

pub struct Program(pub Vec<u8>);
impl Program {
    pub fn new() -> Self {
        Self(vec![0x78, 0xd8])
    } // SEI, CLD
    pub fn write(&mut self, addr: u16, value: u8) {
        self.0
            .extend([0xa9, value, 0x8d, addr as u8, (addr >> 8) as u8]);
    }
    pub fn dma(&mut self, mode: u8, dest: u8, source: u16, count: u16) {
        for (addr, value) in [
            (0x4300, mode),
            (0x4301, dest),
            (0x4302, source as u8),
            (0x4303, (source >> 8) as u8),
            (0x4304, 0),
            (0x4305, count as u8),
            (0x4306, (count >> 8) as u8),
            (0x420b, 1),
        ] {
            self.write(addr, value);
        }
    }
}

/// A ROM that uploads a striped 4bpp tile and palette by DMA, displays BG1
/// in mode 1, then increments WRAM from a native NMI handler. This exercises
/// startup, REP/SEP, DMA, PPU ports, frame timing, WAI and RTI together.
pub fn display_rom() -> Vec<u8> {
    let mut p = Program::new();
    p.0.extend([0x18, 0xfb]); // CLC, XCE: native mode
    p.write(0x2100, 0x80);
    p.write(0x2115, 0x80);
    p.write(0x2116, 0);
    p.write(0x2117, 0);
    p.dma(1, 0x18, 0x9000, 32);
    p.write(0x2121, 0);
    p.dma(0, 0x22, 0x9040, 8);
    p.write(0x2105, 1);
    p.write(0x2107, 0x10); // map at byte $2000
    p.write(0x210b, 0);
    p.write(0x212c, 1);
    p.write(0x2100, 0x0f);
    p.write(0x4200, 0x81);
    p.0.extend([0xcb, 0x80, 0xfd]); // WAI / BRA WAI
    let mut rom = rom(&p.0);
    rom[0x100..0x105].copy_from_slice(&[0xe6, 0x00, 0xad, 0x10, 0x42]); // INC $00, LDA $4210
    rom[0x105] = 0x40; // RTI
    rom[0x7fea..0x7fec].copy_from_slice(&0x8100u16.to_le_bytes());
    // Alternating red and green columns; third palette entry stays unused.
    for y in 0..8 {
        rom[0x1000 + y * 2] = 0xaa;
        rom[0x1001 + y * 2] = 0x55;
    }
    rom[0x1040..0x1048].copy_from_slice(&[0, 0, 0x1f, 0, 0xe0, 3, 0, 0x7c]);
    rom
}

/// An original ROM that uploads an SPC program, a looping BRR waveform
/// and its directory through IPL, then lets the SPC configure the DSP.
pub fn sound_rom() -> Vec<u8> {
    let mut payload = Vec::new();
    for (reg, value) in [
        (0x6c, 0x20),
        (0x0c, 127),
        (0x1c, 127),
        (0, 127),
        (1, 96),
        (2, 0),
        (3, 0x10),
        (4, 0),
        (5, 0),
        (7, 127),
        (0x5d, 4),
        (0x4c, 1),
    ] {
        payload.extend([0x8f, reg, 0xf2, 0x8f, value, 0xf3]);
    }
    payload.extend([0x2f, 0xfe]); // SPC: BRA forever
    payload.resize(0x100, 0);
    payload.extend([0xc3, 0x77, 0x77, 0x99, 0x99, 0x77, 0x77, 0x99, 0x99]);
    payload.resize(0x200, 0);
    payload.extend([0, 3, 0, 3]);
    let mut program = Program::new();
    program.0.extend([0xad, 0x40, 0x21, 0xc9, 0xaa, 0xd0, 0xf9]); // wait for $AA
    program.write(0x2142, 0);
    program.write(0x2143, 2);
    program.write(0x2141, 1);
    program.write(0x2140, 0xcc);
    program.0.extend([0xcd, 0x40, 0x21, 0xd0, 0xfb]);
    for (index, &value) in payload.iter().enumerate() {
        program.write(0x2141, value);
        program.write(0x2140, index as u8);
        program.0.extend([0xcd, 0x40, 0x21, 0xd0, 0xfb]);
    }
    program.write(0x2142, 0);
    program.write(0x2143, 2);
    program.write(0x2141, 0);
    program.write(0x2140, ((payload.len() + 2) as u8) | 1);
    program.0.extend([0xcd, 0x40, 0x21, 0xd0, 0xfb, 0xdb]);
    rom(&program.0)
}

pub fn mode7_rom() -> Vec<u8> {
    let mut p = Program::new();
    p.write(0x2115, 0x80);
    p.write(0x2116, 0);
    p.write(0x2117, 0);
    p.dma(1, 0x18, 0x9000, 128);
    p.write(0x2121, 0);
    p.dma(0, 0x22, 0x9100, 6);
    p.write(0x2105, 7);
    for (reg, value) in [
        (0x211b, 0x0080u16),
        (0x211c, 0),
        (0x211d, 0),
        (0x211e, 0x0100),
    ] {
        p.write(reg, value as u8);
        p.write(reg, (value >> 8) as u8);
    }
    p.write(0x212c, 1);
    p.write(0x2100, 15);
    p.0.push(0xdb);
    let mut rom = rom(&p.0);
    for pixel in 0..64 {
        rom[0x1001 + pixel * 2] = if pixel % 2 == 0 { 1 } else { 2 };
    }
    rom[0x1100..0x1106].copy_from_slice(&[0, 0, 31, 0, 0xe0, 3]);
    rom
}

pub fn color_window_rom() -> Vec<u8> {
    let mut p = Program::new();
    for (a, v) in [
        (0x2121, 0),
        (0x2122, 31),
        (0x2122, 0),
        (0x2132, 0x9f),
        (0x2125, 0x20),
        (0x2126, 64),
        (0x2127, 191),
        (0x2130, 0x80),
        (0x2131, 0x60),
        (0x2100, 15),
    ] {
        p.write(a, v);
    }
    p.0.push(0xdb);
    rom(&p.0)
}

pub fn hires_rom(settings: u8) -> Vec<u8> {
    let mut p = Program::new();
    p.write(0x2115, 0x80);
    p.write(0x2116, 0);
    p.write(0x2117, 0);
    p.dma(1, 0x18, 0x9000, 64);
    p.write(0x2121, 0);
    p.dma(0, 0x22, 0x9100, 6);
    for (r, v) in [
        (0x2105, 5),
        (0x2107, 0x10),
        (0x212c, 1),
        (0x212d, 1),
        (0x2133, settings),
        (0x2100, 15),
    ] {
        p.write(r, v);
    }
    p.0.push(0xdb);
    let mut rom = rom(&p.0);
    for tile in 0..2 {
        for y in 0..8 {
            rom[0x1000 + tile * 32 + y * 2] = if y % 2 == 0 { 255 } else { 0 };
            rom[0x1001 + tile * 32 + y * 2] = if y % 2 == 0 { 0 } else { 255 };
        }
    }
    rom[0x1100..0x1106].copy_from_slice(&[0, 0, 31, 0, 0xe0, 3]);
    rom
}

/// An original S-DD1 cartridge: decompressed output goes straight to VRAM
/// through fixed-address DMA, then a second ordinary DMA uploads its palette.
pub fn sdd1_rom() -> Vec<u8> {
    let mut p = Program::new();
    for (reg, value) in [
        (0x2115, 0x80),
        (0x2116, 0),
        (0x2117, 0),
        (0x4800, 1),
        (0x4801, 1),
        (0x4300, 9),
        (0x4301, 0x18),
        (0x4302, 0),
        (0x4303, 0x90),
        (0x4304, 0xc0),
        (0x4305, 32),
        (0x4306, 0),
        (0x420b, 1),
    ] {
        p.write(reg, value);
    }
    p.write(0x2121, 0);
    p.dma(0, 0x22, 0x9200, 32);
    for (reg, value) in [(0x2105, 1), (0x2107, 0x10), (0x212c, 1), (0x2100, 15)] {
        p.write(reg, value);
    }
    p.0.push(0xdb);
    let mut image = rom(&p.0);
    image.resize(0x20000, 0);
    image[0x7fd5] = 0x32;
    image[0x7fd6] = 0x45;
    image[0x7fd7] = 7;
    let mut seed = 0x4c91_a72du32;
    for byte in &mut image[0x9000..0x9100] {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        *byte = (seed >> 24) as u8;
    }
    image[0x9000] &= 15;
    for color in 0..16u16 {
        image[0x1200 + color as usize * 2..0x1202 + color as usize * 2]
            .copy_from_slice(&color.to_le_bytes());
    }
    image
}
