//! chnnlsv transformations independently expressed over our shared AES/CMAC.
//! Algorithm: https://github.com/uofw/uofw/blob/master/src/kd/chnnlsv/chnnlsv.c
//! Mode policy: PSP hardware pspautotests utility/savedata/secureversion.expected.
//! See ../../docs/savedata-crypto.md for oracle provenance and console limits.
use crate::{crypto_primitives::Aes128, kirk_keys as keys};
const LIMIT: usize = 32 * 1024 * 1024;
const MAC_XOR_3: [u8; 16] = [
    0xfa, 0xaa, 0x50, 0xec, 0x2f, 0xde, 0x54, 0x93, 0xad, 0x14, 0xb2, 0xce, 0xa5, 0x30, 0x05, 0xdf,
];
const MAC_XOR_5: [u8; 16] = [
    0xcb, 0x15, 0xf4, 0x07, 0xf9, 0x6a, 0x52, 0x3c, 0x04, 0xb9, 0xb2, 0xee, 0x5c, 0x53, 0xfa, 0x86,
];
const CIPHER_PRE_3: [u8; 16] = [
    0x36, 0xa5, 0x3e, 0xac, 0xc5, 0x26, 0x9e, 0xa3, 0x83, 0xd9, 0xec, 0x25, 0x6c, 0x48, 0x48, 0x72,
];
const CIPHER_POST_3: [u8; 16] = [
    0xd8, 0xc0, 0xb0, 0xf3, 0x3e, 0x6b, 0x76, 0x85, 0xfd, 0xfb, 0x4d, 0x7d, 0x45, 0x1e, 0x92, 0x03,
];
const CIPHER_PRE_5: [u8; 16] = [
    0x70, 0x44, 0xa3, 0xae, 0xef, 0x5d, 0xa5, 0xf2, 0x85, 0x7f, 0xf2, 0xd6, 0x94, 0xf5, 0x36, 0x3b,
];
const CIPHER_POST_5: [u8; 16] = [
    0xec, 0x6d, 0x29, 0x59, 0x26, 0x35, 0xa5, 0x7f, 0x97, 0x2a, 0x0d, 0xbc, 0xa3, 0x26, 0x33, 0x00,
];
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    RequestSize,
    Version,
    MissingGameKey,
    MissingFuseKey,
    Mode,
    Bounds,
    Length,
    Integrity,
    Sfo,
    FileListFull,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Profile {
    mode: u8,
    game_key: Option<[u8; 16]>,
}
impl Profile {
    pub fn mode(&self) -> u8 {
        self.mode
    }
    pub fn select(size: u32, sdk: u32, version: u32, key: [u8; 16]) -> Result<Self, Error> {
        if !matches!(size, 1480 | 1500 | 1536) {
            return Err(Error::RequestSize);
        }
        if size < 1536 {
            return Ok(Self {
                mode: 1,
                game_key: None,
            });
        }
        if version > 3 {
            return Err(Error::Version);
        }
        if version != 1 && key == [0; 16] {
            return Err(Error::MissingGameKey);
        }
        let modern = sdk >= 0x02070000;
        let mode = match version {
            0 => {
                if modern {
                    5
                } else {
                    3
                }
            }
            1 => 1,
            2 => 3,
            3 => {
                if modern {
                    5
                } else {
                    1
                }
            }
            _ => unreachable!(),
        };
        Ok(Self {
            mode,
            game_key: if mode > 1 { Some(key) } else { None },
        })
    }
}
fn xor(mut a: [u8; 16], b: &[u8; 16]) -> [u8; 16] {
    for i in 0..16 {
        a[i] ^= b[i];
    }
    a
}
fn aes(seed: u32) -> Result<Aes128, Error> {
    Ok(Aes128::new(&keys::key(seed).ok_or(Error::Mode)?))
}

