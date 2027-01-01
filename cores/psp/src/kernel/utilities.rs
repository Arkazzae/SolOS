//! PSP utility imports over coherent interpreter memory and a deterministic RTC.
//!
//! ABI/NIDs: https://github.com/pspdev/pspsdk/blob/master/src/user/UtilsForUser.S
//! and https://github.com/pspdev/pspsdk/blob/master/src/kernel/SysclibForKernel.S.
//! MT state layout and update order match the hardware test:
//! https://github.com/hrydgard/pspautotests/blob/master/tests/hash/mt19937ctx.expected.
//! The RTC epoch is host-configurable; the emulated timezone is UTC. Cache
//! maintenance is already satisfied by unified coherent CPU/GE memory.

use super::{Kernel, KernelError, ThreadState};
use crate::{Cpu, Import, Memory};

const ADDRESS: u32 = 0x8002_00d3;
const NOT_IMPLEMENTED: u32 = 0x8002_0002;
const TOO_BIG: u32 = 0x8001_001b;
const FORMAT_LIMIT: usize = 64 * 1024;
const MT_WORDS: usize = 624;
const MT_BYTES: usize = 4 * (MT_WORDS + 1);

fn word_range(memory: &Memory, address: u32, size: usize) -> bool {
    address != 0 && address & 3 == 0 && memory.check_range(address, size).is_ok()
}

fn clock_to_usec(
    memory: &mut Memory,
    clock: u64,
    seconds: u32,
    micros: u32,
) -> Result<u32, KernelError> {
    // A missing seconds output changes the other output to the low 32 clock
    // bits. Validate both outputs before either write; two missing outputs
    // would fault on hardware and cannot produce a successful conversion.
    if (seconds == 0 && micros == 0)
        || (seconds != 0 && !word_range(memory, seconds, 4))
        || (micros != 0 && !word_range(memory, micros, 4))
    {
        return Ok(ADDRESS);
    }
    if seconds != 0 {
        memory.write_u32(seconds, (clock / 1_000_000) as u32)?;
    }
    if micros != 0 {
        memory.write_u32(
            micros,
            if seconds == 0 {
                clock as u32
            } else {
                (clock % 1_000_000) as u32
            },
        )?;
    }
    Ok(0)
}

impl Kernel {
    pub(crate) fn utilities_supports(import: &Import) -> bool {
        match import.library.as_str() {
            "UtilsForUser" => matches!(
                import.nid,
                0x79d1_c3fa
                    | 0xb435_dec5
                    | 0x3ee3_0821
                    | 0x34b9_fa9e
                    | 0xbfa9_8062
                    | 0x920f_104a
                    | 0xc2df_770e
                    | 0x91e4_f6a7
                    | 0x27cc_57f0
                    | 0x71ec_4271
                    | 0xe860_e75e
                    | 0x06fb_8a63
                    | 0x37fb_5c42
                    | 0x6ad3_45d7
            ),
            "SysMemUserForUser" => matches!(
                import.nid,
                0x13a5_abef | 0xfe70_7fdf | 0xdb83_a952 | 0x50f6_1d8a
            ),
            "ThreadManForUser" => matches!(
                import.nid,
                0x17c1_684e | 0x3b18_3e26 | 0x110d_ec9a | 0xc8cd_158c | 0xba6b_92e2 | 0xe161_9d7c
            ),
            "Kernel_Library" => matches!(import.nid, 0x293b_45b8 | 0xa089_eca4 | 0x1839_852a),
            "SysclibForKernel" => matches!(
                import.nid,
                0xab75_92ff
                    | 0xa48d_2592
                    | 0x0970_49bd
                    | 0x10f3_bb61
                    | 0x86fe_fce9
                    | 0x81d0_d1f7
                    | 0x7f8a_6f23
                    | 0x68a7_8817
            ),
            _ => false,
        }
    }

