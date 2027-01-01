//! Independent bounded PARAM.SFO reader/writer for explicitly unencrypted saves.
//! Layout: https://github.com/hrydgard/ppsspp/blob/master/Core/ELF/ParamSFO.cpp
use std::collections::BTreeMap;
const LIMIT: usize = 64 * 1024;
const FILE_LIST: usize = 99 * 32;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SfoError {
    Malformed(&'static str),
    Encrypted,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Metadata {
    #[serde(with = "serde_big_array::BigArray")]
    pub param: [u8; 1284],
    pub directory: String,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct CryptoFields {
    pub params_offset: usize,
    pub list_offset: usize,
    pub list_len: usize,
    #[serde(with = "serde_big_array::BigArray")]
    pub params: [u8; 128],
    pub files: Vec<(String, [u8; 16])>,
}
/// Retains the plain parser's strict bounds checks while exposing crypto fields
/// separately. The existing plain service continues rejecting encrypted files.
pub(crate) fn crypto_fields(bytes: &[u8]) -> Result<CryptoFields, SfoError> {
    match parse(bytes, "") {
        Ok(_) | Err(SfoError::Encrypted) => {}
        Err(e) => return Err(e),
    }
    let bad = || SfoError::Malformed("invalid savedata security fields");
    let keys = word(bytes, 8).ok_or_else(bad)? as usize;
    let data = word(bytes, 12).ok_or_else(bad)? as usize;
    let count = word(bytes, 16).ok_or_else(bad)? as usize;
    let mut params = None;
    let mut list = None;
    for n in 0..count {
        let i = 20 + n * 16;
        let name_at = keys + u16::from_le_bytes(bytes[i..i + 2].try_into().unwrap()) as usize;
        let name = text(&bytes[name_at..data])?;
        if name != "SAVEDATA_PARAMS" && name != "SAVEDATA_FILE_LIST" {
            continue;
        }
        let format = u16::from_le_bytes(bytes[i + 2..i + 4].try_into().unwrap());
        if format != 4 {
            return Err(bad());
        }
        let len = word(bytes, i + 4).ok_or_else(bad)? as usize;
        let offset = data + word(bytes, i + 12).ok_or_else(bad)? as usize;
        if name == "SAVEDATA_PARAMS" {
            if len != 128 {
                return Err(bad());
            }
            params = Some((offset, bytes[offset..offset + len].try_into().unwrap()));
        } else {
            list = Some((offset, &bytes[offset..offset + len]));
        }
    }
    let (params_offset, params) = params.ok_or_else(bad)?;
    let (list_offset, list) = list.ok_or_else(bad)?;
    if list.len() > FILE_LIST || !list.len().is_multiple_of(32) {
        return Err(bad());
    }
    let mut files = Vec::new();
    for row in list.chunks_exact(32) {
        let name = text(&row[..13])?;
        if name.is_empty() {
            continue;
        }
        if files
            .iter()
            .any(|(old, _): &(String, [u8; 16])| old.eq_ignore_ascii_case(name))
        {
            return Err(bad());
        }
        files.push((name.to_owned(), row[13..29].try_into().unwrap()));
    }
    if params_offset < list_offset + list.len() && list_offset < params_offset + 128 {
        return Err(bad());
    }
    Ok(CryptoFields {
        params_offset,
        list_offset,
        list_len: list.len(),
        params,
        files,
    })
}
fn word(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(i..i.checked_add(4)?)?.try_into().ok()?,
    ))
}
fn text(data: &[u8]) -> Result<&str, SfoError> {
    let n = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    std::str::from_utf8(&data[..n]).map_err(|_| SfoError::Malformed("non-UTF8 SFO text"))
}
fn copy_text(out: &mut [u8], data: &[u8]) -> Result<(), SfoError> {
    let data = text(data)?.as_bytes();
    let n = data.len().min(out.len().saturating_sub(1));
    out[..n].copy_from_slice(&data[..n]);
    Ok(())
}

pub fn parse(bytes: &[u8], filename: &str) -> Result<Metadata, SfoError> {
    parse_impl(bytes, filename, false)
}
pub(crate) fn authenticated_metadata(bytes: &[u8]) -> Result<Metadata, SfoError> {
    parse_impl(bytes, "", true)
}
fn parse_impl(bytes: &[u8], filename: &str, authenticated: bool) -> Result<Metadata, SfoError> {
    let bad = || SfoError::Malformed("invalid SFO table");
    if bytes.len() < 20
        || bytes.len() > LIMIT
        || &bytes[..4] != b"\0PSF"
        || word(bytes, 4) != Some(0x101)
    {
        return Err(bad());
    }
    let keys = word(bytes, 8).ok_or_else(bad)? as usize;
    let data = word(bytes, 12).ok_or_else(bad)? as usize;
    let count = word(bytes, 16).ok_or_else(bad)? as usize;
    if count > 64 || keys < 20 + count * 16 || data < keys || data > bytes.len() {
        return Err(bad());
    }
    let mut values = BTreeMap::new();
    for n in 0..count {
        let i = 20 + n * 16;
        let entry = bytes.get(i..i + 16).ok_or_else(bad)?;
        let key = keys
            .checked_add(u16::from_le_bytes(entry[..2].try_into().unwrap()) as usize)
            .ok_or_else(bad)?;
        if key >= data {
            return Err(bad());
        }
        let rest = &bytes[key..data];
        let len = rest.iter().position(|&b| b == 0).ok_or_else(bad)?;
        if len == 0 || len > 128 {
            return Err(bad());
        }
        let key = std::str::from_utf8(&rest[..len]).map_err(|_| bad())?;
        let format = u16::from_le_bytes(entry[2..4].try_into().unwrap());
        if !matches!(format, 4 | 0x204 | 0x404) {
            return Err(bad());
        }
        let len = word(entry, 4).ok_or_else(bad)? as usize;
        let capacity = word(entry, 8).ok_or_else(bad)? as usize;
        let offset = data
            .checked_add(word(entry, 12).ok_or_else(bad)? as usize)
            .ok_or_else(bad)?;
        if len > capacity
            || offset
                .checked_add(capacity)
                .is_none_or(|end| end > bytes.len())
        {
            return Err(bad());
        }
        let value = &bytes[offset..offset + len];
        if values.insert(key, (format, value)).is_some() {
            return Err(bad());
        }
    }
    let mut param = [0; 1284];
    for (key, range) in [
        ("TITLE", 0..128),
        ("SAVEDATA_TITLE", 128..256),
        ("SAVEDATA_DETAIL", 256..1280),
    ] {
        if let Some(&(format, value)) = values.get(key) {
            if format != 0x204 {
                return Err(bad());
            }
            copy_text(&mut param[range], value)?;
        }
    }
    if let Some(&(format, value)) = values.get("PARENTAL_LEVEL") {
        if format != 0x404 || value.len() != 4 {
            return Err(bad());
        }
        param[1280] = u8::try_from(word(value, 0).unwrap()).map_err(|_| bad())?;
    }
    let directory = if let Some(&(format, value)) = values.get("SAVEDATA_DIRECTORY") {
        if format != 0x204 {
            return Err(bad());
        }
        text(value)?.to_owned()
    } else {
        String::new()
    };
    let Some(&(format, crypto)) = values.get("SAVEDATA_PARAMS") else {
        return Err(SfoError::Encrypted);
    };
    if format != 4 || crypto.len() != 128 {
        return Err(bad());
    }
    if !authenticated && crypto.iter().any(|&b| b != 0) {
        return Err(SfoError::Encrypted);
    }
    if let Some(&(format, list)) = values.get("SAVEDATA_FILE_LIST") {
        if format != 4 || list.len() > FILE_LIST || !list.len().is_multiple_of(32) {
            return Err(bad());
        }
        for entry in list.chunks_exact(32) {
            if !authenticated
                && text(&entry[..13])?.eq_ignore_ascii_case(filename)
                && entry[13..29].iter().any(|&b| b != 0)
            {
                return Err(SfoError::Encrypted);
            }
        }
    }
    Ok(Metadata { param, directory })
}

pub fn encode(param: &[u8; 1284], directory: &str) -> Result<Vec<u8>, SfoError> {
    let mut fields: Vec<(&str, u16, Vec<u8>, usize)> = Vec::new();
    let mut string = |key: &'static str, value: &[u8], capacity: usize| -> Result<(), SfoError> {
        let value = text(value)?.as_bytes();
        if value.len() >= capacity {
            return Err(SfoError::Malformed("SFO string exceeds field"));
        }
        let mut bytes = value.to_vec();
        bytes.push(0);
        fields.push((key, 0x204, bytes, capacity));
        Ok(())
    };
    string("CATEGORY", b"MS", 4)?;
    string("SAVEDATA_DETAIL", &param[256..1280], 1024)?;
    string("SAVEDATA_DIRECTORY", directory.as_bytes(), 64)?;
    string("SAVEDATA_TITLE", &param[128..256], 128)?;
    string("TITLE", &param[..128], 128)?;
    fields.push((
        "PARENTAL_LEVEL",
        0x404,
        u32::from(param[1280]).to_le_bytes().to_vec(),
        4,
    ));
    fields.push(("SAVEDATA_FILE_LIST", 4, vec![0; FILE_LIST], FILE_LIST));
    fields.push(("SAVEDATA_PARAMS", 4, vec![0; 128], 128));
    fields.sort_by_key(|field| field.0);
    let keys = 20 + fields.len() * 16;
    let mut output = vec![0; keys];
    let mut offsets = Vec::new();
    for (name, _, _, _) in &fields {
        offsets.push(output.len() - keys);
        output.extend_from_slice(name.as_bytes());
        output.push(0);
    }
    while !output.len().is_multiple_of(4) {
        output.push(0);
    }
    let data = output.len();
    output[..4].copy_from_slice(b"\0PSF");
    output[4..8].copy_from_slice(&0x101u32.to_le_bytes());
    output[8..12].copy_from_slice(&(keys as u32).to_le_bytes());
    output[12..16].copy_from_slice(&(data as u32).to_le_bytes());
    output[16..20].copy_from_slice(&(fields.len() as u32).to_le_bytes());
    for (n, ((_, format, value, capacity), key)) in fields.into_iter().zip(offsets).enumerate() {
        let i = 20 + n * 16;
        let offset = output.len() - data;
        output[i..i + 2].copy_from_slice(&(key as u16).to_le_bytes());
        output[i + 2..i + 4].copy_from_slice(&format.to_le_bytes());
        output[i + 4..i + 8].copy_from_slice(&(value.len() as u32).to_le_bytes());
        output[i + 8..i + 12].copy_from_slice(&(capacity as u32).to_le_bytes());
        output[i + 12..i + 16].copy_from_slice(&(offset as u32).to_le_bytes());
        output.extend_from_slice(&value);
        output.resize(output.len() + capacity - value.len(), 0);
        while !output.len().is_multiple_of(4) {
            output.push(0);
        }
    }
    Ok(output)
}
