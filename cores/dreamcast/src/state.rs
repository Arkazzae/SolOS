//! Versioned snapshots for synchronous playback. The mounted image, generated
//! code, profiler, audio already sent to the host and PVR scratch buffers stay out.
use crate::Dreamcast;
use savestate::{BadState, State, take};
use std::collections::HashMap;

const MAGIC: &[u8] = b"SOLDC\x01";

pub fn save_list<T: State>(list: &[T], out: &mut Vec<u8>) {
    list.len().save(out);
    for value in list {
        value.save(out);
    }
}

pub fn load_list<T: State + Default>(list: &mut Vec<T>, input: &mut &[u8]) -> Result<(), BadState> {
    let mut count = 0usize;
    count.load(input)?;
    // Every list element is at least two bytes. Grow only as we consume data.
    if count > input.len() / 2 || count > 4 * 1024 * 1024 {
        return Err(BadState);
    }
    list.clear();
    for _ in 0..count {
        let mut value = T::default();
        value.load(input)?;
        list.push(value);
    }
    Ok(())
}

pub fn save_map(map: &HashMap<u32, u32>, out: &mut Vec<u8>) {
    let mut entries: Vec<_> = map.iter().map(|(&k, &v)| (k, v)).collect();
    entries.sort_unstable();
    save_list(&entries, out);
}

pub fn load_map(map: &mut HashMap<u32, u32>, input: &mut &[u8]) -> Result<(), BadState> {
    let mut entries = Vec::<(u32, u32)>::new();
    load_list(&mut entries, input)?;
    map.clear();
    map.extend(entries);
    Ok(())
}

impl Dreamcast {
    /// Capture the current machine including its VMUs. Diagnostic hosts using
    /// asynchronous video must call Machine::finish_render before saving.
    pub fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(30 * 1024 * 1024);
        out.extend_from_slice(MAGIC);
        self.m.bios.disc_id.save(&mut out);
        self.cpu.save(&mut out);
        self.m.save(&mut out);
        let checksum = crc32fast::hash(&out);
        checksum.save(&mut out);
        out
    }

    /// Build a replacement first. A failed load leaves the running game intact.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), BadState> {
        let (mut input, checksum) = data.split_at(data.len().checked_sub(4).ok_or(BadState)?);
        if crc32fast::hash(input).to_le_bytes() != checksum {
            return Err(BadState);
        }
        if take(&mut input, MAGIC.len())? != MAGIC || take(&mut input, 32)? != self.m.bios.disc_id {
            return Err(BadState);
        }
        let mut next = Self::new();
        next.cpu.load(&mut input)?;
        next.m.load(&mut input)?;
        if !input.is_empty() {
            return Err(BadState);
        }
        next.slice = self.slice;
        next.skip_idle = self.skip_idle;
        next.jit.enabled = self.jit.enabled;
        next.m.trace_io = self.m.trace_io;
        next.m.async_render = self.m.async_render;
        next.m.pvr.threads = self.m.pvr.threads;
        next.m.pvr.skip_lists = self.m.pvr.skip_lists;
        next.m.bios.disc_id = self.m.bios.disc_id;
        next.m.disc = self.m.disc.take();
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Stop, maple::Vmu};

    #[test]
    fn replay_from_a_partial_packet_and_reject_bad_snapshots_atomically() {
        let mut dc = Dreamcast::new();
        dc.m.vmus[0] = Some(Vmu::formatted());
        dc.m.ta.reset();
        dc.m.ta.write(0x80000000);
        dc.m.schedule(900, 1 << 8);
        dc.cpu.sleeping = true;
        dc.slice = 512;
        dc.m.aica.s.audio.extend([27, -42]);
        dc.m.bios.disc_id[0] = 42;
        let mut bytes = dc.save_state();
        assert_eq!(dc.run(50_000), Stop::Budget);
        let audio = dc.take_audio();
        assert_eq!(&audio[..2], &[27, -42]);
        let after = dc.save_state();
        dc.m.vmus[0].as_mut().unwrap().data[0] = 53;
        dc.m.bios.disc_id[0] = 43;
        assert_eq!(dc.load_state(&bytes), Err(BadState));
        dc.m.bios.disc_id[0] = 42;
        bytes[512] ^= 1;
        assert_eq!(dc.load_state(&bytes), Err(BadState));
        bytes[512] ^= 1;
        assert_eq!(dc.load_state(&bytes[..bytes.len() - 1]), Err(BadState));
        assert_eq!(dc.m.vmus[0].as_ref().unwrap().data[0], 53);
        dc.load_state(&bytes).unwrap();
        assert_eq!(dc.run(50_000), Stop::Budget);
        assert_eq!(audio, dc.take_audio());
        assert!(after == dc.save_state());
    }
}
