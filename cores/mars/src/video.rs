//! Two 128 KiB DRAMs. The CPU aperture always addresses the one the
//! display is *not* reading. All line-table and auto-fill offsets are words.
use md::WIDTH;
use savestate::state;

#[derive(Clone)]
pub struct Video {
    fb: [Vec<u16>; 2],
    pub palette: [u16; 256],
    mode: u16,
    shift: bool,
    length: u8,
    start: u16,
    fill: u16,
    busy: u16,
    front: bool,
    requested: bool,
    pub vblank: bool,
    pub hblank: bool,
}

state!(Video {
    fb,
    palette,
    mode,
    shift,
    length,
    start,
    fill,
    busy,
    front,
    requested,
    vblank,
    hblank
});

impl Video {
    pub fn new() -> Self {
        Self {
            fb: std::array::from_fn(|_| vec![0; 65536]),
            palette: [0; 256],
            mode: 0,
            shift: false,
            length: 0,
            start: 0,
            fill: 0,
            busy: 0,
            front: false,
            requested: false,
            vblank: true,
            hblank: false,
        }
    }

    pub fn height(&self, pal: bool) -> usize {
        if pal && self.mode & 0x40 != 0 {
            240
        } else {
            224
        }
    }

    pub fn read(&self, offset: u32, pal: bool) -> u16 {
        match offset {
            0 => self.mode | (u16::from(!pal) << 15),
            2 => u16::from(self.shift),
            4 => u16::from(self.length),
            6 => self.start,
            8 => self.fill,
            10 => {
                let pen = self.vblank || self.hblank || self.mode & 1 == 0;
                (u16::from(self.vblank) << 15)
                    | (u16::from(self.hblank) << 14)
                    | (u16::from(pen) << 13)
                    | (u16::from(self.busy != 0) << 1)
                    | u16::from(self.front)
            }
            _ => 0,
        }
    }

    pub fn write(&mut self, offset: u32, value: u16) {
        match offset {
            0 => self.mode = value & 0xc3,
            2 => self.shift = value & 1 != 0,
            4 => self.length = value as u8,
            6 => self.start = value,
            8 => {
                self.fill = value;
                let fb = &mut self.fb[usize::from(!self.front)];
                for _ in 0..=self.length {
                    fb[usize::from(self.start)] = value;
                    self.start = (self.start & 0xff00) | (self.start.wrapping_add(1) & 255);
                }
                self.busy = u16::from(self.length) + 1;
            }
            10 => self.requested = value & 1 != 0,
            _ => {}
        }
        if self.vblank || self.mode & 3 == 0 {
            self.front = self.requested;
        }
    }

    pub fn begin_line(&mut self, blank: bool) {
        self.hblank = false;
        self.vblank = blank;
        if blank {
            self.front = self.requested;
        }
    }

    pub fn advance(&mut self, cycles: u16) {
        self.busy = self.busy.saturating_sub(cycles);
    }

    pub fn word(&self, addr: u32) -> u16 {
        self.fb[usize::from(!self.front)][(addr >> 1) as u16 as usize]
    }

    pub fn store(&mut self, addr: u32, value: u16, mask: u16) {
        let slot = &mut self.fb[usize::from(!self.front)][(addr >> 1) as u16 as usize];
        // Byte writes always preserve a zero byte. The overwrite aperture
        // gives word writes that behaviour too, independently on each lane.
        if addr & 0x20000 == 0 && mask == 0xffff {
            *slot = value;
        } else {
            for lane in [0xff00, 0x00ff] {
                if value & mask & lane != 0 {
                    *slot = (*slot & !lane) | (value & lane);
                }
            }
        }
    }

    pub fn compose(&self, line: usize, output: &mut [u16], opaque: &[bool; WIDTH]) {
        let mode = self.mode & 3;
        if mode == 0 {
            return;
        }
        let pixels = &self.fb[usize::from(self.front)];
        let mut addr = pixels[line];
        let mut fetch = || {
            let value = pixels[usize::from(addr)];
            addr = addr.wrapping_add(1);
            value
        };
        let mut packed = 0;
        let mut run = 0;
        let mut color = 0;
        for (x, pixel) in output.iter_mut().enumerate() {
            match mode {
                1 => {
                    let sub = x + usize::from(self.shift);
                    if x == 0 || sub & 1 == 0 {
                        packed = fetch();
                    }
                    let index = if sub & 1 == 0 {
                        packed >> 8
                    } else {
                        packed & 255
                    };
                    color = self.palette[usize::from(index)];
                }
                2 => color = fetch(),
                _ => {
                    if run == 0 {
                        let pair = fetch();
                        color = self.palette[usize::from(pair & 255)];
                        run = (pair >> 8) + 1;
                    }
                    run -= 1;
                }
            }
            let priority = (self.mode & 0x80 != 0) ^ (color & 0x8000 != 0);
            if priority || !opaque[x] {
                let green = (color >> 5) & 31;
                *pixel = ((color & 31) << 11)
                    | (green << 6)
                    | ((green & 16) << 1)
                    | ((color >> 10) & 31);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_wraps_in_one_page_and_swap_waits_for_blank() {
        let mut v = Video::new();
        v.begin_line(false);
        v.write(0, 2);
        v.write(4, 2);
        v.write(6, 0x23ff);
        v.write(8, 0x4567);
        assert_eq!(v.read(6, false), 0x2302);
        assert_eq!(v.word(0x4602), 0x4567);
        assert_eq!(v.word(0x4800), 0);
        v.store(0x24602, 0x00aa, !0);
        v.store(0x4602, 0, 0xff00);
        assert_eq!(v.word(0x4602), 0x45aa);
        v.write(10, 1);
        assert_eq!(v.read(10, false) & 3, 2);
        v.advance(3);
        v.begin_line(true);
        assert_eq!(v.read(10, false) & 3, 1);
        assert_eq!(v.word(0x4602), 0);
    }

    #[test]
    fn every_mode_obeys_the_line_table_and_priority() {
        let mut v = Video::new();
        let mut out = [0; WIDTH];
        let mut opaque = [false; WIDTH];
        opaque[1] = true;
        opaque[2] = true;
        v.palette[1] = 31;
        v.palette[2] = 0x83e0;
        v.fb[0][7] = 256;
        v.fb[0][256..258].copy_from_slice(&[0x0102, 0x0102]);
        v.write(0, 1);
        v.compose(7, &mut out, &opaque);
        assert_eq!(out[..4], [0xf800, 0x07e0, 0, 0x07e0]);
        v.write(2, 1);
        v.compose(7, &mut out, &[false; WIDTH]);
        assert_eq!(out[..3], [0x07e0, 0xf800, 0x07e0]);
        v.fb[0][256..259].copy_from_slice(&[0x7fff, 0x7c00, 0x801f]);
        v.write(0, 0x82);
        out.fill(0);
        v.compose(7, &mut out, &opaque);
        assert_eq!(out[..3], [0xffff, 0x001f, 0]);
        v.fb[0][256..258].copy_from_slice(&[0xff01, 0x3f02]);
        v.write(0, 3);
        v.compose(7, &mut out, &[false; WIDTH]);
        assert_eq!(out[..256], [0xf800; 256]);
        assert_eq!(out[256..], [0x07e0; 64]);
    }
}
