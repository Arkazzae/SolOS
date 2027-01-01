//! sceReg, the system registry, read only: the categories and keys games read, with the values of a
//! PSP's own registry (as PPSSPP dumped one) except the language and the confirm button, which are the
//! kernel's settings, and the owner, which is Sol. A key a game writes reads back its value; the registry
//! is never saved.
//!
//! NIDs and errors: PSPSDK's sceReg.S and PPSSPP's sceReg.cpp and ErrorCodes.h.

use super::{Kernel, KernelError};
use crate::Memory;
use std::collections::BTreeMap;

const REGISTRY_NOT_FOUND: u32 = 0x8008_2715;
const INVALID_PATH: u32 = 0x8008_2716;
const CATEGORY_NOT_FOUND: u32 = 0x8008_2718;
const INVALID_NAME: u32 = 0x8008_2738;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    Dir,
    Int(u32),
    Str(&'static str),
    /// Set from the kernel's settings when read.
    Language,
    ConfirmButton,
}

const ROOT: &[(&str, Value)] = &[("CONFIG", Value::Dir)];
const CONFIG: &[(&str, Value)] = &[("SYSTEM", Value::Dir), ("DATE", Value::Dir), ("NETWORK", Value::Dir)];
const SYSTEM: &[(&str, Value)] = &[
    ("owner_name", Value::Str(super::OWNER_NAME)),
    ("backlight_brightness", Value::Int(3)),
    ("umd_autoboot", Value::Int(1)),
    ("usb_charge", Value::Int(1)),
    ("umd_cache", Value::Int(1)),
    ("usb_auto_connect", Value::Int(1)),
    ("slide_action", Value::Int(0)),
    ("owner_mob", Value::Int(0)),
    ("owner_dob", Value::Int(0)),
    ("slide_welcome", Value::Int(0)),
    ("exh_mode", Value::Int(0)),
    ("XMB", Value::Dir),
    ("SOUND", Value::Dir),
    ("POWER_SAVING", Value::Dir),
    ("CHARACTER_SET", Value::Dir),
];
const XMB: &[(&str, Value)] =
    &[("theme_type", Value::Int(0)), ("language", Value::Language), ("button_assign", Value::ConfirmButton)];
const SOUND: &[(&str, Value)] = &[
    ("main_volume", Value::Int(27)),
    ("mute", Value::Int(0)),
    ("avls", Value::Int(0)),
    ("equalizer_mode", Value::Int(0)),
    ("operation_sound_mode", Value::Int(1)),
    ("dynamic_normalizer", Value::Int(0)),
];
const POWER_SAVING: &[(&str, Value)] = &[
    ("suspend_interval", Value::Int(600)),
    ("backlight_off_interval", Value::Int(300)),
    ("wlan_mode", Value::Int(0)),
    ("active_backlight_mode", Value::Int(0)),
];
const CHARACTER_SET: &[(&str, Value)] = &[("oem", Value::Int(5)), ("ansi", Value::Int(19))];
const DATE: &[(&str, Value)] = &[
    ("time_format", Value::Int(0)),
    ("date_format", Value::Int(2)),
    ("summer_time", Value::Int(0)),
    ("time_zone_offset", Value::Int(0)),
    ("time_zone_area", Value::Str("united_kingdom")),
];
const NETWORK: &[(&str, Value)] = &[("ADHOC", Value::Dir)];
const ADHOC: &[(&str, Value)] = &[("channel", Value::Int(0)), ("ssid_prefix", Value::Str("PSP"))];

/// A category's keys by its path, as games write it ("/CONFIG/SYSTEM/XMB", with or without the slashes).
fn category(path: &str) -> Option<&'static [(&'static str, Value)]> {
    Some(match path.trim_matches('/') {
        "" => ROOT,
        "CONFIG" => CONFIG,
        "CONFIG/SYSTEM" => SYSTEM,
        "CONFIG/SYSTEM/XMB" => XMB,
        "CONFIG/SYSTEM/SOUND" => SOUND,
        "CONFIG/SYSTEM/POWER_SAVING" => POWER_SAVING,
        "CONFIG/SYSTEM/CHARACTER_SET" => CHARACTER_SET,
        "CONFIG/DATE" => DATE,
        "CONFIG/NETWORK" => NETWORK,
        "CONFIG/NETWORK/ADHOC" => ADHOC,
        _ => return None,
    })
}

