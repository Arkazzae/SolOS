//! Neo Geo AES. A plain .neo cartridge supplies all executable code and data.
mod cart;
mod messages;
mod sound;
mod system;
mod video;

use cart::Cart;
use retro::Machine;
use savestate::{BadState, State, state};
use system::Board;
use video::{HEIGHT, WIDTH};

const MASTER: u32 = 24_167_829;
const HEADER: &[u8] = b"SOLNEO\x01";

#[derive(Clone)]
pub struct NeoGeo {
    cpu: m68k::Cpu,
    board: Board,
    cycles: u32,
    sample_phase: u32,
    frame: Vec<u16>,
    audio: Vec<i16>,
}
state!(NeoGeo {
    cpu,
    board,
    cycles,
    sample_phase,
    frame
});

impl NeoGeo {
    pub fn new(image: &[u8]) -> Result<Self, String> {
        let mut board = Board::new(Cart::parse(image)?);
        let mut cpu = m68k::Cpu::new();
        cpu.reset(&mut board);
        if cpu.pc == 0xc00402 {
            cpu.pc = 0x122;
        }
        Ok(Self {
            cpu,
            board,
            cycles: 0,
            sample_phase: 0,
            frame: vec![0; WIDTH * HEIGHT],
            audio: Vec::with_capacity(1728),
        })
    }

    fn slice(&mut self) {
        // 96 master clocks = 24 pixels = 48 main cycles = 16 sound cycles.
        while self.cycles < 48 && self.board.fault.is_none() {
            let irq = self.board.video.irq();
            let cost = self.cpu.interrupt(&mut self.board, irq);
            if cost != 0 {
                self.cycles += cost;
            } else if self.cpu.stopped {
                self.cycles = 48;
            } else {
                if self.cpu.pc & 0xffffff == 0xc00444 {
                    self.board.next_request(&mut self.cpu);
                }
                let count = self.cpu.instructions;
                self.cycles += self.cpu.step(&mut self.board).max(1);
                if self.cpu.instructions == count {
                    self.board.fault = Some(self.cpu.pc);
                }
            }
        }
        self.cycles = self.cycles.saturating_sub(48);
        self.board.video.tick(24);
        self.board.sound.run(&self.board.cart.music);
        self.sample_phase += 96 * 48_000;
        if self.sample_phase >= MASTER {
            self.sample_phase -= MASTER;
            self.audio
                .extend(self.board.sound.sample(&self.board.cart.samples));
        }
    }

    fn restore(&mut self, data: &[u8]) -> Result<(), BadState> {
        let mut input = data.strip_prefix(HEADER).ok_or(BadState)?;
        let mut id = 0u32;
        let mut crc = 0u32;
        id.load(&mut input)?;
        crc.load(&mut input)?;
        if id != self.board.cart.id || crc != crc32fast::hash(input) {
            return Err(BadState);
        }
        let mut candidate = self.clone();
        candidate.load(&mut input)?;
        if !input.is_empty()
            || candidate.sample_phase >= MASTER
            || candidate.cycles > 256
            || !candidate.board.sound.valid()
            || !candidate.board.video.valid()
            || candidate.board.bank > 7
        {
            return Err(BadState);
        }
        candidate.audio.clear();
        *self = candidate;
        Ok(())
    }
}

impl Machine for NeoGeo {
    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }

    fn pixel_aspect(&self) -> f64 {
        14.0 / 15.0
    }

    fn frame_hz(&self) -> f64 {
        f64::from(MASTER) / (4.0 * 384.0 * 264.0)
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.audio.clear();
        self.board.pads = [system::buttons(pads[0]), system::buttons(pads[1])];
        // Enter at vertical blank so interrupt handlers sample the new pads
        // before any visible lines. The first frame starts at reset instead.
        if self.cpu.instructions != 0 {
            self.board.video.vblank();
        }
        for line in (0x1f0..0x200).chain(0xf8..0x1f0) {
            self.board.video.line = line;
            if (0x110..0x1f0).contains(&line) {
                let y = usize::from(line - 0x110);
                let out = &mut self.frame[y * WIDTH..(y + 1) * WIDTH];
                self.board.video.render(y, &self.board.cart, out);
            }
            for _ in 0..16 {
                self.slice();
            }
        }
    }

    fn pixels(&self) -> &[u16] {
        &self.frame
    }

    fn audio(&self) -> &[i16] {
        &self.audio
    }

    fn fault(&self) -> Option<String> {
        self.board
            .fault
            .map(|pc| format!("Neo Geo halted or reached an unsupported system call at ${pc:06X}"))
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = HEADER.to_vec();
        self.board.cart.id.save(&mut out);
        let at = out.len();
        0u32.save(&mut out);
        self.save(&mut out);
        let crc = crc32fast::hash(&out[at + 4..]);
        out[at..at + 4].copy_from_slice(&crc.to_le_bytes());
        out
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.restore(data)
            .map_err(|_| "invalid or mismatched Neo Geo state".into())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.board.card.clone())
    }

    fn load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() != self.board.card.len() {
            return Err("Neo Geo requires a 2 KiB card".into());
        }
        self.board.card.copy_from_slice(data);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
