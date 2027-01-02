use crate::memory::{LINEAR, Memory, VRAM};
use nds::cpu::Bus;
use savestate::state;

#[derive(Default)]
pub struct Gsp {
    pub shared: u32,
    pub event: u32,
    pub black: bool,
    screens: [Screen; 2],
}
state!(Gsp {
    shared,
    event,
    black,
    screens
});

#[derive(Default)]
struct Screen {
    addr: u32,
    stride: u32,
    format: u32,
}
state!(Screen {
    addr,
    stride,
    format
});

impl Screen {
    fn valid(&self, width: u32) -> bool {
        let row = match self.format {
            0 => 960,
            1 => 720,
            2..=4 => 480,
            _ => return false,
        };
        if !(row..=0x10000).contains(&self.stride) {
            return false;
        }
        let end = self.addr.saturating_add((width - 1) * self.stride + row);
        (self.addr >= LINEAR && end <= LINEAR + 0x400_0000)
            || (self.addr >= VRAM && end <= VRAM + 0x60_0000)
    }
}

impl Gsp {
    pub fn valid(&self) -> bool {
        self.screens.iter().zip([400, 320]).all(|(s, w)| {
            if s.addr == 0 {
                s.format == 0 && s.stride == 0
            } else {
                s.valid(w)
            }
        })
    }

    /// SetBufferSwap and both shared memory slots use the same seven words.
    pub fn swap(&mut self, mem: &Memory, screen: u32, entry: u32) -> bool {
        let Some(lcd) = self.screens.get_mut(screen as usize) else {
            return false;
        };
        let addr = mem.word(entry + 4);
        let stride = mem.word(entry + 12);
        let format = mem.word(entry + 16) & 7;
        let next = Screen {
            addr,
            stride,
            format,
        };
        if !next.valid(if screen == 0 { 400 } else { 320 }) {
            return false;
        }
        *lcd = next;
        true
    }

    pub fn vblank(&mut self, mem: &mut Memory) {
        if self.shared == 0 {
            return;
        }
        for screen in 0..2 {
            let h = self.shared + 0x200 + screen * 0x40;
            if mem.byte(h + 1) & 1 != 0 {
                self.swap(mem, screen, h + 4 + 28 * (mem.byte(h) as u32 & 1));
                mem.write8(h + 1, 0);
            }
            self.interrupt(mem, 2 + screen as u8);
        }
    }

    fn interrupt(&self, mem: &mut Memory, irq: u8) {
        let start = mem.byte(self.shared) as u32;
        let count = mem.byte(self.shared + 1) as u32;
        if count < if irq == 2 || irq == 3 { 32 } else { 52 } {
            mem.write8(self.shared + 12 + (start + count) % 52, irq);
            mem.write8(self.shared + 1, count as u8 + 1);
        }
    }

    // Client zero's 15-entry GX ring. Charge against the *frame* budget, even
    // if the program repeatedly refills the ring in a tight loop.
    pub fn trigger(&self, mem: &mut Memory, budget: &mut usize) -> Result<(), String> {
        if self.shared == 0 {
            return Err("unmapped GSP command ring".into());
        }
        let h = self.shared + 0x800;
        let mut i = mem.byte(h) as u32;
        let mut count = mem.byte(h + 1);
        if i >= 15 || count > 15 {
            return Err("invalid GX command ring".into());
        }
        while count != 0 {
            let cmd = h + 32 + i * 32;
            match mem.byte(cmd) {
                0 => {
                    let len = mem.word(cmd + 12) as usize;
                    if len > *budget {
                        return Err("GX DMA limit exceeded".into());
                    }
                    *budget -= len;
                    mem.dma(mem.word(cmd + 4), mem.word(cmd + 8), len);
                    self.interrupt(mem, 6);
                }
                2 => {
                    let control = mem.word(cmd + 28);
                    let mut irq = None;
                    for unit in 0..2 {
                        let p = cmd + 4 + 12 * unit;
                        let mut addr = mem.word(p);
                        if addr == 0 {
                            continue;
                        }
                        let end = mem.word(p + 8);
                        let mut len =
                            end.checked_sub(addr).ok_or("reversed GX fill range")? as usize;
                        if len > *budget {
                            return Err("GX fill limit exceeded".into());
                        }
                        *budget -= len;
                        let depth = (control >> (8 + unit * 16)) & 3;
                        let width = 2 + depth.min(2) as usize;
                        let color = mem.read::<4>(p + 4);
                        // 3072 is divisible by all three pixel widths.
                        let mut block = [0u8; 3072];
                        for pixel in block.chunks_exact_mut(width) {
                            pixel.copy_from_slice(&color[..width]);
                        }
                        while len != 0 && mem.abort.is_none() {
                            let n = len.min(block.len());
                            mem.write(addr, &block[..n]);
                            addr += n as u32;
                            len -= n;
                        }
                        irq.get_or_insert(unit as u8);
                    }
                    if let Some(id) = irq {
                        self.interrupt(mem, id);
                    }
                }
                5 => {} // cache flush, memory is coherent
                id => return Err(format!("unsupported GX command {id}")),
            }
            i = (i + 1) % 15;
            count -= 1;
            mem.write8(h, i as u8);
            mem.write8(h + 1, count);
        }
        Ok(())
    }

    pub fn draw(&self, mem: &Memory, pixels: &mut [u16]) {
        pixels.fill(0);
        if self.black {
            return;
        }
        for (id, lcd) in self.screens.iter().enumerate() {
            if lcd.addr == 0 {
                continue;
            }
            let width = if id == 0 { 400 } else { 320 };
            let start = id * 400 * 240 + (400 - width) / 2;
            let size = match lcd.format {
                0 => 4,
                1 => 3,
                _ => 2,
            };
            // 3DS LCD memory is column-major with the origin at bottom left.
            for x in 0..width {
                let col = lcd.addr.wrapping_add(lcd.stride.wrapping_mul(x as u32));
                for y in 0..240 {
                    let a = col.wrapping_add((239 - y) as u32 * size);
                    let rgb = match lcd.format {
                        0 | 1 => {
                            let [b, g, r] = mem.read(a.wrapping_add(u32::from(lcd.format == 0)));
                            (r as u16 >> 3) << 11 | (g as u16 >> 2) << 5 | b as u16 >> 3
                        }
                        2 => u16::from_le_bytes(mem.read(a)),
                        3 => {
                            let v = u16::from_le_bytes(mem.read(a));
                            v & 0xffc0 | (v & 0x400) >> 5 | (v >> 1) & 31
                        }
                        _ => {
                            let v = u16::from_le_bytes(mem.read(a));
                            let r = v >> 12;
                            let g = (v >> 8) & 15;
                            let b = (v >> 4) & 15;
                            r << 12 | r >> 3 << 11 | g << 7 | g >> 2 << 5 | b << 1 | b >> 3
                        }
                    };
                    pixels[start + 400 * y + x] = rgb;
                }
            }
        }
    }
}
