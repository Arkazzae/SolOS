//! DSP-4 OAM commands. The list survives across projections of multiple
//! views. Only the scanline budgets start over for each split-screen view.
//! Based on the firmware measurements in tg3000-decomp/docs/DECISIONS.md
//! (dsp4-03b, dsp4-09d through -09l, dsp4-0e-1, two-race-4).

use super::project;
use savestate::state;

const COMMAND: u8 = 0;
const DOT: u8 = 1;
const VIEW: u8 = 2;
const SLOT: u8 = 3;
const CAR: u8 = 4;
const CAR_TAIL: u8 = 5;
const SCENERY: u8 = 6;
const LARGE: u8 = 7;
const SMALL: u8 = 8;

#[derive(Clone)]
pub(super) struct Sprites {
    open: bool,
    sizes: bool,
    entries: usize,
    high: [u16; 16],
    remaining: [u8; 256],
    // Input words in the current group, including any partial car header.
    phase: u8,
    received: usize,
    words: [i16; 7],
    // View centre, unused word, left, right, top and bottom.
    view: [i16; 7],
    crest: i16,
    scale: i16,
    x: i16,
    y: i16,
    attr: u16,
}

state!(Sprites {
    open,
    sizes,
    entries,
    high,
    remaining,
    phase,
    received,
    words,
    view,
    crest,
    scale,
    x,
    y,
    attr
});

impl Default for Sprites {
    fn default() -> Self {
        Self {
            open: false,
            sizes: false,
            entries: 0,
            high: [0; 16],
            remaining: [33; 256],
            phase: COMMAND,
            received: 0,
            words: [0; 7],
            view: [0; 7],
            crest: i16::MAX,
            scale: 0,
            x: 0,
            y: 0,
            attr: 0,
        }
    }
}

impl Sprites {
    pub(super) fn active_command(&self) -> Option<u16> {
        match self.phase {
            COMMAND => None,
            DOT => Some(0x0b),
            _ => Some(9),
        }
    }

    pub(super) fn valid_state(&self) -> bool {
        self.entries <= 128
            && self.remaining.iter().all(|&n| n <= 33)
            && self.received < self.length()
            && !(matches!(self.phase, LARGE | SMALL) && self.received != 0 && self.words[0] == 0)
    }

    fn length(&self) -> usize {
        match self.phase {
            COMMAND => 1,
            VIEW | CAR => 7,
            SCENERY => 5,
            SLOT | CAR_TAIL => 2,
            DOT | SMALL | LARGE => 3,
            _ => 0,
        }
    }

    // The chip reuses these line counters as fractions in its road math.
    pub(super) fn rounding(&self) -> [u16; 2] {
        [95, 127].map(|i| u16::from_le_bytes([self.remaining[i], self.remaining[i + 1]]))
    }

    fn entry(&mut self, x: i16, y: i16, attr: u16, large: bool, out: &mut Vec<u16>) {
        if self.entries == 128 {
            return;
        }
        let cost = if large { 2 } else { 1 };
        // Approximate the chip's line-pair accounting one line at a time.
        // On rejection, earlier lines keep the charge for this sprite.
        for dy in 0..8 * cost {
            let line = &mut self.remaining[usize::from((y as u8).wrapping_add(dy))];
            if *line < cost {
                return;
            }
            *line -= cost;
        }
        let flags = (x as u16 >> 8 & 1) | (u16::from(large && self.sizes) << 1);
        self.high[self.entries / 8] |= flags << (2 * (self.entries % 8));
        self.entries += 1;
        out.extend([1, u16::from_le_bytes([x as u8, y as u8]), attr]);
    }

    fn part(&mut self, out: &mut Vec<u16>) {
        let large = self.phase == LARGE;
        let size = if large { 16 } else { 8 };
        let [_, _, _, left, right, top, bottom] = self.view;
        let x = self.x.wrapping_add(self.words[2]);
        let y = self.y.wrapping_add(self.words[1]);
        if x <= right
            && i32::from(x) + size > i32::from(left)
            && y <= bottom
            && i32::from(y) + size > i32::from(top)
            && y <= self.crest
        {
            // A part across the crest gets an extra masking tile. The two
            // entries compete for the same scanline budget independently.
            if i32::from(y) + size > i32::from(self.crest) {
                self.entry(x, self.crest, 0xee, large, out);
            }
            self.entry(
                x,
                y,
                self.attr.wrapping_add(self.words[0] as u16),
                large,
                out,
            );
        }
        out.push(0);
    }

