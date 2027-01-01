//! Savedata SIZES and LIST use metadata only: no encryption or save mutation.
//! Layout: pspsdk/src/utility/psputility_savedata.h.
//! Hardware allocation and wildcard examples:
//! https://github.com/hrydgard/pspautotests/blob/master/tests/utility/savedata/sizes.expected
//! https://github.com/hrydgard/pspautotests/blob/master/tests/utility/savedata/idlist.expected
use super::{FileSystem, Memory, NOT_FOUND, Request, SavedataError, component, word};
const CLUSTER: u64 = 32768; // Same card geometry as Io's Memory Stick devctl.
const LIMIT: usize = 4096;
const SIZES_BAD: u32 = 0x8011_03c8;
const LIST_BAD: u32 = 0x8011_0328;

pub(super) fn pattern(bytes: &[u8]) -> Result<String, u32> {
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    if !bytes[..len]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'*' | b'?'))
    {
        return Err(super::INVALID_SIZE);
    }
    Ok(String::from_utf8(bytes[..len].to_vec()).unwrap())
}
fn valid(memory: &Memory, address: u32, size: usize) -> bool {
    address != 0 && address & 3 == 0 && memory.check_range(address, size).is_ok()
}
fn set_word(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn space(bytes: u64, up: bool) -> [u8; 8] {
    let mut value = bytes;
    let mut unit = 0;
    while value >= 1024 && unit < 3 {
        value = if up {
            value.div_ceil(1024)
        } else {
            value / 1024
        };
        unit += 1;
    }
    let text = format!("{value} {}", ["B", "KB", "MB", "GB"][unit]);
    let mut out = [0; 8];
    let len = text.len().min(7);
    out[..len].copy_from_slice(&text.as_bytes()[..len]);
    out
}
fn used(clusters: u64) -> Option<[u8; 28]> {
    let bytes = clusters.checked_mul(CLUSTER)?;
    let kb = u32::try_from(bytes / 1024).ok()?;
    let mut out = [0; 28];
    set_word(&mut out, 0, u32::try_from(clusters).ok()?);
    set_word(&mut out, 4, kb);
    out[8..16].copy_from_slice(&space(bytes, true));
    set_word(&mut out, 16, kb);
    out[20..28].copy_from_slice(&space(bytes, true));
    Some(out)
}
fn fs_error(code: u32, sizes: bool) -> Result<u32, SavedataError> {
    if code == super::NOT_SUPPORTED {
        Err(SavedataError::Unsupported(
            "filesystem lacks savedata query metadata",
        ))
    } else {
        Ok(match code {
            crate::io::NO_DEVICE => {
                if sizes {
                    0x8011_03c1
                } else {
                    0x8011_0321
                }
            }
            _ => {
                if sizes {
                    0x8011_03c5
                } else {
                    0x8011_0325
                }
            }
        })
    }
}
pub(super) fn invoke(
    request: &Request,
    memory: &mut Memory,
    fs: &mut dyn FileSystem,
) -> Result<u32, SavedataError> {
    match request.mode {
        8 => sizes(request, memory, fs),
        12 => files(request, memory, fs),
        _ => list(request, memory, fs),
    }
}

const RW_DATA_BROKEN: u32 = 0x8011_0326;
const RW_NO_DATA: u32 = 0x8011_0327;
const RW_BAD_PARAMS: u32 = 0x8011_0328;
/// A file list entry: st_mode, a word, st_size (u64), three 16-byte dates, a 16-byte name.
const ENTRY: usize = 80;
const SYSTEM_FILES: [&str; 5] = ["PARAM.SFO", "ICON0.PNG", "ICON1.PMF", "PIC1.PNG", "SND0.AT3"];

/// FILES: a save's files in three lists, secure ones (named in PARAM.SFO's file list), normal ones and
/// the system ones, each up to the game's maximum, with the PSP's st_mode and their sizes (a secure file of
/// an encrypted save without its 16 bytes of hash). Directories and names with lower case letters are not
/// listed. As PPSSPP's SavedataParam::GetFilesList, which has no file dates here: they stay zero.
fn files(r: &Request, memory: &mut Memory, fs: &mut dyn FileSystem) -> Result<u32, SavedataError> {
    if !valid(memory, r.file_list, 36) {
        return Ok(RW_BAD_PARAMS);
    }
    let info = memory.read_copy(r.file_list, 36)?;
    let maximum = [word(&info, 0), word(&info, 4), word(&info, 8)];
    let lists = [word(&info, 24), word(&info, 28), word(&info, 32)];
    for (group, limit) in [99, 8192, 5].into_iter().enumerate() {
        if lists[group] != 0
            && (maximum[group] > limit || !valid(memory, lists[group], maximum[group] as usize * ENTRY))
        {
            return Ok(RW_BAD_PARAMS);
        }
    }
    let directory = r.directory(&r.slot);
    let mut entries = match fs.list(&directory) {
        Ok(entries) => entries,
        Err(NOT_FOUND) => return Ok(RW_NO_DATA),
        Err(e) => return fs_error(e, false),
    };
    if entries.len() > LIMIT {
        return Err(SavedataError::Unsupported("savedata directory exceeds query limit"));
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    if !entries.iter().any(|e| e.name == "PARAM.SFO" && !e.info.is_directory) {
        return Ok(RW_DATA_BROKEN);
    }
    let sfo = match super::read_file(fs, &format!("{directory}/PARAM.SFO"), super::MAX_SFO) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(RW_DATA_BROKEN),
    };
    let (secure, encrypted) = match super::sfo::crypto_fields(&sfo) {
        Ok(fields) => (fields.files.into_iter().map(|(name, _)| name).collect::<Vec<_>>(), fields.params[0] != 0),
        Err(_) => (Vec::new(), false),
    };
    let mut counts = [0u32; 3];
    for entry in entries.iter().filter(|e| !e.info.is_directory && !e.name.bytes().any(|b| b.is_ascii_lowercase())) {
        let group = if SYSTEM_FILES.contains(&entry.name.as_str()) {
            2
        } else if secure.contains(&entry.name) {
            0
        } else {
            1
        };
        if lists[group] == 0 || counts[group] >= maximum[group] {
            continue;
        }
        let size = if group == 0 && encrypted { entry.info.size.saturating_sub(16) } else { entry.info.size };
        let mut record = [0u8; ENTRY];
        set_word(&mut record, 0, 0x21ff);
        record[8..16].copy_from_slice(&size.to_le_bytes());
        let name = entry.name.as_bytes();
        record[64..64 + name.len().min(16)].copy_from_slice(&name[..name.len().min(16)]);
        memory.load(lists[group] + counts[group] * ENTRY as u32, &record)?;
        counts[group] += 1;
    }
    for (group, count) in counts.into_iter().enumerate() {
        memory.write_u32(r.file_list + 12 + group as u32 * 4, count)?;
    }
    memory.write_u32(r.address + 52, 1021)?;
    Ok(0)
}
fn sizes(r: &Request, memory: &mut Memory, fs: &mut dyn FileSystem) -> Result<u32, SavedataError> {
    if r.size < 1500
        || [(r.ms_free, 20), (r.ms_data, 64), (r.utility_data, 28)]
            .iter()
            .any(|&(p, n)| p != 0 && !valid(memory, p, n))
    {
        return Ok(SIZES_BAD);
    }
    // Read all input and validate all outputs before querying or writing anything.
    let existing = if r.ms_data != 0 {
        let input = memory.read_copy(r.ms_data, 64)?;
        let game = match component(&input[..13], false, false) {
            Ok(v) => v,
            Err(_) => return Ok(SIZES_BAD),
        };
        let slot = if &input[16..19] == b"<>\0" {
            String::new()
        } else {
            match component(&input[16..36], true, false) {
                Ok(v) => v,
                Err(_) => return Ok(SIZES_BAD),
            }
        };
        Some(format!("ms0:/PSP/SAVEDATA/{game}{slot}"))
    } else {
        None
    };
    let mut outputs = Vec::new();
    if r.ms_free != 0 {
        let (free, total) = match fs.free_space("ms0:/") {
            Ok(v) => v,
            Err(e) => return fs_error(e, true),
        };
        if free > total || free / 1024 > u32::MAX as u64 {
            return Ok(SIZES_BAD);
        }
        let mut out = [0; 20];
        set_word(&mut out, 0, CLUSTER as u32);
        set_word(&mut out, 4, (free / CLUSTER) as u32);
        set_word(&mut out, 8, (free / 1024) as u32);
        out[12..20].copy_from_slice(&space(free, false));
        outputs.push((r.ms_free, out.to_vec()));
    }
    let mut result = 0;
    if let Some(directory) = existing {
        let info = match fs.list(&directory) {
            Ok(entries) => {
                if entries.len() > LIMIT {
                    return Err(SavedataError::Unsupported(
                        "savedata directory exceeds query limit",
                    ));
                }
                let mut clusters = 1u64; // Directory itself, in addition to each file.
                for entry in entries {
                    if entry.info.is_directory {
                        return Err(SavedataError::Unsupported(
                            "nested savedata directory sizes",
                        ));
                    }
                    let Some(sum) = clusters.checked_add(entry.info.size.div_ceil(CLUSTER)) else {
                        return Ok(SIZES_BAD);
                    };
                    clusters = sum;
                }
                let Some(info) = used(clusters) else {
                    return Ok(SIZES_BAD);
                };
                info
            }
            Err(NOT_FOUND) => {
                result = 0x8011_03c7;
                [0; 28]
            }
            Err(e) => return fs_error(e, true),
        };
        outputs.push((r.ms_data + 36, info.to_vec()));
    }
    if r.utility_data != 0 {
        if r.data.size as usize > super::MAX_DATA
            || r.icons.iter().any(|b| b.size as usize > super::MAX_ICON)
        {
            return Ok(SIZES_BAD);
        }
        let mut clusters = 2; // New directory plus PARAM.SFO.
        if !r.filename.is_empty() {
            // Firmware encrypted files include a 16-byte header. This computes
            // their required space only; writing/decrypting them remains unsupported.
            clusters += (u64::from(r.data.size) + if r.secure { 16 } else { 0 }).div_ceil(CLUSTER);
        }
        for icon in &r.icons {
            clusters += u64::from(icon.size).div_ceil(CLUSTER);
        }
        let Some(info) = used(clusters) else {
            return Ok(SIZES_BAD);
        };
        outputs.push((r.utility_data, info.to_vec()));
    }
    for (address, bytes) in outputs {
        memory.load(address, &bytes)?;
    }
    Ok(result)
}
fn matches(name: &[u8], pattern: &[u8]) -> bool {
    let (mut n, mut p, mut star, mut retry) = (0, 0, None, 0);
    while n < name.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p].eq_ignore_ascii_case(&name[n])) {
            n += 1;
            p += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            p += 1;
            retry = n;
        } else if let Some(at) = star {
            retry += 1;
            n = retry;
            p = at + 1;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}
