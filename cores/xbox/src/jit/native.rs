//! Linux AArch64. A bounded cache owns all executable pages. Guest values
//! may select registers and immediates, never host addresses.

mod code;
mod translate;

use super::{Cpu, JitStats, Memory};
use code::{Arena, Code};
use translate::Block;

const SETS: usize = 4096;
const HOT: u8 = 16;
const WINDOW: usize = 16;

#[derive(Default, Clone, Copy)]
struct Entry {
    pc: u32,
    bytes: [u8; WINDOW],
    heat: u8,
    warmup: u8,
    compiled: Option<(Block, Code)>,
}

// Keep hot loops resident when unrelated cold PCs hash to the same set.
// Cold and unsupported instructions usually need no extra memory lookup.
#[derive(Default, Clone, Copy)]
struct Set([Entry; 4]);

impl Set {
    #[inline]
    fn lookup(&mut self, pc: u32) -> Option<&mut Entry> {
        if let Some(i) = self.0.iter().position(|e| e.pc == pc && e.heat != 0) {
            let entry = &mut self.0[i];
            entry.heat = entry.heat.saturating_add(1);
            if entry.warmup != 0 {
                entry.warmup -= 1;
                return None;
            }
            return Some(entry);
        }
        self.miss(pc);
        None
    }

    #[cold]
    fn miss(&mut self, pc: u32) {
        let victim = self.0.iter_mut().min_by_key(|e| e.heat).unwrap();
        if victim.heat > 1 {
            victim.heat -= 1;
        } else {
            *victim = Entry {
                pc,
                heat: 1,
                warmup: HOT - 2,
                ..Entry::default()
            };
        }
    }
}

pub(super) struct Cache {
    sets: Vec<Set>,
    arena: Arena,
}

impl Cache {
    pub fn new() -> Option<Self> {
        Some(Self {
            arena: Arena::new()?,
            sets: vec![Set::default(); SETS],
        })
    }

    pub fn flush(&mut self) {
        self.sets.fill(Set::default());
        self.arena.clear();
    }

    pub fn execute(
        &mut self,
        cpu: &mut Cpu,
        memory: &Memory,
        limit: u32,
        anchor: u32,
        stats: &mut JitStats,
    ) -> Result<Option<u32>, ()> {
        let pc = cpu.eip;
        // Never skip an interior kernel thunk or sentinel. A single-page
        // read also excludes the split between user space and kernel space.
        if pc >= 0x8000_0000 {
            return Ok(None);
        }
        let index = (pc.wrapping_mul(0x9e37_79b9) >> (32 - SETS.ilog2())) as usize;
        let Some(entry) = self.sets[index].lookup(pc) else {
            return Ok(None);
        };
        let Some(bytes) = memory.ram_read::<WINDOW>(pc) else {
            return Ok(None);
        };
        // Revalidate the entire translated window on *every* entry, including
        // writes through physical aliases, DMA and virtual page remaps.
        if entry.bytes != bytes {
            if entry.compiled.take().is_some() {
                stats.invalidations += 1;
                entry.bytes = [0; WINDOW];
                entry.warmup = HOT - 1;
                return Ok(None);
            }
            entry.bytes = bytes;
            if let Some((block, words)) = translate::compile(pc, &bytes, limit) {
                let Some(code) = self.arena.install(&words)? else {
                    self.flush();
                    return Ok(None);
                };
                entry.compiled = Some((block, code));
                stats.compiled_blocks += 1;
            }
        }
        let Some((block, code)) = entry.compiled else {
            // Periodically recheck rejected code in case it was replaced.
            entry.warmup = u8::MAX;
            return Ok(None);
        };
        // A spin observation is part of the serialized machine. It must
        // still run on the exact step where the anchor PC is reached.
        let distance = anchor.wrapping_sub(pc);
        if block.count > limit || (distance != 0 && distance < block.span) {
            return Ok(None);
        }
        // Pending x87 exceptions fault before any MMX access. Re-execute
        // the block in the interpreter to preserve the precise fault PC.
        if block.mmx && cpu.fsw & !cpu.fcw & 0x3f != 0 {
            return Ok(None);
        }
        let input = if let Some(address) = block.read {
            let address = address.resolve(cpu);
            let value = if block.wide {
                memory.ram_read(address).map(u64::from_le_bytes)
            } else {
                memory
                    .ram_read(address)
                    .map(u32::from_le_bytes)
                    .map(u64::from)
            };
            let Some(value) = value else { return Ok(None) };
            value
        } else {
            0
        };
        // SAFETY: this entry came from the emitter and was published after
        // install succeeded. flush drops all entries before reusing space.
        unsafe { self.arena.run(code, cpu, input) };
        if block.mmx {
            cpu.fsw &= !0x3800;
            cpu.ftw = 0;
        }
        Ok(Some(block.count))
    }
}
