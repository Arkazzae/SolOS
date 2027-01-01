//! S-SMP: SPC700, 64 KiB sound RAM, timers and four bidirectional ports.
//! Its independent oscillator runs at 1.024 MHz, for both PAL and NTSC.
use crate::{dsp::Dsp, spc};
use savestate::state;

#[path = "apu_sync.rs"]
mod sync;

pub(crate) const CLOCK_HZ: u64 = 1_024_000;

/// The DSP step an SPC file's playback starts at: snes_spc's DSP, started with
/// it, then reads and writes each register in the same clock as this one.
const SPC_STEP: u8 = 1;

// The documented S-SMP IPL instruction stream. Executed by the SPC700,
// including its byte upload protocol; no synthetic port acknowledgements.
// Disassembly: https://problemkaputt.de/fullsnes.htm#snesapumaincpucommunicationport
const IPL: [u8; 64] = [
    0xcd, 0xef, 0xbd, 0xe8, 0x00, 0xc6, 0x1d, 0xd0, 0xfc, 0x8f, 0xaa, 0xf4, 0x8f, 0xbb, 0xf5, 0x78,
    0xcc, 0xf4, 0xd0, 0xfb, 0x2f, 0x19, 0xeb, 0xf4, 0xd0, 0xfc, 0x7e, 0xf4, 0xd0, 0x0b, 0xe4, 0xf5,
    0xcb, 0xf4, 0xd7, 0x00, 0xfc, 0xd0, 0xf3, 0xab, 0x01, 0x10, 0xef, 0x7e, 0xf4, 0x10, 0xeb, 0xba,
    0xf6, 0xda, 0x00, 0xba, 0xf4, 0xc4, 0xf4, 0xdd, 0x5d, 0xd0, 0xdb, 0x1f, 0x00, 0x00, 0xc0, 0xff,
];

#[derive(Clone)]
pub(crate) struct Apu {
    pub cpu: spc::Cpu,
    pub bus: Bus,
    // Kept as a named record after the positional machine state.
    prefix: sync::Prefix,
}
state!(Apu { cpu, bus });

impl Apu {
    pub fn new() -> Self {
        Self {
            cpu: spc::Cpu::new(),
            bus: Bus::new(),
            prefix: sync::Prefix::default(),
        }
    }
    pub fn run_until(&mut self, clock: u64) {
        // Standalone SPC playback has no host processor to synchronise to.
        debug_assert!(!self.prefix.active());
        // A state may have been loaded since.
        self.bus.set_dsp_due();
        while self.bus.clocks < clock {
            self.cpu.step(&mut self.bus);
        }
        self.bus.catch_up();
    }
    /// The sound CPU's state as an SPC file (v0.30, no ID666 tag): RAM with
    /// its I/O bytes as the registers stand, the SPC700's registers and the
    /// DSP's. For comparing the DSP with other players.
    pub fn spc_file(&self) -> Vec<u8> {
        // The SPC format has no place for an instruction in progress. Finish
        // it in a snapshot so exporting never changes the running machine.
        if self.prefix.active() {
            let mut snapshot = self.clone();
            snapshot.finish_instruction();
            return snapshot.spc_file();
        }
        let bus = &self.bus;
        let mut out = vec![0u8; 0x10200];
        out[..33].copy_from_slice(b"SNES-SPC700 Sound File Data v0.30");
        out[33..36].copy_from_slice(&[26, 26, 27]);
        out[36] = 30;
        let r = self.cpu.r;
        out[0x25..0x27].copy_from_slice(&r.pc.to_le_bytes());
        out[0x27..0x2c].copy_from_slice(&[r.a, r.x, r.y, r.psw, r.sp]);
        let ram = &mut out[0x100..0x10100];
        ram.copy_from_slice(&bus.ram);
        ram[0xf0] = bus.test;
        ram[0xf1] = bus.control;
        ram[0xf2] = bus.dsp_addr;
        ram[0xf3] = bus.dsp.read(bus.dsp_addr);
        ram[0xf4..0xf8].copy_from_slice(&bus.input);
        ram[0xf8..0xfa].copy_from_slice(&bus.aux);
        ram[0xfa..0xfd].copy_from_slice(&bus.target);
        ram[0xfd..0x100].copy_from_slice(&bus.output);
        out[0x10100..0x10180].copy_from_slice(bus.dsp.registers());
        out[0x101c0..0x10200].copy_from_slice(&bus.ram[0xffc0..]);
        out
    }

