//! DSP-2 without its firmware: the commands of the NEC µPD77C25 program in
//! Dungeon Master's cartridge, written clean-room. fullsnes names them (01h
//! bitmap to bitplane tile, 03h transparent colour, 05h replace a bitmap
//! using it, 06h reverse a bitmap, 07h add, 08h subtract, 09h multiply, 0Dh
//! scale a bitmap, 0Fh no-op, 10h-FFh mirrors of 00h-0Fh) and nothing more,
//! so what each does with its bytes was found by asking another emulator's
//! DSP-2 about chosen inputs, as a black box, from a test cartridge, and
//! checked against every transfer of Dungeon Master sessions recorded on that
//! emulator's bus. Neither the firmware nor other emulators' code was read.
//! That emulator is the only reference: no other was at hand to settle
//! where it might differ from the chip.
//!
//! Every transfer is a byte: the command, its parameters, then its results.
//! Results come at once, so SR's RQM is always set. Bitmaps hold 4-bit
//! pixels, two to a byte, the left one in the high nibble.

use savestate::state;

/// SR's upper byte as the S-CPU reads it: RQM, DRC (8-bit DR).
const RQM: u8 = 0x80;
const DRC: u8 = 0x04;

/// DR after the results, or with none to give.
const IDLE: u8 = 0xff;

/// The most a command takes (05h: two rows of 255 bytes and their length)
/// and gives.
const MOST_IN: usize = 511;
const MOST_OUT: usize = 255;

#[derive(Clone)]
pub(crate) struct Dsp2 {
    /// The command taking parameters (its low nibble), or None between
    /// commands.
    command: Option<u8>,
    inputs: Box<[u8; MOST_IN]>,
    received: usize,
    outputs: Box<[u8; MOST_OUT]>,
    produced: usize,
    sent: usize,
    /// The colour 05h sees through.
    transparent: u8,
}

state!(Dsp2 { command, inputs, received, outputs, produced, sent, transparent });

/// The parameter bytes a command takes, given those it has so far: the
/// length bytes come first. 07h and 08h (Add, Subtract) take none: the
/// reference treats them as no-ops, and Dungeon Master never sends them.
fn needs(command: u8, inputs: &[u8]) -> usize {
    let first = inputs.first().map(|&n| usize::from(n));
    match command {
        0x01 => 32,
        0x03 => 1,
        0x05 => first.map_or(1, |n| 1 + 2 * n),
        0x06 => first.map_or(1, |n| 1 + n),
        0x09 => 4,
        0x0d => match inputs {
            [width, _, ..] => 2 + usize::from(*width).div_ceil(2),
            _ => 2,
        },
        _ => 0,
    }
}

/// An 8×8 bitmap (four bytes a row) as a 4-bit SNES tile: rows of planes 0
/// and 1, then rows of planes 2 and 3.
fn tile(bitmap: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 32];
    for (index, &pair) in bitmap.iter().enumerate() {
        let (row, x) = (index / 4, index % 4 * 2);
        for (pixel, colour) in [(x, pair >> 4), (x + 1, pair & 0x0f)] {
            for plane in 0..4 {
                if colour >> plane & 1 != 0 {
                    out[plane / 2 * 16 + row * 2 + plane % 2] |= 0x80 >> pixel;
                }
            }
        }
    }
    out
}

/// The overlay's pixels over the background's, except where the overlay
/// has the transparent colour.
fn replace(background: &[u8], overlay: &[u8], transparent: u8) -> Vec<u8> {
    let pick = |back: u8, over: u8| if over == transparent { back } else { over };
    let pixels = |back: u8, over: u8| pick(back >> 4, over >> 4) << 4 | pick(back & 0x0f, over & 0x0f);
    background.iter().zip(overlay).map(|(&back, &over)| pixels(back, over)).collect()
}

/// The pixels in the opposite order.
fn reverse(bitmap: &[u8]) -> Vec<u8> {
    bitmap.iter().rev().map(|&pair| pair.rotate_left(4)).collect()
}

