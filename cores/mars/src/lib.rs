//! Sega 32X cartridge core. Hosts supply a raw homebrew image and two
//! controllers and take RGB565 scanlines, stereo PCM and Quick Resume states.
mod adapter;
mod base;
mod cart;
mod pwm;
mod sh;
mod video;

use adapter::{PWM, VINT};
use base::Base;
use cart::{Cart, fingerprint};
use md::{HEIGHT, WIDTH};
use retro::{Machine, pad};
use savestate::{BadState, State, state};
use sh::Processor;

const HEADER: &[u8] = b"SOL32X\x01";
const LINE: u32 = 3420;
const SLICE: u32 = 228;

#[derive(Clone)]
pub struct Mars {
    cpu: m68k::Cpu,
    z80: z80::Z80,
    sh: [Processor; 2],
    base: Base,
    fraction: u32,
    held: bool,
    height: usize,
    frame: Vec<u16>,
    audio: Vec<i16>,
}
state!(Mars {
    cpu,
    z80,
    sh,
    base,
    fraction,
    held,
    height
});

impl Mars {
    pub fn new(image: &[u8]) -> Result<Self, String> {
        let mut base = Base::new(Cart::parse(image)?);
        let mut cpu = m68k::Cpu::new();
        cpu.reset(&mut base);
        // Handoff to the 68000 application in the fixed cartridge window.
        // Leave the six-byte jump table mapped for subsequent exceptions.
        cpu.pc = 0x880800;
        Ok(Self {
            cpu,
            z80: z80::Z80::new(),
            sh: std::array::from_fn(|i| Processor::new(&base.addon, i)),
            base,
            fraction: 0,
            held: false,
            height: 224,
            frame: vec![0; WIDTH * HEIGHT],
            audio: Vec::with_capacity(2048),
        })
    }

    fn slice(&mut self, start: u32) {
        self.base.run(&mut self.cpu, &mut self.z80, SLICE, start);
        // 68000 = master / 7, Z80 = master / 15, SH-2 and PWM = 3 * master / 7.
        self.fraction += SLICE * 3;
        let clocks = self.fraction / 7;
        self.fraction %= 7;
        let hw = &mut self.base.addon;
        if hw.control & 3 == 3 {
            if self.held {
                hw.cart.copy_program(&mut hw.sdram);
                self.sh = std::array::from_fn(|i| Processor::new(hw, i));
                self.held = false;
            }
            for (index, cpu) in self.sh.iter_mut().enumerate() {
                cpu.run(hw, index, clocks);
            }
        } else {
            self.held = true;
        }
        hw.video.advance(clocks as u16);
        if hw.pwm.advance(clocks as u16) {
            hw.signal(PWM);
        }
        let samples = self.base.sound.audio();
        for &sample in &samples[self.audio.len()..] {
            self.audio
                .push(sample.saturating_add(hw.pwm.sample(self.audio.len() & 1)));
        }
    }

    fn render(&mut self, line: usize) {
        let mut opaque = [false; WIDTH];
        self.base.vdp.render_line_with_mask(&mut opaque);
        let (width, height) = self.base.vdp.dimensions();
        let pixels = &mut self.frame[line * WIDTH..(line + 1) * WIDTH];
        pixels.fill(0);
        if line < height {
            let left = (WIDTH - width) / 2;
            opaque.rotate_right(left);
            pixels[left..left + width]
                .copy_from_slice(&self.base.vdp.frame()[line * width..(line + 1) * width]);
        }
        self.base.addon.video.compose(line, pixels, &opaque);
    }

    fn restore(&mut self, data: &[u8]) -> Result<(), BadState> {
        let mut input = data.strip_prefix(HEADER).ok_or(BadState)?;
        let mut id = 0u64;
        let mut check = 0u64;
        id.load(&mut input)?;
        check.load(&mut input)?;
        if id != self.base.addon.cart.id || fingerprint(input) != check {
            return Err(BadState);
        }
        let mut candidate = self.clone();
        candidate.load(&mut input)?;
        if !input.is_empty()
            || !candidate.base.valid()
            || !candidate.z80.validate()
            || !candidate.sh.iter().all(Processor::valid)
            || candidate.fraction >= 7
            || !matches!(candidate.height, 224 | 240)
        {
            return Err(BadState);
        }
        candidate.frame.fill(0);
        candidate.audio.clear();
        candidate.base.sound.begin_frame();
        *self = candidate;
        Ok(())
    }
}

fn buttons(bits: u32) -> u16 {
    [
        (pad::UP, md::UP),
        (pad::DOWN, md::DOWN),
        (pad::LEFT, md::LEFT),
        (pad::RIGHT, md::RIGHT),
        (pad::WEST, md::A),
        (pad::SOUTH, md::B),
        (pad::EAST, md::C),
        (pad::L1, md::X),
        (pad::NORTH, md::Y),
        (pad::R1, md::Z),
        (pad::START, md::START),
        (pad::SELECT, md::MODE),
    ]
    .into_iter()
    .fold(0, |v, (bit, pin)| if bits & bit != 0 { v | pin } else { v })
}

impl Machine for Mars {
    fn size(&self) -> (usize, usize) {
        (WIDTH, self.height)
    }

    fn pixel_aspect(&self) -> f64 {
        32.0 / 35.0
    }

    fn frame_hz(&self) -> f64 {
        if self.base.addon.cart.pal() {
            53_203_424.0 / (313.0 * f64::from(LINE))
        } else {
            53_693_175.0 / (262.0 * f64::from(LINE))
        }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.base.io.pads = [buttons(pads[0]), buttons(pads[1])];
        self.base.sound.begin_frame();
        self.audio.clear();
        let pal = self.base.addon.cart.pal();
        self.height = self.base.addon.video.height(pal);
        let lines = if pal { 313 } else { 262 };
        for line in 0..lines {
            self.base.vdp.start_line(line as u16, pal);
            self.z80.irq = line == self.base.vdp.dimensions().1;
            self.base.addon.video.begin_line(line >= self.height);
            if line == self.height {
                self.base.addon.signal(VINT);
            } else if line < self.height {
                self.render(line);
            }
            for part in 0..LINE / SLICE {
                if part == 12 {
                    self.base.addon.hblank();
                }
                self.slice(part * SLICE);
            }
        }
    }

    fn pixels(&self) -> &[u16] {
        &self.frame[..WIDTH * self.height]
    }

    fn audio(&self) -> &[i16] {
        &self.audio
    }

    fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(700_000);
        out.extend_from_slice(HEADER);
        self.base.addon.cart.id.save(&mut out);
        let offset = out.len();
        0u64.save(&mut out);
        self.save(&mut out);
        let hash = fingerprint(&out[offset + 8..]);
        out[offset..offset + 8].copy_from_slice(&hash.to_le_bytes());
        out
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.restore(data)
            .map_err(|_| "invalid 32X state or different cartridge".into())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        let ram = &self.base.addon.cart.ram;
        (!ram.is_empty()).then(|| ram.clone())
    }

    fn load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        let ram = &mut self.base.addon.cart.ram;
        if ram.is_empty() || ram.len() != data.len() {
            return Err("32X save RAM size does not match cartridge".into());
        }
        ram.copy_from_slice(data);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