    pub(crate) fn utilities_invoke(
        &mut self,
        import: &Import,
        cpu: &mut Cpu,
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        let a = [cpu.r[4], cpu.r[5], cpu.r[6]];
        if import.library == "ThreadManForUser" {
            // The PSP system clock unit is one microsecond. ABI, conversion
            // values and optional outputs have these hardware test vectors:
            // https://github.com/hrydgard/pspautotests/blob/master/tests/misc/timeconv.cpp
            // https://github.com/hrydgard/pspautotests/blob/master/tests/misc/timeconv.expected
            // The raw-low32 result for a missing seconds output follows the
            // reference implementation (the hardware vector uses only 0x1337):
            // https://github.com/hrydgard/ppsspp/blob/master/Core/HLE/sceKernelTime.cpp
            return match import.nid {
                0x17c1_684e => self.refer_thread_status(a[0], a[1], memory),
                // UID zero is not a current-thread alias for this query.
                // Hardware: tests/threads/threads/exitstatus.expected in pspautotests.
                0x3b18_3e26 => Ok(self.threads.get(&a[0]).map_or(0x8002_0198, |thread| {
                    if matches!(thread.state, ThreadState::Dormant | ThreadState::Exited) {
                        thread.exit_status
                    } else {
                        0x8002_01a4
                    }
                })),
                0x110d_ec9a => {
                    if !word_range(memory, a[1], 8) {
                        return Ok(ADDRESS);
                    }
                    memory.load(a[1], &u64::from(a[0]).to_le_bytes())?;
                    Ok(0)
                }
                0xc8cd_158c => {
                    cpu.r[3] = 0; // The unsigned u32 input is zero-extended into v1:v0.
                    Ok(a[0])
                }
                0xba6b_92e2 => {
                    if !word_range(memory, a[0], 8) {
                        return Ok(ADDRESS);
                    }
                    let clock = u64::from(memory.read_u32(a[0])?)
                        | (u64::from(memory.read_u32(a[0] + 4)?) << 32);
                    clock_to_usec(memory, clock, a[1], a[2])
                }
                0xe161_9d7c => {
                    // The leading 64-bit argument occupies a0/a1; output
                    // pointers are a2/a3, not the wide value's high word.
                    let clock = u64::from(a[0]) | (u64::from(a[1]) << 32);
                    clock_to_usec(memory, clock, a[2], cpu.r[7])
                }
                _ => Ok(NOT_IMPLEMENTED),
            };
        }
        if import.library == "SysclibForKernel" {
            return libc_memory(import.nid, a, memory);
        }
        if import.library == "Kernel_Library" {
            return match import.nid {
                0x293b_45b8 => Ok(self.current_thread()),
                0xa089_eca4 => libc_memory(0x10f3_bb61, a, memory),
                0x1839_852a => libc_memory(0xab75_92ff, a, memory),
                _ => Ok(NOT_IMPLEMENTED),
            };
        }
        if import.library == "SysMemUserForUser" && import.nid == 0x13a5_abef {
            return Ok(match format_message(cpu, memory) {
                Ok(bytes) => {
                    self.io.append_tty(&bytes);
                    0
                }
                Err(error) => error,
            });
        }
        match import.nid {
            0xfe70_7fdf => {
                let options = cpu.r[7];
                if options != 0 {
                    if !word_range(memory, options, 4) {
                        return Ok(ADDRESS);
                    }
                    if memory.read_u32(options)? != 4 {
                        return Ok(0x8002_00d2);
                    }
                }
                if a[1] > 1 {
                    return Ok(0x8002_00d8);
                }
                if a[2] == 0 {
                    return Ok(0x8002_00d9);
                }
                if a[0] == 0 {
                    return Ok(0x8002_0001);
                }
                if super::read_string(memory, a[0], 31).is_err() {
                    return Ok(ADDRESS);
                }
                let Some(block) = self.allocator.allocate(a[2], 256, a[1] == 1, None) else {
                    return Ok(0x8002_00d9);
                };
                let id = self.uid();
                self.blocks.insert(id, block);
                Ok(id)
            }
            0xdb83_a952 => {
                let Some(block) = self.blocks.get(&a[0]) else {
                    return Ok(0x8002_00cb);
                };
                if !word_range(memory, a[1], 4) {
                    return Ok(ADDRESS);
                }
                memory.write_u32(a[1], block.address)?;
                Ok(0)
            }
            0x50f6_1d8a => {
                let Some(block) = self.blocks.remove(&a[0]) else {
                    return Ok(0x8002_00cb);
                };
                self.allocator.release(block);
                Ok(0)
            }
            0x79d1_c3fa | 0xb435_dec5 | 0x920f_104a | 0xc2df_770e => Ok(0),
            0x37fb_5c42 | 0x6ad3_45d7 => {
                // GetGPI/SetGPO use optional SM1 debug hooks. Both hooks start
                // null, and firmware returns zero without storing an output
                // value in that case. This machine has no SM1 debug backend:
                // GPO does not loop back into GPI or access guest memory.
                // https://github.com/uofw/uofw/blob/28306bb5bd4fcdcc0c1d469bf1f3bdb885dde3e9/src/kd/sysmem/start.S#L2352
                // Initial null hooks: same source, lines 3890-3901.
                Ok(0)
            }
            0x3ee3_0821 | 0x34b9_fa9e => {
                // These cache operations never dereference the addressed data.
                Ok(if a[1] > i32::MAX as u32 {
                    0x8000_0104
                } else {
                    0
                })
            }
            0xbfa9_8062 => {
                if a[1] > i32::MAX as u32
                    || a[0]
                        .checked_add(a[1])
                        .is_none_or(|end| end > i32::MAX as u32)
                {
                    return Ok(ADDRESS);
                }
                Ok(if a[1] != 0 && (a[0] & 63 != 0 || a[1] & 63 != 0) {
                    0x8002_044c
                } else {
                    0
                })
            }
            0x91e4_f6a7 => Ok(self.clock_us as u32),
            0x27cc_57f0 => {
                let seconds = self
                    .rtc_epoch_seconds
                    .wrapping_add(self.clock_us / 1_000_000) as u32;
                if a[0] != 0 {
                    // LibcTime returns zero for a bad optional output pointer.
                    if !word_range(memory, a[0], 4) {
                        return Ok(0);
                    }
                    memory.write_u32(a[0], seconds)?;
                }
                Ok(seconds)
            }
            0x71ec_4271 => {
                for address in &a[..2] {
                    if *address != 0 && !word_range(memory, *address, 8) {
                        return Ok(ADDRESS);
                    }
                }
                if a[0] != 0 {
                    memory.write_u32(
                        a[0],
                        self.rtc_epoch_seconds
                            .wrapping_add(self.clock_us / 1_000_000) as u32,
                    )?;
                    memory.write_u32(a[0] + 4, (self.clock_us % 1_000_000) as u32)?;
                }
                if a[1] != 0 {
                    memory.write_u32(a[1], 0)?; // minutes west of UTC
                    memory.write_u32(a[1] + 4, 0)?; // DST correction
                }
                Ok(0)
            }
            0xe860_e75e => mt_init(memory, a[0], a[1]),
            0x06fb_8a63 => mt_next(memory, a[0]),
            _ => Ok(NOT_IMPLEMENTED),
        }
    }

