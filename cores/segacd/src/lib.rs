//! Sega CD / Mega-CD. The host supplies one data track, two pads and
//! a frame clock. No filesystem, firmware or game-specific code.
mod boot;
mod disc;
mod drive;
mod main_bus;
mod pcm;
mod stamp;
mod sub_bus;
#[cfg(test)]
mod tests;

use disc::{Disc, fingerprint};
use m68k::Cpu;
use main_bus::Main;
use retro::{Machine, pad};
use savestate::{BadState, State, state};

const SUB_HZ: u32 = 12_500_000;
const LINE: u32 = 3420;
const STATE: &[u8] = b"SOLSCD\x01";

#[derive(Clone)]
pub struct SegaCd {
    main: Cpu,
    sub: Cpu,
    z80: z80::Z80,
    hw: Main,
    main_debt: u32,
    z_credit: i32,
    sub_phase: u64,
    sub_credit: i32,
    stopped: u8,
    samples: Vec<i16>,
}

state!(SegaCd {
    main,
    sub,
    z80,
    hw,
    main_debt,
    z_credit,
    sub_phase,
    sub_credit,
    stopped
});

fn controller(input: u32) -> u16 {
    [
        (pad::UP, md::UP),
        (pad::DOWN, md::DOWN),
        (pad::LEFT, md::LEFT),
        (pad::RIGHT, md::RIGHT),
        (pad::WEST, md::A),
        (pad::SOUTH, md::B),
        (pad::EAST, md::C),
        (pad::START, md::START),
        (pad::L1, md::X),
        (pad::NORTH, md::Y),
        (pad::R1, md::Z),
        (pad::SELECT, md::MODE),
    ]
    .into_iter()
    .filter(|(bit, _)| input & bit != 0)
    .fold(0, |mask, (_, key)| mask | key)
}

impl SegaCd {
    pub fn new(image: &[u8]) -> Result<Self, String> {
        Self::with_track(image.to_vec())
    }

    /// Keep a host buffer or a read-only mapping alive across resets and restores.
    pub fn with_track(image: impl std::ops::Deref<Target = [u8]> + Send + Sync + 'static) -> Result<Self, String> {
        let mut hw = Main::new(Disc::parse(image)?);
        boot::install(&mut hw)?;
        // H40 Mode 5 with a two-byte increment at the IP handoff.
        for reg in [0x8004, 0x8114, 0x8230, 0x8407, 0x8568, 0x8c81, 0x8f02] {
            hw.vdp.write_control(reg);
        }
        let mut main = Cpu::new();
        let mut sub = Cpu::new();
        main.reset(&mut hw);
        sub.reset(&mut hw.cd);
        Ok(Self {
            main,
            sub,
            z80: z80::Z80::new(),
            hw,
            main_debt: 0,
            z_credit: 0,
            sub_phase: 0,
            sub_credit: 0,
            stopped: 0,
            samples: Vec::with_capacity(1924),
        })
    }

    fn clock(&self) -> u32 {
        if self.hw.pal() {
            53_203_424
        } else {
            53_693_175
        }
    }
    fn lines(&self) -> u16 {
        if self.hw.pal() { 313 } else { 262 }
    }

    fn main_step(&mut self, remaining: u32) -> u32 {
        if self.hw.dma_wait > 0 {
            let wait = self.hw.dma_wait.min(remaining);
            self.hw.dma_wait -= wait;
            return wait;
        }
        if self.main.pc == boot::UNHANDLED {
            self.stopped = 1;
            return remaining;
        }
        let level = self.hw.vdp.irq_level();
        let mut cycles = self.main.interrupt(&mut self.hw, level);
        if cycles != 0 {
            self.hw.vdp.ack_irq(level);
        } else {
            cycles = self.main.step(&mut self.hw);
        }
        cycles.clamp(1, 4096) * 7
    }

