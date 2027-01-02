//! Plain 3DSX. Keep a relocated, page-aligned baseline for copy-on-write RAM.
//! BSS, including its final alignment padding, occupies no space in it.

pub const ENTRY: u32 = 0x0010_0000;
pub const PAGE: usize = 0x1000;
const LIMIT: usize = 0x0400_0000 - ENTRY as usize;

pub struct Program {
    pub id: u32,
    pub data: Vec<u8>,
    pub code_end: u32,
    pub rw_start: u32,
    pub end: u32,
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap())
}

fn half(bytes: &[u8]) -> usize {
    u16::from_le_bytes(bytes[..2].try_into().unwrap()) as usize
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
    let (a, b) = input.split_at_checked(n).ok_or("truncated 3DSX")?;
    *input = b;
    Ok(a)
}

impl Program {
    pub fn parse(image: &[u8]) -> Result<Self, String> {
        if image.len() < 32 || !image.starts_with(b"3DSX") {
            return Err("expected a plain .3dsx homebrew executable".into());
        }
        let header = half(&image[4..]);
        let rel = half(&image[6..]);
        if header < 32
            || rel < 8
            || !rel.is_multiple_of(4)
            || word(&image[8..]) != 0
            || word(&image[12..]) != 0
        {
            return Err("unsupported 3DSX header".into());
        }
        let mut input = image;
        take(&mut input, header)?;
        let tables = take(&mut input, 3 * rel)?;
        let [text, ro, data, bss] = std::array::from_fn(|i| word(&image[16 + i * 4..]) as usize);
        if text < 4 || data < bss || [text, ro, data].iter().any(|&n| n > LIMIT) {
            return Err("invalid 3DSX segment sizes".into());
        }
        let starts = [
            0,
            text.next_multiple_of(PAGE),
            text.next_multiple_of(PAGE) + ro.next_multiple_of(PAGE),
        ];
        let total = starts[2] + data.next_multiple_of(PAGE);
        if total > LIMIT {
            return Err("3DSX exceeds the application address space".into());
        }
        let sizes = [text, ro, data - bss];
        let payload = take(&mut input, sizes.iter().sum())?;
        let mut bytes = vec![0; starts[2] + sizes[2].next_multiple_of(PAGE)];
        let mut offset = 0;
        for (i, &start) in starts.iter().enumerate() {
            bytes[start..start + sizes[i]].copy_from_slice(&payload[offset..offset + sizes[i]]);
            offset += sizes[i];
            // Each relocation kind starts at the beginning of its segment.
            for (kind, count) in tables[i * rel..(i + 1) * rel].chunks_exact(4).enumerate() {
                let size = (word(count) as usize)
                    .checked_mul(4)
                    .ok_or("invalid relocation count")?;
                let entries = take(&mut input, size)?;
                if kind > 1 {
                    continue;
                }
                let mut pos = start;
                for entry in entries.chunks_exact(4) {
                    pos += 4 * half(entry);
                    let end = pos + 4 * half(&entry[2..]);
                    if end > start + sizes[i] {
                        return Err("3DSX relocation outside segment".into());
                    }
                    while pos < end {
                        let value = word(&bytes[pos..]);
                        let target = value & 0x0fff_ffff;
                        let patched = match (kind, value >> 28) {
                            (0, 0) => ENTRY + target,
                            (1, 0) => target.wrapping_sub(pos as u32),
                            (1, 1) => target.wrapping_sub(pos as u32) & 0x7fff_ffff,
                            _ => return Err("unsupported 3DSX relocation".into()),
                        };
                        bytes[pos..pos + 4].copy_from_slice(&patched.to_le_bytes());
                        pos += 4;
                    }
                }
            }
        }
        // A libctru _prm block requests the homebrew loader's launch parameters.
        // No preopened services and no arguments. Leave the launcher's flag
        // word untouched. Applications can obtain sessions from srv: directly.
        if text >= 32 && &bytes[4..8] == b"_prm" {
            for (i, v) in [0u32, 0xffff_ffff, 32 << 20, 16 << 20, 0]
                .into_iter()
                .enumerate()
            {
                bytes[8 + i * 4..12 + i * 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        Ok(Self {
            id: crc32fast::hash(image),
            code_end: ENTRY + starts[1] as u32,
            rw_start: ENTRY + starts[2] as u32,
            end: ENTRY + total as u32,
            data: bytes,
        })
    }
}