    /// The sound CPU from an SPC file, as snes_spc 0.9.0 loads one: the I/O
    /// registers from RAM F0-FF (TEST as at power-on), timers from their
    /// targets and outputs with the dividers at zero, the DSP's registers
    /// with KON's voices keyed; the echo buffer cleared to FFh, as Game
    /// Music Emu does when it starts a track.
    pub fn from_spc(file: &[u8]) -> Option<Apu> {
        if file.len() < 0x10180 || !file.starts_with(b"SNES-SPC700 Sound File Data") {
            return None;
        }
        let mut apu = Apu::new();
        let r = &mut apu.cpu.r;
        r.pc = u16::from_le_bytes([file[0x25], file[0x26]]);
        (r.a, r.x, r.y, r.psw, r.sp) = (file[0x27], file[0x28], file[0x29], file[0x2a], file[0x2b]);
        let bus = &mut apu.bus;
        bus.ram.copy_from_slice(&file[0x100..0x10100]);
        let io = &file[0x1f0..0x200];
        bus.control = io[1];
        bus.dsp_addr = io[2];
        bus.input.copy_from_slice(&io[4..8]);
        bus.aux.copy_from_slice(&io[8..10]);
        bus.target.copy_from_slice(&io[10..13]);
        for (out, &v) in bus.output.iter_mut().zip(&io[13..16]) {
            *out = v & 15;
        }
        bus.dsp.load_registers(&file[0x10100..0x10180], SPC_STEP);
        let regs = bus.dsp.registers();
        if regs[0x6c] & 0x20 == 0 {
            let start = usize::from(regs[0x6d]) * 0x100;
            let end = (start + 0x800 * usize::from(regs[0x7d] & 15)).min(0x10000);
            bus.ram[start..end].fill(0xff);
        }
        Some(apu)
    }

    pub fn valid_state(&self) -> bool {
        self.bus.phase < 128
            && self.bus.output.iter().all(|&v| v < 16)
            && self.bus.dsp.valid_state()
    }
}

#[derive(Clone)]
pub(crate) struct Bus {
    pub ram: Vec<u8>,
    pub clocks: u64,
    pub input: [u8; 4],
    pub ports: [u8; 4],
    control: u8,
    test: u8,
    dsp_addr: u8,
    pub dsp: Dsp,
    aux: [u8; 2],
    target: [u8; 3],
    counter: [u8; 3],
    output: [u8; 3],
    phase: u8,
    /// When set, the sound CPU's DSP register and RAM writes, for replaying
    /// them into another DSP (play-spc); not machine state.
    pub writes: Option<Vec<[u8; 8]>>,
    /// DSP steps (SPC700 clocks) not run yet. The DSP catches up before
    /// anything that could see the difference, so this is not machine state:
    /// it is zero whenever the APU stops.
    dsp_lag: u32,
    /// The lag at which reads wait for the DSP (set_dsp_due); 0 until set.
    dsp_due: u32,
}
state!(Bus {
    ram,
    clocks,
    input,
    ports,
    control,
    test,
    dsp_addr,
    dsp,
    aux,
    target,
    counter,
    output,
    phase
});

