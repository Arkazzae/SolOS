//! Bounded gzip/DEFLATE decoding from RFC 1951 and RFC 1952. No host I/O.
use super::LoadError;

pub(super) fn decode(bytes: &[u8], expected: usize) -> Result<Vec<u8>, LoadError> {
    const MAX_MODULE: usize = 64 * 1024 * 1024;
    if expected > MAX_MODULE {
        return Err(LoadError::Invalid("gzip module exceeds output limit"));
    }
    if bytes.len() < 18 || bytes[..3] != [0x1f, 0x8b, 8] || bytes[3] & 0xe0 != 0 {
        return Err(LoadError::Invalid("invalid gzip module header"));
    }
    let flags = bytes[3];
    let mut cursor = 10usize;
    if flags & 4 != 0 {
        let value = bytes
            .get(cursor..cursor + 2)
            .ok_or(LoadError::Invalid("truncated gzip extra field"))?;
        cursor += 2 + usize::from(u16::from_le_bytes(value.try_into().unwrap()));
    }
    for flag in [8, 16] {
        if flags & flag != 0 {
            let tail = bytes
                .get(cursor..)
                .ok_or(LoadError::Invalid("truncated gzip string"))?;
            let length = tail
                .iter()
                .position(|&byte| byte == 0)
                .ok_or(LoadError::Invalid("unterminated gzip string"))?;
            cursor += length + 1;
        }
    }
    if flags & 2 != 0 {
        let stored = bytes
            .get(cursor..cursor + 2)
            .ok_or(LoadError::Invalid("truncated gzip header CRC"))?;
        if crc32(&bytes[..cursor]) as u16 != u16::from_le_bytes(stored.try_into().unwrap()) {
            return Err(LoadError::Invalid("gzip header CRC mismatch"));
        }
        cursor += 2;
    }
    let payload = bytes
        .get(cursor..)
        .ok_or(LoadError::Invalid("truncated gzip payload"))?;
    let (output, consumed) = inflate(payload, expected)?;
    let trailer = payload
        .get(consumed..consumed + 8)
        .ok_or(LoadError::Invalid("truncated gzip trailer"))?;
    if consumed + 8 != payload.len() {
        return Err(LoadError::Unsupported(
            "multiple gzip members or trailing module bytes",
        ));
    }
    if u32::from_le_bytes(trailer[..4].try_into().unwrap()) != crc32(&output)
        || u32::from_le_bytes(trailer[4..].try_into().unwrap()) as usize != output.len()
        || output.len() != expected
    {
        return Err(LoadError::Invalid(
            "gzip payload CRC or uncompressed size mismatch",
        ));
    }
    Ok(output)
}

struct Bits<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl Bits<'_> {
    fn read(&mut self, count: usize) -> Result<u32, LoadError> {
        let mut value = 0;
        for shift in 0..count {
            let byte = *self
                .bytes
                .get(self.offset / 8)
                .ok_or(LoadError::Invalid("truncated DEFLATE bitstream"))?;
            value |= u32::from((byte >> (self.offset % 8)) & 1) << shift;
            self.offset += 1;
        }
        Ok(value)
    }
    fn align(&mut self) {
        self.offset = self.offset.div_ceil(8) * 8;
    }
}

struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}
impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, LoadError> {
        let mut counts = [0u16; 16];
        for &length in lengths {
            if length > 15 {
                return Err(LoadError::Invalid("DEFLATE Huffman code is too long"));
            }
            counts[length as usize] += 1;
        }
        counts[0] = 0;
        let mut free = 1i32;
        for &count in &counts[1..] {
            free = free * 2 - i32::from(count);
            if free < 0 {
                return Err(LoadError::Invalid("oversubscribed DEFLATE Huffman tree"));
            }
        }
        let mut offsets = [0usize; 16];
        for length in 1..15 {
            offsets[length + 1] = offsets[length] + counts[length] as usize;
        }
        let mut symbols =
            vec![0; lengths.len() - lengths.iter().filter(|&&length| length == 0).count()];
        for (symbol, &length) in lengths.iter().enumerate() {
            if length != 0 {
                let slot = &mut offsets[length as usize];
                symbols[*slot] = symbol as u16;
                *slot += 1;
            }
        }
        Ok(Self { counts, symbols })
    }
    fn symbol(&self, bits: &mut Bits<'_>) -> Result<u16, LoadError> {
        let mut code = 0u32;
        let mut first = 0u32;
        let mut start = 0usize;
        for length in 1..=15 {
            code = (code << 1) | bits.read(1)?;
            let count = u32::from(self.counts[length]);
            if code >= first && code - first < count {
                return Ok(self.symbols[start + (code - first) as usize]);
            }
            start += count as usize;
            first = (first + count) << 1;
        }
        Err(LoadError::Invalid("invalid DEFLATE Huffman code"))
    }
}

