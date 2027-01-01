//! Virtual timers over the kernel's emulated microsecond clock.
//!
//! NIDs/layout: PSPSDK src/user/{ThreadManForUser.S,pspthreadman.h}.
//! Hardware behavior (including the identical pointer ABI of both handlers):
//! https://github.com/hrydgard/pspautotests/tree/master/tests/threads/vtimers
//! Pending actions carry generations so stop/cancel/replacement cannot dispatch
//! an obsolete handler. The parent kernel owns actual guest ISR execution.
//! Handler GP selection is a functional policy (module GP, then registration
//! GP fallback); its exact rule has not been verified on PSP hardware.

use super::{Kernel, KernelError, read_string};
use crate::{Cpu, Import, Memory};
use std::collections::BTreeMap;

const UNKNOWN: u32 = 0x8002_01be;
const ILLEGAL: u32 = 0x8002_01bf;
const CONTEXT: u32 = 0x8002_0064;
const MAX_TIMERS: usize = 4096;

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Timers {
    objects: BTreeMap<u32, VTimer>,
    running: Option<u32>,
}

impl Timers {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct VTimer {
    name: String,
    active: bool,
    base: u64,
    time: u64,
    schedule: u64,
    handler: u32,
    common: u32,
    gp: u32,
    generation: u64,
    pending: bool,
    deadline: Option<u64>,
}

impl VTimer {
    fn current(&self, now: u64) -> u64 {
        self.time.wrapping_add(if self.active {
            now.wrapping_sub(self.base)
        } else {
            0
        })
    }

    fn reschedule(&mut self, now: u64) {
        self.deadline = (self.active && self.handler != 0 && !self.pending)
            .then(|| now.saturating_add(self.schedule.saturating_sub(self.current(now))));
    }

    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.pending = false;
        self.deadline = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TimerCall {
    pub value: u32,
    pub reschedule: bool,
}
impl TimerCall {
    fn returned(value: u32) -> Self {
        Self {
            value,
            reschedule: false,
        }
    }
}

/// A due event, whose guest handler has not necessarily started yet. `scheduled`
/// is timer time. Actual timer time must be sampled when the ISR is dispatched.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingTimerHandler {
    pub id: u32,
    pub generation: u64,
    pub entry: u32,
    pub gp: u32,
    pub common: u32,
    pub scheduled: u64,
    pub deadline: u64,
}

impl Kernel {
    pub(crate) fn timers_supports(import: &Import) -> bool {
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                0x20ff_f560
                    | 0x328f_9e52
                    | 0xb3a5_9970
                    | 0xb7c1_8b77
                    | 0x034a_921f
                    | 0xc0b3_ffd2
                    | 0x542a_d630
                    | 0xfb64_25c3
                    | 0xc68d_9437
                    | 0xd0ae_ee87
                    | 0xd8b2_99ae
                    | 0x53b0_0e9a
                    | 0xd2d6_15ef
                    | 0x5f32_beaa
            )
    }

