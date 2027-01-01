//! Stateful alarms over the emulated microsecond system clock. SDK ABI/NIDs
//! and pspautotests threads/alarm establish common in a0, 20-byte status,
//! one-shot UID retirement, prefix writes and cancellation while masked.
//! GP lookup, late-event catch-up, wide-clock wraparound and exact delivery
//! latency remain functional policies, not verified hardware-exact behavior.
//! As for the current VTimer implementation, the handler's module GP wins;
//! registration GP is the fallback. Unknown high-bit handler return intervals
//! stop explicitly, preserving the live interrupt frame for inspection.
//! Alarms are kernel objects independent of the creator thread. The functional
//! resource limit is 4096, above the 1024 exercised by the hardware fixture.
use super::{Kernel, KernelError};
use crate::{Cpu, Import, Memory};
use std::collections::BTreeMap;
const UNKNOWN: u32 = 0x8002019f;
const MAX_ALARMS: usize = 4096;
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(crate) struct Alarms {
    objects: BTreeMap<u32, Alarm>,
    next_generation: u64,
}
#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Alarm {
    schedule: u64,
    handler: u32,
    common: u32,
    gp: u32,
    generation: u64,
    pending: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct PendingAlarm {
    pub id: u32,
    pub generation: u64,
    pub deadline: u64,
    pub entry: u32,
    pub common: u32,
    pub gp: u32,
}
impl Kernel {
    pub(crate) fn alarms_supports(import: &Import) -> bool {
        import.library == "ThreadManForUser"
            && matches!(
                import.nid,
                0x6652b8ca | 0xb2c25152 | 0x7e65b999 | 0xdaa3f564
            )
    }
    pub(crate) fn alarms_invoke(
        &mut self,
        import: &Import,
        cpu: &Cpu,
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        let a = &cpu.r[4..7];
        match import.nid {
            0x6652b8ca | 0xb2c25152 => {
                if a[1] == 0 || a[1] & 3 != 0 || memory.check_range(a[1], 4).is_err() {
                    return Ok(super::BAD_ADDRESS);
                }
                let delay = if import.nid == 0x6652b8ca {
                    u64::from(a[0])
                } else {
                    if a[0] == 0 || a[0] & 3 != 0 || memory.check_range(a[0], 8).is_err() {
                        return Ok(super::BAD_ADDRESS);
                    }
                    let bytes = memory.read_copy(a[0], 8)?;
                    u64::from_le_bytes(bytes.try_into().unwrap())
                };
                if self.alarms.objects.len() >= MAX_ALARMS {
                    return Ok(0x80020190);
                }
                let generation = self
                    .alarms
                    .next_generation
                    .checked_add(1)
                    .ok_or(KernelError::State("alarm generation exhausted"))?;
                let gp = self
                    .modules
                    .as_ref()
                    .and_then(|m| m.lookup(a[1]))
                    .and_then(|m| m.executable.gp)
                    .unwrap_or(cpu.r[28]);
                let id = self.uid();
                self.alarms.next_generation = generation;
                self.alarms.objects.insert(
                    id,
                    Alarm {
                        schedule: self.clock_us.wrapping_add(delay),
                        handler: a[1],
                        common: a[2],
                        gp,
                        generation,
                        pending: false,
                    },
                );
                Ok(id)
            }
            0x7e65b999 => {
                if self.alarms.objects.remove(&a[0]).is_none() {
                    return Ok(UNKNOWN);
                }
                self.interrupts.alarms.retain(|p| p.id != a[0]);
                Ok(0)
            }
            0xdaa3f564 => {
                let Some(alarm) = self.alarms.objects.get(&a[0]) else {
                    return Ok(UNKNOWN);
                };
                if a[1] == 0 || a[1] & 3 != 0 || memory.check_range(a[1], 4).is_err() {
                    return Ok(super::BAD_ADDRESS);
                }
                let size = memory.read_u32(a[1])?.min(20) as usize;
                if memory.check_range(a[1], size).is_err() {
                    return Ok(super::BAD_ADDRESS);
                }
                let mut bytes = [0u8; 20];
                bytes[..4].copy_from_slice(&20u32.to_le_bytes());
                bytes[4..12].copy_from_slice(&alarm.schedule.to_le_bytes());
                bytes[12..16].copy_from_slice(&alarm.handler.to_le_bytes());
                bytes[16..20].copy_from_slice(&alarm.common.to_le_bytes());
                memory.load(a[1], &bytes[..size])?;
                Ok(0)
            }
            _ => unreachable!(),
        }
    }
    pub(crate) fn alarm_next_deadline(&self) -> Option<u64> {
        self.alarms
            .objects
            .values()
            .filter(|a| !a.pending)
            .map(|a| a.schedule)
            .min()
    }
    pub(crate) fn alarms_poll(&mut self, now: u64) -> Vec<PendingAlarm> {
        let mut due: Vec<_> = self
            .alarms
            .objects
            .iter_mut()
            .filter(|(_, a)| !a.pending && a.schedule <= now)
            .map(|(&id, a)| {
                a.pending = true;
                PendingAlarm {
                    id,
                    generation: a.generation,
                    deadline: a.schedule,
                    entry: a.handler,
                    common: a.common,
                    gp: a.gp,
                }
            })
            .collect();
        due.sort_by_key(|a| (a.deadline, a.id));
        due
    }
    pub(crate) fn alarm_pending_valid(&self, id: u32, generation: u64) -> bool {
        self.alarms
            .objects
            .get(&id)
            .is_some_and(|a| a.pending && a.generation == generation)
    }
    pub(crate) fn alarm_return(
        &mut self,
        id: u32,
        generation: u64,
        result: u32,
    ) -> Result<(), KernelError> {
        if !self.alarm_pending_valid(id, generation) {
            return Ok(());
        }
        if result & 0x80000000 != 0 {
            return Err(KernelError::State(
                "negative alarm handler interval is unverified",
            ));
        }
        if result == 0 {
            self.alarms.objects.remove(&id);
        } else {
            let next = self
                .alarms
                .next_generation
                .checked_add(1)
                .ok_or(KernelError::State("alarm generation exhausted"))?;
            self.alarms.next_generation = next;
            let alarm = self.alarms.objects.get_mut(&id).unwrap();
            alarm.schedule = alarm.schedule.wrapping_add(u64::from(result));
            alarm.generation = next;
            alarm.pending = false;
        }
        Ok(())
    }
}
