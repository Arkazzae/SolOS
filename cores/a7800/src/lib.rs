//! Atari 7800 in NTSC cartridge mode. The CPU and MARIA share a 16-bit
//! address bus. All timing below is in 7.16 MHz MARIA clocks.

mod cartridge;
mod maria;

// Reuse the NMOS instruction engine with this machine's bus and clock.
// The 7800 adds a full address bus and external NMI handling.
use A7800 as A2600;
#[path = "../../a2600/src/audio.rs"]
mod audio;
#[path = "../../a2600/src/cpu.rs"]
mod cpu;
#[path = "../../a2600/src/riot.rs"]
mod riot;

use audio::Sound;
use cartridge::Cartridge;
use cpu::Cpu;
use maria::Maria;
use retro::{Machine, pad};
use riot::Riot;
use savestate::{BadState, State, state, take};

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 240;
const LINE: u16 = 454;
const LINES: u16 = 263;
const FIRST_DMA: u16 = 16;
const LAST_DMA: u16 = 258;
const DMA_START: u16 = 28;
const TOP: u16 = FIRST_DMA + 1;
const LEFT: u16 = LINE - WIDTH as u16;
const MAGIC: &[u8] = b"SOLA78\x01";
const MAX_STATE: usize = WIDTH * HEIGHT * 2 + 4096 + 16384 + 2048;

// The RIOT expects UDLR on the four low bits of each player's input.
const LEFT_FIRE: u16 = 1 << 4;
const RIGHT_FIRE: u16 = 1 << 5;
const PAUSE: u16 = 1 << 6;
const SELECT: u16 = pad::SELECT as u16;
const RESET: u16 = pad::START as u16;

fn joystick(bits: u32) -> u16 {
    let v = bits as u16;
    let buttons = (pad::SOUTH | pad::EAST | pad::WEST) as u16;
    (v >> 12) | ((v & buttons) << 4) | (v & (SELECT | RESET))
}

#[derive(Clone)]
struct Memory {
    ram: [u8; 4096 + 128],
    cart: Cartridge,
}

state!(Memory { ram, cart });

impl Memory {
    // Both bus masters see the same RAM shadows. The last 128 bytes are
    // on the RIOT, separate from the 4 KiB of system RAM.
    fn ram_index(addr: u16) -> Option<usize> {
        let index = match addr {
            0x1800..=0x1fff => addr & 0x0fff,
            0x2000..=0x2fff => addr & 0x07ff,
            0x0040..=0x00ff | 0x0140..=0x01ff | 0x0240..=0x027f | 0x0340..=0x037f => addr & 0x01ff,
            0x0480..=0x04ff | 0x0580..=0x05ff => 4096 + (addr & 127),
            _ => return None,
        };
        Some(usize::from(index))
    }

    fn read(&self, addr: u16) -> u8 {
        if addr >= 0x4000 {
            self.cart.read(addr)
        } else {
            Self::ram_index(addr).map_or(0xff, |i| self.ram[i])
        }
    }

    fn write(&mut self, addr: u16, data: u8) {
        if addr >= 0x4000 {
            self.cart.write(addr, data);
        } else if let Some(i) = Self::ram_index(addr) {
            self.ram[i] = data;
        }
    }
}

#[derive(Clone)]
pub struct A7800 {
    cpu: Cpu,
    mem: Memory,
    maria: Maria,
    riot: Riot,
    sound: Sound,
    pads: [u16; 2],
    line: u16,
    x: u16,
    slow_phase: u16,
    halt_until: u16,
    wsync: bool,
    nmi: bool,
    complete: bool,
    pixels: Vec<u16>,
    audio: Vec<i16>,
    image_id: u64,
}

state!(A7800 {
    cpu,
    mem,
    maria,
    riot,
    sound,
    pads,
    line,
    x,
    slow_phase,
    halt_until,
    wsync,
    nmi,
    pixels,
});

fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