/// Real chnnlsv MAC. Even modes require a genuine configured CMD5 AES key;
/// there is deliberately no fake hash or all-zero-key fallback.
pub fn mac(
    mode: u8,
    bytes: &[u8],
    game_key: Option<&[u8; 16]>,
    fuse_key: Option<&[u8; 16]>,
) -> Result<[u8; 16], Error> {
    if bytes.len() > LIMIT + 16 {
        return Err(Error::Bounds);
    }
    let seed = match mode {
        1 => 3,
        2 => 5,
        3 => 12,
        4 => 13,
        5 => 16,
        6 => 17,
        _ => return Err(Error::Mode),
    };
    let a = aes(seed)?;
    let mut out = a.cmac(bytes);
    if matches!(mode, 3 | 4) {
        out = xor(out, &MAC_XOR_3);
    }
    if matches!(mode, 5 | 6) {
        out = xor(out, &MAC_XOR_5);
    }
    if mode.is_multiple_of(2) {
        Aes128::new(fuse_key.ok_or(Error::MissingFuseKey)?).encrypt(&mut out);
        a.encrypt(&mut out);
    }
    if let Some(key) = game_key {
        out = xor(out, key);
        a.encrypt(&mut out);
    }
    Ok(out)
}
fn cipher_keys(mode: u8) -> Result<(u32, u32, [u8; 16], [u8; 16]), Error> {
    match mode {
        1 => Ok((4, 83, [0; 16], [0; 16])),
        3 => Ok((14, 87, CIPHER_PRE_3, CIPHER_POST_3)),
        5 => Ok((18, 100, CIPHER_PRE_5, CIPHER_POST_5)),
        _ => Err(Error::Mode),
    }
}
fn apply(
    mode: u8,
    iv: &[u8; 16],
    game_key: Option<&[u8; 16]>,
    bytes: &mut [u8],
) -> Result<(), Error> {
    if !bytes.len().is_multiple_of(16) {
        return Err(Error::Length);
    }
    if bytes.len() > LIMIT {
        return Err(Error::Bounds);
    }
    let (header_seed, stream_seed, before, after) = cipher_keys(mode)?;
    let mut header = *iv;
    if let Some(key) = game_key {
        header = xor(header, key);
    }
    header = xor(header, &after);
    aes(header_seed)?
        .cbc_decrypt_with_iv(&mut [0; 16], &mut header)
        .map_err(|_| Error::Length)?;
    header = xor(header, &before);
    let stream = aes(stream_seed)?;
    let mut previous = [0; 16];
    for (index, chunk) in bytes.chunks_exact_mut(16).enumerate() {
        let mut counter = header;
        counter[12..].copy_from_slice(&((index + 1) as u32).to_le_bytes());
        let mut block = counter;
        stream.decrypt(&mut block);
        block = xor(block, &previous);
        for (value, key) in chunk.iter_mut().zip(block) {
            *value ^= key;
        }
        previous = counter;
    }
    Ok(())
}

/// Caller provides 96 fresh random nonce bits (chnnlsv uses CMD14). Only the
/// actual plaintext length plus a 16-byte encrypted header is stored on disk.
/// The file MAC includes zero padding of the ciphertext to an AES boundary.
pub fn encrypt(
    profile: Profile,
    nonce: [u8; 12],
    plain: &[u8],
) -> Result<(Vec<u8>, [u8; 16]), Error> {
    if plain.is_empty() {
        return Err(Error::Length);
    }
    if plain.len() > LIMIT {
        return Err(Error::Bounds);
    }
    let (header_seed, _, before, after) = cipher_keys(profile.mode)?;
    let mut iv = [0; 16];
    iv[..12].copy_from_slice(&nonce);
    iv = xor(iv, &before);
    aes(header_seed)?
        .cbc_encrypt_with_iv(&mut [0; 16], &mut iv)
        .map_err(|_| Error::Length)?;
    iv = xor(iv, &after);
    let aligned = plain.len().checked_add(15).ok_or(Error::Bounds)? & !15;
    let mut cipher = vec![0; aligned];
    cipher[..plain.len()].copy_from_slice(plain);
    apply(profile.mode, &iv, profile.game_key.as_ref(), &mut cipher)?;
    cipher[plain.len()..].fill(0);
    let mut full = Vec::with_capacity(16 + aligned);
    full.extend_from_slice(&iv);
    full.extend_from_slice(&cipher);
    let hash = mac(profile.mode, &full, profile.game_key.as_ref(), None)?;
    full.truncate(16 + plain.len());
    Ok((full, hash))
}

