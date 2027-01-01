//! A GPU capture: the methods PGRAPH executed, the physical RAM and the NV2A's instance
//! memory at the end of a run, in three plain files, so the rendering can be worked on against
//! a title's own frames in seconds instead of the minutes its start-up takes.
//!
//! `PREFIX.methods` is a list of 40-byte little-endian records (channel, subchannel, method,
//! parameter, a flags byte for a resolved parameter and a bound object, the resolved parameter,
//! and the object's handle, instance, class and context); `PREFIX.ram` is the 64 MiB of retail
//! RAM (pages that were never mapped read as zeros); `PREFIX.pramin` is the 1 MiB of instance
//! memory. Replaying the methods in order through a fresh `Pgraph` rebuilds its state, and the
//! RAM holds what the draws read. The RAM is the run's last, so a draw that read memory the
//! title overwrote afterwards sees the newer bytes: good for working on the renderer, not a
//! claim about the frame.

use crate::memory::{Memory, MemoryError};
use crate::nv2a::{Method, ObjectBinding, PRAMIN_BASE, PRAMIN_SIZE};

pub const RECORD_BYTES: usize = 40;
pub const RAM_BYTES: usize = 64 * 1024 * 1024;

const FLAG_RESOLVED: u8 = 1;
const FLAG_OBJECT: u8 = 2;

pub fn encode_methods(methods: &[Method]) -> Vec<u8> {
    let mut out = Vec::with_capacity(methods.len() * RECORD_BYTES);
    for method in methods {
        out.push(method.channel);
        out.push(method.subchannel);
        out.extend(method.method.to_le_bytes());
        out.extend(method.parameter.to_le_bytes());
        let mut flags = 0;
        if method.resolved_parameter.is_some() {
            flags |= FLAG_RESOLVED;
        }
        if method.object.is_some() {
            flags |= FLAG_OBJECT;
        }
        out.push(flags);
        out.extend(method.resolved_parameter.unwrap_or(0).to_le_bytes());
        let object = method.object.unwrap_or(ObjectBinding {
            handle: 0,
            instance: 0,
            class: 0,
            context: [0; 4],
        });
        out.extend(object.handle.to_le_bytes());
        out.extend(object.instance.to_le_bytes());
        out.extend(object.class.to_le_bytes());
        for word in object.context {
            out.extend(word.to_le_bytes());
        }
        // 4 + 4 + 1 + 4 + 4 + 4 + 2 + 16 = 39; one byte of padding keeps records at 40.
        out.push(0);
    }
    out
}

pub fn decode_methods(bytes: &[u8]) -> Result<Vec<Method>, String> {
    if !bytes.len().is_multiple_of(RECORD_BYTES) {
        return Err(format!("{} bytes is not a whole number of records", bytes.len()));
    }
    let word = |record: &[u8], at: usize| u32::from_le_bytes(record[at..at + 4].try_into().unwrap());
    Ok(bytes
        .chunks_exact(RECORD_BYTES)
        .map(|record| {
            let flags = record[8];
            Method {
                channel: record[0],
                subchannel: record[1],
                method: u16::from_le_bytes([record[2], record[3]]),
                parameter: word(record, 4),
                resolved_parameter: (flags & FLAG_RESOLVED != 0).then(|| word(record, 9)),
                object: (flags & FLAG_OBJECT != 0).then(|| ObjectBinding {
                    handle: word(record, 13),
                    instance: word(record, 17),
                    class: u16::from_le_bytes([record[21], record[22]]),
                    context: std::array::from_fn(|i| word(record, 23 + 4 * i)),
                }),
            }
        })
        .collect())
}

/// The retail RAM as one flat image.
pub fn dump_ram(memory: &Memory) -> Vec<u8> {
    let mut ram = vec![0u8; RAM_BYTES];
    for (page, bytes) in memory.physical_pages() {
        let at = page as usize * bytes.len();
        ram[at..at + bytes.len()].copy_from_slice(bytes);
    }
    ram
}

/// A memory with the NV2A, the captured RAM (in the cached window at `0x80000000`, which is
/// where the GPU's physical addresses land) and the captured instance memory.
pub fn restore(ram: &[u8], pramin: &[u8]) -> Result<Memory, MemoryError> {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    for (page, bytes) in ram.chunks_exact(4096).enumerate() {
        let address = 0x8000_0000 + page as u32 * 4096;
        memory.map_zeroed(address, 4096)?;
        if bytes.iter().any(|&byte| byte != 0) {
            memory.write_bytes(address, bytes)?;
        }
    }
    let gpu = memory
        .nv2a_mut()
        .ok_or(MemoryError::Unmapped { address: PRAMIN_BASE })?;
    for (index, word) in pramin.chunks_exact(4).take(PRAMIN_SIZE / 4).enumerate() {
        let value = u32::from_le_bytes(word.try_into().unwrap());
        if value != 0 {
            // PRAMIN is plain storage; a write cannot fail inside it.
            let _ = gpu.write32(PRAMIN_BASE + index as u32 * 4, value);
        }
    }
    Ok(memory)
}
