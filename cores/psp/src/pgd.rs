//! PGD, the DRM wrapper amctrl.prx opens for a game's data files when the game gives its key
//! (sceIoIoctl 0x04100001): a 0x90-byte header with two MACs and an encrypted descriptor, then the
//! data in blocks that each decrypt on their own.
//!
//! The format and the algorithm are as reverse engineered in amctrl.c (tpu; in PPSSPP's libkirk); this
//! is an independent implementation on the crate's AES. The MAC (sceDrmBBMac) is an AES-CMAC under KIRK
//! key 0x38, masked with a constant, and with a version key mixed in by one more encryption. The cipher
//! (sceDrmBBCipher) is a counter stream: each 16-byte counter (a derived 12-byte base and a 32-bit block
//! number) decrypted under KIRK key 0x63 and XORed with the counter before it. Only DRM type 1 is done,
//! the fixed-key MAC and cipher of UMD games; type 2 needs the console's fuse key (KIRK 5 and 8).

use crate::crypto_primitives::Aes128;
use crate::kirk_keys::key;

/// The error a PGD file gives when its MACs do not hold (SCE_ERROR_PGD_INVALID_HEADER).
pub const INVALID_HEADER: u32 = 0x8051_0204;

const MAGIC: &[u8; 4] = b"\0PGD";
/// XORed into every MAC (amctrl's loc_1CD4).
const MAC_MASK: [u8; 16] = [0xE3, 0x50, 0xED, 0x1D, 0x91, 0x0A, 0x1F, 0xD0, 0x29, 0xBB, 0x1C, 0x3E, 0xF3, 0x40, 0x77, 0xFB];
/// Around the derivation of the counter base (loc_1CF4 before it, loc_1CE4 after).
const BASE_IN: [u8; 16] = [0x67, 0x8D, 0x7F, 0xA3, 0x2A, 0x9C, 0xA0, 0xD1, 0x50, 0x8A, 0xD8, 0x38, 0x5E, 0x4B, 0x01, 0x7E];
const BASE_OUT: [u8; 16] = [0x13, 0x5F, 0xA4, 0x7C, 0xAB, 0x39, 0x5B, 0xA4, 0x76, 0xB8, 0xCC, 0xA9, 0x8F, 0x3A, 0x04, 0x45];
/// The fixed key the header's outer MAC is made with, for files sceIo opens (DNAS key 0x1A90).
const FIXED_KEY: [u8; 16] = [0xED, 0xE2, 0x5D, 0x2D, 0xBB, 0xF8, 0x12, 0xE5, 0x3C, 0x5C, 0x59, 0x32, 0xFA, 0xE3, 0xE2, 0x43];

/// Why a header does not open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a PGD file at all: it is read as it is.
    NotPgd,
    /// A PGD file whose MACs fail with this key, or whose descriptor is not valid.
    Invalid,
    /// A DRM type other than 1.
    Unsupported,
}

/// An opened PGD file: where its data is and the keys to decrypt it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pgd {
    pub data_size: u32,
    pub block_size: u32,
    /// Where the first block is, from the start of the header.
    pub data_offset: u32,
    data_key: [u8; 16],
    version_key: [u8; 16],
}

fn aes(seed: u32) -> Aes128 {
    Aes128::new(&key(seed).expect("a known KIRK key"))
}