fn list(r: &Request, memory: &mut Memory, fs: &mut dyn FileSystem) -> Result<u32, SavedataError> {
    if r.size < 1536 || !valid(memory, r.id_list, 12) {
        return Ok(LIST_BAD);
    }
    let input = memory.read_copy(r.id_list, 12)?;
    let max = word(&input, 0) as usize;
    let entries = word(&input, 8);
    if max > LIMIT || (max != 0 && !valid(memory, entries, max * 72)) {
        return Ok(LIST_BAD);
    }
    let items = match fs.list("ms0:/PSP/SAVEDATA") {
        Ok(v) => v,
        Err(NOT_FOUND) => Vec::new(),
        Err(e) => return fs_error(e, false),
    };
    if items.len() > LIMIT {
        return Err(SavedataError::Unsupported(
            "savedata listing exceeds query limit",
        ));
    }
    let mut output = Vec::new();
    for item in items {
        if output.len() / 72 == max {
            break;
        }
        if !item.info.is_directory
            || !item
                .name
                .get(..r.game.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(&r.game))
        {
            continue;
        }
        let Some(slot) = item.name.get(r.game.len()..) else {
            continue;
        };
        if slot.len() > 20
            || component(slot.as_bytes(), true, false).is_err()
            || !matches(slot.as_bytes(), r.slot.as_bytes())
        {
            continue;
        }
        let mut entry = [0; 72];
        set_word(&mut entry, 0, 0x11ff);
        // FileSystem has no timestamp metadata. Unknown dates are zero, as in
        // the existing sceIoGetstat adapter; no host date is fabricated.
        entry[52..52 + slot.len()].copy_from_slice(slot.as_bytes());
        output.extend_from_slice(&entry);
    }
    if !output.is_empty() {
        memory.load(entries, &output)?;
    }
    memory.write_u32(r.id_list + 4, (output.len() / 72) as u32)?;
    Ok(0)
}
