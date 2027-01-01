//! Explicit emulated nonvolatile settings, not an EEPROM dump or key store.
//!
//! ABI/indices/types: nxdk's CC0 xboxkrnl.h:
//! <https://github.com/XboxDev/nxdk/blob/f8c52e4be65bab7d6e10455db8d86d69d232bbe3/lib/xboxkrnl/xboxkrnl.h#L4259-L4291>.
//! Output/short-buffer behavior: Cxbx-Reloaded ExQueryNonVolatileSetting:
//! <https://github.com/Cxbx-Reloaded/Cxbx-Reloaded/blob/585c49a50af1255ab155099e06f24505f9c5a800/src/core/kernel/exports/EmuKrnlEx.cpp#L394-L465>.
//! Values: the EEPROM user and factory sections as documented in
//! <https://github.com/feudalnate/Original-Xbox-Data-Structures/blob/master/EEPROM/README.md>.
//! Only explicitly modeled settings are returned. Unsupported indices remain
//! diagnostic errors rather than silently becoming zero-valued EEPROM data.

use crate::memory::{MAX_MAPPED_BYTES, Memory, MemoryError};

pub const XC_LANGUAGE: u32 = 0x07;
pub const XC_VIDEO: u32 = 0x08;
pub const XC_AUDIO: u32 = 0x09;
pub const XC_P_CONTROL_GAMES: u32 = 0x0a;
pub const XC_P_CONTROL_PASSWORD: u32 = 0x0b;
pub const XC_P_CONTROL_MOVIES: u32 = 0x0c;
pub const XC_MISC: u32 = 0x11;
pub const XC_DVD_REGION: u32 = 0x12;
pub const XC_FACTORY_AV_REGION: u32 = 0x103;
pub const XC_FACTORY_GAME_REGION: u32 = 0x104;
pub const LANGUAGE_ENGLISH: u32 = 1;
pub const VIDEO_WIDESCREEN: u32 = 0x0001_0000;
pub const VIDEO_720P: u32 = 0x0002_0000;
pub const VIDEO_1080I: u32 = 0x0004_0000;
pub const VIDEO_480P: u32 = 0x0008_0000;
pub const VIDEO_60HZ: u32 = 0x0040_0000;
pub const GAME_REGION_PAL: u32 = 4;
pub const AV_REGION_PAL_I: u32 = 0x0080_0300;
pub const XC_MISC_FLAG_DISABLE_DST: u32 = 0x02;
pub const REG_DWORD: u32 = 4;
pub const STATUS_SUCCESS: u32 = 0;
pub const STATUS_BUFFER_TOO_SMALL: u32 = 0xc000_0023;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SettingsProfile {
    /// XC_MISC. Bit 0x02 disables automatic daylight-saving adjustment.
    /// Other bits are retained as explicitly supplied profile data.
    pub misc_flags: u32,
    /// XC_LANGUAGE: 1 English .. 9 Portuguese (no Polish on the Xbox).
    pub language: u32,
    /// XC_VIDEO: 480p/720p/1080i, widescreen, letterbox, 60 Hz on PAL.
    pub video_flags: u32,
    /// XC_AUDIO: 0 stereo, 1 mono, 2 surround, AC3/DTS bits.
    pub audio_flags: u32,
    /// XC_P_CONTROL_GAMES: 0 is "rating pending", i.e. no restriction.
    pub parental_games: u32,
    pub parental_password: u32,
    pub parental_movies: u32,
    /// XC_DVD_REGION: 2 is Europe, Japan, the Middle East.
    pub dvd_region: u32,
    /// XC_FACTORY_GAME_REGION: 1 NTSC-M, 2 NTSC-J, 4 PAL.
    pub game_region: u32,
    /// XC_FACTORY_AV_REGION: the TV standard and its native refresh.
    pub av_region: u32,
}