    fn advance(&mut self, master: u32) {
        if self.hw.zreset_pending {
            self.z80.reset();
            self.hw.zreset_pending = false;
        }
        if self.hw.zreset || self.hw.busreq {
            self.z_credit = 0;
        } else {
            self.z_credit += master as i32;
            while self.z_credit > 0 {
                self.z_credit -= self.z80.step(&mut self.hw).clamp(1, 4096) as i32 * 15;
            }
        }
        self.hw.sound_clocks += master;
        self.hw.io.advance(master);

        // Both expansion clocks are independent of the TV region.
        let hz = u64::from(self.clock());
        self.sub_phase += u64::from(master) * u64::from(SUB_HZ);
        let cycles = (self.sub_phase / hz) as u32;
        self.sub_phase %= hz;
        let board = &mut self.hw.cd;
        board.advance(cycles);
        if !board.running() {
            self.sub_credit = 0;
            return;
        }
        if board.reset {
            self.sub.reset(board);
            board.reset = false;
        }
        self.sub_credit += cycles as i32;
        while self.sub_credit > 0 {
            if self.sub.pc == boot::UNHANDLED {
                self.stopped = 2;
                self.sub_credit = 0;
                break;
            }
            let level = board.irq();
            let mut used = self.sub.interrupt(board, level);
            if used != 0 {
                board.ack_irq(level);
            } else {
                if self.sub.pc == boot::CDBIOS
                    && !self.sub.stopped
                    && board.prg[0x5f22..0x5f24] == [0x4e, 0x75]
                {
                    used = board.bios(&mut self.sub);
                }
                used += self.sub.step(board);
            }
            self.sub_credit -= used.clamp(1, 16384) as i32;
        }
    }

    fn decode(&mut self, mut input: &[u8]) -> Result<(), BadState> {
        if savestate::take(&mut input, STATE.len())? != STATE {
            return Err(BadState);
        }
        let mut id = 0u64;
        id.load(&mut input)?;
        if id != self.hw.cd.disc.id {
            return Err(BadState);
        }
        self.load(&mut input)?;
        if !input.is_empty()
            || self.main_debt > 28672
            || !(-61440..=0).contains(&self.z_credit)
            || self.sub_phase >= u64::from(self.clock())
            || !(-16384..=0).contains(&self.sub_credit)
            || self.stopped > 2
            || !self.hw.valid()
            || !self.z80.validate()
        {
            return Err(BadState);
        }
        self.samples.clear();
        self.hw.sound.begin_frame();
        Ok(())
    }
}

impl Machine for SegaCd {
    fn size(&self) -> (usize, usize) {
        self.hw.vdp.dimensions()
    }
    fn pixel_aspect(&self) -> f64 {
        if self.size().0 == 320 {
            32.0 / 35.0
        } else {
            8.0 / 7.0
        }
    }
    fn frame_hz(&self) -> f64 {
        f64::from(self.clock()) / f64::from(LINE * u32::from(self.lines()))
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.samples.clear();
        self.hw.io.pads = [controller(pads[0]), controller(pads[1])];
        for line in 0..self.lines() {
            if self.stopped != 0 {
                break;
            }
            // Drain one line at a time. RESET can clear the FM sample
            // buffer partway through a frame.
            self.hw.sound.begin_frame();
            self.hw.vdp.start_line(line, self.hw.pal());
            self.hw.vdp.render_line();
            self.z80.irq = line as usize == self.size().1;
            let mut elapsed = self.main_debt;
            while elapsed < LINE {
                self.hw.vdp.set_line_cycles((elapsed / 7) as u16);
                let master = self.main_step(LINE - elapsed);
                self.advance(master);
                elapsed += master;
            }
            self.main_debt = elapsed - LINE;
            self.hw.sound_now();
            for pair in self.hw.sound.audio().chunks_exact(2) {
                let [l, r] = self.hw.cd.pcm.sample();
                self.samples
                    .extend([pair[0].saturating_add(l), pair[1].saturating_add(r)]);
            }
        }
    }

    fn pixels(&self) -> &[u16] {
        self.hw.vdp.frame()
    }
    fn audio(&self) -> &[i16] {
        &self.samples
    }
    fn fault(&self) -> Option<String> {
        match self.stopped {
            1 => Some("unhandled main 68000 exception".into()),
            2 => Some("unhandled sub 68000 exception".into()),
            _ => None,
        }
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1024 * 1024);
        out.extend_from_slice(STATE);
        self.hw.cd.disc.id.save(&mut out);
        self.save(&mut out);
        fingerprint(&out).save(&mut out);
        out
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let (payload, check) = data.split_at(data.len().saturating_sub(8));
        if check != fingerprint(payload).to_le_bytes() {
            return Err("damaged Sega CD state".into());
        }
        let mut candidate = self.clone();
        candidate
            .decode(payload)
            .map_err(|_| "invalid Sega CD state or different disc")?;
        *self = candidate;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.hw.cd.backup.clone())
    }
    fn load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() != self.hw.cd.backup.len() {
            return Err("Sega CD backup RAM must be 8192 bytes".into());
        }
        self.hw.cd.backup.copy_from_slice(data);
        Ok(())
    }
}