fn xor(a: &[u8; 16], b: &[u8; 16]) -> [u8; 16] {
    std::array::from_fn(|i| a[i] ^ b[i])
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

/// sceDrmBBMacFinal for MAC types 1 and 3: the masked CMAC of `data`, then encrypted once more with the
/// version key mixed in, when there is one.
fn mac(data: &[u8], version_key: Option<&[u8; 16]>) -> [u8; 16] {
    let key = aes(0x38);
    let mut mac = xor(&key.cmac(data), &MAC_MASK);
    if let Some(version) = version_key {
        mac = xor(&mac, version);
        key.encrypt(&mut mac);
    }
    mac
}

/// A stored MAC as the computed one reads: type 3 keeps it encrypted under key 0x63.
fn stored(mac: &[u8], type3: bool) -> [u8; 16] {
    let mut mac: [u8; 16] = mac.try_into().unwrap();
    if type3 {
        aes(0x63).decrypt(&mut mac);
    }
    mac
}

/// The version key that makes `data`'s MAC the stored one (bbmac_getkey).
fn version_key(data: &[u8], stored_mac: [u8; 16]) -> [u8; 16] {
    let mut inner = stored_mac;
    aes(0x38).decrypt(&mut inner);
    xor(&mac(data, None), &inner)
}

/// sceDrmBBCipher in decryption mode, type 1: decrypts (or encrypts: it is a stream) `data` in place,
/// from the block after `seed` on.
fn crypt(data: &mut [u8], header_key: &[u8; 16], version_key: &[u8; 16], seed: u32) {
    let mut base = xor(&xor(header_key, version_key), &BASE_IN);
    aes(0x39).decrypt(&mut base);
    let base = xor(&base, &BASE_OUT);
    let counter = |n: u32| {
        let mut block = base;
        block[12..].copy_from_slice(&n.to_le_bytes());
        block
    };
    let stream_key = aes(0x63);
    for (n, chunk) in (seed.wrapping_add(1)..).zip(data.chunks_mut(16)) {
        let mut stream = counter(n);
        stream_key.decrypt(&mut stream);
        // The first counter of a stream follows a zero block.
        let before = if n == 1 { [0; 16] } else { counter(n.wrapping_sub(1)) };
        for ((byte, s), b) in chunk.iter_mut().zip(stream).zip(before) {
            *byte ^= s ^ b;
        }
    }
}

impl Pgd {
    /// Opens a file's first 0x90 bytes with the game's key, or, without one, with the key its inner MAC
    /// gives (as amctrl does).
    pub fn open(header: &[u8; 0x90], game_key: Option<&[u8; 16]>) -> Result<Pgd, Error> {
        if &header[..4] != MAGIC {
            return Err(Error::NotPgd);
        }
        if word(header, 8) != 1 {
            return Err(Error::Unsupported);
        }
        let type3 = word(header, 4) > 1;
        if mac(&header[..0x80], Some(&FIXED_KEY)) != stored(&header[0x80..0x90], type3) {
            return Err(Error::Invalid);
        }
        let inner = stored(&header[0x70..0x80], type3);
        let version_key = match game_key {
            Some(key) if mac(&header[..0x70], Some(key)) == inner => *key,
            Some(_) => return Err(Error::Invalid),
            None => version_key(&header[..0x70], inner),
        };
        let mut descriptor: [u8; 0x30] = header[0x30..0x60].try_into().unwrap();
        crypt(&mut descriptor, header[0x10..0x20].try_into().unwrap(), &version_key, 0);
        let block_size = word(&descriptor, 0x18);
        if !(16..=0x10_0000).contains(&block_size) || !block_size.is_power_of_two() {
            return Err(Error::Invalid);
        }
        Ok(Pgd {
            data_size: word(&descriptor, 0x14),
            block_size,
            data_offset: word(&descriptor, 0x1c),
            data_key: descriptor[..16].try_into().unwrap(),
            version_key,
        })
    }

    /// Decrypts block `index` of the data in place.
    pub fn decrypt_block(&self, index: u32, block: &mut [u8]) {
        crypt(block, &self.data_key, &self.version_key, index.wrapping_mul(self.block_size) >> 4);
    }

    /// Makes a PGD file of `data` (DRM type 1, MAC type 1), for tests: the inverse of `open` and
    /// `decrypt_block`, from the same primitives.
    pub fn seal(data: &[u8], game_key: &[u8; 16], header_key: [u8; 16], data_key: [u8; 16], block_size: u32) -> Vec<u8> {
        let mut header = [0u8; 0x90];
        header[..4].copy_from_slice(MAGIC);
        header[4..8].copy_from_slice(&1u32.to_le_bytes());
        header[8..12].copy_from_slice(&1u32.to_le_bytes());
        header[0x10..0x20].copy_from_slice(&header_key);
        let mut descriptor = [0u8; 0x30];
        descriptor[..16].copy_from_slice(&data_key);
        descriptor[0x14..0x18].copy_from_slice(&(data.len() as u32).to_le_bytes());
        descriptor[0x18..0x1c].copy_from_slice(&block_size.to_le_bytes());
        descriptor[0x1c..0x20].copy_from_slice(&0x90u32.to_le_bytes());
        crypt(&mut descriptor, &header_key, game_key, 0);
        header[0x30..0x60].copy_from_slice(&descriptor);
        let inner = mac(&header[..0x70], Some(game_key));
        header[0x70..0x80].copy_from_slice(&inner);
        let outer = mac(&header[..0x80], Some(&FIXED_KEY));
        header[0x80..0x90].copy_from_slice(&outer);
        let sealed = Pgd { data_size: data.len() as u32, block_size, data_offset: 0x90, data_key, version_key: *game_key };
        let mut out = header.to_vec();
        for (index, chunk) in data.chunks(block_size as usize).enumerate() {
            let mut block = chunk.to_vec();
            block.resize(block_size as usize, 0);
            sealed.decrypt_block(index as u32, &mut block);
            out.extend_from_slice(&block);
        }
        out
    }
}