    pub(crate) fn timers_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<TimerCall, KernelError> {
        let a: [u32; 6] = cpu.r[4..10].try_into().unwrap();
        let now = self.clock_us;
        let nid = import.nid;
        if matches!(nid, 0x20ff_f560 | 0x328f_9e52) && self.interrupt_active() {
            return Ok(TimerCall::returned(CONTEXT));
        }
        if nid == 0x20ff_f560 {
            if a[0] == 0 {
                return Ok(TimerCall::returned(0x8002_0001));
            }
            let name = read_string(memory, a[0], 31)?;
            // Hardware ignores all tested option-size values, even -1.
            if a[1] != 0 {
                memory.read_u32(a[1])?;
            }
            if self.timers.objects.len() >= MAX_TIMERS {
                return Ok(TimerCall::returned(0x8002_0190));
            }
            let id = self.uid();
            self.timers.objects.insert(
                id,
                VTimer {
                    name,
                    active: false,
                    base: 0,
                    time: 0,
                    schedule: 0,
                    handler: 0,
                    common: 0,
                    gp: cpu.r[28],
                    generation: 0,
                    pending: false,
                    deadline: None,
                },
            );
            return Ok(TimerCall::returned(id));
        }
        if nid == 0xfb64_25c3 && self.interrupt_active() {
            cpu.r[3] = u32::MAX;
            return Ok(TimerCall::returned(u32::MAX));
        }
        if matches!(
            nid,
            0xc68d_9437 | 0xd0ae_ee87 | 0xd8b2_99ae | 0x53b0_0e9a | 0xd2d6_15ef
        ) && a[0] == self.timers.running.unwrap_or(0)
        {
            return Ok(TimerCall::returned(ILLEGAL));
        }
        let Some(timer) = self.timers.objects.get_mut(&a[0]) else {
            if matches!(nid, 0xb7c1_8b77 | 0xc0b3_ffd2 | 0xfb64_25c3) {
                cpu.r[3] = u32::MAX;
                return Ok(TimerCall::returned(u32::MAX));
            }
            return Ok(TimerCall::returned(UNKNOWN));
        };
        let value = match nid {
            0x328f_9e52 => {
                self.timers.objects.remove(&a[0]);
                0
            }
            0xb3a5_9970 | 0x034a_921f => {
                // PSP SysClock uses two u32 words: only four-byte alignment.
                memory.read_u32(a[1])?;
                memory.check_range(a[1], 8)?;
                let value = if nid == 0xb3a5_9970 {
                    timer.base
                } else {
                    timer.current(now)
                };
                memory.load(a[1], &value.to_le_bytes())?;
                0
            }
            0xb7c1_8b77 | 0xc0b3_ffd2 => {
                let value = if nid == 0xb7c1_8b77 {
                    timer.base
                } else {
                    timer.current(now)
                };
                cpu.r[3] = (value >> 32) as u32;
                value as u32
            }
            0x542a_d630 | 0xfb64_25c3 => {
                let requested = if nid == 0x542a_d630 {
                    memory.check_range(a[1], 8)?;
                    let low = memory.read_u32(a[1])?;
                    let high = memory.read_u32(a[1].checked_add(4).ok_or(
                        crate::MemoryError::Unmapped {
                            address: a[1],
                            len: 8,
                        },
                    )?)?;
                    u64::from(low) | (u64::from(high) << 32)
                } else {
                    u64::from(a[2]) | (u64::from(a[3]) << 32)
                };
                let old = timer.current(now);
                timer.time = requested.wrapping_sub(if timer.active {
                    now.wrapping_sub(timer.base)
                } else {
                    0
                });
                timer.reschedule(now);
                if nid == 0x542a_d630 {
                    memory.load(a[1], &old.to_le_bytes())?;
                    0
                } else {
                    cpu.r[3] = (old >> 32) as u32;
                    old as u32
                }
            }
            0xc68d_9437 => {
                let was_active = timer.active;
                if !was_active {
                    timer.active = true;
                    timer.base = now;
                    timer.reschedule(now);
                }
                u32::from(was_active)
            }
            0xd0ae_ee87 => {
                let was_active = timer.active;
                if was_active {
                    timer.time = timer.current(now);
                    timer.active = false;
                    timer.base = 0;
                    timer.invalidate();
                }
                u32::from(was_active)
            }
            0xd8b2_99ae | 0x53b0_0e9a => {
                let (schedule, handler, common) = if nid == 0xd8b2_99ae && a[2] == 0 {
                    (0, 0, a[3])
                } else if nid == 0xd8b2_99ae {
                    memory.check_range(a[1], 8)?;
                    let low = memory.read_u32(a[1])?;
                    let high = memory.read_u32(a[1].checked_add(4).ok_or(
                        crate::MemoryError::Unmapped {
                            address: a[1],
                            len: 8,
                        },
                    )?)?;
                    (u64::from(low) | (u64::from(high) << 32), a[2], a[3])
                } else {
                    (u64::from(a[2]) | (u64::from(a[3]) << 32), a[4], a[5])
                };
                timer.invalidate();
                timer.handler = handler;
                if handler != 0 {
                    timer.schedule = schedule;
                    timer.common = common;
                    timer.gp = self
                        .modules
                        .as_ref()
                        .and_then(|modules| modules.lookup(handler))
                        .and_then(|module| module.executable.gp)
                        .unwrap_or(cpu.r[28]);
                }
                timer.reschedule(now);
                0
            }
            0xd2d6_15ef => {
                timer.invalidate();
                timer.handler = 0;
                0
            }
            0x5f32_beaa => {
                let size = memory.read_u32(a[1])?.min(72) as usize;
                memory.check_range(a[1], size)?;
                let mut bytes = [0u8; 72];
                bytes[..4].copy_from_slice(&72u32.to_le_bytes());
                let name = timer.name.as_bytes();
                let len = name.len().min(31);
                bytes[4..4 + len].copy_from_slice(&name[..len]);
                bytes[36..40].copy_from_slice(&u32::from(timer.active).to_le_bytes());
                bytes[40..48].copy_from_slice(&timer.base.to_le_bytes());
                bytes[48..56].copy_from_slice(&timer.current(now).to_le_bytes());
                bytes[56..64].copy_from_slice(&timer.schedule.to_le_bytes());
                bytes[64..68].copy_from_slice(&timer.handler.to_le_bytes());
                bytes[68..72].copy_from_slice(&timer.common.to_le_bytes());
                memory.load(a[1], &bytes[..size])?;
                0
            }
            _ => 0x8002_0002,
        };
        Ok(TimerCall::returned(value))
    }