    /// Byte-prefix status ABI and the SDK 2.60 size change are hardware tested:
    /// https://github.com/hrydgard/pspautotests/blob/master/tests/threads/threads/refer.expected
    /// Runtime uses the interpreter's functional microsecond clock. Preemption
    /// counts record actual scheduler handoffs; releases count accepted waits.
    /// These counters do not claim PSP instruction/cache/interrupt cycle accuracy.
    fn refer_thread_status(
        &mut self,
        id: u32,
        address: u32,
        memory: &mut Memory,
    ) -> Result<u32, KernelError> {
        let id = if id == 0 { self.current } else { id };
        let Some(thread) = self.threads.get(&id) else {
            self.reschedule_pending = true;
            return Ok(0x8002_0198);
        };
        let requested = memory.read_u32(address)?;
        let modern = self.compiled_sdk > 0x0206_0010;
        if modern && requested > 108 {
            self.reschedule_pending = true;
            return Ok(0x8002_01bc);
        }
        let native_size: u32 = if modern { 108 } else { 104 };
        let length = requested.min(native_size) as usize;
        memory.check_range(address, length)?;
        let mut bytes = [0u8; 108];
        let name = thread.name.as_bytes();
        let name_len = name.len().min(31);
        bytes[4..4 + name_len].copy_from_slice(&name[..name_len]);
        let status = match thread.state {
            ThreadState::Running => 1,
            // A suspended thread reports SUSPEND instead of READY, and WAIT | SUSPEND while it waits.
            ThreadState::Ready if thread.suspended => 8,
            ThreadState::Ready => 2,
            ThreadState::Dormant | ThreadState::Exited => 16,
            _ if thread.suspended => 12,
            _ => 4,
        };
        let (wait_type, wait_id) = match thread.state {
            ThreadState::Sleeping => (1, 0),
            ThreadState::Delayed(_) => (2, id),
            ThreadState::WaitingSema { id, .. } => (3, id),
            ThreadState::WaitingEvent { id, .. } => (4, id),
            ThreadState::WaitingMbx { id, .. } => (5, id),
            ThreadState::WaitingVpl { id, .. } => (6, id),
            ThreadState::WaitingFpl { id, .. } => (7, id),
            ThreadState::WaitingMsgPipe { id, .. } => (8, id),
            ThreadState::WaitingThread(id) => (9, id),
            ThreadState::WaitingModule(module) => (
                9,
                self.threads
                    .values()
                    .find(|child| {
                        child
                            .module_start
                            .as_ref()
                            .is_some_and(|wait| wait.module == module && wait.parent == id)
                    })
                    .map_or(0, |child| child.id),
            ),
            ThreadState::WaitingMutex { id, .. } => (self.mutex_wait_type(id), id),
            _ => (0, 0),
        };
        for (offset, value) in [
            (0, native_size),
            (36, thread.attributes),
            (40, status),
            (44, thread.entry),
            (48, thread.stack.address),
            (52, thread.stack.size),
            (56, thread.initial_gp),
            (60, thread.initial_priority),
            (64, thread.priority),
            (68, wait_type),
            (72, wait_id),
            (76, thread.wakeup_count),
            (80, thread.exit_status),
            (84, thread.run_time_us as u32),
            (88, (thread.run_time_us >> 32) as u32),
            (92, thread.intr_preempt_count),
            (96, thread.thread_preempt_count),
            (100, thread.release_count),
        ] {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        memory.load(address, &bytes[..length])?;
        // PSP status queries yield even when only polling another thread.
        self.reschedule_pending = true;
        Ok(0)
    }
}

fn mt_init(memory: &mut Memory, address: u32, seed: u32) -> Result<u32, KernelError> {
    if !word_range(memory, address, MT_BYTES) {
        return Ok(u32::MAX);
    }
    let mut state = [0u32; MT_WORDS];
    state[0] = seed;
    for i in 1..MT_WORDS {
        state[i] = 1_812_433_253u32
            .wrapping_mul(state[i - 1] ^ (state[i - 1] >> 30))
            .wrapping_add(i as u32);
    }
    // PSP Init stores the already twisted array with count zero.
    for i in 0..MT_WORDS {
        state[i] = twist(
            state[i],
            state[(i + 1) % MT_WORDS],
            state[(i + 397) % MT_WORDS],
        );
    }
    let mut bytes = [0u8; MT_BYTES];
    for (i, value) in state.iter().enumerate() {
        bytes[4 + i * 4..8 + i * 4].copy_from_slice(&value.to_le_bytes());
    }
    memory.load(address, &bytes)?;
    Ok(0)
}

fn twist(current: u32, next: u32, distant: u32) -> u32 {
    let joined = (current & 0x8000_0000) | (next & 0x7fff_ffff);
    distant ^ (joined >> 1) ^ if joined & 1 != 0 { 0x9908_b0df } else { 0 }
}

fn mt_next(memory: &mut Memory, address: u32) -> Result<u32, KernelError> {
    if !word_range(memory, address, MT_BYTES) {
        return Ok(u32::MAX);
    }
    let index = memory.read_u32(address)? as usize % MT_WORDS;
    let location = address + 4 + index as u32 * 4;
    let mut value = memory.read_u32(location)?;
    let next = memory.read_u32(address + 4 + ((index + 1) % MT_WORDS) as u32 * 4)?;
    let distant = memory.read_u32(address + 4 + ((index + 397) % MT_WORDS) as u32 * 4)?;
    memory.write_u32(location, twist(value, next, distant))?;
    memory.write_u32(address, ((index + 1) % MT_WORDS) as u32)?;
    value ^= value >> 11;
    value ^= (value << 7) & 0x9d2c_5680;
    value ^= (value << 15) & 0xefc6_0000;
    value ^= value >> 18;
    Ok(value)
}

fn libc_memory(nid: u32, a: [u32; 3], memory: &mut Memory) -> Result<u32, KernelError> {
    match nid {
        0xab75_92ff | 0xa48d_2592 | 0x0970_49bd => {
            let (destination, source) = if nid == 0x0970_49bd {
                (a[1], a[0])
            } else {
                (a[0], a[1])
            };
            if a[2] != 0 {
                if memory.check_range(source, a[2] as usize).is_err()
                    || memory.check_range(destination, a[2] as usize).is_err()
                {
                    return Ok(ADDRESS);
                }
                let bytes = memory.read_copy(source, a[2] as usize)?;
                memory.load(destination, &bytes)?;
            }
            Ok(if nid == 0x0970_49bd { 0 } else { destination })
        }
        0x10f3_bb61 | 0x86fe_fce9 => {
            let (value, size) = if nid == 0x86fe_fce9 {
                (0, a[1])
            } else {
                (a[1] as u8, a[2])
            };
            if size != 0 {
                if memory.check_range(a[0], size as usize).is_err() {
                    return Ok(ADDRESS);
                }
                memory.fill(a[0], size as usize, value)?;
            }
            Ok(if nid == 0x86fe_fce9 { 0 } else { a[0] })
        }
        0x81d0_d1f7 | 0x7f8a_6f23 => {
            if a[2] == 0 {
                return Ok(0);
            }
            if memory.check_range(a[0], a[2] as usize).is_err()
                || memory.check_range(a[1], a[2] as usize).is_err()
            {
                return Ok(ADDRESS);
            }
            let lhs = memory.read_copy(a[0], a[2] as usize)?;
            let rhs = memory.read_copy(a[1], a[2] as usize)?;
            Ok(lhs
                .iter()
                .zip(rhs.iter())
                .find(|(x, y)| x != y)
                .map_or(0, |(&x, &y)| (x as i32 - y as i32) as u32))
        }
        0x68a7_8817 => {
            if a[2] == 0 {
                return Ok(0);
            }
            if memory.check_range(a[0], a[2] as usize).is_err() {
                return Ok(ADDRESS);
            }
            Ok(memory
                .read_copy(a[0], a[2] as usize)?
                .iter()
                .position(|&byte| byte == a[1] as u8)
                .map_or(0, |offset| a[0] + offset as u32))
        }
        _ => Ok(NOT_IMPLEMENTED),
    }
}

struct Arguments<'a> {
    cpu: &'a Cpu,
    memory: &'a Memory,
    index: usize,
}
impl Arguments<'_> {
    fn word(&mut self) -> Result<u32, u32> {
        let index = self.index;
        self.index += 1;
        if index < 8 {
            return Ok(self.cpu.r[4 + index]);
        }
        let address = self.cpu.r[29]
            .checked_add(((index - 8) * 4) as u32)
            .ok_or(ADDRESS)?;
        self.memory.read_u32(address).map_err(|_| ADDRESS)
    }
    fn integer(&mut self, bits: u32) -> Result<u64, u32> {
        if bits != 64 {
            return Ok(u64::from(self.word()?));
        }
        // PSP's EABI aligns 64-bit variadic arguments to an even argument slot.
        self.index = (self.index + 1) & !1;
        let low = self.word()?;
        Ok(u64::from(low) | (u64::from(self.word()?) << 32))
    }
}

