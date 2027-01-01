// Synthetic executables only; no game bytes belong in test sources.
pub const BASE: u32 = 0x10000;
pub const ENTRY: u32 = 0x11000;

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

pub fn executable(code: &[u8], imports: &[u32]) -> Vec<u8> {
    let mut bytes = vec![0; 0x1100];
    bytes[..4].copy_from_slice(b"XBEH");
    for (offset, value) in [
        (0x104, BASE),
        (0x108, 0x1000),
        (0x10c, 0x2000),
        (0x110, 0x178),
        (0x11c, 1),
        (0x120, BASE + 0x200),
        (0x128, ENTRY ^ 0xa8fc57ab),
        (0x130, 0x10000),
        (0x158, (ENTRY + 0x80) ^ 0x5b6d40b6),
        (0x200, 7),
        (0x204, ENTRY),
        (0x208, 4096),
        (0x20c, 0x1000),
        (0x210, 0x100),
        (0x214, BASE + 0x300),
        // A one-page section has the same WORD endpoint counter twice.
        (0x21c, BASE + 0x400),
        (0x220, BASE + 0x400),
    ] {
        put(&mut bytes, offset, value);
    }
    bytes[0x300..0x306].copy_from_slice(b".text\0");
    bytes[0x1000..0x1000 + code.len()].copy_from_slice(code);
    for (i, ordinal) in imports.iter().enumerate() {
        put(&mut bytes, 0x1080 + i * 4, 0x80000000 | ordinal);
    }
    bytes
}
