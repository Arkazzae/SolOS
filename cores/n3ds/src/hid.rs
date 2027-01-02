use crate::memory::Memory;
use nds::cpu::Bus;
use retro::pad;
use savestate::state;

#[derive(Default)]
pub struct Hid {
    pub shared: u32,
    pub pointer: Option<(u16, u16)>,
    pub cursor: (u16, u16),
    pub aim: bool,
    held: u32,
    previous: u32,
    touch: Option<(u16, u16)>,
}
state!(Hid {
    shared,
    pointer,
    cursor,
    aim,
    held,
    previous,
    touch
});

impl Hid {
    pub fn new() -> Self {
        Self {
            cursor: (160, 120),
            ..Self::default()
        }
    }

    pub fn valid(&self) -> bool {
        [self.touch, self.pointer, Some(self.cursor)]
            .iter()
            .flatten()
            .all(|&(x, y)| x < 320 && y < 240)
    }

    pub fn sample(&mut self, mut pad: u32) {
        self.aim = pad & pad::L2 != 0;
        if let Some(at) = self.pointer {
            self.cursor = at;
        } else if self.aim {
            let axis = |v: u16, pos, neg, max| {
                let d = i16::from(pad & pos != 0) - i16::from(pad & neg != 0);
                (v as i16 + 4 * d).clamp(0, max) as u16
            };
            self.cursor.0 = axis(self.cursor.0, pad::RIGHT, pad::LEFT, 319);
            self.cursor.1 = axis(self.cursor.1, pad::DOWN, pad::UP, 239);
        }
        if self.aim {
            pad &= !(pad::RIGHT | pad::LEFT | pad::UP | pad::DOWN);
        }
        self.touch = self.pointer.or((pad & pad::R2 != 0).then_some(self.cursor));
        self.previous = self.held;
        self.held = 0;
        for (i, key) in [
            pad::EAST,
            pad::SOUTH,
            pad::SELECT,
            pad::START,
            pad::RIGHT,
            pad::LEFT,
            pad::UP,
            pad::DOWN,
            pad::R1,
            pad::L1,
            pad::NORTH,
            pad::WEST,
        ]
        .iter()
        .enumerate()
        {
            if pad & key != 0 {
                self.held |= 1 << i;
            }
        }
    }

    // One pad and touch report per frame in the two eight-entry HID rings.
    pub fn publish(&self, mem: &mut Memory, frame: u64, ticks: u64) {
        let base = self.shared;
        if base == 0 {
            return;
        }
        let index = frame as u32 & 7;
        for ring in [base, base + 0xa8] {
            if index == 0 {
                let prev = mem.read::<8>(ring);
                mem.write(ring + 8, &prev);
                mem.write(ring, &ticks.to_le_bytes());
            }
            mem.write32(ring + 0x10, index);
        }
        mem.write32(base + 0x1c, self.held);
        let entry = base + 0x28 + 16 * index;
        mem.write32(entry, self.held);
        mem.write32(entry + 4, self.held & !self.previous);
        mem.write32(entry + 8, self.previous & !self.held);
        let (x, y) = self.touch.unwrap_or_default();
        let coords = x as u32 | ((y as u32) << 16);
        for at in [base + 0xc0, base + 0xc8 + 8 * index] {
            mem.write32(at, coords);
            mem.write32(at + 4, u32::from(self.touch.is_some()));
        }
    }
}