impl A7800 {
    /// Start directly from the cartridge's reset vector, with MARIA and
    /// system RAM accessible. There is no firmware or 2600 mode.
    pub fn new(image: &[u8]) -> Result<Self, String> {
        let mut machine = Self {
            cpu: Cpu::default(),
            mem: Memory {
                ram: [0; 4096 + 128],
                cart: Cartridge::new(image)?,
            },
            maria: Maria::default(),
            riot: Riot::default(),
            sound: Sound::default(),
            pads: [0; 2],
            line: 0,
            x: 0,
            slow_phase: 0,
            halt_until: 0,
            wsync: false,
            nmi: false,
            complete: false,
            pixels: vec![0; WIDTH * HEIGHT],
            audio: Vec::with_capacity(1610),
            image_id: checksum(image),
        };
        machine.reset_cpu();
        Ok(machine)
    }

    fn active(&self) -> bool {
        (FIRST_DMA..=LAST_DMA).contains(&self.line)
    }

    fn advance(&mut self, clocks: u16) {
        self.slow_phase += clocks;
        if self.slow_phase >= 6 {
            self.slow_phase -= 6;
            self.riot.tick();
            self.sound.tick(&mut self.audio);
        }

        let end = self.x + clocks;
        if self.x < DMA_START && end >= DMA_START && self.active() {
            let (duration, dli) = self.maria.dma(&self.mem, self.line);
            self.halt_until = DMA_START + duration;
            self.nmi |= dli;
        }
        // Display the previous line buffer as the CPU runs. Mid-line
        // changes to the palette affect only the remaining pixels.
        if end > LEFT && (TOP..TOP + HEIGHT as u16).contains(&self.line) {
            let row = (self.line - TOP) as usize * WIDTH;
            let left = self.x.saturating_sub(LEFT) as usize;
            let right = (end.min(LINE) - LEFT) as usize;
            self.maria
                .paint(self.line, left, &mut self.pixels[row + left..row + right]);
        }

        self.x = end;
        if self.x >= LINE {
            self.x -= LINE;
            self.wsync = false;
            self.halt_until = 0;
            self.line += 1;
            if self.line == LINES {
                self.line = 0;
                self.complete = true;
            }
        }
    }

    fn tick(&mut self) {
        self.advance(4);
    }

    fn wait_for_bus(&mut self) {
        while self.wsync || self.x < self.halt_until {
            self.tick();
        }
    }

    // Only the TIA and RIOT slow down Sally's clock during a transfer.
    fn transfer(&mut self, addr: u16) {
        let slow = addr & 0xfcff < 0x20 || addr & 0xfe80 == 0x0280 || addr & 0xfe80 == 0x0480;
        self.advance(if slow { 6 } else { 4 });
    }

    fn input(&mut self, port: u8) -> u8 {
        let player = usize::from(if port < 12 { (port - 8) >> 1 } else { port - 12 });
        let dual = self.riot.read(2, self.pads) & [4, 16][player] == 0;
        let buttons = self.pads[player];
        // Two-button mode drives the paddle inputs high independently.
        // In single-button mode either fire button grounds INPT4/5.
        let high = match port {
            8 | 10 => dual && buttons & RIGHT_FIRE != 0,
            9 | 11 => dual && buttons & LEFT_FIRE != 0,
            _ => dual || buttons & (RIGHT_FIRE | LEFT_FIRE) == 0,
        };
        u8::from(high) << 7
    }

    fn read(&mut self, addr: u16) -> u8 {
        self.wait_for_bus();
        self.transfer(addr);
        match addr {
            _ if addr & 0xfcff == 0x28 => u8::from(!self.active()) << 7, // MSTAT
            _ if (8..=13).contains(&(addr & 0xfcff)) => self.input(addr as u8),
            _ if addr & 0xfe80 == 0x0280 => {
                let reg = addr as u8 & 7;
                let mut value = self.riot.read(reg, self.pads);
                if reg == 2
                    && (self.pads[0] | self.pads[1]) & PAUSE != 0
                    && self.riot.read(3, self.pads) & 8 == 0
                {
                    value &= !8;
                }
                value
            }
            _ => self.mem.read(addr),
        }
    }

