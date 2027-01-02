//! SuperGrafx HuC6202. The inputs are the two VDCs' resolved nine-bit colour
//! indices. Bit 8 distinguishes sprite from background and the low nibble
//! distinguishes opaque from transparent, even when two RGB colours match.

use savestate::state;

#[derive(Clone)]
pub(super) struct Vpc {
    priority: [u8; 2],
    windows: [u16; 2],
    pub st_second: bool,
}

state!(Vpc { priority, windows, st_second });

impl Vpc {
    pub fn new() -> Self {
        // A HuCard which does not program the VPC sees the first VDC.
        Self { priority: [0x11; 2], windows: [0; 2], st_second: false }
    }

    pub fn validate(&self) -> bool {
        self.windows.iter().all(|&end| end <= 0x3ff)
    }

    pub fn read(&self, port: u16) -> u8 {
        match port {
            8 | 9 => self.priority[usize::from(port & 1)],
            10..=13 => {
                let window = self.windows[usize::from((port - 10) >> 1)];
                (window >> ((port & 1) * 8)) as u8
            }
            14 => u8::from(self.st_second),
            _ => 0,
        }
    }

    pub fn write(&mut self, port: u16, value: u8) {
        match port {
            8 | 9 => self.priority[usize::from(port & 1)] = value,
            10..=13 => {
                let window = &mut self.windows[usize::from((port - 10) >> 1)];
                *window = if port & 1 == 0 {
                    *window & 0x300 | u16::from(value)
                } else {
                    *window & 0xff | u16::from(value & 3) << 8
                };
            }
            14 => self.st_second = value & 1 != 0,
            _ => {}
        }
    }

    /// A window starts at sync. Its right edge is inclusive. Passing the
    /// first edge selects the high nibble, the second selects register $09.
    pub fn mix(&self, dot: usize, first: u16, second: u16) -> u16 {
        let high = dot > usize::from(self.windows[0]);
        let reg = usize::from(dot > usize::from(self.windows[1]));
        let control = self.priority[reg] >> (u8::from(high) * 4);
        match control & 3 {
            0 => 0,
            1 => first,
            2 => second,
            _ if first & 15 == 0 => second,
            _ if second & 15 == 0 => first,
            _ => match (control >> 2 & 3, first & 0x100 != 0, second & 0x100 != 0) {
                (1, false, true) | (2, true, false) => second,
                _ => first,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_edges_are_inclusive_and_can_appear_in_either_order() {
        let mut vpc = Vpc::new();
        vpc.write(8, 0x21);
        vpc.write(9, 0x30);
        vpc.write(10, 0x60);
        vpc.write(11, 0xfd);
        vpc.write(12, 0x80);
        vpc.write(13, 1);
        assert_eq!(vpc.read(11), 1);
        assert_eq!(vpc.read(12), 0x80);
        assert_eq!(vpc.mix(0x160, 1, 2), 1);
        assert_eq!(vpc.mix(0x161, 1, 2), 2);
        assert_eq!(vpc.mix(0x180, 1, 2), 2);
        assert_eq!(vpc.mix(0x181, 1, 2), 1);
        vpc.write(12, 0x40);
        assert_eq!(vpc.mix(0x140, 1, 2), 1);
        assert_eq!(vpc.mix(0x141, 1, 2), 0);
        assert_eq!(vpc.mix(0x161, 0, 2), 2);
    }

    #[test]
    fn only_opaque_pixels_compete_in_the_four_priority_modes() {
        let mut vpc = Vpc::new();
        for mode in 0..4 {
            vpc.write(9, 0x30 | (mode << 6));
            assert_eq!(vpc.mix(65, 1, 2), 1);
            assert_eq!(vpc.mix(65, 0x101, 0x102), 0x101);
            assert_eq!(vpc.mix(65, 1, 0x102), if mode == 1 { 0x102 } else { 1 });
            assert_eq!(vpc.mix(65, 0x101, 2), if mode == 2 { 2 } else { 0x101 });
            assert_eq!(vpc.mix(65, 0, 0x102), 0x102);
            assert_eq!(vpc.mix(65, 1, 0x100), 1);
            assert_eq!(vpc.mix(65, 0, 0x100), 0x100);
        }
    }
}