/// Open registries, open categories by handle, and the keys games wrote.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Registry {
    open: u32,
    categories: BTreeMap<u32, String>,
    next_handle: u32,
    written: BTreeMap<(String, String), Vec<u8>>,
}

pub(crate) fn supports(nid: u32) -> bool {
    matches!(
        nid,
        0x92e4_1280
            | 0xfa8a_5739
            | 0x3946_1b4d
            | 0x1d8a_762e
            | 0x0cae_832b
            | 0x0d69_bf40
            | 0x2c0d_b9dd
            | 0xd447_5aa8
            | 0x28a8_e98a
            | 0xc576_8d02
            | 0x30be_0259
            | 0x1776_8e14
    )
}

fn string(memory: &Memory, address: u32) -> Option<String> {
    let mut text = Vec::new();
    for offset in 0..256 {
        match memory.read_u8(address.wrapping_add(offset)).ok()? {
            0 => return String::from_utf8(text).ok(),
            byte => text.push(byte),
        }
    }
    None
}

fn aligned(memory: &Memory, address: u32) -> bool {
    address & 3 == 0 && memory.check_range(address, 4).is_ok()
}

impl Kernel {
    /// A key's type (2 int, 3 string, 1 directory) and bytes, as the registry holds it now.
    fn registry_value(&self, path: &str, name: &str, value: Value) -> (u32, Vec<u8>) {
        if let Some(bytes) = self.registry.written.get(&(path.to_string(), name.to_string())) {
            let kind = if matches!(value, Value::Str(_)) { 3 } else { 2 };
            return (kind, bytes.clone());
        }
        match value {
            Value::Dir => (1, Vec::new()),
            Value::Int(n) => (2, n.to_le_bytes().to_vec()),
            Value::Language => (2, self.language.to_le_bytes().to_vec()),
            Value::ConfirmButton => (2, self.confirm_button.to_le_bytes().to_vec()),
            Value::Str(text) => (3, [text.as_bytes(), &[0]].concat()),
        }
    }

    fn open_key(&self, handle: u32, name: &str) -> Result<(String, usize, Value), u32> {
        let path = self.registry.categories.get(&handle).ok_or(0u32)?;
        let keys = category(path).ok_or(CATEGORY_NOT_FOUND)?;
        let index = keys.iter().position(|(key, _)| *key == name).ok_or(u32::MAX)?;
        Ok((path.clone(), index, keys[index].1))
    }

    fn write_info(&self, memory: &mut Memory, (path, name, value): (&str, &str, Value), outputs: [u32; 2]) -> Result<(), KernelError> {
        let (kind, bytes) = self.registry_value(path, name, value);
        if aligned(memory, outputs[0]) {
            memory.write_u32(outputs[0], kind)?;
        }
        if aligned(memory, outputs[1]) {
            memory.write_u32(outputs[1], if kind == 1 { 0 } else { bytes.len() as u32 })?;
        }
        Ok(())
    }

    fn write_value(&self, memory: &mut Memory, (path, name, value): (&str, &str, Value), buffer: u32, size: u32) -> Result<(), KernelError> {
        let (_, bytes) = self.registry_value(path, name, value);
        let count = bytes.len().min(size as usize);
        if count != 0 {
            memory.load(buffer, &bytes[..count])?;
        }
        Ok(())
    }