/// A row of `width` pixels drawn `scaled` pixels wide. Narrower: output
/// pixel j takes the source pixel at j·2w/(2s + 1), the step held in 16.16
/// fixed point, so the source is sampled a little before its middle; an odd
/// width's last nibble is the next pixel by the same step. As wide or wider
/// (not drawn by Dungeon Master, and unsteady on the reference): the row as
/// it is, then colour 0.
fn scale(width: u8, scaled: u8, bitmap: &[u8]) -> Vec<u8> {
    let (width, scaled) = (usize::from(width), usize::from(scaled));
    let pixel = |i: usize| bitmap.get(i / 2).map_or(0, |&pair| if i.is_multiple_of(2) { pair >> 4 } else { pair & 0x0f });
    let step = ((2 * width) << 16) / (2 * scaled + 1);
    let source = |j: usize| match scaled < width {
        true => pixel((j * step) >> 16),
        false if j < width => pixel(j),
        false => 0,
    };
    (0..scaled.div_ceil(2)).map(|k| source(2 * k) << 4 | source(2 * k + 1)).collect()
}

impl Default for Dsp2 {
    fn default() -> Self {
        Dsp2 {
            command: None,
            inputs: Box::new([0; MOST_IN]),
            received: 0,
            outputs: Box::new([0; MOST_OUT]),
            produced: 0,
            sent: 0,
            transparent: 0,
        }
    }
}

impl Dsp2 {
    pub fn new() -> Self {
        Self::default()
    }

    /// A command known and short of parameters, or results not all read;
    /// nothing past the arrays.
    pub fn valid_state(&self) -> bool {
        let inputs = self.inputs.get(..self.received);
        let taking = |c: u8| c < 0x10 && self.produced == 0 && inputs.is_some_and(|i| i.len() < needs(c, i));
        self.command.is_none_or(taking) && self.received <= MOST_IN && self.sent <= self.produced
            && self.produced <= MOST_OUT
    }

    pub fn read_status(&self) -> u8 {
        RQM | DRC
    }

    /// DR's next byte without taking it.
    pub fn peek_data(&self) -> u8 {
        if self.sent < self.produced { self.outputs[self.sent] } else { IDLE }
    }

    pub fn read_data(&mut self) -> u8 {
        let value = self.peek_data();
        self.sent = (self.sent + 1).min(self.produced);
        value
    }

    /// A command byte, or the running command's next parameter. A command
    /// byte drops results left unread.
    pub fn write_data(&mut self, value: u8) {
        if self.command.is_none() {
            self.command = Some(value & 0x0f);
            (self.received, self.produced, self.sent) = (0, 0, 0);
        } else if let Some(slot) = self.inputs.get_mut(self.received) {
            *slot = value;
            self.received += 1;
        }
        self.run_if_ready();
    }

    fn run_if_ready(&mut self) {
        let Some(command) = self.command else {
            return;
        };
        let inputs = &self.inputs[..self.received];
        if inputs.len() < needs(command, inputs) {
            return;
        }
        self.command = None;
        let results = match command {
            0x01 => tile(inputs),
            0x03 => {
                self.transparent = inputs[0] & 0x0f;
                Vec::new()
            }
            0x05 => {
                let n = usize::from(inputs[0]);
                replace(&inputs[1..1 + n], &inputs[1 + n..], self.transparent)
            }
            0x06 => reverse(&inputs[1..]),
            0x09 => {
                let a = u32::from(u16::from_le_bytes([inputs[0], inputs[1]]));
                let b = u32::from(u16::from_le_bytes([inputs[2], inputs[3]]));
                (a * b).to_le_bytes().to_vec()
            }
            0x0d => scale(inputs[0], inputs[1], &inputs[2..]),
            _ => Vec::new(),
        };
        self.outputs[..results.len()].copy_from_slice(&results);
        self.produced = results.len();
    }
}

#[cfg(test)]
#[path = "dsp2_tests.rs"]
mod tests;