fn guest_string(memory: &Memory, address: u32, precision: Option<usize>) -> Result<Vec<u8>, u32> {
    let maximum = precision.unwrap_or(FORMAT_LIMIT).min(FORMAT_LIMIT);
    let mut result = Vec::new();
    for index in 0..maximum {
        let location = address.checked_add(index as u32).ok_or(ADDRESS)?;
        let byte = memory.read_u8(location).map_err(|_| ADDRESS)?;
        if byte == 0 {
            return Ok(result);
        }
        result.push(byte);
    }
    if precision.is_some() {
        Ok(result)
    } else {
        Err(TOO_BIG)
    }
}

fn number(format: &[u8], cursor: &mut usize) -> Result<usize, u32> {
    let mut value = 0usize;
    while let Some(&digit @ b'0'..=b'9') = format.get(*cursor) {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add((digit - b'0') as usize))
            .ok_or(TOO_BIG)?;
        if value > FORMAT_LIMIT {
            return Err(TOO_BIG);
        }
        *cursor += 1;
    }
    Ok(value)
}

fn format_message(cpu: &Cpu, memory: &Memory) -> Result<Vec<u8>, u32> {
    let format = guest_string(memory, cpu.r[4], None)?;
    let mut arguments = Arguments {
        cpu,
        memory,
        index: 1,
    };
    let mut output = Vec::new();
    let mut cursor = 0;
    while cursor < format.len() {
        if format[cursor] != b'%' {
            if output.len() == FORMAT_LIMIT {
                return Err(TOO_BIG);
            }
            output.push(format[cursor]);
            cursor += 1;
            continue;
        }
        cursor += 1;
        if format.get(cursor) == Some(&b'%') {
            if output.len() == FORMAT_LIMIT {
                return Err(TOO_BIG);
            }
            output.push(b'%');
            cursor += 1;
            continue;
        }
        let (mut left, mut plus, mut space, mut alternate, mut zero) =
            (false, false, false, false, false);
        while let Some(&flag) = format.get(cursor) {
            match flag {
                b'-' => left = true,
                b'+' => plus = true,
                b' ' => space = true,
                b'#' => alternate = true,
                b'0' => zero = true,
                _ => break,
            }
            cursor += 1;
        }
        let width = if format.get(cursor) == Some(&b'*') {
            cursor += 1;
            let width = arguments.word()? as i32;
            if width < 0 {
                left = true;
            }
            let width = width.unsigned_abs() as usize;
            if width > FORMAT_LIMIT {
                return Err(TOO_BIG);
            }
            width
        } else {
            number(&format, &mut cursor)?
        };
        let precision = if format.get(cursor) == Some(&b'.') {
            cursor += 1;
            if format.get(cursor) == Some(&b'*') {
                cursor += 1;
                let precision = arguments.word()? as i32;
                if precision < 0 {
                    None
                } else {
                    if precision as usize > FORMAT_LIMIT {
                        return Err(TOO_BIG);
                    }
                    Some(precision as usize)
                }
            } else {
                Some(number(&format, &mut cursor)?)
            }
        } else {
            None
        };
        let mut bits = 32;
        let mut modified = true;
        match format.get(cursor) {
            Some(b'h') => {
                cursor += 1;
                bits = if format.get(cursor) == Some(&b'h') {
                    cursor += 1;
                    8
                } else {
                    16
                };
            }
            Some(b'l') => {
                cursor += 1;
                if format.get(cursor) == Some(&b'l') {
                    cursor += 1;
                    bits = 64;
                }
            }
            Some(b'j') => {
                cursor += 1;
                bits = 64;
            }
            Some(b'z' | b't') => {
                cursor += 1;
            }
            _ => modified = false,
        }
        let conversion = *format.get(cursor).ok_or(NOT_IMPLEMENTED)?;
        cursor += 1;
        let mut prefix = Vec::new();
        let mut numeric = false;
        let mut body = match conversion {
            b's' if !modified => guest_string(memory, arguments.word()?, precision)?,
            b'c' if !modified => vec![arguments.word()? as u8],
            b'd' | b'i' | b'u' | b'x' | b'X' | b'o' | b'p' => {
                numeric = true;
                let raw = arguments.integer(if conversion == b'p' { 32 } else { bits })?;
                let signed = matches!(conversion, b'd' | b'i');
                let value = if signed {
                    let signed = match bits {
                        8 => raw as i8 as i64,
                        16 => raw as i16 as i64,
                        32 => raw as i32 as i64,
                        _ => raw as i64,
                    };
                    if signed < 0 {
                        prefix.push(b'-');
                    } else if plus {
                        prefix.push(b'+');
                    } else if space {
                        prefix.push(b' ');
                    }
                    signed.unsigned_abs()
                } else {
                    match bits {
                        8 => raw as u8 as u64,
                        16 => raw as u16 as u64,
                        32 => raw as u32 as u64,
                        _ => raw,
                    }
                };
                let mut digits = match conversion {
                    b'x' | b'p' => format!("{value:x}"),
                    b'X' => format!("{value:X}"),
                    b'o' => format!("{value:o}"),
                    _ => value.to_string(),
                }
                .into_bytes();
                if precision == Some(0) && value == 0 {
                    digits.clear();
                }
                let digit_width = precision.unwrap_or(if conversion == b'p' { 8 } else { 0 });
                if digits.len() < digit_width {
                    let mut padded = vec![b'0'; digit_width - digits.len()];
                    padded.extend(digits);
                    digits = padded;
                }
                if conversion == b'p'
                    || (alternate && value != 0 && matches!(conversion, b'x' | b'X'))
                {
                    prefix.extend(if conversion == b'X' { b"0X" } else { b"0x" });
                }
                if alternate && conversion == b'o' && digits.first() != Some(&b'0') {
                    prefix.push(b'0');
                }
                digits
            }
            _ => return Err(NOT_IMPLEMENTED),
        };
        let padding = width.saturating_sub(prefix.len() + body.len());
        if output
            .len()
            .saturating_add(prefix.len() + body.len() + padding)
            > FORMAT_LIMIT
        {
            return Err(TOO_BIG);
        }
        let zero_padding = zero && numeric && precision.is_none();
        if !(left || zero_padding) {
            output.resize(output.len() + padding, b' ');
        }
        output.extend(prefix);
        if !left && zero_padding {
            output.resize(output.len() + padding, b'0');
        }
        output.append(&mut body);
        if left {
            output.resize(output.len() + padding, b' ');
        }
    }
    Ok(output)
}