    pub(crate) fn registry_call(&mut self, nid: u32, a: [u32; 6], memory: &mut Memory) -> Result<u32, KernelError> {
        Ok(match nid {
            // OpenRegistry(param, mode, handle): there is one registry, handle 0.
            0x92e4_1280 => {
                if aligned(memory, a[2]) {
                    memory.write_u32(a[2], 0)?;
                }
                self.registry.open += 1;
                0
            }
            0xfa8a_5739 | 0x3946_1b4d => {
                if a[0] != 0 {
                    return Ok(REGISTRY_NOT_FOUND);
                }
                if nid == 0xfa8a_5739 {
                    self.registry.open = self.registry.open.saturating_sub(1);
                    if self.registry.open == 0 {
                        self.registry.categories.clear();
                    }
                }
                0
            }
            // OpenCategory(registry, name, mode, handle).
            0x1d8a_762e => {
                if !aligned(memory, a[3]) {
                    return Ok(u32::MAX);
                }
                let Some(name) = (a[1] != 0).then(|| string(memory, a[1])).flatten() else {
                    return Ok(INVALID_NAME);
                };
                if a[0] != 0 {
                    memory.write_u32(a[3], u32::MAX)?;
                    return Ok(REGISTRY_NOT_FOUND);
                }
                if name.is_empty() || name == "/" {
                    return Ok(INVALID_PATH);
                }
                if category(&name).is_none() {
                    memory.write_u32(a[3], u32::MAX)?;
                    return Ok(CATEGORY_NOT_FOUND);
                }
                self.registry.next_handle += 1;
                let handle = self.registry.next_handle;
                self.registry.categories.insert(handle, name.trim_matches('/').to_string());
                memory.write_u32(a[3], handle)?;
                0
            }
            0x0cae_832b => {
                self.registry.categories.remove(&a[0]);
                0
            }
            0x0d69_bf40 => 0,
            // GetKeysNum(category, count).
            0x2c0d_b9dd => {
                let Some(keys) = self.registry.categories.get(&a[0]).and_then(|path| category(path)) else {
                    return Ok(0);
                };
                if !aligned(memory, a[1]) {
                    return Ok(u32::MAX);
                }
                memory.write_u32(a[1], keys.len() as u32)?;
                0
            }
            // GetKeyInfo(category, name, key handle, type, size): the key's index is its handle.
            0xd447_5aa8 | 0xc576_8d02 => {
                let Some(name) = string(memory, a[1]) else {
                    return Ok(u32::MAX);
                };
                match self.open_key(a[0], &name) {
                    Ok((path, index, value)) => {
                        let outputs = if nid == 0xd447_5aa8 {
                            if aligned(memory, a[2]) {
                                memory.write_u32(a[2], index as u32)?;
                            }
                            [a[3], a[4]]
                        } else {
                            [a[2], a[3]]
                        };
                        self.write_info(memory, (&path, &name, value), outputs)?;
                        0
                    }
                    Err(error) => error,
                }
            }
            // GetKeyValue(category, key handle, buffer, size).
            0x28a8_e98a => {
                let Some(path) = self.registry.categories.get(&a[0]).cloned() else {
                    return Ok(0);
                };
                let Some(&(name, value)) = category(&path).and_then(|keys| keys.get(a[1] as usize)) else {
                    return Ok(u32::MAX);
                };
                self.write_value(memory, (&path, name, value), a[2], a[3])?;
                0
            }
            // GetKeyValueByName(category, name, buffer, size) and SetKeyValue(category, name, buffer, size).
            0x30be_0259 | 0x1776_8e14 => {
                let Some(name) = string(memory, a[1]) else {
                    return Ok(u32::MAX);
                };
                match self.open_key(a[0], &name) {
                    Ok((path, _, value)) if nid == 0x30be_0259 => {
                        self.write_value(memory, (&path, &name, value), a[2], a[3])?;
                        0
                    }
                    Ok((path, _, _)) => {
                        let bytes = memory.read_copy(a[2], a[3] as usize)?;
                        self.registry.written.insert((path, name), bytes);
                        0
                    }
                    Err(error) => error,
                }
            }
            _ => return Err(KernelError::State("unimplemented registry call")),
        })
    }
}
