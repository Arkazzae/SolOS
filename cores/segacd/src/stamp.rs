//! Rotation and scaling in unified Word RAM. A trace vector supplies a
//! new starting point and signed pixel step for each destination line.
use savestate::state;

#[derive(Clone, Default)]
pub struct Stamp {
    regs: [u16; 8],
    line: u16,
    clocks: u32,
    busy: bool,
}

state!(Stamp {
    regs,
    line,
    clocks,
    busy
});

const MASK: usize = 0x3ffff;
const FIELDS: [u16; 8] = [7, 0xffe0, 31, 0xfff8, 63, 511, 255, 0xfffe];

fn word(ram: &[u8], addr: usize) -> usize {
    u16::from_be_bytes([ram[addr & MASK], ram[(addr + 1) & MASK]]) as usize
}

// Both the stamp and image buffer use the VDP's column order of tiles.
fn packed(x: usize, y: usize, height: usize) -> usize {
    (x / 8) * height * 4 + y * 4 + (x & 7) / 2
}

pub fn plot(byte: &mut u8, right: bool, dot: u8, mode: u8) {
    let shift = if right { 0 } else { 4 };
    let old = (*byte >> shift) & 15;
    match (mode >> 3) & 3 {
        1 if old != 0 => return,
        2 if dot == 0 => return,
        _ => {}
    }
    *byte = (*byte & !(15 << shift)) | (dot << shift);
}

impl Stamp {
    pub fn valid(&self) -> bool {
        self.line <= 255
            && self.clocks < 2048
            && self.regs.iter().zip(FIELDS).all(|(&v, m)| v & !m == 0)
            && (!self.busy || self.regs[6] > 0)
    }

    pub fn read(&self, addr: usize) -> u8 {
        if addr == 0 {
            return u8::from(self.busy) << 7;
        }
        self.regs[addr / 2].to_be_bytes()[addr & 1]
    }

    pub fn write(&mut self, addr: usize, v: u8) {
        let reg = addr / 2;
        let mut bytes = self.regs[reg].to_be_bytes();
        bytes[addr & 1] = v;
        self.regs[reg] = u16::from_be_bytes(bytes) & FIELDS[reg];
        if reg == 6 && self.regs[6] == 0 {
            self.busy = false;
        }
        if addr == 15 {
            self.line = 0;
            self.clocks = 0;
            self.busy = self.regs[6] != 0;
        }
    }

    fn pixel(&self, ram: &[u8], x: usize, y: usize) -> u8 {
        let flags = self.regs[0];
        let size = if flags & 2 != 0 { 32 } else { 16 };
        let extent = if flags & 4 != 0 { 4096 } else { 256 };
        if flags & 1 == 0 && (x >= extent || y >= extent) {
            return 0;
        }
        let stride = extent / size;
        let index = ((y / size) % stride) * stride + (x / size) % stride;
        let map = (self.regs[1] as usize * 4) & !(stride * stride * 2 - 1);
        let entry = word(ram, map + index * 2);
        let id = entry & if size == 32 { 0x7fc } else { 0x7ff };
        if id == 0 {
            return 0;
        }
        let (x, y) = (x % size, y % size);
        let last = size - 1;
        let (x, y) = match (entry >> 13) & 3 {
            0 => (x, y),
            1 => (last - y, x),
            2 => (last - x, last - y),
            _ => (y, last - x),
        };
        let x = if entry & 0x8000 != 0 { last - x } else { x };
        let byte = ram[id * 128 + packed(x, y, size)];
        if x & 1 == 0 { byte >> 4 } else { byte & 15 }
    }

    fn draw(&self, ram: &mut [u8], mode: u8) {
        let trace = self.regs[7] as usize * 4 + self.line as usize * 8;
        let mut x = (word(ram, trace) as i32) << 8;
        let mut y = (word(ram, trace + 2) as i32) << 8;
        let dx = word(ram, trace + 4) as i16 as i32;
        let dy = word(ram, trace + 6) as i16 as i32;
        let height = (self.regs[2] as usize + 1) * 8;
        let left = self.regs[4] as usize & 7;
        let row = (self.regs[4] as usize >> 3) + self.line as usize;
        for col in left..left + self.regs[5] as usize {
            let dot = self.pixel(ram, (x as usize >> 11) & 8191, (y as usize >> 11) & 8191);
            let dst = (self.regs[3] as usize * 4 + packed(col, row, height)) & MASK;
            plot(&mut ram[dst], col & 1 != 0, dot, mode);
            x += dx;
            y += dy;
        }
    }

    pub fn advance(&mut self, ram: &mut [u8], mode: u8, cycles: u32) -> bool {
        if !self.busy || mode & 5 != 0 {
            return false;
        }
        self.clocks += cycles;
        // Approximate setup and pixel cost. Budgeting by row also bounds
        // repeated trace-register writes from a malfunctioning guest.
        let cost = 16 + u32::from(self.regs[5]) * 2;
        while self.clocks >= cost {
            self.clocks -= cost;
            self.draw(ram, mode);
            self.line = (self.line + 1) & 255;
            self.regs[6] -= 1;
            if self.regs[6] == 0 {
                self.busy = false;
                self.clocks = 0;
                return true;
            }
        }
        false
    }
}
