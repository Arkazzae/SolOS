//! PSP packed ELF relocations. The input stays untouched and no guest memory
//! is written until the resulting fixed-address ELF passes the normal loader.
//!
//! Format references: PSPSDK tools/elftypes.h and tools/psp-prxgen.c; relocation
//! field meanings cross-checked against PPSSPP Core/ELF/ElfReader.cpp.

use super::{LoadError, half, range, word};
use std::collections::BTreeMap;

const RELOC: u32 = 0x7000_00a0;
const RELOC2: u32 = 0x7000_00a1;

#[derive(Clone, Copy)]
struct Segment {
    header: usize,
    offset: usize,
    address: u32,
    file_size: usize,
    memory_size: u32,
}

#[derive(Clone, Copy)]
struct Relocation {
    offset: usize,
    info: u32,
    original: u32,
    base: u32,
}

pub(super) fn relocate(bytes: &[u8], base: u32) -> Result<Vec<u8>, LoadError> {
    if bytes.len() < 52
        || &bytes[..7] != b"\x7fELF\x01\x01\x01"
        || half(bytes, 18) != 8
        || half(bytes, 40) != 52
        || word(bytes, 20) != 1
    {
        return Err(LoadError::Invalid("invalid ELF32/MIPS PRX header"));
    }
    if base & 3 != 0 {
        return Err(LoadError::Invalid("PRX base is not instruction-aligned"));
    }
    let phoff = word(bytes, 28) as usize;
    let phnum = half(bytes, 44) as usize;
    let shoff = word(bytes, 32) as usize;
    let shnum = half(bytes, 48) as usize;
    if phnum == 0 || phnum == 0xffff || phoff < 52 || half(bytes, 42) != 32 {
        return Err(LoadError::Invalid("invalid PRX program headers"));
    }
    range(bytes, phoff, phnum * 32)?;
    if shnum != 0 {
        if shoff < 52 || half(bytes, 46) != 40 {
            return Err(LoadError::Invalid("invalid PRX section headers"));
        }
        range(bytes, shoff, shnum * 40)?;
    }
    let mut segments = vec![None; phnum];
    let mut tables = Vec::new();
    let mut compressed_tables = Vec::new();
    let mut relocation_headers = Vec::new();
    for (index, slot) in segments.iter_mut().enumerate() {
        let header = phoff + index * 32;
        let kind = word(bytes, header);
        let offset = word(bytes, header + 4) as usize;
        let size = word(bytes, header + 16) as usize;
        if kind == 1 || kind == RELOC || kind == RELOC2 {
            range(bytes, offset, size)?;
        }
        match kind {
            1 => {
                let address = base
                    .checked_add(word(bytes, header + 8))
                    .ok_or(LoadError::Invalid("PRX segment address overflows"))?;
                let memory_size = word(bytes, header + 20);
                if size > memory_size as usize || address.checked_add(memory_size).is_none() {
                    return Err(LoadError::Invalid("invalid PRX segment size"));
                }
                *slot = Some(Segment {
                    header,
                    offset,
                    address,
                    file_size: size,
                    memory_size,
                });
            }
            RELOC => {
                tables.push((offset, size));
                relocation_headers.push(header);
            }
            RELOC2 => {
                compressed_tables.push((offset, size, index));
                relocation_headers.push(header);
            }
            _ => (),
        }
    }
    // Program relocation segments cover the same records as section headers;
    // use sections only when no relocation program segment was supplied.
    let use_sections = tables.is_empty() && compressed_tables.is_empty();
    let mut relocation_sections = Vec::new();
    for index in 0..shnum {
        let header = shoff + index * 40;
        let kind = word(bytes, header + 4);
        if kind == RELOC || kind == RELOC2 {
            let offset = word(bytes, header + 16) as usize;
            let size = word(bytes, header + 20) as usize;
            range(bytes, offset, size)?;
            if use_sections {
                if kind == RELOC2 {
                    compressed_tables.push((offset, size, phnum));
                } else {
                    tables.push((offset, size));
                }
            }
            relocation_sections.push(header);
        }
    }
    let mut records = Vec::new();
    let mut covered = Vec::new();
    for (offset, size) in tables {
        if size % 8 != 0 {
            return Err(LoadError::Invalid("truncated PRX relocation table"));
        }
        if covered
            .iter()
            .any(|&(previous, length)| offset < previous + length && previous < offset + size)
        {
            return Err(LoadError::Invalid("overlapping PRX relocation tables"));
        }
        covered.push((offset, size));
        for at in (offset..offset + size).step_by(8) {
            let relative_offset = word(bytes, at) as usize;
            let info = word(bytes, at + 4);
            let kind = info & 0xff;
            if kind == 0 {
                continue;
            }
            if !matches!(kind, 1 | 2 | 4 | 5 | 6 | 7) || info >> 24 != 0 {
                return Err(LoadError::Unsupported("PRX relocation type"));
            }
            let target = segment(&segments, ((info >> 8) & 0xff) as usize)?;
            let reference = segment(&segments, ((info >> 16) & 0xff) as usize)?;
            if relative_offset
                .checked_add(4)
                .is_none_or(|end| end > target.file_size)
                || (kind != 2 && (target.address as usize + relative_offset) & 3 != 0)
            {
                return Err(LoadError::Invalid(
                    "PRX relocation target is outside file-backed segment",
                ));
            }
            let file_offset = target.offset + relative_offset;
            records.push(Relocation {
                offset: file_offset,
                info,
                original: word(bytes, file_offset),
                base: reference.address,
            });
        }
    }
    let mut output = bytes.to_vec();
    let mut pending = BTreeMap::<u32, Vec<(usize, u32, u32)>>::new();
    for record in records {
        let kind = record.info & 0xff;
        let opcode = record.original;
        let value = match kind {
            1 | 6 => {
                if kind == 6
                    && let Some(highs) = pending.remove(&(record.info >> 8))
                {
                    for (offset, high_opcode, reference) in highs {
                        let value = ((high_opcode & 0xffff) << 16)
                            .wrapping_add(opcode as i16 as i32 as u32)
                            .wrapping_add(reference);
                        put(
                            &mut output,
                            offset,
                            (high_opcode & 0xffff_0000) | (value.wrapping_add(0x8000) >> 16),
                        );
                    }
                }
                (opcode & 0xffff_0000) | (opcode.wrapping_add(record.base) & 0xffff)
            }
            2 => opcode.wrapping_add(record.base),
            4 => (opcode & 0xfc00_0000) | ((opcode.wrapping_add(record.base >> 2)) & 0x03ff_ffff),
            5 => {
                pending.entry(record.info >> 8).or_default().push((
                    record.offset,
                    opcode,
                    record.base,
                ));
                continue;
            }
            7 => opcode, // Already relative to the module's GP, which also relocates.
            _ => unreachable!(),
        };
        put(&mut output, record.offset, value);
    }
    if !pending.is_empty() {
        return Err(LoadError::Invalid(
            "PRX HI16 relocation has no matching LO16",
        ));
    }
    for (offset, size, segment_index) in compressed_tables {
        if covered
            .iter()
            .any(|&(previous, length)| offset < previous + length && previous < offset + size)
        {
            return Err(LoadError::Invalid("overlapping PRX relocation tables"));
        }
        covered.push((offset, size));
        compressed_relocations(
            &mut output,
            &segments,
            &bytes[offset..offset + size],
            segment_index,
        )?;
    }
    // Zero may be either a real module_start at relative address zero or a
    // library with no initializer. Preserve both sentinels until the ELF
    // metadata parser can distinguish those cases from the actual exports.
    let declared_entry = word(bytes, 24);
    let entry = if matches!(declared_entry, 0 | u32::MAX) {
        declared_entry
    } else {
        base.checked_add(declared_entry)
            .ok_or(LoadError::Invalid("PRX entry overflows"))?
    };
    output[16..18].copy_from_slice(&2u16.to_le_bytes());
    put(&mut output, 24, entry);
    for segment in segments.into_iter().flatten() {
        put(&mut output, segment.header + 8, segment.address);
        // The normal loader validates occupied guest memory including BSS.
        debug_assert!(segment.file_size <= segment.memory_size as usize);
    }
    for header in relocation_headers {
        put(&mut output, header, 0);
    }
    for index in 0..shnum {
        let header = shoff + index * 40;
        if word(bytes, header + 8) & 2 != 0 {
            let address = base
                .checked_add(word(bytes, header + 12))
                .ok_or(LoadError::Invalid("PRX section address overflows"))?;
            put(&mut output, header + 12, address);
        }
    }
    for header in relocation_sections {
        put(&mut output, header + 4, 0);
        put(&mut output, header + 20, 0);
    }
    Ok(output)
}

