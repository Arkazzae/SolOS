//! The HuC6260 video colour encoder: 512 nine-bit colours (GRB, three bits each), and the clock of the picture. The
//! dot clock is the master clock over 4, 3 or 2, which is how wide a picture of the same time on the TV can be.

use savestate::state;

#[derive(Clone)]
pub struct Vce {
    control: u8,
    address: u16,
    palette: Box<[u16; 512]>,
    /// The palette as RGB565, what the VDC's lines are made of. Not in the state: `refresh` makes it again.
    pub rgb: Box<[u16; 512]>,
}

state!(Vce { control, address, palette });

fn rgb565(colour: u16, grey: bool) -> u16 {
    let (g, r, b) = (u32::from(colour >> 6) & 7, u32::from(colour >> 3) & 7, u32::from(colour) & 7);
    if grey {
        let y = (r * 299 + g * 587 + b * 114) * 31 / (7 * 1000);
        return ((y << 11) | (y << 6) | y) as u16;
    }
    let scale5 = |c: u32| (c * 31 + 3) / 7;
    ((scale5(r) << 11) | ((g * 63 + 3) / 7) << 5 | scale5(b)) as u16
}

impl Vce {
    pub fn new() -> Self {
        Self {
            control: 0,
            address: 0,
            palette: vec![0; 512].into_boxed_slice().try_into().unwrap(),
            rgb: vec![0; 512].into_boxed_slice().try_into().unwrap(),
        }
    }

    /// Master clocks per VDC dot.
    pub fn divider(&self) -> u32 {
        if self.control & 2 != 0 {
            2
        } else if self.control & 1 != 0 {
            3
        } else {
            4
        }
    }

    /// Lines in a frame, by bit 2 of the control register.
    pub fn lines(&self) -> u32 {
        if self.control & 4 != 0 { 263 } else { 262 }
    }

    fn grey(&self) -> bool {
        self.control & 0x80 != 0
    }

    /// Makes the RGB table again from the palette, after a state is loaded.
    pub fn refresh(&mut self) {
        let grey = self.grey();
        for (rgb, &colour) in self.rgb.iter_mut().zip(self.palette.iter()) {
            *rgb = rgb565(colour, grey);
        }
    }

    pub fn validate(&self) -> bool {
        self.address < 512 && self.palette.iter().all(|&colour| colour < 512)
    }

    pub fn read(&mut self, offset: u16) -> u8 {
        match offset & 7 {
            4 => self.palette[usize::from(self.address)] as u8,
            5 => {
                let value = 0xfe | (self.palette[usize::from(self.address)] >> 8) as u8;
                self.address = (self.address + 1) & 0x1ff;
                value
            }
            _ => 0xff,
        }
    }

    pub fn write(&mut self, offset: u16, value: u8) {
        match offset & 7 {
            0 => {
                let was_grey = self.grey();
                self.control = value;
                if self.grey() != was_grey {
                    self.refresh();
                }
            }
            2 => self.address = (self.address & 0x100) | u16::from(value),
            3 => self.address = (self.address & 0xff) | (u16::from(value & 1) << 8),
            4 => self.set_colour((self.palette[usize::from(self.address)] & 0x100) | u16::from(value)),
            5 => {
                self.set_colour((self.palette[usize::from(self.address)] & 0xff) | (u16::from(value & 1) << 8));
                self.address = (self.address + 1) & 0x1ff;
            }
            _ => {}
        }
    }

    fn set_colour(&mut self, colour: u16) {
        let index = usize::from(self.address);
        self.palette[index] = colour;
        self.rgb[index] = rgb565(colour, self.grey());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_extremes_of_a_channel_are_black_and_full() {
        assert_eq!(rgb565(0, false), 0);
        assert_eq!(rgb565(0x1ff, false), 0xffff);
        assert_eq!(rgb565(7 << 3, false), 0b11111 << 11);
        assert_eq!(rgb565(7 << 6, false), 0b111111 << 5);
        assert_eq!(rgb565(7, false), 0b11111);
    }

    #[test]
    fn the_data_port_steps_after_the_high_byte() {
        let mut vce = Vce::new();
        vce.write(2, 0x10);
        vce.write(3, 0);
        vce.write(4, 0xff);
        vce.write(5, 1);
        assert_eq!(vce.palette[0x10], 0x1ff);
        assert_eq!(vce.rgb[0x10], 0xffff);
        assert_eq!(vce.address, 0x11);
        vce.write(2, 0x10);
        assert_eq!(vce.read(4), 0xff);
        assert_eq!(vce.address, 0x10);
        assert_eq!(vce.read(5), 0xff);
        assert_eq!(vce.address, 0x11);
    }

    #[test]
    fn the_dot_clock_and_the_frame_length() {
        let mut vce = Vce::new();
        assert_eq!((vce.divider(), vce.lines()), (4, 262));
        vce.write(0, 1);
        assert_eq!(vce.divider(), 3);
        vce.write(0, 2 | 4);
        assert_eq!((vce.divider(), vce.lines()), (2, 263));
    }
}
