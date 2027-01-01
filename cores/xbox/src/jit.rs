//! Optional AArch64 translation of small, frequently executed IA-32 blocks.
//! The interpreter remains authoritative for all unhandled instructions,
//! exceptions, page misses and device accesses. No host code is serialized.

use crate::cpu::Cpu;
use crate::memory::Memory;

#[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
mod native;

/// Host counters since launch. Successful restores discard translations but
/// preserve both the runtime setting and these counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitStats {
    pub enabled: bool,
    pub compiled_blocks: u64,
    pub executed_blocks: u64,
    pub native_instructions: u64,
    /// CPU instructions handed to the interpreter while enabled.
    pub fallbacks: u64,
    /// Compiled entries discarded after the instruction bytes changed.
    pub invalidations: u64,
}

#[derive(Default)]
pub(crate) struct Jit {
    stats: JitStats,
    #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
    cache: Option<native::Cache>,
}

impl Jit {
    pub fn stats(&self) -> JitStats {
        self.stats
    }

    pub fn set_enabled(&mut self, enabled: bool) -> bool {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        if enabled != self.stats.enabled {
            self.cache = if enabled { native::Cache::new() } else { None };
            self.stats.enabled = self.cache.is_some();
        }
        let _ = enabled;
        self.stats.enabled
    }

    pub fn flush(&mut self) {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        if let Some(cache) = &mut self.cache {
            cache.flush();
        }
    }

    pub fn execute(
        &mut self,
        cpu: &mut Cpu,
        memory: &Memory,
        limit: u32,
        anchor: u32,
    ) -> Option<u32> {
        #[cfg(all(target_os = "linux", target_arch = "aarch64", target_endian = "little"))]
        if let Some(cache) = &mut self.cache {
            match cache.execute(cpu, memory, limit, anchor, &mut self.stats) {
                Ok(Some(n)) => {
                    cpu.tsc = cpu.tsc.wrapping_add(u64::from(n));
                    self.stats.executed_blocks += 1;
                    self.stats.native_instructions += u64::from(n);
                    return Some(n);
                }
                Ok(None) => {}
                Err(()) => {
                    // Host denied changing executable permissions.
                    self.set_enabled(false);
                }
            }
            self.stats.fallbacks += 1;
        }
        let _ = (cpu, memory, limit, anchor);
        None
    }
}
