//! Functional EE/R5900 integer interpreter. Scalar instructions update the
//! low 64 bits and preserve the high half of a GPR; LQ/SQ transfer all 128.
//! The two multiply/divide pipelines occupy the low/high halves of HI and LO.
//!
//! Encoding/behaviour cross-checks (no external implementation is included):
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/R5900OpcodeImpl.cpp>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/Interpreter.cpp>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/MMI.cpp>
//! <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/R5900OpcodeTables.cpp>
//!
//! Raw execution stops on faults and exposes SYSCALL/BREAK as host events.
//! System execution uses COP0 translation and exception vectors. COP1, packed
//! MMI and the VU interface have independent functional engines. EE dual-issue
//! timing is not yet modelled. Branches in delay slots are rejected explicitly.
//! Config.DCE enables an actual 8 KiB data cache. Uncached accesses and DMA
//! bypass it; CACHE tag/data, hit/index maintenance, refill, dirty writeback
//! and lock state share the same storage. Instruction fetch remains coherent;
//! instruction-cache/BTAC diagnostics and cache timing are unsupported.
//! SYNC completes this functional engine's ordered bus work; PREF is a hint.
//! CACHE encodings/address exceptions: EE Core Instruction Set Manual, pp.
//! 294-313 <https://docs.alexrp.com/mips/ee_insns.pdf>; the SDK's SIF preflight
//! uses DHWBIN <https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/src/kernel.S>.

use crate::cache::{CacheError, DataCache, Policy};
use crate::cop0::{Cop0, TranslationFault};
use crate::fpu::Fpu;
use crate::memory::{Memory, MemoryError};
use std::fmt;

#[cfg(test)]
mod local_tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepOutcome {
    Executed,
    Stalled,
    Syscall { code: u32 },
    Break { code: u32 },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CpuError {
    Memory(MemoryError),
    Cache {
        pc: u32,
        error: CacheError,
    },
    Translation {
        address: u32,
        write: bool,
        fault: TranslationFault,
    },
    CoprocessorUnusable {
        pc: u32,
        coprocessor: u8,
    },
    Kernel {
        pc: u32,
        message: String,
    },
    Iop {
        pc: u32,
        message: String,
    },
    IopHle {
        message: String,
    },
    ReservedInstruction {
        pc: u32,
        instruction: u32,
    },
    ArithmeticOverflow {
        pc: u32,
    },
    BranchInDelaySlot {
        pc: u32,
    },
    Trap {
        pc: u32,
        code: u16,
    },
}

impl From<MemoryError> for CpuError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl fmt::Display for CpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "{error}"),
            Self::Cache { pc, error } => write!(f, "{error} at EE PC {pc:#010x}"),
            Self::Translation {
                address,
                write,
                fault,
            } => write!(f, "EE TLB {fault:?} at {address:#010x} (write={write})"),
            Self::CoprocessorUnusable { pc, coprocessor } => {
                write!(f, "COP{coprocessor} is disabled at {pc:#010x}")
            }
            Self::Kernel { pc, message } => write!(f, "EE kernel at {pc:#010x}: {message}"),
            Self::Iop { pc, message } => write!(f, "IOP at {pc:#010x}: {message}"),
            Self::IopHle { message } => write!(f, "IOP HLE: {message}"),
            Self::ReservedInstruction { pc, instruction } => {
                write!(
                    f,
                    "unsupported EE instruction {instruction:#010x} at {pc:#010x}"
                )
            }
            Self::ArithmeticOverflow { pc } => write!(f, "integer overflow at {pc:#010x}"),
            Self::BranchInDelaySlot { pc } => write!(f, "branch in delay slot at {pc:#010x}"),
            Self::Trap { pc, code } => write!(f, "trap {code:#x} at {pc:#010x}"),
        }
    }
}

impl std::error::Error for CpuError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Memory(error) => Some(error),
            Self::Cache { error, .. } => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Cpu {
    pub r: [u128; 32],
    pub hi: u128,
    pub lo: u128,
    /// Shift amount in bytes for the EE's funnel-shift instructions.
    pub sa: u32,
    pub cop0: Cop0,
    pub fpu: Fpu,
    pub dcache: DataCache,
    system_mode: bool,
    /// Use `jump` to reposition execution and discard a pending branch.
    pub pc: u32,
    pub next_pc: u32,
    in_delay_slot: bool,
}

fn sext32(value: u32) -> u64 {
    value as i32 as i64 as u64
}

fn half(value: u128, bank: u32) -> u64 {
    (value >> (bank * 64)) as u64
}

fn put_half(value: &mut u128, bank: u32, bits: u64) {
    let shift = bank * 64;
    *value = (*value & !((u64::MAX as u128) << shift)) | ((bits as u128) << shift);
}

impl Cpu {
    pub fn new(entry: u32) -> Self {
        Self {
            r: [0; 32],
            hi: 0,
            lo: 0,
            sa: 0,
            cop0: Cop0::default(),
            fpu: Fpu::default(),
            dcache: DataCache::new(),
            system_mode: false,
            pc: entry,
            next_pc: entry.wrapping_add(4),
            in_delay_slot: false,
        }
    }

    pub fn jump(&mut self, entry: u32) {
        self.pc = entry;
        self.next_pc = entry.wrapping_add(4);
        self.in_delay_slot = false;
    }

    pub fn in_delay_slot(&self) -> bool {
        self.in_delay_slot
    }

    /// Direct ELF diagnostics retain explicit aliases. A system machine uses
    /// CP0 privilege checks and the TLB for all CPU accesses.
    pub fn set_system_mode(&mut self, enabled: bool) {
        self.system_mode = enabled;
    }
    pub fn system_mode(&self) -> bool {
        self.system_mode
    }

    fn translate(&self, address: u32, write: bool) -> Result<u32, CpuError> {
        if !self.system_mode {
            return Ok(address);
        }
        self.cop0
            .translate(address, write)
            .map_err(|fault| CpuError::Translation {
                address,
                write,
                fault,
            })
    }

    /// Translate an HLE guest pointer without touching data or cache state.
    /// Raw direct-ELF aliases are normalized to the same physical bus address.
    pub fn guest_physical(&self, address: u32, write: bool) -> Result<u32, CpuError> {
        self.translate(address, write).map(Self::cache_physical)
    }