/// Integrity is checked before producing any plaintext. The length is derived
/// from the authenticated file, never from an untrusted claimed plaintext size.
pub fn decrypt(profile: Profile, file: &[u8], expected: &[u8; 16]) -> Result<Vec<u8>, Error> {
    if file.len() <= 16 {
        return Err(Error::Length);
    }
    if file.len() > LIMIT + 16 {
        return Err(Error::Bounds);
    }
    let size = file.len() - 16;
    let aligned = file.len().checked_add(15).ok_or(Error::Bounds)? & !15;
    let mut full = vec![0; aligned];
    full[..file.len()].copy_from_slice(file);
    let actual = mac(profile.mode, &full, profile.game_key.as_ref(), None)?;
    if actual
        .iter()
        .zip(expected)
        .fold(0u8, |different, (a, b)| different | (a ^ b))
        != 0
    {
        return Err(Error::Integrity);
    }
    let iv: [u8; 16] = full[..16].try_into().unwrap();
    let mut plain = full.split_off(16);
    apply(profile.mode, &iv, profile.game_key.as_ref(), &mut plain)?;
    plain.truncate(size);
    Ok(plain)
}

fn sfo_mac(mode: u8, file: &[u8], fuse_key: Option<&[u8; 16]>) -> Result<[u8; 16], Error> {
    if file.len() > 64 * 1024 {
        return Err(Error::Bounds);
    }
    let mut padded = file.to_vec();
    padded.resize(file.len().checked_add(15).ok_or(Error::Bounds)? & !15, 0);
    mac(mode, &padded, None, fuse_key)
}
fn different(a: &[u8], b: &[u8]) -> bool {
    a.len() != b.len() || a.iter().zip(b).fold(0u8, |v, (a, b)| v | (a ^ b)) != 0
}
/// Produces every real SFO hash. The CMD5 key is a configured virtual/physical
/// console input; no fallback hash is inserted when that input is unavailable.
pub fn sign_sfo(template: &[u8], mode: u8, fuse_key: &[u8; 16]) -> Result<Vec<u8>, Error> {
    let fields = super::sfo::crypto_fields(template).map_err(|_| Error::Sfo)?;
    let even = match mode {
        1 => 2,
        3 => 4,
        5 => 6,
        _ => return Err(Error::Mode),
    };
    let offset = fields.params_offset;
    let mut out = template.to_vec();
    out[offset..offset + 128].fill(0);
    let hash = sfo_mac(even, &out, Some(fuse_key))?;
    out[offset + 0x20..offset + 0x30].copy_from_slice(&hash);
    out[offset] = 1;
    if mode != 1 {
        out[offset] |= if mode == 3 { 0x20 } else { 0x40 };
        let hash = sfo_mac(mode, &out, None)?;
        out[offset + 0x70..offset + 0x80].copy_from_slice(&hash);
    }
    let hash = sfo_mac(1, &out, None)?;
    out[offset + 0x10..offset + 0x20].copy_from_slice(&hash);
    Ok(out)
}

/// Validates the global SFO hashes for portable/unbound files. The per-console
/// hash remains authenticated by those hashes, but need not match this console.
/// A caller that explicitly requires console binding supplies its CMD5 key.
/// This low-level option does not claim to implement the utility's full bind ABI.
pub fn verify_sfo(file: &[u8], mode: u8, console_binding: Option<&[u8; 16]>) -> Result<(), Error> {
    let fields = super::sfo::crypto_fields(file).map_err(|_| Error::Sfo)?;
    let flag = match mode {
        1 => 1,
        3 => 0x21,
        5 => 0x41,
        _ => return Err(Error::Mode),
    };
    if fields.params[0] != flag {
        return Err(Error::Integrity);
    }
    let offset = fields.params_offset;
    let mut copy = file.to_vec();
    copy[offset + 0x10..offset + 0x20].fill(0);
    let hash = sfo_mac(1, &copy, None)?;
    if different(&hash, &fields.params[0x10..0x20]) {
        return Err(Error::Integrity);
    }
    if mode != 1 {
        copy[offset + 0x70..offset + 0x80].fill(0);
        let hash = sfo_mac(mode, &copy, None)?;
        if different(&hash, &fields.params[0x70..0x80]) {
            return Err(Error::Integrity);
        }
    }
    if let Some(key) = console_binding {
        copy[offset..offset + 128].fill(0);
        let hash = sfo_mac(mode + 1, &copy, Some(key))?;
        if different(&hash, &fields.params[0x20..0x30]) {
            return Err(Error::Integrity);
        }
    }
    Ok(())
}

pub fn sfo_file_hash(file: &[u8], filename: &str) -> Result<[u8; 16], Error> {
    let fields = super::sfo::crypto_fields(file).map_err(|_| Error::Sfo)?;
    fields
        .files
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(filename))
        .map(|(_, hash)| hash)
        .ok_or(Error::Sfo)
}