fn compressed_relocations(
    output: &mut [u8],
    segments: &[Option<Segment>],
    stream: &[u8],
    index: usize,
) -> Result<(), LoadError> {
    let mut cursor = 0;
    let header = take(stream, &mut cursor, 4)?;
    let flags_bits = u32::from(header[2]);
    let type_bits = u32::from(header[3]);
    let segment_bits = usize::BITS - index.saturating_sub(1).leading_zeros();
    let segment_bits = segment_bits.max(1);
    let fields = flags_bits + segment_bits + type_bits;
    if flags_bits == 0 || flags_bits > 8 || type_bits == 0 || type_bits > 8 || fields >= 16 {
        return Err(LoadError::Invalid(
            "invalid compressed PRX relocation bit widths",
        ));
    }
    let flags_size = *stream
        .get(cursor)
        .ok_or(LoadError::Invalid("missing PRX relocation flag table"))?
        as usize;
    if flags_size == 0 {
        return Err(LoadError::Invalid("empty PRX relocation flag table"));
    }
    let flags = take(stream, &mut cursor, flags_size)?;
    let types_size = *stream
        .get(cursor)
        .ok_or(LoadError::Invalid("missing PRX relocation type table"))?
        as usize;
    if types_size == 0 {
        return Err(LoadError::Invalid("empty PRX relocation type table"));
    }
    let types = take(stream, &mut cursor, types_size)?;
    let mut target_segment = 0;
    let mut target_offset = 0i64;
    let mut low = 0i32;
    let mut previous_type = None;
    while cursor < stream.len() {
        let command = u16::from_le_bytes(take(stream, &mut cursor, 2)?.try_into().unwrap());
        let flag_index = u32::from(command) & ((1 << flags_bits) - 1);
        let flag = *flags.get(flag_index as usize).ok_or(LoadError::Invalid(
            "compressed PRX flag index is outside table",
        ))?;
        let selected = ((u32::from(command) >> flags_bits) & ((1 << segment_bits) - 1)) as usize;
        if flag & 1 == 0 {
            segment(segments, selected)?;
            target_segment = selected;
            target_offset = match flag & 6 {
                0 => i64::from(u32::from(command) >> (flags_bits + segment_bits)),
                4 => i64::from(u32::from_le_bytes(
                    take(stream, &mut cursor, 4)?.try_into().unwrap(),
                )),
                _ => return Err(LoadError::Invalid("invalid compressed PRX base encoding")),
            };
            continue;
        }
        let reference = segment(segments, selected)?.address;
        let kind_index =
            (u32::from(command) >> (flags_bits + segment_bits)) & ((1 << type_bits) - 1);
        let kind = *types.get(kind_index as usize).ok_or(LoadError::Invalid(
            "compressed PRX type index is outside table",
        ))?;
        let delta = i32::from(command as i16) >> fields;
        target_offset = match flag & 6 {
            0 => target_offset + i64::from(delta),
            2 => {
                let extra = u16::from_le_bytes(take(stream, &mut cursor, 2)?.try_into().unwrap());
                target_offset + i64::from((delta << 16) | i32::from(extra))
            }
            4 => i64::from(u32::from_le_bytes(
                take(stream, &mut cursor, 4)?.try_into().unwrap(),
            )),
            _ => return Err(LoadError::Invalid("invalid compressed PRX delta encoding")),
        };
        low = match flag & 0x38 {
            0 => 0,
            8 => {
                if previous_type == Some(4) {
                    low
                } else {
                    0
                }
            }
            0x10 => i32::from(i16::from_le_bytes(
                take(stream, &mut cursor, 2)?.try_into().unwrap(),
            )),
            _ => {
                return Err(LoadError::Invalid(
                    "invalid compressed PRX HI16 addend encoding",
                ));
            }
        };
        let target = segment(segments, target_segment)?;
        if target_offset < 0
            || target_offset + 4 > target.file_size as i64
            || (i64::from(target.address) + target_offset) & 3 != 0
        {
            return Err(LoadError::Invalid(
                "compressed PRX patch is outside file-backed segment",
            ));
        }
        let offset = target.offset + target_offset as usize;
        let opcode = word(output, offset);
        let value = match kind {
            0 => opcode,
            1 | 5 => (opcode & 0xffff_0000) | (opcode.wrapping_add(reference) & 0xffff),
            2 => opcode.wrapping_add(reference),
            3 | 6 | 7 => {
                let opcode = match kind {
                    6 => (opcode & 0x03ff_ffff) | 0x0800_0000,
                    7 => (opcode & 0x03ff_ffff) | 0x0c00_0000,
                    _ => opcode,
                };
                (opcode & 0xfc00_0000) | (opcode.wrapping_add(reference >> 2) & 0x03ff_ffff)
            }
            4 => {
                let address = (opcode << 16)
                    .wrapping_add(low as u32)
                    .wrapping_add(reference);
                (opcode & 0xffff_0000) | (address.wrapping_add(0x8000) >> 16)
            }
            _ => {
                return Err(LoadError::Unsupported(
                    "compressed PRX relocation operation",
                ));
            }
        };
        put(output, offset, value);
        previous_type = Some(kind);
    }
    Ok(())
}

fn take<'a>(bytes: &'a [u8], cursor: &mut usize, size: usize) -> Result<&'a [u8], LoadError> {
    let end = cursor
        .checked_add(size)
        .ok_or(LoadError::Invalid("PRX relocation stream overflows"))?;
    let result = bytes
        .get(*cursor..end)
        .ok_or(LoadError::Invalid("truncated PRX relocation stream"))?;
    *cursor = end;
    Ok(result)
}

fn segment(segments: &[Option<Segment>], index: usize) -> Result<Segment, LoadError> {
    segments
        .get(index)
        .copied()
        .flatten()
        .ok_or(LoadError::Invalid(
            "PRX relocation references an unloaded segment",
        ))
}

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
