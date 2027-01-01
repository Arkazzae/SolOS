//! XcSHAInit, XcSHAUpdate, XcSHAFinal and XcHMAC for guest interoperability.
//! Keep the opaque context in guest RAM, so memcpy and interleaving work.
//! ABI and 24-byte prefix: nxdk xboxkrnl.exe.def, Cxbx-Reloaded EmuKrnlXc.cpp.
use crate::memory::{Memory, MemoryError};

const IV: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];

struct Sha {
    state: [u32; 5],
    bits: u64,
    block: [u8; 64],
}

impl Sha {
    fn new() -> Self {
        Self {
            state: IV,
            bits: 0,
            block: [0; 64],
        }
    }

    fn load(mem: &Memory, addr: u32) -> Result<Self, MemoryError> {
        let mut bytes = [0; 92];
        mem.read_bytes(addr, &mut bytes)?;
        let mut sha = Self::new();
        for (word, chunk) in sha.state.iter_mut().zip(bytes.chunks_exact(4)) {
            *word = u32::from_le_bytes(chunk.try_into().unwrap());
        }
        sha.bits = u64::from_le_bytes(bytes[20..28].try_into().unwrap());
        sha.block.copy_from_slice(&bytes[28..]);
        Ok(sha)
    }

    fn store(&self, mem: &mut Memory, addr: u32) -> Result<(), MemoryError> {
        let mut bytes = [0; 92];
        for (chunk, word) in bytes.chunks_exact_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_le_bytes());
        }
        bytes[20..28].copy_from_slice(&self.bits.to_le_bytes());
        bytes[28..].copy_from_slice(&self.block);
        mem.write_bytes(addr, &bytes)
    }

    fn feed(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let at = (self.bits / 8 % 64) as usize;
            let count = data.len().min(64 - at);
            self.block[at..at + count].copy_from_slice(&data[..count]);
            self.bits = self.bits.wrapping_add(count as u64 * 8);
            if at + count == 64 {
                self.compress();
            }
            data = &data[count..];
        }
    }

    fn read(&mut self, mem: &Memory, mut input: u32, mut len: u32) -> Result<(), MemoryError> {
        let mut buf = [0; 4096];
        while len != 0 {
            let n = len.min(buf.len() as u32);
            mem.read_bytes(input, &mut buf[..n as usize])?;
            self.feed(&buf[..n as usize]);
            len -= n;
            if len > 0 {
                input = input.checked_add(n).ok_or(MemoryError::AddressOverflow)?;
            }
        }
        Ok(())
    }

    fn digest(mut self) -> [u8; 20] {
        let bits = self.bits;
        let mut pad = [0u8; 64];
        pad[0] = 128;
        self.feed(&pad[..64 - ((bits / 8 + 8) % 64) as usize]);
        self.feed(&bits.to_be_bytes());
        let mut result = [0; 20];
        for (chunk, word) in result.chunks_exact_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        result
    }

    // Same SHA-1 block transform as emu/psp/src/crypto_primitives.rs.
    fn compress(&mut self) {
        let mut words = [0u32; 80];
        for (slot, chunk) in words.iter_mut().zip(self.block.chunks_exact(4)) {
            *slot = u32::from_be_bytes(chunk.try_into().unwrap());
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = self.state;
        for (index, word) in words.into_iter().enumerate() {
            let (function, constant) = match index {
                0..20 => ((b & c) | (!b & d), 0x5a82_7999),
                20..40 => (b ^ c ^ d, 0x6ed9_eba1),
                40..60 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(function)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in self.state.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
}

fn base(ctx: u32) -> Result<u32, MemoryError> {
    ctx.checked_add(24).ok_or(MemoryError::AddressOverflow)
}

pub(super) fn init(mem: &mut Memory, ctx: u32) -> Result<(), MemoryError> {
    Sha::new().store(mem, base(ctx)?)
}

pub(super) fn update(mem: &mut Memory, ctx: u32, input: u32, len: u32) -> Result<(), MemoryError> {
    let addr = base(ctx)?;
    let mut sha = Sha::load(mem, addr)?;
    sha.read(mem, input, len)?;
    sha.store(mem, addr)
}

pub(super) fn finish(mem: &mut Memory, ctx: u32, out: u32) -> Result<(), MemoryError> {
    let addr = base(ctx)?;
    let digest = Sha::load(mem, addr)?.digest();
    mem.check_write(out, 20)?;
    mem.write_bytes(addr, &[0; 92])?;
    mem.write_bytes(out, &digest)
}

pub(super) fn hmac(mem: &mut Memory, args: [u32; 7]) -> Result<(), MemoryError> {
    let [key, size, a, n, b, m, out] = args;
    let mut pad = [0; 64];
    // Xbox truncates the key to one block.
    if size != 0 {
        mem.read_bytes(key, &mut pad[..size.min(64) as usize])?;
    }
    let mut inner = Sha::new();
    inner.feed(&pad.map(|v| v ^ 0x36));
    inner.read(mem, a, n)?;
    inner.read(mem, b, m)?;
    let mut outer = Sha::new();
    outer.feed(&pad.map(|v| v ^ 0x5c));
    outer.feed(&inner.digest());
    mem.write_bytes(out, &outer.digest())
}
