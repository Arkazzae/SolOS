//! PSP executable envelopes and the subset of KIRK used by retail games.
//! Shared AES/SHA-1 follow FIPS 197 / FIPS 180; CMAC follows SP 800-38B.
//! PSP field locations and published key constants were cross-checked with
//! PSPSDK/PPSSPP's PRX format research. This module does no host I/O.
//!
//! <https://doi.org/10.6028/NIST.FIPS.197-upd1>
//! <https://doi.org/10.6028/NIST.FIPS.180-4>
//! <https://doi.org/10.6028/NIST.SP.800-38B>
//! <https://github.com/hrydgard/ppsspp/blob/master/Core/ELF/PrxDecrypter.cpp>
//! <https://github.com/hrydgard/ppsspp/blob/master/ext/libkirk/kirk_engine.c>

use super::{LoadError, word};
use crate::crypto_primitives::{Aes128 as Aes, sha1};
#[path = "gzip.rs"]
mod gzip;

const KIRK1: [u8; 16] = [
    0x98, 0xc9, 0x40, 0x97, 0x5c, 0x1d, 0x10, 0xe8, 0x7f, 0xe6, 0x0e, 0xa3, 0xfd, 0x03, 0xa8, 0xba,
];
const KIRK_4B: [u8; 16] = [
    0x0c, 0xfd, 0x67, 0x9a, 0xf9, 0xb4, 0x72, 0x4f, 0xd7, 0x8d, 0xd6, 0xe9, 0x96, 0x42, 0x28, 0x8b,
];
const KIRK_5D: [u8; 16] = [
    0x11, 0x5a, 0x5d, 0x20, 0xd5, 0x3a, 0x8d, 0xd3, 0x9c, 0xc5, 0xaf, 0x41, 0x0f, 0x0f, 0x18, 0x6f,
];
const KIRK_5B: [u8; 16] = [
    0x8d, 0x26, 0xb9, 0x0f, 0x43, 0x1d, 0xbb, 0x08, 0xdb, 0x1d, 0xda, 0xc5, 0xb5, 0x2c, 0x92, 0xed,
];

pub(super) fn decode(bytes: &[u8]) -> Result<Vec<u8>, LoadError> {
    if bytes.len() < 0x150 || &bytes[..4] != b"~PSP" {
        return Err(LoadError::Invalid("truncated PSP encrypted module header"));
    }
    let declared = word(bytes, 0x2c) as usize;
    if declared != bytes.len() {
        return Err(LoadError::Invalid("PSP envelope size disagrees with file"));
    }
    let tag = word(bytes, 0xd0);
    let output = match tag {
        0x0000_0000 => legacy(bytes, &TAG0_KEY, &KIRK_42)?,
        0x3ace_4dce => legacy(bytes, &TAG3A_KEY, &KIRK_5B)?,
        0x4467_415d => legacy(bytes, &TAG44_KEY, &KIRK_59)?,

        0xc0cb_167c => legacy(bytes, &EBOOT_2, &KIRK_5D)?,
        0x0800_0000 => legacy(bytes, &EBOOT_1, &KIRK_4B)?,
        0xd916_0bf0 => modern(
            bytes,
            &[
                0x83, 0x83, 0xf1, 0x37, 0x53, 0xd0, 0xbe, 0xfc, 0x8d, 0xa7, 0x32, 0x52, 0x46, 0x0a,
                0xc2, 0xc2,
            ],
        )?,
        0xd916_12f0 => modern(
            bytes,
            &[
                0x9e, 0x20, 0xe1, 0xcd, 0xd7, 0x88, 0xde, 0xc0, 0x31, 0x9b, 0x10, 0xaf, 0xc5, 0xb8,
                0x73, 0x23,
            ],
        )?,
        0xd916_13f0 => modern(
            bytes,
            &[
                0xeb, 0xff, 0x40, 0xd8, 0xb4, 0x1a, 0xe1, 0x66, 0x91, 0x3b, 0x8f, 0x64, 0xb6, 0xfc,
                0xb7, 0x12,
            ],
        )?,
        // Published SDK 2.80 user-library tag key (keys280_1), KIRK slot 0x5B.
        // Uses the existing authenticated decoder; no new cipher algorithm.
        0x457b_05f0 => modern_with_key(
            bytes,
            &[
                0x40, 0x9b, 0xc6, 0x9b, 0xa9, 0xfb, 0x84, 0x7f, 0x72, 0x21, 0xd2, 0x36, 0x96, 0x55,
                0x09, 0x74,
            ],
            &KIRK_5B,
        )?,
        // SDK 3.00 user libraries, including both Patapon LIBCCC modules.
        // Published tag key / KIRK slot: PrxDecrypter keys300_1, code 0x5B.
        0x457b_06f0 => modern_with_key(
            bytes,
            &[
                0x15, 0x07, 0x63, 0x26, 0xdb, 0xe2, 0x69, 0x34, 0x56, 0x08, 0x2a, 0x93, 0x4e, 0x4b,
                0x8a, 0xb2,
            ],
            &KIRK_5B,
        )?,
        _ => return Err(LoadError::Unsupported("PSP encryption tag")),
    };
    let output = if output.starts_with(&[0x1f, 0x8b]) {
        gzip::decode(&output, word(bytes, 0x28) as usize)?
    } else {
        output
    };
    if output.len() != word(bytes, 0x28) as usize {
        return Err(LoadError::Invalid("PSP uncompressed ELF size mismatch"));
    }
    if !output.starts_with(b"\x7fELF") {
        return Err(LoadError::Invalid("decrypted PSP module is not ELF"));
    }
    Ok(output)
}