impl Bus {
    fn new() -> Self {
        Self {
            ram: vec![0; 65536],
            clocks: 0,
            input: [0; 4],
            ports: [0; 4],
            control: 0x80,
            test: 0x0a,
            dsp_addr: 0xff,
            dsp: Dsp::new(),
            aux: [0xff; 2],
            target: [0; 3],
            counter: [0; 3],
            output: [0; 3],
            phase: 0,
            writes: None,
            dsp_lag: 0,
            dsp_due: 0,
        }
    }

    #[inline]
    fn tick(&mut self, cycles: u32) {
        if cycles != 1 {
            self.tick_many(cycles);
            return;
        }
        self.clocks += 1;
        self.phase = (self.phase + 1) & 127;
        self.dsp_lag += 1;
        if self.phase & 15 == 0 && self.test & 9 == 8 && self.control & 7 != 0 {
            self.clock_timers(u32::from(self.phase == 0), 1);
        }
    }

    #[inline(never)]
    fn tick_many(&mut self, cycles: u32) {
        let old_phase = u64::from(self.phase);
        let phase = old_phase + u64::from(cycles);
        self.clocks += u64::from(cycles);
        self.phase = phase as u8 & 127;
        self.dsp_lag += cycles;
        // Timers do not access sound RAM, so their edges commute with DSP
        // samples within one bus access. CPU register side effects follow
        // tick(), preserving read-to-clear and target/enable timing.
        if self.test & 9 == 8 && self.control & 7 != 0 {
            let fast = (phase >> 4) - (old_phase >> 4);
            if fast != 0 {
                self.clock_timers((phase >> 7) as u32, fast as u32);
            }
        }
    }

    #[inline(never)]
    fn clock_timers(&mut self, slow: u32, fast: u32) {
        for i in 0..3 {
            if self.control & (1 << i) == 0 {
                continue;
            }
            for _ in 0..if i == 2 { fast } else { slow } {
                self.counter[i] = self.counter[i].wrapping_add(1);
                if self.counter[i] == self.target[i] {
                    self.counter[i] = 0;
                    self.output[i] = (self.output[i] + 1) & 15;
                }
            }
        }
    }

    fn access_cycles(&self, addr: u16) -> u32 {
        if self.test & 0xf0 == 0 {
            return 1;
        }
        let io = (0xf0..=0xff).contains(&addr) || self.control & 0x80 != 0 && addr >= 0xffc0;
        let setting = if io {
            self.test >> 6
        } else {
            self.test >> 4 & 3
        };
        [1, 2, 5, 10][usize::from(setting)]
    }

    // TEST's slow settings take 5 or 10 DSP clocks per bus access but
    // the timer dividers see 4 or 8. Count from the start of this access
    // so a CPU sync in a wait state cannot change its length.
    #[inline]
    fn wait(&mut self, from: u32, to: u32) {
        if from == 0 && to == 1 {
            self.tick(1);
        } else {
            let extra = to / 5 - from / 5;
            self.tick(to - from - extra);
            self.clocks += u64::from(extra);
            self.dsp_lag += extra;
        }
    }

    fn set_test(&mut self, value: u8) {
        // The dividers count falling edges. Gating off a high prescaler
        // line generates one last edge, even between timer ticks.
        if self.test & 9 == 8 && value & 9 != 8 {
            self.clock_timers(u32::from(self.phase & 64 != 0), u32::from(self.phase & 8 != 0));
        }
        self.test = value;
    }

    fn ram_writable(&self) -> bool {
        self.test & 6 == 2
    }

    fn read_raw(&mut self, addr: u16) -> u8 {
        match addr {
            0xf0 | 0xf1 | 0xfa..=0xfc => 0,
            0xf2 => self.dsp_addr,
            0xf3 => self.dsp.read(self.dsp_addr),
            0xf4..=0xf7 => self.input[usize::from(addr - 0xf4)],
            0xf8 | 0xf9 => self.aux[usize::from(addr - 0xf8)],
            0xfd..=0xff => {
                let i = usize::from(addr - 0xfd);
                let v = self.output[i];
                self.output[i] = 0;
                v
            }
            0xffc0..=0xffff if self.control & 0x80 != 0 => IPL[usize::from(addr - 0xffc0)],
            _ if self.test & 4 != 0 => 0x5a,
            _ => self.ram[usize::from(addr)],
        }
    }

