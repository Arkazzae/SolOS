//! Functional PSP input, LCD, UMD and power state. The virtual clock is in
//! microseconds and starts at vblank. Blocking services expose their deadline
//! without writing outputs; the kernel retries the same import after waking.
//!
//! NIDs/ABI: PSP SDK ctrl/display/umd/power headers and import tables at
//! <https://github.com/pspdev/pspsdk/tree/master/src>. Sampling/latch and timing
//! cross-checks: PPSSPP's sceCtrl.cpp/sceDisplay.cpp and their hardware tests.

mod peripherals;
pub use peripherals::PeripheralState;

use crate::{Cpu, Import, Memory, MemoryError};
use std::collections::{BTreeMap, VecDeque};

const INVALID_MODE: u32 = 0x8000_0107;
const INVALID_SIZE: u32 = 0x8000_0104;
const INVALID_VALUE: u32 = 0x8000_01fe;
const INVALID_ARGUMENT: u32 = 0x8001_0016;
const NOT_SUPPORTED: u32 = 0x8001_b000;
const WAIT_TIMEOUT: u32 = 0x8002_01a8;
const WAIT_CANCEL: u32 = 0x8002_01a9;
const USER_BUTTONS: u32 = 0x0003_ffff;
const FRAME_NUMERATOR: u128 = 1_001_000_000;
const FRAME_DENOMINATOR: u128 = 60_000;
const VBLANK_US: u64 = 770;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceResult {
    Return(u32),
    WaitUntil(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DeviceFramebuffer {
    pub address: u32,
    pub stride: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Sample {
    timestamp: u32,
    buttons: u32,
    lx: u8,
    ly: u8,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct DriveWait {
    deadline: Option<u64>,
    cancelled: bool,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Devices {
    peripherals: PeripheralState,
    input: (u32, u8, u8),
    input_events: BTreeMap<u64, (u32, u8, u8)>,
    input_changes: VecDeque<(u64, u32, u8, u8)>,
    input_clock_us: u64,
    #[serde(with = "serde_big_array::BigArray")]
    samples: [Sample; 64],
    write_sample: usize,
    read_sample: usize,
    next_sample: u64,
    sample_cycle: u32,
    sample_mode: u32,
    old_buttons: u32,
    latch: [u32; 4],
    latch_count: u32,
    idle_thresholds: [i32; 2],
    active_framebuffer: DeviceFramebuffer,
    pending_framebuffer: Option<(u64, DeviceFramebuffer)>,
    display_waits: BTreeMap<(u32, u32), u64>,
    disc_present: bool,
    disc_active: bool,
    drive_callback: Option<u32>,
    drive_waits: BTreeMap<(u32, u32), DriveWait>,
    replace_permitted: bool,
    callbacks: VecDeque<(u32, u32)>,
    pub cpu_clock_hz: u32,
    pub bus_clock_hz: u32,
    pub pll_clock_hz: u32,
    pub ac_power: bool,
    pub battery_percent: Option<u8>,
    power_callbacks: [u32; 16],
    power_locks: u32,
    pub last_activity_us: u64,
    volatile_locked: bool,
}

impl Default for Devices {
    fn default() -> Self {
        Self::new()
    }
}

impl Devices {
    pub fn new() -> Self {
        Self {
            peripherals: PeripheralState::default(),
            input: (0, 128, 128),
            input_events: BTreeMap::new(),
            input_changes: VecDeque::new(),
            input_clock_us: 0,
            samples: [Sample {
                timestamp: 0,
                buttons: 0,
                lx: 128,
                ly: 128,
            }; 64],
            write_sample: 1,
            read_sample: 0,
            next_sample: frame_boundary(1),
            sample_cycle: 0,
            sample_mode: 0,
            old_buttons: 0,
            latch: [0, 0, 0, u32::MAX],
            latch_count: 0,
            idle_thresholds: [-1; 2],
            active_framebuffer: DeviceFramebuffer {
                address: 0x0400_0000,
                stride: 512,
                format: 3,
                width: 480,
                height: 272,
            },
            pending_framebuffer: None,
            display_waits: BTreeMap::new(),
            disc_present: false,
            disc_active: false,
            drive_callback: None,
            drive_waits: BTreeMap::new(),
            replace_permitted: false,
            callbacks: VecDeque::new(),
            cpu_clock_hz: 222_000_000,
            bus_clock_hz: 111_000_000,
            pll_clock_hz: 222_000_000,
            ac_power: true,
            battery_percent: None,
            power_callbacks: [0; 16],
            power_locks: 0,
            last_activity_us: 0,
            volatile_locked: false,
        }
    }

    pub fn set_input(&mut self, buttons: u32, lx: u8, ly: u8) {
        self.change_input(self.input_clock_us, (buttons & USER_BUTTONS, lx, ly));
    }
    /// Applies queued earlier/current input before a live host transition.
    /// Advancing preserves both the guest sample ring and the host change log.
    pub fn set_input_at(&mut self, clock_us: u64, buttons: u32, lx: u8, ly: u8) {
        self.advance(clock_us);
        self.set_input(buttons, lx, ly);
    }
    /// Current host controller state, without consuming the guest sample ring.
    pub fn input_state(&self) -> (u32, u8, u8) {
        self.input
    }
    /// Host transitions are separate from the guest sample/latch rings. A
    /// frontend can process a whole press/release even across an idle jump.
    /// Retains the latest 4096 changes; hosts should drain after each run.
    pub fn drain_input_changes(&mut self, clock_us: u64) -> Vec<(u64, u32, u8, u8)> {
        self.advance(clock_us);
        self.input_changes.drain(..).collect()
    }
    fn change_input(&mut self, time_us: u64, state: (u32, u8, u8)) {
        if self.input != state {
            if self.input_changes.len() == 4096 {
                self.input_changes.pop_front();
            }
            self.input_changes
                .push_back((time_us, state.0, state.1, state.2));
            self.input = state;
        }
    }
    /// Schedules a host controller state at a virtual microsecond timestamp.
    /// Sampling remains exact across idle clock jumps. A timestamp replaces
    /// any earlier event at that time; at most 4096 future states are retained.
    pub fn queue_input(&mut self, clock_us: u64, buttons: u32, lx: u8, ly: u8) -> bool {
        if clock_us < self.input_clock_us
            || (self.input_events.len() == 4096 && !self.input_events.contains_key(&clock_us))
        {
            return false;
        }
        self.input_events
            .insert(clock_us, (buttons & USER_BUTTONS, lx, ly));
        true
    }
    pub fn set_disc_present(&mut self, present: bool) {
        if self.disc_present == present {
            return;
        }
        self.disc_present = present;
        if !present {
            self.disc_active = false;
        }
        self.notify_drive();
    }
    pub fn set_disc_active(&mut self, active: bool) {
        self.disc_active = active && self.disc_present;
        self.notify_drive();
    }
    pub fn drive_status(&self) -> u32 {
        if !self.disc_present {
            1
        } else {
            2 | 0x10 | if self.disc_active { 0x20 } else { 0 }
        }
    }
    pub fn take_callback_notifications(&mut self) -> Vec<(u32, u32)> {
        self.callbacks.drain(..).collect()
    }
    fn notify_drive(&mut self) {
        if let Some(callback) = self.drive_callback {
            self.callbacks.push_back((callback, self.drive_status()));
        }
    }
    pub fn framebuffer(&mut self, clock_us: u64) -> DeviceFramebuffer {
        self.advance(clock_us);
        self.active_framebuffer
    }
    /// Thread termination discards its deferred device operations. Registered
    /// device callbacks are independent kernel objects and remain untouched.
    pub fn cancel_thread_waits(&mut self, thread: u32) {
        self.display_waits.retain(|&(owner, _), _| owner != thread);
        self.drive_waits.retain(|&(owner, _), _| owner != thread);
    }
    pub fn next_vblank(clock_us: u64) -> u64 {
        frame_boundary(frame_number(clock_us).saturating_add(1))
    }

    pub fn advance(&mut self, clock_us: u64) {
        if let Some((deadline, framebuffer)) = self.pending_framebuffer
            && clock_us >= deadline
        {
            self.active_framebuffer = framebuffer;
            self.pending_framebuffer = None;
        }
        while let Some((&timestamp, &state)) = self.input_events.first_key_value() {
            if timestamp > clock_us {
                break;
            }
            if timestamp != 0 {
                self.advance_samples(timestamp - 1);
            }
            self.change_input(timestamp, state);
            self.input_events.pop_first();
        }
        self.advance_samples(clock_us);
        self.input_clock_us = self.input_clock_us.max(clock_us);
    }

    fn advance_samples(&mut self, clock_us: u64) {
        if clock_us < self.next_sample {
            return;
        }
        let first = self.next_sample;
        let count = if self.sample_cycle == 0 {
            frame_number(clock_us).saturating_sub(frame_number(first)) + 1
        } else {
            (clock_us - first) / u64::from(self.sample_cycle) + 1
        };
        let buttons = self.input.0;
        let changed = buttons ^ self.old_buttons;
        self.latch[0] |= buttons & changed;
        self.latch[1] |= self.old_buttons & changed;
        self.latch[2] |= buttons;
        self.latch[3] |= !buttons;
        self.latch_count = self
            .latch_count
            .saturating_add(count.min(u64::from(u32::MAX)) as u32);
        self.old_buttons = buttons;
        let first_frame = frame_number(first);
        // Only the last 64 samples survive the hardware ring. Latches above
        // still account for every elapsed sample even after a large time jump.
        for index in count.saturating_sub(64)..count {
            let timestamp = if self.sample_cycle == 0 {
                frame_boundary(first_frame + index)
            } else {
                first.saturating_add(index.saturating_mul(u64::from(self.sample_cycle)))
            };
            self.samples[self.write_sample] = Sample {
                timestamp: timestamp as u32,
                buttons,
                lx: if self.sample_mode == 0 {
                    128
                } else {
                    self.input.1
                },
                ly: if self.sample_mode == 0 {
                    128
                } else {
                    self.input.2
                },
            };
            self.write_sample = (self.write_sample + 1) % 64;
            if self.read_sample == self.write_sample {
                self.read_sample = (self.read_sample + 1) % 64;
            }
        }
        self.next_sample = if self.sample_cycle == 0 {
            frame_boundary(first_frame.saturating_add(count))
        } else {
            first.saturating_add(count.saturating_mul(u64::from(self.sample_cycle)))
        };
    }

    pub fn supports(import: &Import) -> bool {
        if peripherals::supports(import) {
            return true;
        }
        match import.library.as_str() {
            "sceCtrl" => matches!(
                import.nid,
                0x6a27_74f3
                    | 0x02ba_ad91
                    | 0x1f40_11e6
                    | 0xda6b_76a1
                    | 0x3a62_2550
                    | 0xc152_080a
                    | 0x1f80_3938
                    | 0x60b8_1f86
                    | 0xb1d0_e5cd
                    | 0x0b58_8501
                    | 0xa714_4800
                    | 0x6876_60fa
            ),
            "sceDisplay" => matches!(
                import.nid,
                0x0e20_f177
                    | 0xdea1_97d4
                    | 0xdba6_c4c4
                    | 0x289d_82fe
                    | 0xeeda_2e54
                    | 0xb4f3_78fa
                    | 0x9c6e_aad7
                    | 0x4d4e_10ec
                    | 0x36cd_fade
                    | 0x8eb9_ec49
                    | 0x984c_27e7
                    | 0x46f1_86c3
                    | 0x40f1_469c
                    | 0x77ed_8b3a
                    | 0x773d_d3a3
                    | 0x210e_ab3a
            ),
            "sceUmdUser" => matches!(
                import.nid,
                0x2062_8e6f
                    | 0x340b_7686
                    | 0x46eb_b729
                    | 0x4a9e_5e29
                    | 0x5620_2973
                    | 0x6af9_b50a
                    | 0x6b4a_146c
                    | 0x8753_3940
                    | 0x8ef0_8fce
                    | 0xaee7_404d
                    | 0xbd2b_de07
                    | 0xc618_3d47
                    | 0xcbe9_f02a
                    | 0xe837_42ba
            ),
            "scePower" => matches!(
                import.nid,
                0x843f_bf43
                    | 0xb8d7_b3fb
                    | 0xfee0_3a2f
                    | 0x478f_e6f5
                    | 0xfdb5_bfe9
                    | 0xbd68_1969
                    | 0xb1a5_2c83
                    | 0x9bad_b3eb
                    | 0x7374_86f2
                    | 0xebd1_77d6
                    | 0x4699_89ad
                    | 0x34f9_c463
                    | 0xea38_2a27
                    | 0x8744_0f5e
                    | 0x0afd_0d8b
                    | 0x1e49_0401
                    | 0xd307_5926
                    | 0x2085_d15d
                    | 0x04b7_766e
                    | 0xdfa8_baf8
                    | 0xdb9d_28dd
                    | 0xefd3_c963
                    | 0xd6d0_16ef
                    | 0xca3d_34c1
            ),
            "sceSuspendForUser" => matches!(
                import.nid,
                0xeadb_1bd7 | 0x3aee_7261 | 0x090c_cb3f | 0x3e02_71d3 | 0xa14f_40b2 | 0xa569_e425
            ),
            _ => false,
        }
    }

    pub fn invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
        clock_us: u64,
        current_thread: u32,
    ) -> Result<DeviceResult, MemoryError> {
        self.advance(clock_us);
        if let Some(value) = self.peripheral_value(import) {
            return Ok(DeviceResult::Return(value));
        }
        let a: [u32; 4] = cpu.r[4..8].try_into().unwrap();
        if let Some(call) = peripherals::remote_call(import) {
            if call == peripherals::RemoteCall::PeekKeys {
                memory.write_u32(a[0], 0)?;
            }
            return Ok(DeviceResult::Return(0));
        }
        match import.library.as_str() {
            "sceCtrl" => self.controller(import.nid, a, memory, clock_us),
            "sceDisplay" => self.display(import.nid, a, cpu, memory, clock_us, current_thread),
            "sceUmdUser" => self.umd(import.nid, a, memory, clock_us, current_thread),
            "scePower" | "sceSuspendForUser" => self.power(import, a, cpu, memory, clock_us),
            _ => Ok(DeviceResult::Return(NOT_SUPPORTED)),
        }
    }

    /// Executes immediate device operations, preserving any outer wait token
    /// if the current context cannot begin another blocking operation.
    #[allow(clippy::too_many_arguments)] // Same guest call context plus the kernel's wait permission.
    pub fn invoke_with_wait_allowed(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
        clock_us: u64,
        current_thread: u32,
        allowed: bool,
    ) -> Result<DeviceResult, MemoryError> {
        let key = (current_thread, import.nid);
        let display = self.display_waits.get(&key).copied();
        let drive = self.drive_waits.get(&key).copied();
        let result = self.invoke(import, cpu, memory, clock_us, current_thread)?;
        if !allowed && matches!(result, DeviceResult::WaitUntil(_)) {
            if let Some(target) = display {
                self.display_waits.insert(key, target);
            } else {
                self.display_waits.remove(&key);
            }
            if let Some(wait) = drive {
                self.drive_waits.insert(key, wait);
            } else {
                self.drive_waits.remove(&key);
            }
            return Ok(DeviceResult::Return(0x8002_01a7));
        }
        Ok(result)
    }

    fn controller(
        &mut self,
        nid: u32,
        a: [u32; 4],
        memory: &mut Memory,
        now: u64,
    ) -> Result<DeviceResult, MemoryError> {
        use DeviceResult::{Return, WaitUntil};
        let result = match nid {
            0x6a27_74f3 => {
                if a[0] != 0 && !(5555..=20000).contains(&a[0]) {
                    INVALID_VALUE
                } else {
                    let old = self.sample_cycle;
                    self.sample_cycle = a[0];
                    self.next_sample = if a[0] == 0 {
                        Self::next_vblank(now)
                    } else {
                        now.saturating_add(u64::from(a[0]))
                    };
                    old
                }
            }
            0x02ba_ad91 => {
                memory.write_u32(a[0], self.sample_cycle)?;
                0
            }
            0x1f40_11e6 => {
                if a[0] > 1 {
                    INVALID_MODE
                } else {
                    let old = self.sample_mode;
                    self.sample_mode = a[0];
                    old
                }
            }
            0xda6b_76a1 => {
                memory.write_u32(a[0], self.sample_mode)?;
                0
            }
            0x3a62_2550 | 0xc152_080a | 0x1f80_3938 | 0x60b8_1f86 => {
                let count = a[1] as usize;
                if count > 64 {
                    return Ok(Return(INVALID_SIZE));
                }
                if count == 0 {
                    return Ok(Return(0));
                }
                let peek = matches!(nid, 0x3a62_2550 | 0xc152_080a);
                let negative = matches!(nid, 0xc152_080a | 0x60b8_1f86);
                let available = (self.write_sample + 64 - self.read_sample) % 64;
                let count = if peek { count } else { count.min(available) };
                if count == 0 {
                    return Ok(WaitUntil(self.next_sample));
                }
                memory.check_range(a[0], count * 16)?;
                let start = (self.write_sample + 64 - count) % 64;
                let mut bytes = vec![0; count * 16];
                for index in 0..count {
                    let sample = self.samples[(start + index) % 64];
                    let offset = index * 16;
                    bytes[offset..offset + 4].copy_from_slice(&sample.timestamp.to_le_bytes());
                    let buttons = if negative {
                        !sample.buttons
                    } else {
                        sample.buttons
                    };
                    bytes[offset + 4..offset + 8].copy_from_slice(&buttons.to_le_bytes());
                    bytes[offset + 8] = sample.lx;
                    bytes[offset + 9] = sample.ly;
                }
                memory.load(a[0], &bytes)?;
                if !peek {
                    self.read_sample = self.write_sample;
                }
                count as u32
            }
            0xb1d0_e5cd | 0x0b58_8501 => {
                memory.check_range(a[0], 16)?;
                let bytes: Vec<_> = self.latch.iter().flat_map(|v| v.to_le_bytes()).collect();
                memory.load(a[0], &bytes)?;
                let count = self.latch_count;
                if nid == 0x0b58_8501 {
                    self.latch = [0; 4];
                    self.latch_count = 0;
                }
                count
            }
            0xa714_4800 => {
                if a[..2].iter().any(|&v| !(-1..=128).contains(&(v as i32))) {
                    INVALID_VALUE
                } else {
                    self.idle_thresholds = [a[0] as i32, a[1] as i32];
                    0
                }
            }
            0x6876_60fa => {
                write_optional_words(
                    memory,
                    &[
                        (a[0], self.idle_thresholds[0] as u32),
                        (a[1], self.idle_thresholds[1] as u32),
                    ],
                )?;
                0
            }
            _ => NOT_SUPPORTED,
        };
        Ok(Return(result))
    }

    fn wait_display(
        &mut self,
        thread: u32,
        nid: u32,
        now: u64,
        already_blank: bool,
        frames: u32,
    ) -> DeviceResult {
        let key = (thread, nid);
        if let Some(&target) = self.display_waits.get(&key) {
            if now >= target {
                self.display_waits.remove(&key);
                DeviceResult::Return(0)
            } else {
                DeviceResult::WaitUntil(target)
            }
        } else if already_blank {
            DeviceResult::Return(0)
        } else {
            let target = frame_boundary(frame_number(now).saturating_add(u64::from(frames)));
            self.display_waits.insert(key, target);
            DeviceResult::WaitUntil(target)
        }
    }

    fn display(
        &mut self,
        nid: u32,
        a: [u32; 4],
        cpu: &mut Cpu,
        memory: &mut Memory,
        now: u64,
        thread: u32,
    ) -> Result<DeviceResult, MemoryError> {
        use DeviceResult::Return;
        let result = match nid {
            0x0e20_f177 => {
                if a[0] != 0 {
                    INVALID_MODE
                } else if a[1] != 480 || a[2] != 272 {
                    INVALID_SIZE
                } else {
                    return Ok(self.wait_display(thread, nid, now, false, 1));
                }
            }
            0xdea1_97d4 => {
                write_optional_words(memory, &[(a[0], 0), (a[1], 480), (a[2], 272)])?;
                0
            }
            0xdba6_c4c4 => {
                cpu.fpu.r[0] = (60_000_f32 / 1001.).to_bits();
                0
            }
            0x289d_82fe => {
                if a[3] > 1 || a[2] > 3 {
                    INVALID_MODE
                } else if a[0] != 0
                    && (a[0] & 15 != 0 || !a[1].is_power_of_two() || a[1] < 480 || a[1] > 2048)
                {
                    INVALID_VALUE
                } else {
                    let bytes_per_pixel = if a[2] == 3 { 4 } else { 2 };
                    let size = ((271 * u64::from(a[1]) + 480) * bytes_per_pixel) as usize;
                    if a[0] != 0 && memory.check_range(a[0], size).is_err() {
                        return Ok(Return(0x8000_0103));
                    }
                    let framebuffer = DeviceFramebuffer {
                        address: a[0],
                        stride: a[1],
                        format: a[2],
                        width: 480,
                        height: 272,
                    };
                    if a[3] == 0 {
                        self.active_framebuffer = framebuffer;
                        self.pending_framebuffer = None;
                    } else {
                        self.pending_framebuffer = Some((Self::next_vblank(now), framebuffer));
                    }
                    0
                }
            }
            0xeeda_2e54 => {
                if a[3] > 1 {
                    INVALID_MODE
                } else {
                    let fb = if a[3] == 1 {
                        self.pending_framebuffer
                            .map(|(_, fb)| fb)
                            .unwrap_or(self.active_framebuffer)
                    } else {
                        self.active_framebuffer
                    };
                    write_optional_words(
                        memory,
                        &[(a[0], fb.address), (a[1], fb.stride), (a[2], fb.format)],
                    )?;
                    0
                }
            }
            0xb4f3_78fa => u32::from(self.active_framebuffer.address != 0),
            0x9c6e_aad7 => frame_number(now) as u32,
            0x4d4e_10ec => u32::from(in_vblank(now)),
            0x36cd_fade | 0x8eb9_ec49 => {
                return Ok(self.wait_display(thread, nid, now, in_vblank(now), 1));
            }
            0x984c_27e7 | 0x46f1_86c3 => return Ok(self.wait_display(thread, nid, now, false, 1)),
            // Hardware display/vblankmulti.expected: signed count <=0 is
            // INVALID_VALUE; positive N waits N vblanks, even during vblank.
            // https://github.com/hrydgard/pspautotests/blob/master/tests/display/vblankmulti.expected
            0x40f1_469c | 0x77ed_8b3a => {
                if (a[0] as i32) <= 0 {
                    INVALID_VALUE
                } else {
                    return Ok(self.wait_display(thread, nid, now, false, a[0]));
                }
            }
            0x773d_d3a3 => {
                ((u128::from(now) * FRAME_DENOMINATOR * 286 / FRAME_NUMERATOR) % 286) as u32
            }
            0x210e_ab3a => (u128::from(now) * FRAME_DENOMINATOR * 286 / FRAME_NUMERATOR) as u32,
            _ => NOT_SUPPORTED,
        };
        Ok(Return(result))
    }

    fn umd(
        &mut self,
        nid: u32,
        a: [u32; 4],
        memory: &mut Memory,
        now: u64,
        thread: u32,
    ) -> Result<DeviceResult, MemoryError> {
        use DeviceResult::{Return, WaitUntil};
        let result = match nid {
            0x46eb_b729 => u32::from(self.disc_present),
            0x6b4a_146c => self.drive_status(),
            0x2062_8e6f => 0, // No read/spin failure has been reported to this virtual drive.
            0x340b_7686 => {
                if memory.read_u32(a[0])? != 8 {
                    INVALID_SIZE
                } else if !self.disc_present {
                    0x8001_007b
                } else {
                    memory.check_range(a[0], 8)?;
                    memory.write_u32(a[0] + 4, 0x10)?;
                    0
                }
            }
            0xc618_3d47 | 0xe837_42ba => {
                let drive = guest_device_name(memory, a[1])?;
                if a[0] != 1 || !drive.eq_ignore_ascii_case("disc0:") {
                    INVALID_ARGUMENT
                } else if !self.disc_present {
                    0x8001_007b
                } else {
                    self.set_disc_active(nid == 0xc618_3d47);
                    0
                }
            }
            0xaee7_404d => {
                if a[0] == 0 {
                    0x8002_01a1
                } else {
                    self.drive_callback = Some(a[0]);
                    self.notify_drive();
                    0
                }
            }
            0xbd2b_de07 => {
                if self.drive_callback == Some(a[0]) {
                    self.drive_callback = None;
                    0
                } else {
                    0x8002_01a1
                }
            }
            0x8753_3940 => {
                self.replace_permitted = false;
                0
            }
            0xcbe9_f02a => {
                self.replace_permitted = true;
                0
            }
            0x8ef0_8fce | 0x5620_2973 | 0x4a9e_5e29 => {
                if a[0] & 0x3b == 0 {
                    return Ok(Return(INVALID_ARGUMENT));
                }
                let key = (thread, nid);
                if self.drive_waits.get(&key).is_some_and(|w| w.cancelled) {
                    self.drive_waits.remove(&key);
                    return Ok(Return(WAIT_CANCEL));
                }
                if self.drive_status() & a[0] != 0 {
                    self.drive_waits.remove(&key);
                    return Ok(Return(0));
                }
                let wait = self.drive_waits.entry(key).or_insert(DriveWait {
                    deadline: (nid != 0x8ef0_8fce && a[1] != 0)
                        .then(|| now.saturating_add(u64::from(a[1]))),
                    cancelled: false,
                });
                if wait.deadline.is_some_and(|deadline| now >= deadline) {
                    self.drive_waits.remove(&key);
                    return Ok(Return(WAIT_TIMEOUT));
                }
                return Ok(WaitUntil(
                    wait.deadline
                        .unwrap_or(u64::MAX)
                        .min(now.saturating_add(1000)),
                ));
            }
            0x6af9_b50a => {
                for wait in self.drive_waits.values_mut() {
                    wait.cancelled = true;
                }
                0
            }
            _ => NOT_SUPPORTED,
        };
        Ok(Return(result))
    }

    fn power(
        &mut self,
        import: &Import,
        a: [u32; 4],
        cpu: &mut Cpu,
        memory: &mut Memory,
        now: u64,
    ) -> Result<DeviceResult, MemoryError> {
        use DeviceResult::{Return, WaitUntil};
        let result = match (import.library.as_str(), import.nid) {
            ("sceSuspendForUser", 0x3e02_71d3 | 0xa14f_40b2) => {
                if a[0] != 0 {
                    INVALID_MODE
                } else if self.volatile_locked {
                    if import.nid == 0xa14f_40b2 {
                        0x802b_0200
                    } else {
                        return Ok(WaitUntil(now.saturating_add(1000)));
                    }
                } else {
                    write_optional_words(memory, &[(a[1], 0x0840_0000), (a[2], 0x0040_0000)])?;
                    self.volatile_locked = true;
                    0
                }
            }
            ("sceSuspendForUser", 0xa569_e425) => {
                if a[0] != 0 {
                    INVALID_MODE
                } else if !self.volatile_locked {
                    0x8002_01ae
                } else {
                    self.volatile_locked = false;
                    0
                }
            }
            (_, 0x843f_bf43) => {
                if !(1..=333).contains(&a[0]) || a[0] > self.pll_clock_hz / 1_000_000 {
                    INVALID_VALUE
                } else {
                    self.cpu_clock_hz = a[0] * 1_000_000;
                    0
                }
            }
            (_, 0xb8d7_b3fb) => {
                if !(1..=167).contains(&a[0]) {
                    INVALID_VALUE
                } else {
                    self.bus_clock_hz = a[0] * 1_000_000;
                    0
                }
            }
            // Firmware 3.50/6.30 aliases have the same three-argument ABI.
            // Cross-check: PPSSPP Core/HLE/scePower.cpp export table.
            (_, 0x7374_86f2 | 0xebd1_77d6 | 0x4699_89ad) => {
                if !(19..=333).contains(&a[0])
                    || !(1..=333).contains(&a[1])
                    || !(1..=167).contains(&a[2])
                    || a[1] > a[0]
                    || a[2] * 2 > a[0]
                {
                    INVALID_VALUE
                } else {
                    self.pll_clock_hz = a[0] * 1_000_000;
                    self.cpu_clock_hz = a[1] * 1_000_000;
                    self.bus_clock_hz = a[2] * 1_000_000;
                    0
                }
            }
            (_, 0xfee0_3a2f | 0xfdb5_bfe9) => self.cpu_clock_hz / 1_000_000,
            (_, 0x478f_e6f5 | 0xbd68_1969) => self.bus_clock_hz / 1_000_000,
            (_, 0x34f9_c463) => self.pll_clock_hz / 1_000_000,
            (_, 0xb1a5_2c83 | 0x9bad_b3eb | 0xea38_2a27) => {
                let hz = match import.nid {
                    0xb1a5_2c83 => self.cpu_clock_hz,
                    0x9bad_b3eb => self.bus_clock_hz,
                    _ => self.pll_clock_hz,
                };
                cpu.fpu.r[0] = (hz as f32 / 1_000_000.).to_bits();
                0
            }
            (_, 0x8744_0f5e) => u32::from(self.ac_power),
            (_, 0x0afd_0d8b) => u32::from(self.battery_percent.is_some()),
            (_, 0x1e49_0401) => 0, // This virtual stationary console does not charge a battery.
            (_, 0xd307_5926) => u32::from(self.battery_percent.is_some_and(|percent| percent < 12)),
            (_, 0x2085_d15d) => self.battery_percent.map(u32::from).unwrap_or(NOT_SUPPORTED),
            (_, 0xefd3_c963 | 0x090c_cb3f) => {
                if !matches!(a[0], 0 | 1 | 6) {
                    INVALID_VALUE
                } else {
                    self.last_activity_us = now;
                    0
                }
            }
            (_, 0xd6d0_16ef | 0xeadb_1bd7) => {
                if a[0] != 0 {
                    INVALID_MODE
                } else {
                    self.power_locks = self.power_locks.saturating_add(1);
                    0
                }
            }
            (_, 0xca3d_34c1 | 0x3aee_7261) => {
                if a[0] != 0 {
                    INVALID_MODE
                } else if self.power_locks == 0 {
                    INVALID_VALUE
                } else {
                    self.power_locks -= 1;
                    0
                }
            }
            (_, 0x04b7_766e) => {
                let requested = a[0] as i32;
                if !(-1..16).contains(&requested) {
                    0x8000_0102
                } else if a[1] == 0 {
                    0x8000_0100
                } else {
                    let slot = if requested == -1 {
                        self.power_callbacks.iter().position(|&id| id == 0)
                    } else {
                        Some(requested as usize)
                    };
                    match slot {
                        None => 0x8000_0022,
                        Some(slot) if self.power_callbacks[slot] != 0 => 0x8000_0020,
                        Some(slot) => {
                            self.power_callbacks[slot] = a[1];
                            let status = if self.ac_power { 0x1000 } else { 0 }
                                | self
                                    .battery_percent
                                    .map(|p| 0x80 | u32::from(p))
                                    .unwrap_or(0);
                            self.callbacks.push_back((a[1], status));
                            if requested == -1 { slot as u32 } else { 0 }
                        }
                    }
                }
            }
            (_, 0xdfa8_baf8 | 0xdb9d_28dd) => {
                if a[0] >= 16 {
                    0x8000_0102
                } else if self.power_callbacks[a[0] as usize] == 0 {
                    0x8000_0025
                } else {
                    self.power_callbacks[a[0] as usize] = 0;
                    0
                }
            }
            _ => NOT_SUPPORTED,
        };
        Ok(Return(result))
    }
}

fn frame_number(clock_us: u64) -> u64 {
    (u128::from(clock_us) * FRAME_DENOMINATOR / FRAME_NUMERATOR) as u64
}
fn frame_boundary(frame: u64) -> u64 {
    (u128::from(frame) * FRAME_NUMERATOR)
        .div_ceil(FRAME_DENOMINATOR)
        .min(u128::from(u64::MAX)) as u64
}
fn in_vblank(clock_us: u64) -> bool {
    clock_us.saturating_sub(frame_boundary(frame_number(clock_us))) < VBLANK_US
}

fn write_optional_words(memory: &mut Memory, values: &[(u32, u32)]) -> Result<(), MemoryError> {
    for &(address, _) in values {
        if address != 0 {
            memory.read_u32(address)?;
        }
    }
    for &(address, value) in values {
        if address != 0 {
            memory.write_u32(address, value)?;
        }
    }
    Ok(())
}

fn guest_device_name(memory: &Memory, address: u32) -> Result<String, MemoryError> {
    let mut bytes = Vec::new();
    for offset in 0..16 {
        let byte = memory.read_u8(address.wrapping_add(offset))?;
        if byte == 0 {
            break;
        }
        bytes.push(byte);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