fn legacy(bytes: &[u8], seed_words: &[u32; 36], key: &[u8; 16]) -> Result<Vec<u8>, LoadError> {
    let mut seed = [0u8; 144];
    for (chunk, value) in seed.chunks_exact_mut(4).zip(seed_words) {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
    let mut rearranged = [0u8; 336];
    rearranged[..4].copy_from_slice(&bytes[0xd0..0xd4]);
    rearranged[4..64].copy_from_slice(&bytes[0xd4..0x110]);
    rearranged[64..128].copy_from_slice(&bytes[0x110..0x150]);
    rearranged[128..208].copy_from_slice(&bytes[0x80..0xd0]);
    rearranged[208..].copy_from_slice(&bytes[..0x80]);
    let mut authenticated = false;
    // Early envelopes store this header directly; later ones CBC-encrypt
    // its central 160 bytes. Both variants retain the same SHA-1 check.
    for encrypted in [false, true] {
        if encrypted {
            Aes::new(key).cbc_decrypt(&mut rearranged[16..176]);
        }
        let mut message = Vec::with_capacity(332);
        message.extend_from_slice(&seed[..20]);
        message.extend_from_slice(&rearranged[24..]);
        if sha1(&message) == rearranged[4..24] {
            authenticated = true;
            break;
        }
    }
    if !authenticated {
        return Err(LoadError::Invalid("PSP encrypted header SHA-1 mismatch"));
    }
    let mut header = [0u8; 144];
    header.copy_from_slice(&rearranged[64..208]);
    for (index, value) in header[..112].iter_mut().enumerate() {
        *value ^= seed[index + 20];
    }
    Aes::new(key).cbc_decrypt(&mut header[..112]);
    for (index, value) in header[..112].iter_mut().enumerate() {
        *value ^= seed[index + 32];
    }
    private_block(bytes, &header)
}

fn modern(bytes: &[u8], seed_key: &[u8; 16]) -> Result<Vec<u8>, LoadError> {
    modern_with_key(bytes, seed_key, &KIRK_5D)
}

fn modern_with_key(
    bytes: &[u8],
    seed_key: &[u8; 16],
    kirk_key: &[u8; 16],
) -> Result<Vec<u8>, LoadError> {
    if bytes[0xd4..0x12c].iter().any(|&value| value != 0) {
        return Err(LoadError::Unsupported("PSP encrypted header variant"));
    }
    let aes = Aes::new(kirk_key);
    let mut seed = [0u8; 144];
    for (counter, chunk) in seed.chunks_exact_mut(16).enumerate() {
        chunk.copy_from_slice(seed_key);
        chunk[0] = counter as u8;
    }
    aes.cbc_decrypt(&mut seed);
    let mut rearranged = [0u8; 336];
    rearranged[..4].copy_from_slice(&bytes[0xd0..0xd4]);
    rearranged[92..108].copy_from_slice(&bytes[0x140..0x150]);
    rearranged[108..128].copy_from_slice(&bytes[0x12c..0x140]);
    rearranged[128..176].copy_from_slice(&bytes[0x80..0xb0]);
    rearranged[176..192].copy_from_slice(&bytes[0xc0..0xd0]);
    rearranged[192..208].copy_from_slice(&bytes[0xb0..0xc0]);
    rearranged[208..].copy_from_slice(&bytes[..0x80]);
    aes.cbc_decrypt(&mut rearranged[92..188]);
    let mut message = Vec::with_capacity(332);
    message.extend_from_slice(&rearranged[..4]);
    message.extend_from_slice(&seed[..16]);
    message.extend_from_slice(&rearranged[4..108]);
    message.extend_from_slice(&rearranged[128..]);
    if sha1(&message) != rearranged[108..128] {
        return Err(LoadError::Invalid("PSP encrypted header SHA-1 mismatch"));
    }
    let mut header = [0u8; 144];
    header[112..128].copy_from_slice(&rearranged[192..208]);
    for index in 0..64 {
        header[index] = rearranged[128 + index] ^ seed[16 + index];
    }
    aes.cbc_decrypt(&mut header[..64]);
    for index in 0..64 {
        header[index] ^= seed[80 + index];
    }
    header[96..100].copy_from_slice(&1u32.to_le_bytes());
    private_block(bytes, &header)
}

fn private_block(bytes: &[u8], header: &[u8; 144]) -> Result<Vec<u8>, LoadError> {
    if word(header, 96) != 1 || header[100] != 0 {
        return Err(LoadError::Unsupported(
            "KIRK private block mode or ECDSA signature",
        ));
    }
    let size = word(header, 112) as usize;
    let offset = word(header, 116) as usize;
    let padded = size
        .checked_add(15)
        .ok_or(LoadError::Invalid("KIRK data size overflows"))?
        & !15;
    let available = bytes.len() - 0x40;
    if 144usize
        .checked_add(offset)
        .and_then(|value| value.checked_add(padded))
        .is_none_or(|end| end > available)
        || size != word(bytes, 0xb0) as usize
    {
        return Err(LoadError::Invalid("KIRK private data exceeds PSP envelope"));
    }
    let mut keys = [0u8; 32];
    keys.copy_from_slice(&header[..32]);
    Aes::new(&KIRK1).cbc_decrypt(&mut keys);
    let authentication = Aes::new(keys[16..].try_into().unwrap());
    if authentication.cmac(&header[96..]) != header[32..48] {
        return Err(LoadError::Invalid("KIRK private header CMAC mismatch"));
    }
    // The authenticated data is the reconstructed header tail, the original
    // 128-byte PSP prefix and then the encrypted payload, rounded to a block.
    let mut message = Vec::with_capacity(48 + offset + padded);
    message.extend_from_slice(&header[96..]);
    message.extend_from_slice(&bytes[..0x80]);
    message.extend_from_slice(&bytes[0x150..]);
    let message = message
        .get(..48 + offset + padded)
        .ok_or(LoadError::Invalid("truncated KIRK authenticated data"))?;
    if authentication.cmac(message) != header[48..64] {
        return Err(LoadError::Invalid("KIRK private data CMAC mismatch"));
    }
    let encrypted_offset = 0x40 + 144 + offset;
    let mut result = bytes[encrypted_offset..encrypted_offset + padded].to_vec();
    Aes::new(keys[..16].try_into().unwrap()).cbc_decrypt(&mut result);
    result.truncate(size);
    Ok(result)
}

const EBOOT_1: [u32; 36] = [
    0x18cb69ef, 0x158e8912, 0xdef90ebb, 0x4cb0fb23, 0x3687ee18, 0x868d4a6e, 0x19b5c756, 0xee16551d,
    0xe7cb2d6c, 0x9747c660, 0xce95143f, 0x2956f477, 0x03824ade, 0x210c9df1, 0x5029eb24, 0x81dfe69f,
    0x39c89b00, 0xb00c8b91, 0xef2df9c2, 0xe13a93fc, 0x8b94a4a8, 0x491dd09d, 0x686a400d, 0xced4c7e4,
    0x96c8b7c9, 0x1eaadc28, 0xa4170b84, 0x505d5ddc, 0x5da6c3cf, 0x0e5dfa2d, 0x6e7919b5, 0xce5e29c7,
    0xaaacdb94, 0x45f70cdd, 0x62a73725, 0xcce6563d,
];
const EBOOT_2: [u32; 36] = [
    0xda8e36fa, 0x5dd97447, 0x76c19874, 0x97e57eaf, 0x1cab09bd, 0x9835bac6, 0x03d39281, 0x03b205cf,
    0x2882e734, 0xe714f663, 0xb96e2775, 0xbd8aafc7, 0x1dd3ec29, 0xeca4a16c, 0x5f69ec87, 0x85981e92,
    0x7cfcae21, 0xbae9dd16, 0xe6a97804, 0x2eee02fc, 0x61df8a3d, 0xdd310564, 0x9697e149, 0xc2453f3b,
    0xf91d8456, 0x39da6bc8, 0xb3e5fef5, 0x89c593a3, 0xfb5c8abc, 0x6c0b7212, 0xe10dd3cb, 0x98d0b2a8,
    0x5fd61847, 0xf0dc2357, 0x7701166a, 0x0f5c3b68,
];

// Published legacy PRX tag seed data; these use the existing authenticated
// SHA-1/KIRK-CMAC decoder unchanged. Sources: PrxDecrypter tag table and
// libkirk key vault (numeric format/key facts, no algorithm implementation).
const TAG0_KEY: [u32; 36] = [
    0x7b21f3be, 0x299c5e1d, 0x1c9c5e71, 0x96cb4645, 0x3c9b1be0, 0xeb85de3d, 0x4a7f2022, 0xc2206eaa,
    0xd50b3265, 0x55770567, 0x3c080840, 0x981d55f2, 0x5fd8f6f3, 0xee8eb0c5, 0x944d8152, 0xf8278651,
    0x2705bafa, 0x8420e533, 0x27154ae9, 0x4819aa32, 0x59a3aa40, 0x2cb3cf65, 0xf274466d, 0x3a655605,
    0x21b0f88f, 0xc5b18d26, 0x64c19051, 0xd669c94e, 0xe87035f2, 0x9d3a5909, 0x6f4e7102, 0xdca946ce,
    0x8416881b, 0xbab097a5, 0x249125c6, 0xb34c0872,
];
const TAG3A_KEY: [u32; 36] = [
    0x67877069, 0x3abd5617, 0xc23ab1dc, 0xab57507d, 0x066a7f40, 0x24def9b9, 0x06f759e4, 0xdcf524b1,
    0x13793e5e, 0x0359022d, 0xaae7e1a2, 0x76b9b2fa, 0x9a160340, 0x87822fba, 0x19e28fbb, 0x9e338a02,
    0xd8007e9a, 0xea317af1, 0x630671de, 0x0b67ca7c, 0x865192af, 0xea3c3526, 0x2b448c8e, 0x8b599254,
    0x4602e9cb, 0x4de16cda, 0xe164d5bb, 0x07ecd88e, 0x99ffe5f8, 0x768800c1, 0x53b091ed, 0x84047434,
    0xb426dbbc, 0x36f948bb, 0x46142158, 0x749bb492,
];
const TAG44_KEY: [u32; 36] = [
    0xef80e005, 0x3a54689f, 0x43c99ccd, 0x1b7727be, 0x5cb80038, 0xdd2efe62, 0xf369f92c, 0x160f94c5,
    0x29560019, 0xbf3c10c5, 0xf2ce5566, 0xcea2c626, 0xb601816f, 0x64e7481e, 0x0c34debd, 0x98f29cb0,
    0x3fc504d7, 0xc8fb39f0, 0x0221b3d8, 0x63f936a2, 0x9a3a4800, 0x6ecc32e3, 0x8e120cfd, 0xb0361623,
    0xaee1e689, 0x745502eb, 0xe4a6c61c, 0x74f23eb4, 0xd7fa5813, 0xb01916eb, 0x12328457, 0xd2bc97d2,
    0x646425d8, 0x328380a5, 0x43da8ab1, 0x4b122ac9,
];
const KIRK_42: [u8; 16] = [
    0x5E, 0xE5, 0x04, 0x39, 0x62, 0x32, 0x02, 0xFA, 0x85, 0x39, 0x3F, 0x72, 0xBB, 0x77, 0xFD, 0x1A,
];
const KIRK_59: [u8; 16] = [
    0x00, 0xEF, 0xFD, 0x18, 0x08, 0xA4, 0x05, 0x89, 0x3C, 0x38, 0xFB, 0x25, 0x72, 0x70, 0x61, 0x06,
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn aes_fips197_known_answer() {
        let aes = Aes::new(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
        let plain = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let cipher = [
            0x69, 0xc4, 0xe0, 0xd8, 0x6a, 0x7b, 0x04, 0x30, 0xd8, 0xcd, 0xb7, 0x80, 0x70, 0xb4,
            0xc5, 0x5a,
        ];
        let mut block = plain;
        aes.encrypt(&mut block);
        assert_eq!(block, cipher);
        aes.decrypt(&mut block);
        assert_eq!(block, plain);
    }
    #[test]
    fn sha1_known_answers() {
        assert_eq!(
            sha1(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ]
        );
        assert_eq!(
            sha1(b""),
            [
                0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60,
                0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09
            ]
        );
    }
    #[test]
    fn cmac_nist_empty_and_one_block_vectors() {
        let aes = Aes::new(&[
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ]);
        assert_eq!(
            aes.cmac(&[]),
            [
                0xbb, 0x1d, 0x69, 0x29, 0xe9, 0x59, 0x37, 0x28, 0x7f, 0xa3, 0x7d, 0x12, 0x9b, 0x75,
                0x67, 0x46
            ]
        );
        assert_eq!(
            aes.cmac(&[
                0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
                0x17, 0x2a
            ]),
            [
                0x07, 0x0a, 0x16, 0xb4, 0x6b, 0x4d, 0x41, 0x44, 0xf7, 0x9b, 0xdd, 0x9d, 0xd0, 0x4a,
                0x28, 0x7c
            ]
        );
    }

    fn encrypt_cbc(aes: &Aes, bytes: &mut [u8]) {
        let mut previous = [0; 16];
        for chunk in bytes.chunks_exact_mut(16) {
            let mut block: [u8; 16] = (&*chunk).try_into().unwrap();
            for index in 0..16 {
                block[index] ^= previous[index];
            }
            aes.encrypt(&mut block);
            chunk.copy_from_slice(&block);
            previous = block;
        }
    }

    #[test]
    fn authenticates_private_block_and_rejects_corruption_before_decrypting() {
        let mut bytes = vec![0; 0x160];
        bytes[..4].copy_from_slice(b"~PSP");
        bytes[0xb0..0xb4].copy_from_slice(&16u32.to_le_bytes());
        let plain = *b"\x7fELFtest-payload";
        bytes[0x150..].copy_from_slice(&plain);
        encrypt_cbc(&Aes::new(&[0x42; 16]), &mut bytes[0x150..]);
        let mut header = [0; 144];
        header[..16].fill(0x42);
        header[16..32].fill(0x24);
        encrypt_cbc(&Aes::new(&KIRK1), &mut header[..32]);
        header[96..100].copy_from_slice(&1u32.to_le_bytes());
        header[112..116].copy_from_slice(&16u32.to_le_bytes());
        header[116..120].copy_from_slice(&128u32.to_le_bytes());
        let authentication = Aes::new(&[0x24; 16]);
        let signature = authentication.cmac(&header[96..]);
        header[32..48].copy_from_slice(&signature);
        let mut authenticated = header[96..].to_vec();
        authenticated.extend_from_slice(&bytes[..128]);
        authenticated.extend_from_slice(&bytes[0x150..]);
        header[48..64].copy_from_slice(&authentication.cmac(&authenticated));
        assert_eq!(private_block(&bytes, &header).unwrap(), plain);
        bytes[0x150] ^= 1;
        assert!(private_block(&bytes, &header).is_err());
        bytes[0x150] ^= 1;
        header[32] ^= 1;
        assert!(private_block(&bytes, &header).is_err());
        header[112..116].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(private_block(&bytes, &header).is_err());
    }

    #[test]
    fn rejects_truncated_envelopes_unknown_tags_and_inconsistent_sizes() {
        let mut bytes = vec![0; 0x150];
        bytes[..4].copy_from_slice(b"~PSP");
        for length in 0..bytes.len() {
            assert!(decode(&bytes[..length]).is_err());
        }
        bytes[0x2c..0x30].copy_from_slice(&0x150u32.to_le_bytes());
        // Tag zero is now supported, but a zeroed malformed envelope must
        // still fail authentication rather than become a decrypted module.
        assert!(matches!(decode(&bytes), Err(LoadError::Invalid(_))));
        bytes[0xd0..0xd4].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        assert!(matches!(decode(&bytes), Err(LoadError::Unsupported(_))));
        bytes[0xd0..0xd4].copy_from_slice(&0xd916_13f0u32.to_le_bytes());
        assert!(matches!(decode(&bytes), Err(LoadError::Invalid(_))));
        bytes[0x2c..0x30].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(decode(&bytes), Err(LoadError::Invalid(_))));
    }
}