    fn write_raw(&mut self, addr: u16, value: u8, page_one: bool) {
        if self.writes.is_some() {
            self.log_write(addr, value);
        }
        if self.ram_writable() {
            self.ram[usize::from(addr)] = value;
        }
        match addr {
            0xf0 if !page_one => self.set_test(value),
            0xf1 => {
                for i in 0..3 {
                    if self.control & (1 << i) == 0 && value & (1 << i) != 0 {
                        self.counter[i] = 0;
                        self.output[i] = 0;
                    }
                }
                if value & 0x10 != 0 {
                    self.input[0] = 0;
                    self.input[1] = 0;
                }
                if value & 0x20 != 0 {
                    self.input[2] = 0;
                    self.input[3] = 0;
                }
                self.control = value;
            }
            0xf2 => self.dsp_addr = value,
            0xf3 => {
                self.dsp.write(self.dsp_addr, value);
            }
            0xf4..=0xf7 => self.ports[usize::from(addr - 0xf4)] = value,
            0xf8 | 0xf9 => self.aux[usize::from(addr - 0xf8)] = value,
            0xfa..=0xfc => self.target[usize::from(addr - 0xfa)] = value,
            _ => {}
        }
    }
}

impl Bus {
    /// One record a write: the clock (32 bits), 0 for a DSP register or 1 for
    /// a RAM byte, the address and the value.
    #[cold]
    fn log_write(&mut self, addr: u16, value: u8) {
        let clock = (self.clocks as u32).to_le_bytes();
        let record = |kind: u8, addr: u16| {
            let [lo, hi] = addr.to_le_bytes();
            [clock[0], clock[1], clock[2], clock[3], kind, lo, hi, value]
        };
        let ram = self.ram_writable().then(|| record(1, addr));
        let dsp = (addr == 0xf3 && self.dsp_addr < 0x80).then(|| record(0, u16::from(self.dsp_addr)));
        if let Some(log) = self.writes.as_mut() {
            log.extend(ram.into_iter().chain(dsp));
        }
    }
}

impl Bus {
    /// Runs the DSP steps owed, so the DSP stands where it would have, run a
    /// step every clock.
    #[inline(never)]
    pub fn catch_up(&mut self) {
        let steps = std::mem::take(&mut self.dsp_lag);
        self.dsp.run_steps(&mut self.ram, self.test & 2 != 0, steps);
        self.set_dsp_due();
    }

    /// Steps owed at which a read must wait for the DSP: those that reach
    /// the echo buffer's writes at T30-T31, counted from the DSP's next step.
    fn set_dsp_due(&mut self) {
        let step = self.dsp.step();
        self.dsp_due = if step == 31 { 1 } else { u32::from(30 - step.min(30)) + 1 };
    }
}

impl Bus {
    fn finish_read(&mut self, addr: u16) -> u8 {
        // The DSP's registers, or anything once the steps owed include the
        // echo buffer's writes.
        if self.dsp_lag >= self.dsp_due || addr == 0xf3 && self.dsp_lag != 0 {
            self.catch_up();
        }
        self.read_raw(addr)
    }
    fn finish_write(&mut self, addr: u16, value: u8, page_one: bool) {
        // Every write may be sound RAM the DSP reads, or its registers.
        if self.dsp_lag != 0 {
            self.catch_up();
        }
        self.write_raw(addr, value, page_one);
    }
}