fn inflate(bytes: &[u8], limit: usize) -> Result<(Vec<u8>, usize), LoadError> {
    let mut bits = Bits { bytes, offset: 0 };
    let mut output = Vec::with_capacity(limit.min(1024 * 1024));
    loop {
        let last = bits.read(1)? != 0;
        let kind = bits.read(2)?;
        match kind {
            0 => {
                bits.align();
                let size = bits.read(16)? as usize;
                let inverse = bits.read(16)? as usize;
                if size ^ inverse != 0xffff {
                    return Err(LoadError::Invalid("DEFLATE stored block length mismatch"));
                }
                if output.len() + size > limit {
                    return Err(LoadError::Invalid("DEFLATE output exceeds module size"));
                }
                let start = bits.offset / 8;
                let block = bytes
                    .get(start..start + size)
                    .ok_or(LoadError::Invalid("truncated DEFLATE stored block"))?;
                output.extend_from_slice(block);
                bits.offset += size * 8;
            }
            1 | 2 => {
                let (literal, distance) = if kind == 1 {
                    let mut lengths = [8u8; 288];
                    lengths[144..256].fill(9);
                    lengths[256..280].fill(7);
                    (Huffman::new(&lengths)?, Huffman::new(&[5; 32])?)
                } else {
                    dynamic_trees(&mut bits)?
                };
                compressed_block(&mut bits, &literal, &distance, &mut output, limit)?;
            }
            _ => return Err(LoadError::Invalid("reserved DEFLATE block type")),
        }
        if last {
            return Ok((output, bits.offset.div_ceil(8)));
        }
    }
}

fn dynamic_trees(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman), LoadError> {
    let literals = bits.read(5)? as usize + 257;
    let distances = bits.read(5)? as usize + 1;
    let code_count = bits.read(4)? as usize + 4;
    if literals > 286 {
        return Err(LoadError::Invalid("invalid DEFLATE literal alphabet size"));
    }
    let order = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let mut code_lengths = [0; 19];
    for &slot in &order[..code_count] {
        code_lengths[slot] = bits.read(3)? as u8;
    }
    let codes = Huffman::new(&code_lengths)?;
    let mut lengths = Vec::<u8>::with_capacity(literals + distances);
    while lengths.len() < literals + distances {
        let (value, count) = match codes.symbol(bits)? {
            length @ 0..=15 => (length as u8, 1),
            16 => (
                *lengths
                    .last()
                    .ok_or(LoadError::Invalid("DEFLATE repeat has no preceding length"))?,
                bits.read(2)? as usize + 3,
            ),
            17 => (0, bits.read(3)? as usize + 3),
            18 => (0, bits.read(7)? as usize + 11),
            _ => unreachable!(),
        };
        if lengths.len() + count > literals + distances {
            return Err(LoadError::Invalid(
                "DEFLATE code-length repeat overruns table",
            ));
        }
        lengths.resize(lengths.len() + count, value);
    }
    if lengths[256] == 0 {
        return Err(LoadError::Invalid("DEFLATE literal tree has no end marker"));
    }
    Ok((
        Huffman::new(&lengths[..literals])?,
        Huffman::new(&lengths[literals..])?,
    ))
}