    pub(crate) fn timer_next_deadline(&self) -> Option<u64> {
        self.timers
            .objects
            .values()
            .filter_map(|timer| timer.deadline)
            .min()
    }

    pub(crate) fn timers_poll(&mut self, now: u64) -> Vec<PendingTimerHandler> {
        let mut due: Vec<_> = self
            .timers
            .objects
            .iter()
            .filter_map(|(&id, timer)| {
                timer
                    .deadline
                    .filter(|deadline| *deadline <= now)
                    .map(|deadline| (deadline, id))
            })
            .collect();
        due.sort_unstable();
        due.into_iter()
            .map(|(deadline, id)| {
                let timer = self.timers.objects.get_mut(&id).unwrap();
                timer.pending = true;
                timer.deadline = None;
                PendingTimerHandler {
                    id,
                    generation: timer.generation,
                    entry: timer.handler,
                    gp: timer.gp,
                    common: timer.common,
                    scheduled: timer.schedule,
                    deadline,
                }
            })
            .collect()
    }

    pub(crate) fn timer_pending_valid(&self, id: u32, generation: u64) -> bool {
        self.timers.objects.get(&id).is_some_and(|timer| {
            timer.pending && timer.generation == generation && timer.active && timer.handler != 0
        })
    }

    pub(crate) fn timer_current_time(&self, id: u32, now: u64) -> Option<u64> {
        self.timers.objects.get(&id).map(|timer| timer.current(now))
    }

    pub(crate) fn timer_set_running(&mut self, id: Option<u32>) -> Option<u32> {
        std::mem::replace(&mut self.timers.running, id)
    }