    /// Validate a guest function pointer without allocating a D-cache line.
    pub fn check_guest_code(&self, memory: &Memory, address: u32) -> Result<(), CpuError> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            }
            .into());
        }
        memory.check_range(self.translate(address, false)?, 4)?;
        Ok(())
    }

    fn cache_error(&self, error: CacheError) -> CpuError {
        match error {
            CacheError::Memory(error) => CpuError::Memory(error),
            error => CpuError::Cache { pc: self.pc, error },
        }
    }
    fn cache_physical(address: u32) -> u32 {
        crate::memory::ram_offset(address, 1).map_or_else(
            || {
                if (0x8000_0000..0xc000_0000).contains(&address) {
                    address & 0x1fff_ffff
                } else {
                    address
                }
            },
            |offset| offset as u32,
        )
    }
    fn data_policy(&self, virtual_address: u32) -> Result<Option<Policy>, CpuError> {
        if self.cop0.r[16] & (1 << 16) == 0 {
            return Ok(None);
        }
        let kseg0 = (0x8000_0000..0xa000_0000).contains(&virtual_address);
        let mode = if self.system_mode {
            self.cop0
                .cache_mode(virtual_address)
                .ok_or_else(|| self.cache_error(CacheError::UnsupportedPolicy(255)))?
        } else if kseg0 {
            self.cop0.r[16] as u8 & 7
        } else if virtual_address < crate::memory::RAM_SIZE as u32 {
            // Direct ELF/HLE address profile: low RAM is cached, 0x2/0x3 and
            // KSEG1 RAM views are uncached. Full system mode instead uses TLB.
            3
        } else {
            2
        };
        match mode {
            2 | 7 => Ok(None),
            3 => Ok(Some(Policy::WriteBackAllocate)),
            0 if kseg0 => Ok(Some(Policy::WriteThroughNoAllocate)),
            other => Err(self.cache_error(CacheError::UnsupportedPolicy(other))),
        }
    }
    /// Validate a non-MMIO guest buffer using the same translation, write
    /// permissions and cache policy as EE loads/stores. No clocks or PC change.
    pub fn check_guest(
        &self,
        memory: &Memory,
        address: u32,
        length: usize,
        write: bool,
    ) -> Result<(), CpuError> {
        if length > u32::MAX as usize || u64::from(address) + length as u64 > 1u64 << 32 {
            return Err(MemoryError::Unmapped {
                address,
                len: length,
            }
            .into());
        }
        let mut cache_plan = self.dcache.clone();
        let mut offset = 0;
        while offset < length {
            let virtual_address = address + offset as u32;
            let physical = self.translate(virtual_address, write)?;
            let size = (4096 - (virtual_address as usize & 4095)).min(length - offset);
            memory.check_range(physical, size)?;
            if write && (0x1fc0_0000..0x2000_0000).contains(&Self::cache_physical(physical)) {
                return Err(MemoryError::ReadOnly {
                    address: virtual_address,
                }
                .into());
            }
            if let Some(policy) = self.data_policy(virtual_address)? {
                let mut at = 0;
                while at < size {
                    let va = virtual_address + at as u32;
                    cache_plan
                        .check_line(
                            va,
                            Self::cache_physical(physical + at as u32),
                            write,
                            policy,
                        )
                        .map_err(|e| self.cache_error(e))?;
                    at += (64 - (va as usize & 63)).min(size - at);
                }
            }
            offset += size;
        }
        Ok(())
    }
    /// HLE reads the CPU's real data view. Raw DMA must continue using Memory.
    pub fn read_guest(
        &mut self,
        memory: &mut Memory,
        address: u32,
        length: usize,
    ) -> Result<Vec<u8>, CpuError> {
        self.check_guest(memory, address, length, false)?;
        let mut result = Vec::with_capacity(length);
        for offset in 0..length {
            let va = address + offset as u32;
            let pa = self.translate(va, false)?;
            result.push(self.read_data(memory, va, pa, 1)? as u8);
        }
        Ok(result)
    }
    /// A read of what the processor sees that changes no cache state: a line the data cache has
    /// supplies its bytes (the dirty ones included), a miss reads RAM and allocates nothing. It is
    /// the view of a transfer the kernel makes for the DMA controller.
    pub fn peek_guest(
        &mut self,
        memory: &mut Memory,
        address: u32,
        length: usize,
    ) -> Result<Vec<u8>, CpuError> {
        self.check_guest(memory, address, length, false)?;
        let mut result = Vec::with_capacity(length);
        for offset in 0..length {
            let va = address + offset as u32;
            let pa = self.translate(va, false)?;
            let cached = if self.data_policy(va)?.is_some() {
                self.dcache.peek(va, Self::cache_physical(pa))
            } else {
                None
            };
            result.push(match cached {
                Some(byte) => byte,
                None => memory.read_u8(pa)?,
            });
        }
        Ok(result)
    }
    /// HLE output uses real cached stores, after validating the whole buffer.
    pub fn write_guest(
        &mut self,
        memory: &mut Memory,
        address: u32,
        bytes: &[u8],
    ) -> Result<(), CpuError> {
        self.check_guest(memory, address, bytes.len(), true)?;
        for (offset, &byte) in bytes.iter().enumerate() {
            let va = address + offset as u32;
            let pa = self.translate(va, true)?;
            self.write_data(memory, va, pa, 1, u128::from(byte))?;
        }
        Ok(())
    }
    pub fn read_guest_u32(&mut self, memory: &mut Memory, address: u32) -> Result<u32, CpuError> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            }
            .into());
        }
        Ok(u32::from_le_bytes(
            self.read_guest(memory, address, 4)?.try_into().unwrap(),
        ))
    }
    pub fn write_guest_u32(
        &mut self,
        memory: &mut Memory,
        address: u32,
        value: u32,
    ) -> Result<(), CpuError> {
        if address & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address,
                alignment: 4,
            }
            .into());
        }
        self.write_guest(memory, address, &value.to_le_bytes())
    }
    fn read_data(
        &mut self,
        memory: &mut Memory,
        virtual_address: u32,
        address: u32,
        width: usize,
    ) -> Result<u128, CpuError> {
        if let Some(policy) = self.data_policy(virtual_address)? {
            let result = self.dcache.read(
                virtual_address,
                Self::cache_physical(address),
                width,
                policy,
                memory,
            );
            return result.map_err(|e| self.cache_error(e));
        }
        Ok(match width {
            1 => u128::from(memory.bus_read_u8(address)?),
            2 => u128::from(memory.bus_read_u16(address)?),
            4 => u128::from(memory.bus_read_u32(address)?),
            8 => u128::from(memory.bus_read_u64(address)?),
            16 => memory.bus_read_u128(address)?,
            _ => unreachable!(),
        })
    }
    fn write_data(
        &mut self,
        memory: &mut Memory,
        virtual_address: u32,
        address: u32,
        width: usize,
        value: u128,
    ) -> Result<(), CpuError> {
        if let Some(policy) = self.data_policy(virtual_address)? {
            let result = self.dcache.write(
                virtual_address,
                Self::cache_physical(address),
                width,
                value,
                policy,
                memory,
            );
            return result.map_err(|e| self.cache_error(e));
        }
        match width {
            1 => memory.write_u8(address, value as u8)?,
            2 => memory.write_u16(address, value as u16)?,
            4 => memory.write_u32(address, value as u32)?,
            8 => memory.write_u64(address, value as u64)?,
            16 => memory.write_u128(address, value)?,
            _ => unreachable!(),
        }
        Ok(())
    }
    fn write_masked_data(
        &mut self,
        memory: &mut Memory,
        virtual_address: u32,
        address: u32,
        width: usize,
        value: u128,
        mask: u128,
    ) -> Result<(), CpuError> {
        if let Some(policy) = self.data_policy(virtual_address)? {
            let result = self.dcache.write_masked(
                virtual_address,
                Self::cache_physical(address),
                width,
                value,
                mask,
                policy,
                memory,
            );
            return result.map_err(|e| self.cache_error(e));
        }
        let old = self.read_data(memory, virtual_address, address, width)?;
        self.write_data(
            memory,
            virtual_address,
            address,
            width,
            (old & !mask) | (value & mask),
        )
    }

    fn reg(&self, index: usize) -> u128 {
        if index == 0 { 0 } else { self.r[index] }
    }

    fn write64(&mut self, index: usize, value: u64) {
        if index != 0 {
            put_half(&mut self.r[index], 0, value);
        }
    }

    fn write128(&mut self, index: usize, value: u128) {
        if index != 0 {
            self.r[index] = value;
        }
    }

    fn product(&mut self, bank: u32, rd: usize, a: u64, b: u64, unsigned: bool, add: bool) {
        let product = if unsigned {
            (a as u32 as u64) * (b as u32 as u64)
        } else {
            ((a as i32 as i64) * (b as i32 as i64)) as u64
        };
        let accumulator =
            (half(self.hi, bank) as u32 as u64) << 32 | half(self.lo, bank) as u32 as u64;
        let result = if add {
            product.wrapping_add(accumulator)
        } else {
            product
        };
        put_half(&mut self.lo, bank, sext32(result as u32));
        put_half(&mut self.hi, bank, sext32((result >> 32) as u32));
        self.write64(rd, sext32(result as u32));
    }

    fn divide(&mut self, bank: u32, a: u64, b: u64, unsigned: bool) {
        let (q, r) = if unsigned {
            let (a, b) = (a as u32, b as u32);
            match a.checked_div(b) {
                Some(q) => (q, a % b),
                None => (u32::MAX, a),
            }
        } else {
            let (a, b) = (a as i32, b as i32);
            if b == 0 {
                (if a < 0 { 1 } else { u32::MAX }, a as u32)
            } else if a == i32::MIN && b == -1 {
                (i32::MIN as u32, 0)
            } else {
                ((a / b) as u32, (a % b) as u32)
            }
        };
        put_half(&mut self.lo, bank, sext32(q));
        put_half(&mut self.hi, bank, sext32(r));
    }

    /// Executes one instruction. Errors preserve PC, the branch pipeline and
    /// destination registers. Memory validates a complete store before writing.
    pub fn step(&mut self, memory: &mut Memory) -> Result<StepOutcome, CpuError> {
        if self.pc & 3 != 0 {
            return Err(MemoryError::Unaligned {
                address: self.pc,
                alignment: 4,
            }
            .into());
        }
        let address = self.translate(self.pc, false)?;
        let instruction = match memory.ram_word(address) {
            Some(word) => word,
            None => memory.bus_read_u32(address)?,
        };
        let outcome = self.execute(memory, instruction)?;
        if outcome != StepOutcome::Stalled {
            self.cop0.tick();
        }
        Ok(outcome)
    }

    /// The scheduler bounds this run at the next device or Count/Compare
    /// event. Local instructions cannot observe or change COP0 counters, so
    /// charge them together, even when the next instruction faults.
    pub(crate) fn run_local(
        &mut self,
        memory: &mut Memory,
        limit: u64,
    ) -> (u64, Result<(), CpuError>) {
        if self.system_mode {
            return (0, Ok(()));
        }
        let mut elapsed = 0;
        let mut result = Ok(());
        let mut previous = u32::MAX;
        while elapsed < limit {
            // Check the entry and backward branch targets before probing
            // the next opcode. A polling loop can start with an MMIO load.
            if self.pc < previous && limit - elapsed >= 12 {
                let fixed = crate::spin::skip(self, memory, limit - elapsed);
                elapsed += if fixed == 0 && limit - elapsed >= 24
                    && memory.ram_word(self.pc).is_some_and(|w| w >> 26 == 36)
                {
                    self.copy_bytes(memory, limit - elapsed)
                } else {
                    fixed
                };
                if elapsed == limit {
                    break;
                }
            }
            previous = self.pc;
            match self.step_local(memory) {
                Ok(true) => elapsed += 1,
                Ok(false) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        if elapsed != 0 {
            self.cop0.advance(elapsed);
        }
        (elapsed, result)
    }

    /// Recognize a forward LBU/SB loop with a decrementing count.
    /// Leave the last iteration (untaken BNE) to the normal decoder.
    #[inline(never)]
    fn copy_bytes(&mut self, memory: &mut Memory, budget: u64) -> u64 {
        let Some(load) = memory.ram_word(self.pc) else {
            return 0;
        };
        if load & 0xfc00_ffff != 0x9000_0000
            || self.pc & 3 != 0
            || self.in_delay_slot
            || self.next_pc != self.pc + 4
            || self.r[0] != 0
            || self.cop0.r[16] & (1 << 16) != 0
        {
            return 0;
        }
        let word = |offset| memory.ram_word(self.pc + offset).unwrap_or(0);
        let src = load >> 21 & 31;
        let temp = load >> 16 & 31;
        let count = word(4) >> 21 & 31;
        let dst = word(12) >> 21 & 31;
        // GCC schedules the destination increment before the branch or in
        // its delay slot. Compare register operands as well as opcodes.
        let addiu = |r: u32, imm: u32| 0x2400_0000 | r << 21 | r << 16 | imm;
        let delay_increment = word(16) >> 26 == 5;
        let (branch, increment, period) = if delay_increment {
            (word(16), word(20), 6)
        } else {
            if memory.ram_word(self.pc + 24) != Some(0) {
                return 0;
            }
            (word(20), word(16), 7)
        };
        let sentinel = branch >> 16 & 31;
        if word(4) != addiu(count, 0xffff)
            || word(8) != addiu(src, 1)
            || word(12) != 0xa000_0000 | dst << 21 | temp << 16
            || increment != addiu(dst, 1)
            || branch != 0x1400_0000 | count << 21 | sentinel << 16 | (0x10001 - period)
        {
            return 0;
        }
        let mut used = 1u32 | 1 << sentinel;
        for reg in [src, dst, count, temp] {
            if used & (1 << reg) != 0 {
                return 0;
            }
            used |= 1 << reg;
        }
        let low = |i: u32| self.reg(i as usize) as u32;
        let (from, to, n) = (low(src), low(dst), low(count));
        let iterations = n.wrapping_sub(low(sentinel)).saturating_sub(1);
        let bytes = u64::from(iterations).min(budget / u64::from(period)) as usize;
        if bytes < 4 {
            return 0;
        }
        let (Some(a), Some(b)) = (
            crate::memory::ram_offset(from, bytes),
            crate::memory::ram_offset(to, bytes),
        ) else {
            return 0;
        };
        // A store to a later source byte feeds the next load. Also reject
        // stores to the loop itself, even via another alias of EE RAM.
        if (b > a && b < a + bytes)
            || (b < (self.pc + period * 4) as usize && b + bytes > self.pc as usize)
        {
            return 0;
        }
        let last = memory.copy_ram(a, b, bytes);
        self.write64(temp as usize, u64::from(last));
        self.write64(count as usize, sext32(n.wrapping_sub(bytes as u32)));
        self.write64(src as usize, sext32(from.wrapping_add(bytes as u32)));
        self.write64(dst as usize, sext32(to.wrapping_add(bytes as u32)));
        bytes as u64 * u64::from(period)
    }

    /// The EE and VU1 share no data during this interval. A local EE
    /// instruction can commit before the corresponding micro pair. A
    /// proven polling loop can also cover a whole sequence of pairs.
    pub(crate) fn run_with_vu1(
        &mut self,
        memory: &mut Memory,
        limit: u64,
    ) -> (u64, Result<(), CpuError>) {
        if self.system_mode {
            return (0, Ok(()));
        }
        let mut elapsed = 0;
        let mut previous = u32::MAX;
        let mut result = Ok(());
        while elapsed < limit {
            if self.pc < previous && limit - elapsed >= 12 {
                let fixed = crate::spin::skip(self, memory, limit - elapsed);
                if fixed != 0 {
                    let end = memory.run_independent_vu1(elapsed + fixed);
                    // An event can cut the final loop short. Replay only
                    // that prefix with the old INTC_STAT still visible.
                    self.cop0.advance(elapsed);
                    let (spent, result) = self.run_local(memory, end - elapsed);
                    debug_assert_eq!(elapsed + spent, end);
                    return (end, result);
                }
            }
            previous = self.pc;
            match self.step_local(memory) {
                Ok(true) => elapsed += 1,
                Ok(false) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
            // On a microcode fault, the final bus tick retries it in
            // scheduler order and reports it through the device path.
            if memory.vu1_event_due(elapsed) {
                break;
            }
        }
        self.cop0.advance(elapsed);
        (elapsed, result)
    }

    /// Fetch only from ordinary EE RAM. The scheduler has excluded events
    /// that could change INTC_STAT, which has no read side effects. Leave
    /// other MMIO, COP0, VU and traps to a fully synchronized step.
    #[inline(always)]
    fn step_local(&mut self, memory: &mut Memory) -> Result<bool, CpuError> {
        if self.pc & 3 != 0 {
            return Ok(false);
        }
        let Some(word) = memory.ram_word(self.pc) else {
            return Ok(false);
        };
        let local = match word >> 26 {
            0 => !matches!(word & 63, 12 | 13),
            1..=15 | 17 | 20..=25 | 28 => true,
            26 | 27 | 30..=46 | 49 | 55 | 57 | 63 => {
                let base = self.reg((word >> 21 & 31) as usize) as u32;
                let address = base.wrapping_add_signed(word as i16 as i32);
                let Some(at) = crate::memory::ram_offset(address, 1) else {
                    if word >> 26 == 35 && address == 0x1000_f000 {
                        self.write64((word >> 16 & 31) as usize, sext32(memory.hardware.intc_stat));
                        self.retire(None, None);
                        return Ok(true);
                    }
                    return Ok(false);
                };
                // In direct mode the low and KSEG0 views can be cached.
                // All other RAM views always bypass the data cache.
                let cached = self.cop0.r[16] & (1 << 16) != 0
                    && address & 0x7fff_ffff < crate::memory::RAM_SIZE as u32;
                if !cached && self.direct_data(memory, word, at) {
                    self.retire(None, None);
                    return Ok(true);
                }
                true
            }
            _ => false,
        };
        if !local {
            return Ok(false);
        }
        let outcome = self.execute(memory, word)?;
        debug_assert_eq!(outcome, StepOutcome::Executed);
        Ok(true)
    }

    /// The caller has already established that this is a direct RAM view
    /// with no translation, cache or bus side effects. Keep misalignment
    /// faults and partial-word merge operations in the regular decoder.
    #[inline]
    fn direct_data(&mut self, memory: &mut Memory, word: u32, at: usize) -> bool {
        let rt = (word >> 16 & 31) as usize;
        match word >> 26 {
            30 => self.write128(rt, u128::from_le_bytes(*memory.ram_at(at & !15))),
            31 => *memory.ram_at(at & !15) = self.reg(rt).to_le_bytes(),
            32 => self.write64(rt, i8::from_le_bytes(*memory.ram_at(at)) as i64 as u64),
            33 if at & 1 == 0 => {
                self.write64(rt, i16::from_le_bytes(*memory.ram_at(at)) as i64 as u64)
            }
            35 if at & 3 == 0 => self.write64(rt, sext32(u32::from_le_bytes(*memory.ram_at(at)))),
            36 => self.write64(rt, u8::from_le_bytes(*memory.ram_at(at)) as u64),
            37 if at & 1 == 0 => self.write64(rt, u16::from_le_bytes(*memory.ram_at(at)) as u64),
            39 if at & 3 == 0 => self.write64(rt, u32::from_le_bytes(*memory.ram_at(at)) as u64),
            40 => *memory.ram_at(at) = (self.reg(rt) as u8).to_le_bytes(),
            41 if at & 1 == 0 => *memory.ram_at(at) = (self.reg(rt) as u16).to_le_bytes(),
            43 if at & 3 == 0 => *memory.ram_at(at) = (self.reg(rt) as u32).to_le_bytes(),
            49 if at & 3 == 0 => self.fpu.r[rt] = u32::from_le_bytes(*memory.ram_at(at)),
            55 if at & 7 == 0 => self.write64(rt, u64::from_le_bytes(*memory.ram_at(at))),
            57 if at & 3 == 0 => *memory.ram_at(at) = self.fpu.r[rt].to_le_bytes(),
            63 if at & 7 == 0 => *memory.ram_at(at) = (self.reg(rt) as u64).to_le_bytes(),
            _ => return false,
        }
        true
    }

    #[inline]
    fn execute(&mut self, memory: &mut Memory, instruction: u32) -> Result<StepOutcome, CpuError> {
        // Keep the high-frequency scalar instructions out of the larger
        // decoder that validates coprocessor, cache and bus accesses.
        if instruction == 0 {
            self.retire(None, None);
            return Ok(StepOutcome::Executed);
        }
        let op = instruction >> 26;
        let rs = ((instruction >> 21) & 31) as usize;
        let rt = ((instruction >> 16) & 31) as usize;
        let rd = ((instruction >> 11) & 31) as usize;
        let sh = (instruction >> 6) & 31;
        let imm = instruction as u16;
        let simm = imm as i16 as i64 as u64;
        let (a, b) = (self.reg(rs) as u64, self.reg(rt) as u64);
        let mut branch = None;
        let target = self.pc.wrapping_add(4).wrapping_add((simm as u32) << 2);
        match op {
            0 => match instruction & 63 {
                0x00 => self.write64(rd, sext32((b as u32) << sh)),
                0x02 if rs == 0 => self.write64(rd, sext32((b as u32) >> sh)),
                0x03 => self.write64(rd, sext32(((b as i32) >> sh) as u32)),
                0x21 => self.write64(rd, sext32((a as u32).wrapping_add(b as u32))),
                0x23 => self.write64(rd, sext32((a as u32).wrapping_sub(b as u32))),
                0x24 => self.write64(rd, a & b),
                0x25 => self.write64(rd, a | b),
                0x26 => self.write64(rd, a ^ b),
                0x27 => self.write64(rd, !(a | b)),
                0x2a => self.write64(rd, u64::from((a as i64) < (b as i64))),
                0x2b => self.write64(rd, u64::from(a < b)),
                0x2d => self.write64(rd, a.wrapping_add(b)),
                0x2f => self.write64(rd, a.wrapping_sub(b)),
                _ => return self.execute_extended(memory, instruction),
            },
            2..=7 | 20..=23 if self.in_delay_slot => {
                return Err(CpuError::BranchInDelaySlot { pc: self.pc });
            }
            2 | 3 => {
                branch = Some((
                    true,
                    false,
                    (self.pc.wrapping_add(4) & 0xf000_0000) | ((instruction & 0x03ff_ffff) << 2),
                ));
                if op == 3 {
                    self.write64(31, self.pc.wrapping_add(8) as u64);
                }
            }
            4..=7 | 20..=23 => {
                let taken = match op & 15 {
                    4 => a == b,
                    5 => a != b,
                    6 => (a as i64) <= 0,
                    _ => (a as i64) > 0,
                };
                branch = Some((taken, op >= 20, target));
            }
            9 => self.write64(rt, sext32((a as u32).wrapping_add(simm as u32))),
            10 => self.write64(rt, u64::from((a as i64) < (simm as i64))),
            11 => self.write64(rt, u64::from(a < simm)),
            12 => self.write64(rt, a & u64::from(imm)),
            13 => self.write64(rt, a | u64::from(imm)),
            14 => self.write64(rt, a ^ u64::from(imm)),
            15 => self.write64(rt, sext32(u32::from(imm) << 16)),
            25 => self.write64(rt, a.wrapping_add(simm)),
            _ => return self.execute_extended(memory, instruction),
        }
        self.retire(branch, None);
        Ok(StepOutcome::Executed)
    }

    #[inline]
    fn retire(&mut self, branch: Option<(bool, bool, u32)>, immediate_jump: Option<u32>) {
        self.r[0] = 0;
        if let Some(target) = immediate_jump {
            self.jump(target);
        } else if let Some((taken, likely, target)) = branch {
            if likely && !taken {
                self.pc = self.pc.wrapping_add(8);
                self.next_pc = self.pc.wrapping_add(4);
                self.in_delay_slot = false;
            } else {
                self.pc = self.next_pc;
                self.next_pc = if taken {
                    target
                } else {
                    self.pc.wrapping_add(4)
                };
                self.in_delay_slot = true;
            }
        } else {
            self.pc = self.next_pc;
            self.next_pc = self.pc.wrapping_add(4);
            self.in_delay_slot = false;
        }
    }

    fn execute_extended(
        &mut self,
        memory: &mut Memory,
        instruction: u32,
    ) -> Result<StepOutcome, CpuError> {
        let op = instruction >> 26;
        let coprocessor = match op {
            16..=18 => Some((op - 16) as u8),
            47 => Some(0), // CACHE is subject to the same CU0 rule as COP0.
            49 | 57 => Some(1),
            54 | 62 => Some(2),
            _ => None,
        };
        if self.system_mode
            && let Some(coprocessor) = coprocessor
        {
            let status = self.cop0.r[12];
            let kernel_cop0 = coprocessor == 0 && (status & 6 != 0 || status & 0x18 == 0);
            if !kernel_cop0 && status & (1 << (28 + coprocessor)) == 0 {
                return Err(CpuError::CoprocessorUnusable {
                    pc: self.pc,
                    coprocessor,
                });
            }
        }
        let rs = ((instruction >> 21) & 31) as usize;
        let rt = ((instruction >> 16) & 31) as usize;
        let rd = ((instruction >> 11) & 31) as usize;
        let sh = (instruction >> 6) & 31;
        let fun = instruction & 63;
        let (aq, bq) = (self.reg(rs), self.reg(rt));
        let (a, b) = (aq as u64, bq as u64);
        let imm = instruction as u16;
        let simm = imm as i16 as i64 as u64;
        let virtual_address = (a as u32).wrapping_add(simm as u32);
        let alignment = match op {
            33 | 37 | 41 => 2,
            35 | 39 | 43 | 49 | 57 => 4,
            55 | 63 => 8,
            54 | 62 => 16,
            _ => 1,
        };
        if virtual_address & (alignment - 1) != 0 {
            return Err(MemoryError::Unaligned {
                address: virtual_address,
                alignment: alignment as u8,
            }
            .into());
        }
        // Cache hit operations translate as a DATA read, even for writeback:
        // the D bit is not a write permission check on existing dirty lines.
        // Most index operations only select by virtual index/way. DXSTG also
        // lists address/TLB exceptions, although selection is still indexed.
        // BFH ignores its operand; BHINBT compares virtual BTAC addresses.
        let cache_hit = op == 47 && matches!(rt, 0x0b | 0x12 | 0x18 | 0x1a | 0x1c);
        let data_access =
            cache_hit || matches!(op, 26 | 27 | 30..=46 | 49 | 54 | 55 | 57 | 62 | 63);
        let store = matches!(op, 31 | 40..=46 | 57 | 62 | 63);
        let address = if data_access {
            self.translate(virtual_address, store)?
        } else {
            virtual_address
        };
        let reserved = CpuError::ReservedInstruction {
            pc: self.pc,
            instruction,
        };
        let overflow = CpuError::ArithmeticOverflow { pc: self.pc };
        let control = (op == 0 && matches!(fun, 8 | 9))
            || (op == 1 && matches!(rt, 0..=3 | 16..=19))
            || (matches!(op, 16..=18) && rs == 8);
        if self.in_delay_slot && control {
            return Err(CpuError::BranchInDelaySlot { pc: self.pc });
        }
        let target = self.pc.wrapping_add(4).wrapping_add((simm as u32) << 2);
        // (taken, likely, destination). Ordinary untaken branches still have
        // a delay slot; an untaken likely branch skips it entirely.
        let mut branch = None;
        let mut immediate_jump = None;
        let mut outcome = StepOutcome::Executed;
        match op {
            0 => match fun {
                0x04 => self.write64(rd, sext32((b as u32) << (a & 31))),
                0x06 => self.write64(rd, sext32((b as u32) >> (a & 31))),
                0x07 => self.write64(rd, sext32(((b as i32) >> (a & 31)) as u32)),
                0x08 | 0x09 => {
                    branch = Some((true, false, a as u32));
                    if fun == 0x09 {
                        self.write64(rd, self.pc.wrapping_add(8) as u64);
                    }
                }
                0x0a if b == 0 => self.write64(rd, a),
                0x0b if b != 0 => self.write64(rd, a),
                0x0a | 0x0b => {}
                0x0c => {
                    outcome = StepOutcome::Syscall {
                        code: (instruction >> 6) & 0xfffff,
                    }
                }
                0x0d => {
                    outcome = StepOutcome::Break {
                        code: (instruction >> 6) & 0xfffff,
                    }
                }
                0x0f => {} // SYNC: synchronous cacheless memory model.
                0x10 => self.write64(rd, self.hi as u64),
                0x11 => put_half(&mut self.hi, 0, a),
                0x12 => self.write64(rd, self.lo as u64),
                0x13 => put_half(&mut self.lo, 0, a),
                0x14 => self.write64(rd, b << (a & 63)),
                0x16 => self.write64(rd, b >> (a & 63)),
                0x17 => self.write64(rd, ((b as i64) >> (a & 63)) as u64),
                0x18 | 0x19 => self.product(0, rd, a, b, fun == 0x19, false),
                0x1a | 0x1b => self.divide(0, a, b, fun == 0x1b),
                0x20 => self.write64(
                    rd,
                    (a as i32).checked_add(b as i32).ok_or(overflow)? as i64 as u64,
                ),
                0x22 => self.write64(
                    rd,
                    (a as i32).checked_sub(b as i32).ok_or(overflow)? as i64 as u64,
                ),
                0x28 => self.write64(rd, self.sa as u64),
                0x29 => self.sa = a as u32 & 15,
                0x2c => self.write64(rd, (a as i64).checked_add(b as i64).ok_or(overflow)? as u64),
                0x2e => self.write64(rd, (a as i64).checked_sub(b as i64).ok_or(overflow)? as u64),
                0x30..=0x34 | 0x36 => {
                    let trapped = match fun {
                        0x30 => (a as i64) >= (b as i64),
                        0x31 => a >= b,
                        0x32 => (a as i64) < (b as i64),
                        0x33 => a < b,
                        0x34 => a == b,
                        _ => a != b,
                    };
                    if trapped {
                        return Err(CpuError::Trap {
                            pc: self.pc,
                            code: ((instruction >> 6) & 1023) as u16,
                        });
                    }
                }
                0x38 => self.write64(rd, b << sh),
                0x3a => self.write64(rd, b >> sh),
                0x3b => self.write64(rd, ((b as i64) >> sh) as u64),
                0x3c => self.write64(rd, b << (sh + 32)),
                0x3e => self.write64(rd, b >> (sh + 32)),
                0x3f => self.write64(rd, ((b as i64) >> (sh + 32)) as u64),
                _ => return Err(reserved),
            },
            1 => match rt {
                0..=3 | 16..=19 => {
                    let taken = if rt & 1 == 0 {
                        (a as i64) < 0
                    } else {
                        (a as i64) >= 0
                    };
                    if rt >= 16 {
                        self.write64(31, self.pc.wrapping_add(8) as u64);
                    }
                    branch = Some((taken, rt & 2 != 0, target));
                }
                8..=12 | 14 => {
                    let trapped = match rt {
                        8 => (a as i64) >= (simm as i64),
                        9 => a >= simm,
                        10 => (a as i64) < (simm as i64),
                        11 => a < simm,
                        12 => a == simm,
                        _ => a != simm,
                    };
                    if trapped {
                        return Err(CpuError::Trap {
                            pc: self.pc,
                            code: 0,
                        });
                    }
                }
                24 => self.sa = ((a as u32) & 15) ^ (u32::from(imm) & 15),
                25 => self.sa = (((a as u32) & 7) ^ (u32::from(imm) & 7)) << 1,
                _ => return Err(reserved),
            },
            8 => self.write64(
                rt,
                (a as i32).checked_add(imm as i16 as i32).ok_or(overflow)? as i64 as u64,
            ),
            16 => match rs {
                // The performance counters: register 25 with the counter named by the low bits.
                0 if rd == 25 && instruction & 0x7c0 == 0 => {
                    let value = self
                        .cop0
                        .read_performance(instruction & 0x3f)
                        .ok_or(reserved)?;
                    self.write64(rt, sext32(value));
                }
                4 if rd == 25 && instruction & 0x7c0 == 0 => {
                    if !self.cop0.write_performance(instruction & 0x3f, b as u32) {
                        return Err(reserved);
                    }
                }
                0 if instruction & 0x7ff == 0 => {
                    let value = self.cop0.read(rd).ok_or(reserved)?;
                    self.write64(rt, sext32(value));
                }
                4 if instruction & 0x7ff == 0 => {
                    if !self.cop0.write(rd, b as u32) {
                        return Err(reserved);
                    }
                }
                8 if rt < 4 => {
                    // CPCOND0: every channel the priority control watches has its interrupt flag set.
                    branch = Some((
                        memory.hardware.cpcond0() == (rt & 1 != 0),
                        rt & 2 != 0,
                        target,
                    ))
                }
                16 => match fun {
                    1 if self.cop0.tlb_read() => {}
                    2 if self.cop0.tlb_write(false) => {}
                    6 if self.cop0.tlb_write(true) => {}
                    8 => self.cop0.tlb_probe(),
                    24 if !self.in_delay_slot => immediate_jump = Some(self.cop0.eret()),
                    56 => self.cop0.set_interrupt_enabled(true),
                    57 => self.cop0.set_interrupt_enabled(false),
                    _ => return Err(reserved),
                },
                _ => return Err(reserved),
            },
            17 => match rs {
                0 if instruction & 0x7ff == 0 => self.write64(rt, sext32(self.fpu.r[rd])),
                2 if instruction & 0x7ff == 0 => {
                    let value = self.fpu.read_control(rd as u32).ok_or(reserved)?;
                    self.write64(rt, sext32(value));
                }
                4 if instruction & 0x7ff == 0 => self.fpu.r[rd] = b as u32,
                6 if instruction & 0x7ff == 0 => {
                    if !self.fpu.write_control(rd as u32, b as u32) {
                        return Err(reserved);
                    }
                }
                8 if rt < 4 => {
                    branch = Some((self.fpu.condition() == (rt & 1 != 0), rt & 2 != 0, target))
                }
                16 | 20 => {
                    self.fpu.execute(instruction).map_err(|_| reserved)?;
                }
                _ => return Err(reserved),
            },
            18 => match rs {
                1 | 2 | 5 | 6 if instruction & 1 != 0 && memory.vu_busy(0) => {
                    return Ok(StepOutcome::Stalled);
                }
                1 if instruction & 0x7fe == 0 => self.write128(rt, memory.vu[0].vector(rd)),
                2 if instruction & 0x7fe == 0 => {
                    self.write64(rt, sext32(memory.read_vu_control(rd)))
                }
                5 if instruction & 0x7fe == 0 => memory.vu[0].set_vector(rd, bq),
                6 if instruction & 0x7fe == 0 => memory.write_vu_control(rd, b as u32)?,
                16..=31 if memory.vu_busy(0) => return Ok(StepOutcome::Stalled),
                16..=31 => memory.vu0_macro(instruction)?,
                _ => return Err(reserved),
            },
            24 => self.write64(
                rt,
                (a as i64).checked_add(simm as i64).ok_or(overflow)? as u64,
            ),
            26 | 27 => {
                let m = self.read_data(memory, virtual_address & !7, address & !7, 8)? as u64;
                let s = (address & 7) * 8;
                let value = if op == 26 {
                    let n = 56 - s;
                    (b & !(u64::MAX << n)) | (m << n)
                } else {
                    (b & !(u64::MAX >> s)) | (m >> s)
                };
                self.write64(rt, value);
            }
            28 => match fun {
                4 => {
                    // Count redundant sign bits in each of the low two words,
                    // excluding the sign bit itself. Preserve upper 64 bits.
                    let count = |word: u32| {
                        (if word & 0x8000_0000 == 0 { word } else { !word }).leading_zeros() - 1
                    };
                    self.write64(
                        rd,
                        u64::from(count(a as u32)) | (u64::from(count((a >> 32) as u32)) << 32),
                    );
                }
                0 | 1 | 32 | 33 => self.product(u32::from(fun >= 32), rd, a, b, fun & 1 != 0, true),
                16 => self.write64(rd, half(self.hi, 1)),
                17 => put_half(&mut self.hi, 1, a),
                18 => self.write64(rd, half(self.lo, 1)),
                19 => put_half(&mut self.lo, 1, a),
                24 | 25 => self.product(1, rd, a, b, fun == 25, false),
                26 | 27 => self.divide(1, a, b, fun == 27),
                // A useful subset of 128-bit register transfers/logical MMI.
                9 if sh == 8 => self.write128(rd, self.hi),
                9 if sh == 9 => self.write128(rd, self.lo),
                9 if sh == 14 => self.write128(rd, (u128::from(a) << 64) | u128::from(b)),
                9 if sh == 18 => self.write128(rd, aq & bq),
                9 if sh == 19 => self.write128(rd, aq ^ bq),
                40 if sh == 16 => {
                    // PADDUW: each of four unsigned lanes saturates separately.
                    // In particular, PADDUW rd,$zero,$zero clears all 128 bits.
                    let mut result = 0;
                    for lane in 0..4 {
                        let shift = lane * 32;
                        let value = ((aq >> shift) as u32).saturating_add((bq >> shift) as u32);
                        result |= u128::from(value) << shift;
                    }
                    self.write128(rd, result);
                }
                41 if sh == 8 => self.hi = aq,
                41 if sh == 9 => self.lo = aq,
                41 if sh == 14 => self.write128(rd, ((bq >> 64) << 64) | (aq >> 64)),
                41 if sh == 18 => self.write128(rd, aq | bq),
                41 if sh == 19 => self.write128(rd, !(aq | bq)),
                _ if crate::mmi::execute(
                    instruction,
                    &mut self.r,
                    &mut self.hi,
                    &mut self.lo,
                    self.sa,
                ) => {}
                _ => return Err(reserved),
            },
            30 => {
                let value = self.read_data(memory, virtual_address & !15, address & !15, 16)?;
                self.write128(rt, value);
            }
            31 => self.write_data(memory, virtual_address & !15, address & !15, 16, bq)?,
            32 => {
                let value = self.read_data(memory, virtual_address, address, 1)?;
                self.write64(rt, value as i8 as i64 as u64);
            }
            33 => {
                let value = self.read_data(memory, virtual_address, address, 2)?;
                self.write64(rt, value as i16 as i64 as u64);
            }
            34 | 38 => {
                let m = self.read_data(memory, virtual_address & !3, address & !3, 4)? as u32;
                let s = (address & 3) * 8;
                let value = if op == 34 {
                    let n = 24 - s;
                    (b as u32 & !(u32::MAX << n)) | (m << n)
                } else {
                    (b as u32 & !(u32::MAX >> s)) | (m >> s)
                };
                self.write64(rt, sext32(value));
            }
            35 => {
                let value = self.read_data(memory, virtual_address, address, 4)?;
                self.write64(rt, sext32(value as u32));
            }
            36 => {
                let value = self.read_data(memory, virtual_address, address, 1)?;
                self.write64(rt, value as u64);
            }
            37 => {
                let value = self.read_data(memory, virtual_address, address, 2)?;
                self.write64(rt, value as u64);
            }
            39 => {
                let value = self.read_data(memory, virtual_address, address, 4)?;
                self.write64(rt, value as u64);
            }
            40 => self.write_data(memory, virtual_address, address, 1, u128::from(b as u8))?,
            41 => self.write_data(memory, virtual_address, address, 2, u128::from(b as u16))?,
            42 | 46 => {
                let aligned = address & !3;
                let s = (address & 3) * 8;
                let (value, mask) = if op == 42 {
                    let n = 24 - s;
                    ((b as u32) >> n, u32::MAX >> n)
                } else {
                    ((b as u32) << s, u32::MAX << s)
                };
                self.write_masked_data(
                    memory,
                    virtual_address & !3,
                    aligned,
                    4,
                    u128::from(value),
                    u128::from(mask),
                )?;
            }
            43 => self.write_data(memory, virtual_address, address, 4, u128::from(b as u32))?,
            47 => match rt {
                // Fetch remains coherent and there are no stored BTAC entries.
                0x07 | 0x0a | 0x0b | 0x0c => {}
                0x10..=0x14 | 0x16 | 0x18 | 0x1a | 0x1c => {
                    let result = self.dcache.execute(
                        rt as u8,
                        virtual_address,
                        Some(Self::cache_physical(address)),
                        self.cop0.r[28],
                        memory,
                    );
                    let effect = result.map_err(|e| self.cache_error(e))?;
                    if let Some(taglo) = effect.taglo {
                        self.cop0.r[28] = taglo;
                    }
                    if let Some(hit) = effect.hit {
                        self.cop0.r[12] = (self.cop0.r[12] & !(1 << 18)) | (u32::from(hit) << 18);
                    }
                }
                // I-cache and BTAC diagnostics require their own actual state.
                _ => return Err(reserved),
            },
            49 => self.fpu.r[rt] = self.read_data(memory, virtual_address, address, 4)? as u32,
            44 | 45 => {
                let aligned = address & !7;
                let s = (address & 7) * 8;
                let (value, mask) = if op == 44 {
                    let n = 56 - s;
                    (b >> n, u64::MAX >> n)
                } else {
                    (b << s, u64::MAX << s)
                };
                self.write_masked_data(
                    memory,
                    virtual_address & !7,
                    aligned,
                    8,
                    u128::from(value),
                    u128::from(mask),
                )?;
            }
            51 => {} // PREF: cache hints have no effect in the current model.
            54 => {
                let value = self.read_data(memory, virtual_address, address, 16)?;
                memory.vu[0].set_vector(rt, value);
            }
            55 => {
                let value = self.read_data(memory, virtual_address, address, 8)?;
                self.write64(rt, value as u64);
            }
            57 => self.write_data(
                memory,
                virtual_address,
                address,
                4,
                u128::from(self.fpu.r[rt]),
            )?,
            62 => self.write_data(
                memory,
                virtual_address,
                address,
                16,
                memory.vu[0].vector(rt),
            )?,
            63 => self.write_data(memory, virtual_address, address, 8, u128::from(b))?,
            _ => return Err(reserved),
        }
        self.retire(branch, immediate_jump);
        Ok(outcome)
    }

    /// System execution vectors architectural exceptions instead of exposing
    /// SYSCALL/BREAK or instruction faults as diagnostic host stops.
    pub fn step_system(&mut self, memory: &mut Memory) -> Result<StepOutcome, CpuError> {
        self.system_mode = true;
        let pc = self.pc;
        let delay = self.in_delay_slot;
        if self.cop0.interrupt_pending() {
            self.cop0.tick();
            let vector = self.cop0.exception(0, pc, delay, None, false);
            self.jump(vector);
            return Ok(StepOutcome::Executed);
        }
        let outcome = self.step(memory);
        // A raw diagnostic fault preserves Count along with the instruction's
        // other state. Converting that fault to a system exception consumes an
        // issue tick, like interrupt entry. SYSCALL/BREAK already ticked inside
        // step(), so they must not be counted a second time here.
        let faulted = outcome.is_err();
        let (code, address, refill, ce) = match outcome {
            Ok(StepOutcome::Executed | StepOutcome::Stalled) => return outcome,
            Ok(StepOutcome::Syscall { .. }) => (8, None, false, None),
            Ok(StepOutcome::Break { .. }) => (9, None, false, None),
            Err(CpuError::Translation {
                address,
                write,
                fault,
            }) => {
                let code = match fault {
                    TranslationFault::Modified => 1,
                    TranslationFault::Privilege => {
                        if write {
                            5
                        } else {
                            4
                        }
                    }
                    _ => {
                        if write {
                            3
                        } else {
                            2
                        }
                    }
                };
                (code, Some(address), fault == TranslationFault::Miss, None)
            }
            Err(CpuError::Memory(
                error @ (MemoryError::Device { .. }
                | MemoryError::Graphics { .. }
                | MemoryError::Vector { .. }
                | MemoryError::Vif { .. }),
            )) => return Err(CpuError::Memory(error)),
            Err(CpuError::Memory(error)) => {
                let fetched = self
                    .translate(pc, false)
                    .ok()
                    .and_then(|address| memory.bus_read_u32(address).ok());
                let (address, store, instruction) = if let Some(instruction) = fetched {
                    let op = instruction >> 26;
                    let rs = ((instruction >> 21) & 31) as usize;
                    let address =
                        (self.reg(rs) as u32).wrapping_add(instruction as i16 as i32 as u32);
                    (address, matches!(op, 31 | 40..=46 | 57 | 62 | 63), false)
                } else {
                    (pc, false, true)
                };
                let code = match error {
                    MemoryError::Unaligned { .. } => {
                        if store {
                            5
                        } else {
                            4
                        }
                    }
                    _ => {
                        if instruction {
                            6
                        } else {
                            7
                        }
                    }
                };
                let exception_address = if code == 6 || code == 7 {
                    self.cop0.translate(address, store).unwrap_or(address)
                } else {
                    address
                };
                (code, Some(exception_address), false, None)
            }
            Err(CpuError::ReservedInstruction { .. }) => (10, None, false, None),
            Err(CpuError::CoprocessorUnusable { coprocessor, .. }) => {
                (11, None, false, Some(coprocessor))
            }
            Err(CpuError::ArithmeticOverflow { .. }) => (12, None, false, None),
            Err(CpuError::Trap { .. }) => (13, None, false, None),
            Err(error) => return Err(error),
        };
        if let Some(ce) = ce {
            self.cop0.r[13] = (self.cop0.r[13] & !(3 << 28)) | (u32::from(ce) << 28);
        }
        if faulted {
            self.cop0.tick();
        }
        let vector = self.cop0.exception(code, pc, delay, address, refill);
        self.jump(vector);
        Ok(StepOutcome::Executed)
    }
}