fn compressed_block(
    bits: &mut Bits<'_>,
    literals: &Huffman,
    distances: &Huffman,
    output: &mut Vec<u8>,
    limit: usize,
) -> Result<(), LoadError> {
    const LENGTHS: [usize; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const EXTRA_LENGTH: [usize; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DISTANCES: [usize; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const EXTRA_DISTANCE: [usize; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    loop {
        match literals.symbol(bits)? {
            value @ 0..=255 => {
                if output.len() == limit {
                    return Err(LoadError::Invalid("DEFLATE output exceeds module size"));
                }
                output.push(value as u8);
            }
            256 => return Ok(()),
            length @ 257..=285 => {
                let slot = length as usize - 257;
                let size = LENGTHS[slot] + bits.read(EXTRA_LENGTH[slot])? as usize;
                let distance = distances.symbol(bits)? as usize;
                if distance >= 30 {
                    return Err(LoadError::Invalid("reserved DEFLATE distance code"));
                }
                let distance = DISTANCES[distance] + bits.read(EXTRA_DISTANCE[distance])? as usize;
                if distance > output.len() || output.len() + size > limit {
                    return Err(LoadError::Invalid(
                        "invalid DEFLATE back-reference or output size",
                    ));
                }
                for _ in 0..size {
                    output.push(output[output.len() - distance]);
                }
            }
            _ => return Err(LoadError::Invalid("reserved DEFLATE length code")),
        }
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut value = u32::MAX;
    for &byte in bytes {
        value ^= u32::from(byte);
        for _ in 0..8 {
            value = (value >> 1) ^ if value & 1 != 0 { 0xedb8_8320 } else { 0 };
        }
    }
    !value
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hex(text: &str) -> Vec<u8> {
        text.as_bytes()
            .chunks_exact(2)
            .map(|bytes| u8::from_str_radix(std::str::from_utf8(bytes).unwrap(), 16).unwrap())
            .collect()
    }
    fn stored() -> Vec<u8> {
        hex(
            "1f8b08000000000000ff011900e6ff50535020686f6d656272657720677a69702073616d706c65003d80455619000000",
        )
    }
    #[test]
    fn decodes_independent_zlib_vectors_for_all_block_types() {
        let cases = [
            (stored(), b"PSP homebrew gzip sample\0".to_vec()),
            (
                hex(
                    "1f8b0800000000000213cb48cdc9c95728282e50c818658db24659a3ac51d6286b9435ca1a658db24659a3ac51d6286b9435ca1a658db24659a3ac51d6286b9435ca1a658db24659a3ac51d6286b9435ca1a658db24659a3ac51d6286bc8b200149c40f010270000",
                ),
                b"hello psp ".repeat(1000),
            ),
            (
                hex(
                    "1f8b08000000000002ffedc6c90900200c00b055ba8ac72a828f8205f707e710f20864afcc13752bb6999999999999999999999999999999999999d9b76b7d4c801f3c7629c90ac02b0000",
                ),
                [b"hello psp ".repeat(1000), b"ABCD".repeat(300)].concat(),
            ),
        ];
        for (compressed, plain) in cases {
            assert_eq!(decode(&compressed, plain.len()).unwrap(), plain);
        }
        assert!(
            decode(&hex("1f8b080000000000020303000000000000000000"), 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }
    #[test]
    fn validates_optional_headers_and_header_crc() {
        let basic = stored();
        let mut bytes = basic[..10].to_vec();
        bytes[3] = 0x1e;
        bytes.extend_from_slice(b"\x03\0abcmod.prx\0comment\0");
        bytes.extend_from_slice(&(crc32(&bytes) as u16).to_le_bytes());
        let header_crc = bytes.len() - 2;
        bytes.extend_from_slice(&basic[10..]);
        assert_eq!(decode(&bytes, 25).unwrap(), b"PSP homebrew gzip sample\0");
        bytes[header_crc] ^= 1;
        assert!(decode(&bytes, 25).is_err());
    }
    #[test]
    fn rejects_truncation_corruption_trailing_members_and_output_overflow() {
        let bytes = stored();
        for length in 0..bytes.len() {
            assert!(decode(&bytes[..length], 25).is_err());
        }
        assert!(decode(&bytes, 24).is_err());
        assert!(decode(&bytes, 64 * 1024 * 1024 + 1).is_err());
        for offset in [3, 13, bytes.len() - 8, bytes.len() - 4] {
            let mut bad = bytes.clone();
            bad[offset] ^= 0x20;
            assert!(decode(&bad, 25).is_err());
        }
        assert!(decode(&[bytes.clone(), bytes].concat(), 25).is_err());
        assert!(Huffman::new(&[1, 1, 1]).is_err());
    }
}