    pub(crate) fn timer_return(&mut self, id: u32, generation: u64, result: u32, now: u64) {
        let Some(timer) = self.timers.objects.get_mut(&id) else {
            return;
        };
        if !timer.pending || timer.generation != generation {
            return;
        }
        timer.invalidate();
        if result == 0 {
            timer.handler = 0;
        } else {
            timer.schedule = timer.schedule.wrapping_add(u64::from(result));
            timer.reschedule(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LoadedSegment;

    const ENTRY: u32 = 0x0880_4000;
    const DATA: u32 = ENTRY + 0x1000;
    const OUT: u32 = DATA + 128;

    fn setup() -> (Kernel, Cpu, Memory) {
        let mut cpu = Cpu::new(ENTRY);
        let mut memory = Memory::new();
        let kernel = Kernel::boot(
            &mut cpu,
            &mut memory,
            &[LoadedSegment {
                address: ENTRY,
                size: 0x2000,
                flags: 7,
            }],
            ENTRY,
        )
        .unwrap();
        memory.load(DATA, b"timer\0").unwrap();
        (kernel, cpu, memory)
    }
    fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
        c.r[4..12].fill(0);
        c.r[4..4 + args.len()].copy_from_slice(args);
        let import = Import {
            library: "ThreadManForUser".into(),
            nid,
            stub: ENTRY,
        };
        assert!(Kernel::timers_supports(&import));
        let result = k.timers_invoke(&import, c, m).unwrap();
        assert!(!result.reschedule);
        c.r[2] = result.value;
        result.value
    }
    fn create(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
        call(k, c, m, 0x20ff_f560, &[DATA, 0])
    }
    fn wide(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, id: u32, value: u64) -> u64 {
        let low = call(
            k,
            c,
            m,
            nid,
            &[id, 0xdead_beef, value as u32, (value >> 32) as u32],
        );
        u64::from(low) | (u64::from(c.r[3]) << 32)
    }
    fn status(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32) -> Vec<u8> {
        m.write_u32(OUT, 72).unwrap();
        assert_eq!(call(k, c, m, 0x5f32_beaa, &[id, OUT]), 0);
        m.read_copy(OUT, 72).unwrap()
    }
    fn arm(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32, schedule: u64, common: u32) {
        assert_eq!(
            call(
                k,
                c,
                m,
                0x53b0_0e9a,
                &[
                    id,
                    0xdead_beef,
                    schedule as u32,
                    (schedule >> 32) as u32,
                    ENTRY + 16,
                    common
                ]
            ),
            0
        );
    }

    #[test]
    fn hardware_create_options_name_and_initial_layout() {
        let (mut k, mut c, mut m) = setup();
        assert_eq!(
            call(&mut k, &mut c, &mut m, 0x20ff_f560, &[0, 0]),
            0x8002_0001
        );
        for size in [u32::MAX, 0, 1, 4, 7, 8, 12, 4096, i32::MAX as u32] {
            m.write_u32(DATA + 64, size).unwrap();
            let id = call(&mut k, &mut c, &mut m, 0x20ff_f560, &[DATA, DATA + 64]);
            let bytes = status(&mut k, &mut c, &mut m, id);
            assert_eq!(&bytes[..4], &72u32.to_le_bytes());
            assert_eq!(&bytes[4..10], b"timer\0");
            assert_eq!(&bytes[10..], &[0; 62]);
        }
        m.load(DATA, b"123456789012345678901234567890123456789\0")
            .unwrap();
        let id = create(&mut k, &mut c, &mut m);
        assert_eq!(
            &status(&mut k, &mut c, &mut m, id)[4..36],
            b"1234567890123456789012345678901\0"
        );
        m.write_u8(DATA, 0).unwrap();
        let blank = create(&mut k, &mut c, &mut m);
        assert_eq!(status(&mut k, &mut c, &mut m, blank)[4], 0);
        assert_ne!(create(&mut k, &mut c, &mut m), blank);
        for _ in 0..1024 {
            assert!(create(&mut k, &mut c, &mut m) < 0x8000_0000);
        }
    }

    #[test]
    fn hardware_refer_size_prefixes_preserve_every_unwritten_byte() {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m);
        let expected = status(&mut k, &mut c, &mut m, id);
        for size in [u32::MAX, 0, 1, 4, 8, 9, 32, 64, 70, 72, 800] {
            m.fill(OUT, 80, 0xcc).unwrap();
            m.write_u32(OUT, size).unwrap();
            let before = m.read_copy(OUT, 80).unwrap();
            assert_eq!(call(&mut k, &mut c, &mut m, 0x5f32_beaa, &[id, OUT]), 0);
            let len = size.min(72) as usize;
            assert_eq!(m.read_copy(OUT, len).unwrap(), expected[..len]);
            assert_eq!(
                m.read_copy(OUT + len as u32, 80 - len).unwrap(),
                before[len..]
            );
        }
    }

    #[test]
    fn timer_time_is_accumulated_across_starts_and_pointer_set_returns_old_u64() {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m);
        k.clock_us = 10_000;
        assert_eq!(call(&mut k, &mut c, &mut m, 0xc68d_9437, &[id]), 0);
        assert_eq!(call(&mut k, &mut c, &mut m, 0xc68d_9437, &[id]), 1);
        k.clock_us += 1234;
        assert_eq!(wide(&mut k, &mut c, &mut m, 0xc0b3_ffd2, id, 0), 1234);
        assert_eq!(wide(&mut k, &mut c, &mut m, 0xb7c1_8b77, id, 0), 10_000);
        let requested = 0x1234_5678_9abc_def0u64;
        // Four-byte-aligned SysClock need not have eight-byte alignment.
        m.load(OUT + 4, &requested.to_le_bytes()).unwrap();
        assert_eq!(call(&mut k, &mut c, &mut m, 0x542a_d630, &[id, OUT + 4]), 0);
        assert_eq!(m.read_copy(OUT + 4, 8).unwrap(), 1234u64.to_le_bytes());
        assert_eq!(wide(&mut k, &mut c, &mut m, 0xc0b3_ffd2, id, 0), requested);
        k.clock_us += 2000;
        assert_eq!(call(&mut k, &mut c, &mut m, 0xd0ae_ee87, &[id]), 1);
        assert_eq!(call(&mut k, &mut c, &mut m, 0xd0ae_ee87, &[id]), 0);
        assert_eq!(wide(&mut k, &mut c, &mut m, 0xb7c1_8b77, id, 0), 0);
        k.clock_us += 50_000;
        assert_eq!(
            wide(&mut k, &mut c, &mut m, 0xc0b3_ffd2, id, 0),
            requested + 2000
        );
        call(&mut k, &mut c, &mut m, 0xc68d_9437, &[id]);
        k.clock_us += 7;
        assert_eq!(
            wide(&mut k, &mut c, &mut m, 0xc0b3_ffd2, id, 0),
            requested + 2007
        );
    }