impl SettingsProfile {
    /// Selected emulated settings: all miscellaneous flags clear, so the
    /// documented DISABLE_DST bit is clear. This does not supply a timezone
    /// or implement timekeeping, and is not a claim about a real console.
    ///
    /// The rest is a European (PAL) console, matching PAL discs, set to
    /// English, stereo, no parental limits and 60 Hz output: Sol OS shows
    /// games at 60 Hz on the TV. Hosts may supply other values.
    pub const fn emulated_retail() -> Self {
        Self {
            misc_flags: 0,
            language: LANGUAGE_ENGLISH,
            video_flags: VIDEO_60HZ,
            audio_flags: 0,
            parental_games: 0,
            parental_password: 0,
            parental_movies: 0,
            dvd_region: 2,
            game_region: GAME_REGION_PAL,
            av_region: AV_REGION_PAL_I,
        }
    }

    fn dword(&self, index: u32) -> Result<u32, SettingsError> {
        match index {
            XC_LANGUAGE => Ok(self.language),
            XC_VIDEO => Ok(self.video_flags),
            XC_AUDIO => Ok(self.audio_flags),
            XC_P_CONTROL_GAMES => Ok(self.parental_games),
            XC_P_CONTROL_PASSWORD => Ok(self.parental_password),
            XC_P_CONTROL_MOVIES => Ok(self.parental_movies),
            XC_MISC => Ok(self.misc_flags),
            XC_DVD_REGION => Ok(self.dvd_region),
            XC_FACTORY_AV_REGION => Ok(self.av_region),
            XC_FACTORY_GAME_REGION => Ok(self.game_region),
            _ => Err(SettingsError::UnsupportedIndex(index)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Query {
    pub index: u32,
    pub type_address: u32,
    pub value_address: u32,
    pub value_length: u32,
    pub result_length_address: u32,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SettingsError {
    Memory(MemoryError),
    Invalid(&'static str),
    UnsupportedIndex(u32),
}

impl From<MemoryError> for SettingsError {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}

impl std::fmt::Display for SettingsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Memory(error) => write!(f, "nonvolatile setting guest memory: {error}"),
            Self::Invalid(reason) => write!(f, "invalid nonvolatile setting query: {reason}"),
            Self::UnsupportedIndex(index) => {
                write!(f, "unimplemented nonvolatile setting index {index:#x}")
            }
        }
    }
}

impl std::error::Error for SettingsError {}

fn output(memory: &Memory, address: u32, size: u32) -> Result<(), SettingsError> {
    if address == 0 {
        return Err(SettingsError::Invalid("null output pointer"));
    }
    if size as usize > MAX_MAPPED_BYTES {
        return Err(SettingsError::Invalid(
            "output buffer exceeds the RAM budget",
        ));
    }
    let end = u64::from(address) + u64::from(size);
    if end > 1 << 32 {
        return Err(MemoryError::AddressOverflow.into());
    }
    // No guest-controlled host allocation. Validate the full writable span
    // before any earlier Type/ResultLength output can be published.
    memory.check_write(address, size as usize)?;
    Ok(())
}

/// ExQueryNonVolatileSetting's five arguments. ResultLength is optional.
/// Short buffers publish the required size without touching Type or Value.
/// Successful queries clear the whole supplied buffer before copying the
/// setting. All outputs are preflighted before the first write, so invalid
/// pointers cannot partially publish a successful setting.
pub fn query(
    memory: &mut Memory,
    profile: &SettingsProfile,
    request: Query,
) -> Result<u32, SettingsError> {
    let value = profile.dword(request.index)?;
    if request.result_length_address != 0 {
        output(memory, request.result_length_address, 4)?;
    }
    if request.value_length < 4 {
        if request.result_length_address != 0 {
            memory.write32(request.result_length_address, 4)?;
        }
        return Ok(STATUS_BUFFER_TOO_SMALL);
    }
    output(memory, request.type_address, 4)?;
    output(memory, request.value_address, request.value_length)?;
    if request.result_length_address != 0 {
        memory.write32(request.result_length_address, 4)?;
    }
    memory.write32(request.type_address, REG_DWORD)?;
    let zeros = [0; 4096];
    let mut done = 0;
    while done < request.value_length {
        let count = (request.value_length - done).min(zeros.len() as u32);
        memory.write_bytes(request.value_address + done, &zeros[..count as usize])?;
        done += count;
    }
    memory.write32(request.value_address, value)?;
    Ok(STATUS_SUCCESS)
}
