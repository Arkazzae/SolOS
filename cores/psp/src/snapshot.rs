//! Quick Resume. Host attachments stay with the open game. Generated code,
//! workers and caches are never loaded from untrusted storage.
use crate::Psp;
use savestate::snapshot::{decode, encode};

const FORMAT: &[u8; 8] = b"SOLPSP01";

impl Psp {
    pub fn save_state(&self) -> Vec<u8> {
        encode(FORMAT, self)
    }

    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.restore(decode(FORMAT, data)?)
    }

    pub(crate) fn restore(&mut self, mut next: Self) -> Result<(), String> {
        if next.program_id != self.program_id || self.kernel.is_some() != next.kernel.is_some() {
            return Err("PSP snapshot is for another program".into());
        }
        if !next.memory.valid_size()
            || next.import_stubs.values().chain(&next.resolved_imports).any(|&i| i >= next.imports.len())
        {
            return Err("invalid PSP memory or import table".into());
        }
        next.mark_special();
        next.set_jit(self.jit_enabled());
        if let (Some(k), Some(live)) = (&mut next.kernel, &mut self.kernel) {
            k.ge.restore_host(&mut live.ge);
            k.io.filesystem = live.io.filesystem.take();
            k.console_crypto = std::mem::take(&mut live.console_crypto);
            k.atrac.factory = live.atrac.factory.take();
            k.mpeg.factory = live.mpeg.factory.take();
            k.mp3.factory = live.mp3.factory.take();
        }
        *self = next;
        Ok(())
    }
}

/// Fixed-size matrices in the audio decoders have rows larger than serde's
/// built-in arrays. Keep both dimensions checked.
pub(crate) mod rows {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer, const N: usize, const M: usize>(
        rows: &[[f32; N]; M], s: S,
    ) -> Result<S::Ok, S::Error> {
        rows.as_flattened().serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>, const N: usize, const M: usize>(
        d: D,
    ) -> Result<[[f32; N]; M], D::Error> {
        let data = Vec::<f32>::deserialize(d)?;
        if data.len() != N * M {
            return Err(serde::de::Error::custom("incorrect audio buffer length"));
        }
        let mut rows = [[0.0; N]; M];
        rows.as_flattened_mut().copy_from_slice(&data);
        Ok(rows)
    }
}