    #[test]
    fn hardware_wide_time_abi_and_u64_wrapping_are_preserved() {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m);
        let mut previous = 0;
        for value in [1, 0x1234_5678_9012_3456, u64::MAX, 0] {
            assert_eq!(
                wide(&mut k, &mut c, &mut m, 0xfb64_25c3, id, value),
                previous
            );
            previous = value;
        }
        wide(&mut k, &mut c, &mut m, 0xfb64_25c3, id, u64::MAX - 4);
        call(&mut k, &mut c, &mut m, 0xc68d_9437, &[id]);
        k.clock_us += 10;
        assert_eq!(wide(&mut k, &mut c, &mut m, 0xc0b3_ffd2, id, 0), 5);
    }

    #[test]
    fn bad_objects_and_self_mutation_have_hardware_specific_errors() {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m);
        for nid in [
            0xc68d_9437,
            0xd0ae_ee87,
            0xd8b2_99ae,
            0x53b0_0e9a,
            0xd2d6_15ef,
        ] {
            assert_eq!(call(&mut k, &mut c, &mut m, nid, &[0]), ILLEGAL);
            assert_eq!(call(&mut k, &mut c, &mut m, nid, &[0xdead_beef]), UNKNOWN);
        }
        k.timer_set_running(Some(id));
        for nid in [
            0xc68d_9437,
            0xd0ae_ee87,
            0xd8b2_99ae,
            0x53b0_0e9a,
            0xd2d6_15ef,
        ] {
            assert_eq!(call(&mut k, &mut c, &mut m, nid, &[id]), ILLEGAL);
            assert_eq!(call(&mut k, &mut c, &mut m, nid, &[0]), UNKNOWN);
        }
        k.timer_set_running(None);
        for nid in [0xb7c1_8b77, 0xc0b3_ffd2, 0xfb64_25c3] {
            assert_eq!(wide(&mut k, &mut c, &mut m, nid, 0, 0), u64::MAX);
        }
        call(&mut k, &mut c, &mut m, 0x328f_9e52, &[id]);
        for nid in [0xc68d_9437, 0xd0ae_ee87, 0xd2d6_15ef, 0x5f32_beaa] {
            assert_eq!(call(&mut k, &mut c, &mut m, nid, &[id, 0]), UNKNOWN);
        }
    }

    #[test]
    fn deadlines_are_virtual_time_targets_and_periodic_return_keeps_original_schedule() {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m);
        k.clock_us = 10_000;
        wide(&mut k, &mut c, &mut m, 0xfb64_25c3, id, 400);
        c.r[28] = 0x1234_0000;
        arm(&mut k, &mut c, &mut m, id, 500, 0xcafe_0000);
        assert_eq!(k.timer_next_deadline(), None);
        call(&mut k, &mut c, &mut m, 0xc68d_9437, &[id]);
        assert_eq!(k.timer_next_deadline(), Some(10_100));
        assert!(k.timers_poll(10_099).is_empty());
        let event = k.timers_poll(10_150).pop().unwrap();
        assert_eq!(
            (
                event.id,
                event.entry,
                event.gp,
                event.common,
                event.scheduled
            ),
            (id, ENTRY + 16, 0x1234_0000, 0xcafe_0000, 500)
        );
        assert_eq!(k.timer_current_time(id, 10_150), Some(550));
        assert!(k.timers_poll(20_000).is_empty());
        assert_eq!(k.timer_next_deadline(), None);
        k.timer_return(id, event.generation, 1000, 10_150);
        assert_eq!(k.timer_next_deadline(), Some(11_100)); // 1500 timer time; not dispatch+1000.
        let second = k.timers_poll(11_100).pop().unwrap();
        assert_eq!(second.scheduled, 1500);
        k.timer_return(id, second.generation, 0, 11_100);
        assert_eq!(k.timer_next_deadline(), None);
        let bytes = status(&mut k, &mut c, &mut m, id);
        assert_eq!(u32::from_le_bytes(bytes[36..40].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(bytes[56..64].try_into().unwrap()), 1500);
        assert_eq!(u32::from_le_bytes(bytes[64..68].try_into().unwrap()), 0);
        assert_eq!(
            u32::from_le_bytes(bytes[68..72].try_into().unwrap()),
            0xcafe_0000
        );
    }

    #[test]
    fn setting_current_time_past_schedule_makes_one_handler_due() {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m);
        arm(&mut k, &mut c, &mut m, id, 20_000, 0);
        call(&mut k, &mut c, &mut m, 0xc68d_9437, &[id]);
        assert_eq!(k.timer_next_deadline(), Some(20_000));
        k.clock_us = 1000;
        wide(&mut k, &mut c, &mut m, 0xfb64_25c3, id, 20_000);
        assert_eq!(k.timer_next_deadline(), Some(1000));
        assert_eq!(k.timers_poll(1000).len(), 1);
        assert!(k.timers_poll(1000).is_empty());
    }

    #[test]
    fn masked_pending_cancel_stop_delete_and_replacement_cannot_shift_other_actions() {
        for nid in [
            0xd2d6_15ef,
            0xd0ae_ee87,
            0x328f_9e52,
            0x53b0_0e9a,
            0xd8b2_99ae,
        ] {
            let (mut k, mut c, mut m) = setup();
            let mut ids = Vec::new();
            for target in [100, 200, 300] {
                let id = create(&mut k, &mut c, &mut m);
                arm(&mut k, &mut c, &mut m, id, target, id);
                call(&mut k, &mut c, &mut m, 0xc68d_9437, &[id]);
                ids.push(id);
            }
            let due = k.timers_poll(2000);
            assert_eq!(due.iter().map(|e| e.id).collect::<Vec<_>>(), ids);
            let middle = ids[1];
            if nid == 0x53b0_0e9a {
                arm(&mut k, &mut c, &mut m, middle, 100_000, 999);
            } else {
                call(&mut k, &mut c, &mut m, nid, &[middle, 0, 0, 0]);
            }
            let valid: Vec<_> = due
                .iter()
                .filter(|e| k.timer_pending_valid(e.id, e.generation))
                .map(|e| e.id)
                .collect();
            assert_eq!(valid, [ids[0], ids[2]]);
            // Returning an old pending action cannot cancel a newer handler.
            k.timer_return(middle, due[1].generation, 0, 2000);
            if nid == 0x53b0_0e9a {
                assert_eq!(k.timer_next_deadline(), Some(100_000));
            }
        }
    }

    #[test]
    fn invalid_clock_or_status_outputs_do_not_change_timer_state_or_partially_write() {
        let (mut k, mut c, mut m) = setup();
        let id = create(&mut k, &mut c, &mut m);
        wide(
            &mut k,
            &mut c,
            &mut m,
            0xfb64_25c3,
            id,
            0x1234_5678_9abc_def0,
        );
        for nid in [0x542a_d630, 0xd8b2_99ae, 0x5f32_beaa] {
            for address in [0, OUT + 1, 0x09ff_fffc] {
                m.write_u32(0x09ff_fffc, 72).unwrap();
                c.r[4] = id;
                c.r[5] = address;
                c.r[6] = ENTRY + 16;
                c.r[7] = 0;
                let import = Import {
                    library: "ThreadManForUser".into(),
                    nid,
                    stub: ENTRY,
                };
                assert!(k.timers_invoke(&import, &mut c, &mut m).is_err());
                assert_eq!(k.timer_current_time(id, 0), Some(0x1234_5678_9abc_def0));
                assert_eq!(m.read_u32(0x09ff_fffc).unwrap(), 72);
            }
        }
        // Clearing a handler doesn't dereference a NULL schedule (hardware ISR test).
        assert_eq!(call(&mut k, &mut c, &mut m, 0xd8b2_99ae, &[id, 0, 0, 0]), 0);
    }
}