    // Returns true at a command boundary. Command 9 alternates writes and
    // replies, ending only at the 8000h marker in place of a scale word.
    pub(super) fn feed(&mut self, word: u16, out: &mut Vec<u16>) -> bool {
        if self.phase == COMMAND {
            match word {
                3 | 0xe => {
                    if word == 3 || !self.open {
                        self.entries = 0;
                        self.high.fill(0);
                        self.open = true;
                    }
                    self.remaining.fill(if word == 3 { 33 } else { 16 });
                }
                5 => self.sizes = true,
                6 => {
                    out.extend(self.high);
                    self.open = false;
                }
                9 => self.phase = VIEW,
                0xb => self.phase = DOT,
                _ => {}
            }
            return self.phase == COMMAND;
        }

        if matches!(self.phase, LARGE | SMALL) && self.received == 0 && word == 0 {
            self.phase = if self.phase == LARGE { SMALL } else { SLOT };
            return false;
        }
        self.words[self.received] = word as i16;
        self.received += 1;
        if self.received < self.length() {
            return false;
        }
        self.received = 0;
        let w = self.words;
        self.phase = match self.phase {
            DOT => {
                let y = w[1];
                let before = self.entries;
                if (-7..0).contains(&y) || (y >= 0 && matches!(y & 511, 0..=232 | 234)) {
                    self.entry(w[0], y, w[2] as u16, false, out);
                }
                if self.entries == before {
                    out.push(0);
                }
                COMMAND
            }
            VIEW => {
                self.view = w;
                self.crest = i16::MAX;
                SLOT
            }
            SLOT => {
                // Even an empty road slot may obscure the next object.
                self.crest = self.crest.min(self.view[1].wrapping_add(w[0]));
                self.scale = w[1];
                match word {
                    0 => SLOT,
                    0x8000 => COMMAND,
                    0x9000..=0x9fff => CAR,
                    _ => SCENERY,
                }
            }
            SCENERY => {
                let [road_x, line, side, height, attr, ..] = w;
                self.x = self.view[0]
                    .wrapping_sub(road_x)
                    .wrapping_add(project(side, self.scale));
                self.y = self.view[1]
                    .wrapping_add(line)
                    .wrapping_add(project(height, self.scale));
                self.attr = attr as u16;
                LARGE
            }
            CAR => {
                // The high byte of distance interpolates two road samples.
                let [distance, ya, yb, xa, xb, scale, side] = w;
                let weight = i32::from(distance as u16 >> 8);
                let lerp = |a: i16, b: i16| {
                    let delta = i32::from(a) - i32::from(b);
                    b.wrapping_add(((delta * weight) >> 8) as i16)
                };
                let lateral = side.wrapping_sub(lerp(xa, xb));
                out.push(lateral as u16);
                self.scale = scale;
                self.x = self.view[0].wrapping_add(project(lateral, scale));
                self.y = self.view[1].wrapping_add(project(lerp(ya, yb), scale));
                CAR_TAIL
            }
            CAR_TAIL => {
                self.y = self.y.wrapping_add(project(w[0], self.scale));
                self.attr = w[1] as u16;
                LARGE
            }
            LARGE | SMALL => {
                self.part(out);
                self.phase
            }
            _ => unreachable!(),
        };
        self.phase == COMMAND
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use savestate::State;

    fn send(chip: &mut Sprites, words: &[u16]) -> Vec<u16> {
        let mut results = Vec::new();
        for &w in words {
            let done = chip.feed(w, &mut results);
            assert_eq!(done, chip.active_command().is_none());
            assert!(chip.valid_state());
        }
        results
    }

    #[test]
    fn scenery_clips_at_the_earliest_crest_and_packs_the_high_table() {
        let mut s = Sprites::default();
        send(&mut s, &[3, 5, 9, 8, 100, 0, 0, 256, 4, 220]);
        send(&mut s, &[4, 0]); // Empty slot at line 104.
        send(&mut s, &[60, 0x4000, 0, 4, 0xffec, 0, 0xff00]);
        // Large sprite at (-2,104), partly off screen and at the crest.
        assert_eq!(
            send(&mut s, &[0x2001, 0, 0]),
            [1, 0x68fe, 0xee, 1, 0x68fe, 0x1f01, 0]
        );
        assert_eq!(send(&mut s, &[1, 1, 0]), [0]); // Behind the crest.
        assert_eq!(send(&mut s, &[1, 0, 0xfff2]), [0]); // x = -16.
        // Small sprite ending just above the crest.
        assert_eq!(send(&mut s, &[0, 2, 0xfff8, 0]), [1, 0x60fe, 0xff02, 0]);
        assert_eq!(
            send(&mut s, &[0, 0, 0x8000, 6]),
            [0x1f, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn car_resumes_between_samples_and_uses_the_high_distance_byte() {
        let mut s = Sprites::default();
        send(&mut s, &[3, 9, 128, 100, 0, 0, 256, 4, 220]);
        send(&mut s, &[100, 0x9000, 0x80ff, 30, 10, 300]);
        let mut data = Vec::new();
        s.save(&mut data);
        let mut copy = Sprites::default();
        copy.load(&mut data.as_slice()).unwrap();
        assert_eq!(copy.active_command(), Some(9));
        // Halfway between (300,30) and (-100,10), then half scale.
        assert_eq!(send(&mut copy, &[0xff9c, 0x4000, 120]), [20]);
        assert_eq!(
            send(&mut copy, &[6, 0x1800, 0x21, 0xfff0, 5]),
            [1, 0x618f, 0x1821, 0]
        );
    }

    #[test]
    fn split_views_renew_the_line_limit_and_share_the_high_table() {
        let mut s = Sprites::default();
        send(&mut s, &[0xe, 5]);
        for _ in 0..16 {
            assert_eq!(send(&mut s, &[0x0b, 0, 127, 3]), [1, 0x7f00, 3]);
        }
        assert_eq!(send(&mut s, &[0x0b, 0, 125, 3]), [0]);
        assert_eq!(s.rounding(), [0x1010, 0]);
        assert_eq!(s.remaining[125], 15);
        assert_eq!(send(&mut s, &[0xe, 0x0b, 256, 127, 3]), [1, 0x7f00, 3]);
        assert_eq!(s.rounding(), [0x1010, 0x0f0f]);
        assert_eq!(send(&mut s, &[6])[..3], [0, 0, 1]);
        assert_eq!(send(&mut s, &[0xe, 6]), [0; 16]);
    }

    #[test]
    fn rejects_invalid_sprite_states() {
        for s in [
            Sprites {
                entries: 129,
                ..Sprites::default()
            },
            Sprites {
                phase: CAR,
                received: 7,
                ..Sprites::default()
            },
            Sprites {
                phase: 255,
                ..Sprites::default()
            },
            Sprites {
                phase: LARGE,
                received: 1,
                ..Sprites::default()
            },
        ] {
            assert!(!s.valid_state());
        }
    }
}