pub fn upsert_file_hash(template: &[u8], filename: &str, hash: [u8; 16]) -> Result<Vec<u8>, Error> {
    if filename.is_empty()
        || filename.len() > 13
        || matches!(filename, "." | "..")
        || !filename
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(Error::Sfo);
    }
    let fields = super::sfo::crypto_fields(template).map_err(|_| Error::Sfo)?;
    let mut vacant = None;
    let mut found = None;
    for (i, row) in template[fields.list_offset..fields.list_offset + fields.list_len]
        .chunks_exact(32)
        .enumerate()
    {
        let len = row[..13].iter().position(|&v| v == 0).unwrap_or(13);
        if row[..len].eq_ignore_ascii_case(filename.as_bytes()) {
            found = Some(i);
            break;
        }
        if len == 0 && vacant.is_none() {
            vacant = Some(i);
        }
    }
    let index = found.or(vacant).ok_or(Error::FileListFull)?;
    let mut out = template.to_vec();
    let at = fields.list_offset + index * 32;
    out[at..at + 32].fill(0);
    out[at..at + filename.len()].copy_from_slice(filename.as_bytes());
    out[at + 13..at + 29].copy_from_slice(&hash);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto_primitives::sha1;
    fn decode<const N: usize>(text: &str) -> [u8; N] {
        assert_eq!(text.len(), N * 2);
        std::array::from_fn(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap())
    }
    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 13 + 7) as u8).collect()
    }
    fn gamekey() -> [u8; 16] {
        std::array::from_fn(|i| (i * 3 + 1) as u8)
    }
    #[test]
    fn mac_matches_verbatim_firmware_reconstruction_with_independent_commoncrypto_aes() {
        let fuse = std::array::from_fn(|i| 0x80 + i as u8);
        let key = gamekey();
        let mut count = 0;
        for line in include_str!("goldens.txt")
            .lines()
            .filter(|s| s.starts_with("MAC "))
        {
            let f: Vec<_> = line.split_whitespace().collect();
            let mode = f[1].parse().unwrap();
            let size = f[2].parse().unwrap();
            let actual = mac(
                mode,
                &pattern(size),
                if f[3] == "1" { Some(&key) } else { None },
                Some(&fuse),
            )
            .unwrap();
            assert_eq!(actual, decode::<16>(f[4]), "{line}");
            count += 1;
        }
        assert_eq!(count, 108);
    }
    #[test]
    fn secure_files_match_independent_primary_vectors_including_truncated_cipher_padding() {
        let mut count = 0;
        for line in include_str!("goldens.txt")
            .lines()
            .filter(|s| s.starts_with("FILE "))
        {
            let f: Vec<_> = line.split_whitespace().collect();
            let mode = f[1].parse::<u8>().unwrap();
            let size = f[2].parse().unwrap();
            let profile = Profile {
                mode,
                game_key: if mode == 1 { None } else { Some(gamekey()) },
            };
            let plain = pattern(size);
            let (file, hash) =
                encrypt(profile, std::array::from_fn(|i| 0x40 + i as u8), &plain).unwrap();
            assert_eq!(file.len(), size + 16);
            assert_eq!(file[..16], decode::<16>(f[3]));
            assert_eq!(sha1(&file), decode::<20>(f[4]), "{line}");
            assert_eq!(hash, decode::<16>(f[5]), "{line}");
            assert_eq!(decrypt(profile, &file, &hash).unwrap(), plain);
            count += 1;
        }
        assert_eq!(count, 24);
    }
    #[test]
    fn hardware_secureversion_matrix_selects_real_keyed_modes_and_rejects_missing_keys() {
        // Hardware trials explicitly measure 1.50/2.00/2.50/2.60 and3.xx-6.xx.
        for sdk in [
            0x01050010, 0x02000010, 0x02050010, 0x02060010, 0x03000010, 0x03070010, 0x06060010,
        ] {
            let modern = sdk >= 0x03000000;
            for (version, expected) in [
                (0, if modern { 5 } else { 3 }),
                (1, 1),
                (2, 3),
                (3, if modern { 5 } else { 1 }),
            ] {
                assert_eq!(
                    Profile::select(1536, sdk, version, gamekey())
                        .unwrap()
                        .mode(),
                    expected
                );
                let no_key = Profile::select(1536, sdk, version, [0; 16]);
                if version == 1 {
                    assert_eq!(no_key.unwrap().mode(), 1);
                } else {
                    assert_eq!(no_key, Err(Error::MissingGameKey));
                }
            }
            for version in [4, 5, 6, u32::MAX] {
                assert_eq!(
                    Profile::select(1536, sdk, version, gamekey()),
                    Err(Error::Version)
                );
            }
        }
        for size in [1480, 1500] {
            assert_eq!(
                Profile::select(size, 0x06060010, u32::MAX, [0; 16])
                    .unwrap()
                    .mode(),
                1
            );
        }
    }
    #[test]
    fn tampered_header_ciphertext_hash_or_key_never_produces_plaintext() {
        let p = Profile::select(1536, 0x03010110, 0, gamekey()).unwrap();
        let (file, hash) = encrypt(p, [7; 12], &pattern(31)).unwrap();
        for offset in [0, 15, 16, file.len() - 1] {
            let mut bad = file.clone();
            bad[offset] ^= 1;
            assert_eq!(decrypt(p, &bad, &hash), Err(Error::Integrity));
        }
        let mut bad = hash;
        bad[0] ^= 1;
        assert_eq!(decrypt(p, &file, &bad), Err(Error::Integrity));
        let wrong = Profile::select(1536, 0x03010110, 0, [1; 16]).unwrap();
        assert_eq!(decrypt(wrong, &file, &hash), Err(Error::Integrity));
        assert_eq!(mac(6, b"test", None, None), Err(Error::MissingFuseKey));
        assert_eq!(decrypt(p, &[0; 16], &[0; 16]), Err(Error::Length));
        assert_eq!(encrypt(p, [7; 12], &[]), Err(Error::Length));
    }
    #[test]
    fn signed_sfo_matches_primary_oracle_and_portable_checks_do_not_require_own_console() {
        let template = include_bytes!("fixtures/template.bin");
        let fuse = std::array::from_fn(|i| 0x80 + i as u8);
        let foreign = [0x71; 16];
        for (mode, golden) in [
            (1, include_bytes!("fixtures/sfo-mode1.bin").as_slice()),
            (3, include_bytes!("fixtures/sfo-mode3.bin").as_slice()),
            (5, include_bytes!("fixtures/sfo-mode5.bin").as_slice()),
        ] {
            assert_eq!(sign_sfo(template, mode, &fuse).unwrap(), golden);
            verify_sfo(golden, mode, None).unwrap();
            verify_sfo(golden, mode, Some(&fuse)).unwrap();
            assert_eq!(
                verify_sfo(golden, mode, Some(&foreign)),
                Err(Error::Integrity)
            );
            let offset = super::super::sfo::crypto_fields(golden)
                .unwrap()
                .params_offset;
            for at in [0, 0x10, 0x20, 0x70] {
                let mut bad = golden.to_vec();
                bad[offset + at] ^= 1;
                assert!(verify_sfo(&bad, mode, None).is_err());
            }
        }
    }
    #[test]
    fn file_hash_updates_preserve_other_entries_and_are_covered_by_the_sfo_mac() {
        let template = include_bytes!("fixtures/template.bin");
        let first = upsert_file_hash(template, "A.BIN", [1; 16]).unwrap();
        let second = upsert_file_hash(&first, "B.BIN", [2; 16]).unwrap();
        assert_eq!(sfo_file_hash(&second, "a.bin").unwrap(), [1; 16]);
        assert_eq!(sfo_file_hash(&second, "B.BIN").unwrap(), [2; 16]);
        let signed = sign_sfo(&second, 5, &[0x80; 16]).unwrap();
        verify_sfo(&signed, 5, None).unwrap();
        let changed = upsert_file_hash(&signed, "A.BIN", [3; 16]).unwrap();
        assert_eq!(verify_sfo(&changed, 5, None), Err(Error::Integrity));
        assert_eq!(sfo_file_hash(&signed, "A.BIN").unwrap(), [1; 16]);
        assert_eq!(
            upsert_file_hash(template, "../escape", [0; 16]),
            Err(Error::Sfo)
        );
        let mut full = template.to_vec();
        for i in 0..99 {
            full = upsert_file_hash(&full, &format!("F{i:03}.BIN"), [i as u8; 16]).unwrap();
        }
        let snapshot = full.clone();
        assert_eq!(
            upsert_file_hash(&full, "EXTRA.BIN", [1; 16]),
            Err(Error::FileListFull)
        );
        assert_eq!(full, snapshot);
    }
}
