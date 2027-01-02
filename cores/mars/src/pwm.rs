//! Stereo pulse-width modulation. Each 12-bit pulse is held until the
//! next one is available. The mono register feeds both three-word FIFOs.
use savestate::state;

#[derive(Clone, Default)]
struct Channel {
    fifo: [u16; 3],
    count: usize,
    output: i16,
}
state!(Channel {
    fifo,
    count,
    output
});

impl Channel {
    fn status(&self) -> u16 {
        match self.count {
            0 => 0x4000,
            3 => 0x8000,
            _ => 0,
        }
    }

    fn push(&mut self, pulse: u16) {
        if self.count == 3 {
            self.fifo.rotate_left(1);
            self.count -= 1;
        }
        self.fifo[self.count] = pulse & 0x0fff;
        self.count += 1;
    }

    fn tick(&mut self, period: u16) {
        if self.count > 0 {
            let width = self.fifo[0].saturating_sub(1).min(period);
            self.output = ((i32::from(width) * 32768 / i32::from(period)) - 16384) as i16;
            self.fifo.rotate_left(1);
            self.count -= 1;
        }
    }
}

#[derive(Clone, Default)]
pub struct Pwm {
    control: u16,
    cycle: u16,
    phase: u16,
    timer: u16,
    latch: [u16; 3],
    channels: [Channel; 2],
    pub request: bool,
}
state!(Pwm {
    control,
    cycle,
    phase,
    timer,
    latch,
    channels,
    request
});

impl Pwm {
    pub fn valid(&self) -> bool {
        self.channels.iter().all(|c| c.count <= 3)
            && self.phase < 4096
            && self.cycle < 4096
            && self.timer < 16
    }

    pub fn read(&self, reg: u32) -> u16 {
        match reg {
            0x30 => self.control,
            0x32 => self.cycle,
            0x34 => self.channels[0].status(),
            0x36 => self.channels[1].status(),
            _ => self.channels[0].status() & self.channels[1].status(),
        }
    }

    pub fn write(&mut self, reg: u32, value: u16, mask: u16, sh: bool) {
        if reg == 0x30 {
            let bits = mask & if sh { 0x0f8f } else { 0x0f };
            self.control = (self.control & !bits) | (value & bits);
            self.timer = 0;
            self.request = false;
        } else if reg == 0x32 {
            self.cycle = (self.cycle & !mask) | (value & mask & 0xfff);
            self.phase = 0;
        } else {
            let index = ((reg - 0x34) / 2) as usize;
            let pulse = (self.latch[index] & !mask) | (value & mask);
            self.latch[index] = pulse;
            if mask & 255 != 0 {
                for (i, channel) in self.channels.iter_mut().enumerate() {
                    if i == index || index == 2 {
                        channel.push(pulse);
                    }
                }
            }
        }
    }

    pub fn advance(&mut self, cycles: u16) -> bool {
        let period = self.cycle.wrapping_sub(1) & 4095;
        if self.control & 15 == 0 || period == 0 {
            return false;
        }
        let count = self.control >> 8;
        let interval = if count == 0 { 16 } else { count };
        self.phase += cycles;
        let mut irq = false;
        while self.phase >= period {
            self.phase -= period;
            for channel in &mut self.channels {
                channel.tick(period);
            }
            self.timer += 1;
            if self.timer >= interval {
                self.timer = 0;
                irq = true;
                self.request = self.control & 128 != 0;
            }
        }
        irq
    }

    pub fn sample(&self, side: usize) -> i16 {
        match (self.control >> (2 * side)) & 3 {
            1 => self.channels[side].output,
            2 => self.channels[side ^ 1].output,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_routing_and_timer_are_clocked_by_the_sh_bus() {
        let mut pwm = Pwm::default();
        pwm.write(0x30, 0x28a, !0, true);
        pwm.write(0x32, 101, !0, true);
        for n in [51, 101, 51, 1] {
            pwm.write(0x34, n, !0, true);
        }
        pwm.write(0x36, 1, !0, true);
        assert_eq!(pwm.read(0x34), 0x8000);
        assert!(!pwm.advance(100));
        assert_eq!([pwm.sample(0), pwm.sample(1)], [-16384, 16384]);
        assert!(pwm.advance(100) && pwm.request);
        assert_eq!(pwm.sample(1), 0);
        assert_eq!(pwm.read(0x36), 0x4000);
    }
}
