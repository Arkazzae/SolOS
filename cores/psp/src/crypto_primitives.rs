//! Shared independent FIPS AES-128/SHA-1 and NIST CMAC primitives.
//! Moved from the existing authenticated PRX loader, without duplicating crypto.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockLengthError;
const fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut result = 0;
    while b != 0 {
        if b & 1 != 0 {
            result ^= a;
        }
        a = (a << 1) ^ if a & 0x80 != 0 { 0x1b } else { 0 };
        b >>= 1;
    }
    result
}
const fn substitution() -> [u8; 256] {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut inverse = if index == 0 { 0 } else { 1 };
        let mut power = 254;
        let mut factor = index as u8;
        while power != 0 {
            if power & 1 != 0 {
                inverse = multiply(inverse, factor);
            }
            factor = multiply(factor, factor);
            power >>= 1;
        }
        table[index] = inverse
            ^ inverse.rotate_left(1)
            ^ inverse.rotate_left(2)
            ^ inverse.rotate_left(3)
            ^ inverse.rotate_left(4)
            ^ 0x63;
        index += 1;
    }
    table
}
const SBOX: [u8; 256] = substitution();
const fn inverse_substitution() -> [u8; 256] {
    let mut result = [0; 256];
    let mut index = 0;
    while index < 256 {
        result[SBOX[index] as usize] = index as u8;
        index += 1;
    }
    result
}
const INVERSE: [u8; 256] = inverse_substitution();
const fn multiplication_table(factor: u8) -> [u8; 256] {
    let mut result = [0; 256];
    let mut index = 0;
    while index < 256 {
        result[index] = multiply(index as u8, factor);
        index += 1;
    }
    result
}
const M2: [u8; 256] = multiplication_table(2);
const M3: [u8; 256] = multiplication_table(3);
const M9: [u8; 256] = multiplication_table(9);
const M11: [u8; 256] = multiplication_table(11);
const M13: [u8; 256] = multiplication_table(13);
const M14: [u8; 256] = multiplication_table(14);

pub(crate) struct Aes128 {
    schedule: [u8; 176],
}
impl Aes128 {
    /// Updates the IV for the next chunk. Invalid lengths change neither input
    /// nor IV, allowing bounded streaming callers such as future PGD readers.
    pub(crate) fn cbc_encrypt_with_iv(
        &self,
        iv: &mut [u8; 16],
        bytes: &mut [u8],
    ) -> Result<(), BlockLengthError> {
        if !bytes.len().is_multiple_of(16) {
            return Err(BlockLengthError);
        }
        for chunk in bytes.chunks_exact_mut(16) {
            let mut block: [u8; 16] = chunk.try_into().unwrap();
            for i in 0..16 {
                block[i] ^= iv[i];
            }
            self.encrypt(&mut block);
            chunk.copy_from_slice(&block);
            *iv = block;
        }
        Ok(())
    }
    pub(crate) fn cbc_decrypt_with_iv(
        &self,
        iv: &mut [u8; 16],
        bytes: &mut [u8],
    ) -> Result<(), BlockLengthError> {
        if !bytes.len().is_multiple_of(16) {
            return Err(BlockLengthError);
        }
        for chunk in bytes.chunks_exact_mut(16) {
            let ciphertext: [u8; 16] = chunk.try_into().unwrap();
            let mut block = ciphertext;
            self.decrypt(&mut block);
            for i in 0..16 {
                block[i] ^= iv[i];
            }
            chunk.copy_from_slice(&block);
            *iv = ciphertext;
        }
        Ok(())
    }
    pub(crate) fn new(key: &[u8; 16]) -> Self {
        let mut schedule = [0; 176];
        schedule[..16].copy_from_slice(key);
        let mut rcon = 1;
        for offset in (16..176).step_by(4) {
            let mut t: [u8; 4] = schedule[offset - 4..offset].try_into().unwrap();
            if offset % 16 == 0 {
                t.rotate_left(1);
                t = t.map(|value| SBOX[value as usize]);
                t[0] ^= rcon;
                rcon = multiply(rcon, 2);
            }
            for index in 0..4 {
                schedule[offset + index] = schedule[offset - 16 + index] ^ t[index];
            }
        }
        Self { schedule }
    }
    fn add_key(&self, state: &mut [u8; 16], round: usize) {
        for (value, key) in state
            .iter_mut()
            .zip(&self.schedule[round * 16..round * 16 + 16])
        {
            *value ^= key;
        }
    }
    fn shift(state: &mut [u8; 16], inverse: bool) {
        let old = *state;
        for row in 0..4 {
            for column in 0..4 {
                let source = if inverse {
                    (column + 4 - row) % 4
                } else {
                    (column + row) % 4
                };
                state[row + column * 4] = old[row + source * 4];
            }
        }
    }
    pub(crate) fn encrypt(&self, block: &mut [u8; 16]) {
        self.add_key(block, 0);
        for round in 1..=10 {
            *block = block.map(|value| SBOX[value as usize]);
            Self::shift(block, false);
            if round != 10 {
                for column in block.chunks_exact_mut(4) {
                    let [a, b, c, d] = <[u8; 4]>::try_from(&*column).unwrap().map(usize::from);
                    column.copy_from_slice(&[
                        M2[a] ^ M3[b] ^ c as u8 ^ d as u8,
                        a as u8 ^ M2[b] ^ M3[c] ^ d as u8,
                        a as u8 ^ b as u8 ^ M2[c] ^ M3[d],
                        M3[a] ^ b as u8 ^ c as u8 ^ M2[d],
                    ]);
                }
            }
            self.add_key(block, round);
        }
    }
    pub(crate) fn decrypt(&self, block: &mut [u8; 16]) {
        self.add_key(block, 10);
        for round in (0..10).rev() {
            Self::shift(block, true);
            *block = block.map(|value| INVERSE[value as usize]);
            self.add_key(block, round);
            if round != 0 {
                for column in block.chunks_exact_mut(4) {
                    let [a, b, c, d] = <[u8; 4]>::try_from(&*column).unwrap().map(usize::from);
                    column.copy_from_slice(&[
                        M14[a] ^ M11[b] ^ M13[c] ^ M9[d],
                        M9[a] ^ M14[b] ^ M11[c] ^ M13[d],
                        M13[a] ^ M9[b] ^ M14[c] ^ M11[d],
                        M11[a] ^ M13[b] ^ M9[c] ^ M14[d],
                    ]);
                }
            }
        }
    }
    pub(crate) fn cbc_decrypt(&self, bytes: &mut [u8]) {
        debug_assert_eq!(bytes.len() % 16, 0);
        let mut previous = [0; 16];
        for chunk in bytes.chunks_exact_mut(16) {
            let ciphertext: [u8; 16] = (&*chunk).try_into().unwrap();
            let mut block = ciphertext;
            self.decrypt(&mut block);
            for index in 0..16 {
                chunk[index] = block[index] ^ previous[index];
            }
            previous = ciphertext;
        }
    }
    pub(crate) fn cmac(&self, bytes: &[u8]) -> [u8; 16] {
        fn double(mut value: [u8; 16]) -> [u8; 16] {
            let high = value[0] & 0x80;
            for index in 0..15 {
                value[index] = (value[index] << 1) | (value[index + 1] >> 7);
            }
            value[15] <<= 1;
            if high != 0 {
                value[15] ^= 0x87;
            }
            value
        }
        let mut key = [0; 16];
        self.encrypt(&mut key);
        let k1 = double(key);
        let k2 = double(k1);
        let count = bytes.len().div_ceil(16).max(1);
        let mut state = [0; 16];
        for index in 0..count {
            let offset = index * 16;
            let remaining = bytes.len().saturating_sub(offset).min(16);
            let mut block = [0; 16];
            block[..remaining].copy_from_slice(&bytes[offset..offset + remaining]);
            if index + 1 == count {
                let subkey = if remaining == 16 {
                    k1
                } else {
                    block[remaining] = 0x80;
                    k2
                };
                for at in 0..16 {
                    block[at] ^= subkey[at];
                }
            }
            for at in 0..16 {
                state[at] ^= block[at];
            }
            self.encrypt(&mut state);
        }
        state
    }
}

