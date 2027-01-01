//! A versioned, checksummed envelope. Each core owns its eight-byte format
//! tag and bumps it when the serialized layout changes. Host resources such
//! as open discs must be reattached by the caller after decoding succeeds.
use bincode::Options;
use serde::{Serialize, de::DeserializeOwned};

pub use crc32fast::hash as checksum;

const MAX_BYTES: usize = 256 << 20;

fn codec() -> impl Options {
    bincode::DefaultOptions::new()
        .with_fixint_encoding()
        .reject_trailing_bytes()
}

/// Serialize directly into the output buffer, avoiding a second copy of RAM.
pub fn encode(tag: &[u8; 8], value: &impl Serialize) -> Vec<u8> {
    let mut out = tag.to_vec();
    if codec().serialize_into(&mut out, value).is_err() || out.len() > MAX_BYTES - 4 {
        return Vec::new();
    }
    out.extend_from_slice(&crc32fast::hash(&out).to_le_bytes());
    out
}

pub fn decode<T: DeserializeOwned>(tag: &[u8; 8], data: &[u8]) -> Result<T, String> {
    if !(12..=MAX_BYTES).contains(&data.len()) || !data.starts_with(tag) {
        return Err("unsupported snapshot format or size".into());
    }
    let (body, checksum) = data.split_at(data.len() - 4);
    if checksum != crc32fast::hash(body).to_le_bytes() {
        return Err("snapshot checksum mismatch".into());
    }
    codec()
        .with_limit(MAX_BYTES as u64)
        .deserialize(&body[8..])
        .map_err(|e| format!("invalid snapshot: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_tag_checksum_and_complete_payload() {
        const TAG: &[u8; 8] = b"SOLtest1";
        let mut data = encode(TAG, &vec![0u32, 1, 123456]);
        assert_eq!(decode::<Vec<u32>>(TAG, &data).unwrap(), [0, 1, 123456]);
        assert!(decode::<u32>(TAG, &data).is_err());
        assert!(decode::<Vec<u32>>(b"SOLtest2", &data).is_err());
        assert!(decode::<Vec<u32>>(TAG, &data[..7]).is_err());
        data[16] ^= 1;
        assert!(decode::<Vec<u32>>(TAG, &data).is_err());
    }
}

/// Transfer large byte buffers as a single slice. The decoder borrows from
/// the checked payload before allocating the destination memory.
pub mod bytes {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(data: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(data)
    }

    pub fn deserialize<'de, D, T>(d: D) -> Result<T, D::Error>
    where
        D: Deserializer<'de>,
        T: From<Vec<u8>>,
    {
        Ok(<&[u8]>::deserialize(d)?.to_vec().into())
    }
}