    fn write(&mut self, addr: u16, data: u8) {
        while self.x < self.halt_until {
            self.tick();
        }
        self.transfer(addr);
        match addr {
            _ if addr & 0xfcff == 0x24 => self.wsync = true,
            _ if (0x20..0x40).contains(&(addr & 0xfcff)) => self.maria.write(addr as u8, data),
            _ if (0x15..=0x1a).contains(&(addr & 0xfcff)) => self.sound.write(addr as u8, data),
            _ if addr & 0xfe80 == 0x0280 => {
                self.riot.write(addr as u8 & 31, data);
                self.riot.update_pins(self.pads);
            }
            _ => self.mem.write(addr, data),
        }
    }

    // Display-list interrupts use the non-maskable vector. They complete
    // the interrupted instruction first and push status with B clear.
    fn interrupt(&mut self) {
        self.nmi = false;
        self.read(self.cpu.pc);
        self.read(self.cpu.pc);
        let [lo, hi] = self.cpu.pc.to_le_bytes();
        for v in [hi, lo, self.cpu.p & !0x10 | 0x20] {
            self.write(0x0100 | u16::from(self.cpu.s), v);
            self.cpu.s = self.cpu.s.wrapping_sub(1);
        }
        self.cpu.p |= 4;
        self.cpu.pc = u16::from_le_bytes([self.read(0xfffa), self.read(0xfffb)]);
    }

    fn restore(&mut self, bytes: &[u8]) -> Result<(), BadState> {
        // Quick Resume is taken only between frames. The last instruction
        // may have run a few bus cycles into line zero of the next frame.
        let mut data = bytes;
        if take(&mut data, MAGIC.len())? != MAGIC {
            return Err(BadState);
        }
        let mut game = 0u64;
        game.load(&mut data)?;
        if game != self.image_id {
            return Err(BadState);
        }
        self.load(&mut data)?;
        if !data.is_empty()
            || !self.mem.cart.valid()
            || !self.sound.valid()
            || !self.riot.valid()
            || !self.maria.valid()
            || self.cpu.p & 0x30 != 0x20
            || self.slow_phase >= 6
            || self.line != 0
            || self.x >= 64
            || self.halt_until != 0
        {
            return Err(BadState);
        }
        self.audio.clear();
        Ok(())
    }
}

impl Machine for A7800 {
    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }

    fn frame_hz(&self) -> f64 {
        7_159_090.0 / f64::from(LINES) / f64::from(LINE)
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.pads = [joystick(pads[0]), joystick(pads[1])];
        self.riot.update_pins(self.pads);
        self.audio.clear();
        self.complete = false;
        while !self.complete {
            self.wait_for_bus();
            if self.complete {
                break;
            }
            if self.nmi && !self.cpu.jammed {
                self.interrupt();
            } else {
                self.step();
            }
        }
    }

    fn pixels(&self) -> &[u16] {
        &self.pixels
    }

    fn audio(&self) -> &[i16] {
        &self.audio
    }

    fn fault(&self) -> Option<String> {
        self.cpu
            .jammed
            .then(|| format!("Atari 7800 CPU jammed at ${:04x}", self.cpu.pc.wrapping_sub(1)))
    }

    fn save_state(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(MAX_STATE);
        bytes.extend_from_slice(MAGIC);
        self.image_id.save(&mut bytes);
        self.save(&mut bytes);
        checksum(&bytes).save(&mut bytes);
        bytes
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let error = "invalid or mismatched Atari 7800 state";
        if !(8..=MAX_STATE).contains(&data.len()) {
            return Err(error.into());
        }
        let (body, sum) = data.split_at(data.len() - 8);
        if checksum(body).to_le_bytes() != sum {
            return Err(error.into());
        }
        let mut next = self.clone();
        next.restore(body).map_err(|_| error)?;
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