impl spc::Bus for Bus {
    fn read(&mut self, addr: u16) -> u8 {
        self.wait(0, self.access_cycles(addr));
        self.finish_read(addr)
    }
    fn write(&mut self, addr: u16, value: u8, page_one: bool) {
        self.wait(0, self.access_cycles(addr));
        self.finish_write(addr, value, page_one);
    }
    fn idle(&mut self) {
        self.wait(0, self.access_cycles(0xf0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spc::Bus as _;
    use savestate::State;

    /// An SPC file keeps RAM, the SPC700's and DSP's registers and the I/O
    /// registers, and loads back as snes_spc loads one: dividers at zero,
    /// KON pending, the echo buffer cleared to FFh while echo writes are on.
    #[test]
    fn spc_files_round_trip_the_sound_cpu() {
        let mut apu = Apu::new();
        for (i, b) in apu.bus.ram.iter_mut().enumerate() {
            *b = (i * 7 + (i >> 8)) as u8;
        }
        apu.cpu.r.pc = 0x1234;
        (apu.cpu.r.a, apu.cpu.r.x, apu.cpu.r.y, apu.cpu.r.psw, apu.cpu.r.sp) = (1, 2, 3, 0x02, 0xef);
        apu.bus.write_raw(0xf1, 0x83, false);
        apu.bus.write_raw(0xfa, 0x40, false);
        apu.bus.input = [9, 8, 7, 6];
        apu.bus.output[0] = 5;
        for (reg, value) in [(0x4c, 0x81), (0x6c, 0x00), (0x6d, 0x60), (0x7d, 0x02), (0x0c, 0x7f)] {
            apu.bus.write_raw(0xf2, reg, false);
            apu.bus.write_raw(0xf3, value, false);
        }
        let file = apu.spc_file();
        assert_eq!(file.len(), 0x10200);
        let back = Apu::from_spc(&file).unwrap();
        assert_eq!(back.cpu.r.pc, 0x1234);
        assert_eq!((back.cpu.r.a, back.cpu.r.x, back.cpu.r.y, back.cpu.r.psw, back.cpu.r.sp), (1, 2, 3, 0x02, 0xef));
        assert_eq!((back.bus.control, back.bus.target[0], back.bus.input, back.bus.output[0]), (0x83, 0x40, [9, 8, 7, 6], 5));
        assert_eq!(back.bus.dsp.registers(), apu.bus.dsp.registers());
        // RAM as it was, but F0-FF as the registers stand.
        assert!(back.bus.ram[..0xf0] == apu.bus.ram[..0xf0] && back.bus.ram[0x100..0x6000] == apu.bus.ram[0x100..0x6000]);
        assert_eq!(back.bus.ram[0xf1], 0x83);
        assert!(back.bus.ram[0x6000..0x7000].iter().all(|&b| b == 0xff), "the echo buffer, 2 × 2 KiB");
        assert!(back.bus.ram[0x7000..] == apu.bus.ram[0x7000..]);
        assert!(Apu::from_spc(&file[..0x1000]).is_none());
    }

    fn tick_per_cycle(bus: &mut Bus, cycles: u32, access: bool) {
        for cycle in 1..=cycles {
            bus.clocks += 1;
            bus.dsp.run(&mut bus.ram, bus.test & 2 != 0);
            if access && cycle % 5 == 0 {
                continue;
            }
            bus.phase = (bus.phase + 1) & 127;
            if bus.test & 9 != 8 {
                continue;
            }
            for i in 0..3 {
                if bus.control & (1 << i) == 0 || bus.phase & if i == 2 { 15 } else { 127 } != 0 {
                    continue;
                }
                bus.counter[i] = bus.counter[i].wrapping_add(1);
                if bus.counter[i] == bus.target[i] {
                    bus.counter[i] = 0;
                    bus.output[i] = (bus.output[i] + 1) & 15;
                }
            }
        }
    }

    fn access_cycles_reference(bus: &Bus, addr: u16) -> u32 {
        let io = (0xf0..=0xff).contains(&addr) || bus.control & 0x80 != 0 && addr >= 0xffc0;
        let setting = if io { bus.test >> 6 } else { bus.test >> 4 & 3 };
        [1, 2, 5, 10][usize::from(setting)]
    }

    #[test]
    fn batched_clocks_match_every_cycle_with_live_brr_echo_and_timer_register_accesses() {
        let mut base = Bus::new();
        base.ram[0x100..0x104].copy_from_slice(&[0, 2, 0, 2]);
        base.ram[0x200..0x209]
            .copy_from_slice(&[0xc3, 0x77, 0x77, 0x99, 0x99, 0x77, 0x77, 0x99, 0x99]);
        for (reg, value) in [
            (0, 127),
            (1, 96),
            (2, 0),
            (3, 0x10),
            (7, 127),
            (0x0c, 127),
            (0x1c, 127),
            (0x2c, 64),
            (0x3c, 64),
            (0x0d, 50),
            (0x4d, 1),
            (0x5d, 1),
            (0x6d, 0x40),
            (0x7d, 1),
            (0x0f, 127),
            (0x6c, 0),
            (0x4c, 1),
        ] {
            base.dsp.write(reg, value);
        }
        base.dsp_addr = 0x0d;
        let mut heard_sound = false;
        let (mut actual, mut expected) = (Vec::new(), Vec::new());
        for phase in 0..128u8 {
            let mut fast = base.clone();
            // The DSP clock and timer phase are independent state fields.
            fast.clocks = 1000 + u64::from(phase) * 7;
            fast.phase = phase;
            fast.control = 0x87;
            fast.target = [0, 1, 255];
            fast.counter = [phase, phase.wrapping_mul(37), 255 - phase];
            let mut reference = fast.clone();
            for (step, cycles) in [
                0, 1, 2, 5, 10, 15, 16, 17, 31, 32, 33, 127, 128, 129, 511, 1024,
            ]
            .into_iter()
            .enumerate()
            {
                fast.tick(cycles);
                tick_per_cycle(&mut reference, cycles, false);
                let reg = [0xf0, 0xf1, 0xfa, 0xfb, 0xfc, 0xf3][step % 6];
                let value = phase.wrapping_mul(13) ^ (step as u8).wrapping_mul(29);
                fast.write(reg, value, false);
                let wait = access_cycles_reference(&reference, reg);
                tick_per_cycle(&mut reference, wait, true);
                reference.write_raw(reg, value, false);
                for reg in [0xfd + step as u16 % 3, 0xf3, 0x200, 0xffc0] {
                    let got = fast.read(reg);
                    let wait = access_cycles_reference(&reference, reg);
                    tick_per_cycle(&mut reference, wait, true);
                    assert_eq!(got, reference.read_raw(reg), "phase {phase}, step {step}");
                }
                actual.clear();
                expected.clear();
                fast.catch_up();
                fast.save(&mut actual);
                reference.save(&mut expected);
                assert!(actual == expected, "state at phase {phase}, step {step}");
                assert_eq!(fast.dsp.samples, reference.dsp.samples);
            }
            heard_sound |= fast.dsp.samples.iter().any(|&v| v != 0);
        }
        assert!(
            heard_sound,
            "the reference must exercise audible BRR output"
        );
    }

    #[test]
    fn timers_divide_prescale_clear_on_read_and_treat_zero_as_256() {
        let mut bus = Bus::new();
        bus.write_raw(0xfa, 2, false);
        bus.write_raw(0xfb, 1, false);
        bus.write_raw(0xfc, 3, false);
        bus.write_raw(0xf1, 7, false);
        bus.tick(127);
        assert_eq!(bus.output, [0, 0, 2]);
        bus.tick(1);
        assert_eq!(bus.output, [0, 1, 2]);
        bus.tick(128);
        assert_eq!(bus.output, [1, 2, 5]);
        assert_eq!(bus.read_raw(0xfd), 1);
        assert_eq!(bus.read_raw(0xfd), 0);
        assert_eq!(bus.read_raw(0xfe), 2);
        assert_eq!(bus.read_raw(0xff), 5);
        bus.write_raw(0xf1, 0, false);
        bus.write_raw(0xfc, 0, false);
        bus.write_raw(0xf1, 4, false);
        bus.tick(16 * 255);
        assert_eq!(bus.output[2], 0);
        bus.tick(16);
        assert_eq!(bus.output[2], 1);
        bus.tick(16 * 256 * 16);
        assert_eq!(bus.output[2], 1, "4-bit output wraps");
    }

    #[test]
    fn timer_prescaler_is_free_running_and_enabling_resets_the_divider() {
        let mut bus = Bus::new();
        bus.tick(8);
        bus.write_raw(0xfc, 1, false);
        bus.write_raw(0xf1, 4, false);
        bus.tick(7);
        assert_eq!(bus.output[2], 0);
        bus.tick(1);
        assert_eq!(bus.output[2], 1);
        bus.write_raw(0xf1, 4, false);
        assert_eq!(bus.output[2], 1, "already enabled does not reset");
        bus.write_raw(0xf1, 0, false);
        bus.write_raw(0xf1, 4, false);
        assert_eq!(bus.output[2], 0);
        bus.write_raw(0xf0, 2, false);
        bus.tick(128);
        assert_eq!(bus.output[2], 0, "TEST can disable timers");
    }

    #[test]
    fn stores_dummy_read_timer_output_except_postincrement() {
        let mut apu = Apu::new();
        apu.cpu.r.pc = 0x200;
        apu.bus.ram[0x200..0x203].copy_from_slice(&[0x8f, 0, 0xfd]); // MOV $FD,#0
        apu.bus.output[0] = 7;
        apu.cpu.step(&mut apu.bus);
        assert_eq!(apu.bus.output[0], 0);
        apu.cpu.r.pc = 0x200;
        apu.cpu.r.x = 0xfd;
        apu.bus.ram[0x200] = 0xaf; // MOV (X)+,A
        apu.bus.output[0] = 7;
        apu.cpu.step(&mut apu.bus);
        assert_eq!(apu.bus.output[0], 7);
    }

    #[test]
    fn ports_are_independent_and_control_clears_only_inputs() {
        let mut bus = Bus::new();
        bus.input = [1, 2, 3, 4];
        bus.write_raw(0xf4, 0xa5, false);
        assert_eq!(bus.read_raw(0xf4), 1);
        assert_eq!(bus.ports[0], 0xa5);
        bus.write_raw(0xf1, 0x90, false);
        assert_eq!(bus.input, [0, 0, 3, 4]);
        assert_eq!(bus.ports[0], 0xa5);
        bus.write_raw(0xf1, 0xa0, false);
        assert_eq!(bus.input, [0; 4]);
    }

    #[test]
    fn ipl_executes_upload_protocol_and_can_be_disabled_without_losing_ram() {
        let mut apu = Apu::new();
        apu.run_until(4000);
        assert_eq!(&apu.bus.ports[..2], &[0xaa, 0xbb]);
        apu.bus.write_raw(0xffc0, 0x5a, false);
        assert_eq!(apu.bus.read_raw(0xffc0), 0xcd);
        apu.bus.write_raw(0xf1, 0, false);
        assert_eq!(apu.bus.read_raw(0xffc0), 0x5a);
        apu.bus.write_raw(0xf2, 0x8c, false);
        apu.bus.write_raw(0xf3, 0x7f, false);
        assert_eq!(
            apu.bus.read_raw(0xf3),
            0,
            "DSP writes through bit-7 mirror are ignored"
        );
        let clocks = apu.bus.clocks;
        apu.bus.write(0x200, 0x12, false);
        assert_eq!(apu.bus.clocks, clocks + 1);
    }
}