pub(crate) fn sha1(bytes: &[u8]) -> [u8; 20] {
    let mut padded = bytes.to_vec();
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&(bytes.len() as u64 * 8).to_be_bytes());
    let mut hash = [
        0x6745_2301u32,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    for block in padded.chunks_exact(64) {
        let mut words = [0u32; 80];
        for (slot, chunk) in words.iter_mut().zip(block.chunks_exact(4)) {
            *slot = u32::from_be_bytes(chunk.try_into().unwrap());
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = hash;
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
        for (slot, value) in hash.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut result = [0; 20];
    for (chunk, value) in result.chunks_exact_mut(4).zip(hash) {
        chunk.copy_from_slice(&value.to_be_bytes());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hex<const N: usize>(s: &str) -> [u8; N] {
        assert_eq!(s.len(), N * 2);
        std::array::from_fn(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).unwrap())
    }
    #[test]
    fn cbc_streaming_matches_nist_800_38a_f2_1_across_chunk_boundaries() {
        // https://doi.org/10.6028/NIST.SP.800-38A, F.2.1 AES128-CBC.
        let a = Aes128::new(&hex("2b7e151628aed2a6abf7158809cf4f3c"));
        let initial = hex("000102030405060708090a0b0c0d0e0f");
        let plain = hex::<64>(concat!(
            "6bc1bee22e409f96e93d7e117393172a",
            "ae2d8a571e03ac9c9eb76fac45af8e51",
            "30c81c46a35ce411e5fbc1191a0a52ef",
            "f69f2445df4f9b17ad2b417be66c3710"
        ));
        let cipher = hex::<64>(concat!(
            "7649abac8119b246cee98e9b12e9197d",
            "5086cb9b507219ee95db113a917678b2",
            "73bed6b8e3c1743b7116e69e22229516",
            "3ff1caa1681fac09120eca307586e1a7"
        ));
        let mut data = plain;
        let mut iv = initial;
        a.cbc_encrypt_with_iv(&mut iv, &mut data[..16]).unwrap();
        a.cbc_encrypt_with_iv(&mut iv, &mut data[16..]).unwrap();
        assert_eq!(data, cipher);
        assert_eq!(iv, cipher[48..]);
        iv = initial;
        a.cbc_decrypt_with_iv(&mut iv, &mut data[..48]).unwrap();
        a.cbc_decrypt_with_iv(&mut iv, &mut data[48..]).unwrap();
        assert_eq!(data, plain);
        assert_eq!(iv, cipher[48..]);
    }
    #[test]
    fn rejected_partial_cbc_blocks_preserve_both_iv_and_bytes() {
        let a = Aes128::new(&[1; 16]);
        let mut iv = [2; 16];
        let mut bytes = [3; 17];
        assert_eq!(
            a.cbc_encrypt_with_iv(&mut iv, &mut bytes),
            Err(BlockLengthError)
        );
        assert_eq!(iv, [2; 16]);
        assert_eq!(bytes, [3; 17]);
        assert_eq!(
            a.cbc_decrypt_with_iv(&mut iv, &mut bytes),
            Err(BlockLengthError)
        );
        assert_eq!(iv, [2; 16]);
        assert_eq!(bytes, [3; 17]);
    }
}
