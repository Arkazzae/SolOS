//! Checked RESET/ROMDIR wire data for our native IOP firmware. Parsing neither
//! executes a module nor acknowledges BOOTEND. A familiar file name is not an
//! authorization to replace its code with a native service.
//!
//! Format/behaviour references (independent Rust implementation):
//! <https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/src/iopcontrol.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/common/include/sifcmd-common.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/udnl/src/udnl.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/tools/romimg/src/romimg.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/eesync/src/eesync.c>
use std::{collections::HashSet, fmt};
#[path = "iop_reboot/profiles.rs"]
mod profiles;
#[path = "iop_reboot/sha256.rs"]
mod sha256;

/// Deterministic firmware content fingerprint, without authentication claims.
pub fn fingerprint(bytes: &[u8]) -> [u8; 32] {
    sha256::digest(bytes)
}

/// What an IOPRP image our native firmware stands in for is. Identification
/// alone does not initialize any services.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum NativeFirmwareProfile {
    /// Content identities captured from the supplied discs.
    Ioprp280,
    Ioprp300,
    /// Any other image made only of the standard ROM modules our BIOS
    /// replaces, each confirmed by its ROMDIR name and its own IRX module
    /// name (see [`STANDARD_MODULES`]), with the version tag its LOADFILE
    /// answers GET_VERSION with (`PsIIloadfile` and four digits in its code).
    Standard {
        loadfile_version: [u8; 4],
    },
}

/// The standard IOP ROM modules our native BIOS provides, by ROMDIR name and
/// the module name in their IRX, the same in IOPRP234, 280, 300 and 310.
pub const STANDARD_MODULES: &[(&str, &str)] = &[
    ("SYSMEM", "System_Memory_Manager"),
    ("LOADCORE", "Module_Manager"),
    ("SIFCMD", "IOP_SIF_rpc_interface"),
    ("SIFMAN", "IOP_SIF_manager"),
    ("THREADMAN", "Multi_Thread_Manager"),
    ("IOMAN", "IO/File_Manager"),
    // Sic: the module calls itself so.
    ("MODLOAD", "Moldule_File_loader"),
    ("FILEIO", "FILEIO_service"),
    ("CDVDMAN", "cdvd_driver"),
    ("CDVDFSV", "cdvd_ee_driver"),
    ("LOADFILE", "LoadModuleByEE"),
    ("TIMEMANI", "Timer_Manager"),
    ("ROMDRV", "ROM_file_driver"),
    ("EESYNC", "SyncEE"),
    ("SYSCLIB", "System_C_lib"),
    ("STDIO", "Stdio"),
];

/// LOADFILE's GET_VERSION tag when an image does not replace LOADFILE.
pub const DEFAULT_LOADFILE_VERSION: [u8; 4] = *b"3000";

/// The four digits after `PsIIloadfile` in a LOADFILE module's bytes.
fn loadfile_version(module: &[u8]) -> Option<[u8; 4]> {
    const MARK: &[u8] = b"PsIIloadfile";
    let at = module.windows(MARK.len()).position(|w| w == MARK)? + MARK.len();
    let digits: [u8; 4] = module.get(at..at + 4)?.try_into().ok()?;
    digits.iter().all(u8::is_ascii_digit).then_some(digits)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirmwareEntry {
    pub name: &'static str,
    pub version: u16,
    pub bytes: usize,
    pub sha256: [u8; 32],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FirmwareManifest {
    pub profile: NativeFirmwareProfile,
    pub image_bytes: usize,
    pub image_sha256: [u8; 32],
    /// Exact ROMDIR order of all IRX payloads after RESET/ROMDIR/EXTINFO.
    pub modules: &'static [FirmwareEntry],
}
pub const KNOWN_FIRMWARE_PROFILES: &[FirmwareManifest] = &profiles::MANIFESTS;
impl NativeFirmwareProfile {
    /// The captured manifest of an exact profile; none for a standard one.
    pub fn manifest(self) -> Option<&'static FirmwareManifest> {
        KNOWN_FIRMWARE_PROFILES.iter().find(|m| m.profile == self)
    }
    /// The four bytes LOADFILE answers GET_VERSION with.
    pub fn loadfile_version(self) -> [u8; 4] {
        match self {
            NativeFirmwareProfile::Ioprp280 => *b"2800",
            NativeFirmwareProfile::Ioprp300 => *b"3000",
            NativeFirmwareProfile::Standard { loadfile_version } => loadfile_version,
        }
    }
    /// A short name for reports: IOPRP280, IOPRP300, or standard (LOADFILE 2340).
    pub fn name(self) -> String {
        match self {
            NativeFirmwareProfile::Ioprp280 => "IOPRP280".into(),
            NativeFirmwareProfile::Ioprp300 => "IOPRP300".into(),
            NativeFirmwareProfile::Standard { loadfile_version } => {
                format!(
                    "standard (LOADFILE {})",
                    String::from_utf8_lossy(&loadfile_version)
                )
            }
        }
    }
}

pub const RESET_COMMAND: u32 = 0x8000_0003;
pub const RESET_PACKET_BYTES: usize = 104;
pub const RESET_ARGUMENT_MAX: usize = 79;
const MAX_ROM_FILES: usize = 256;
const MAX_BOOT_CONFIG_BYTES: usize = 64 * 1024;
const MAX_BOOT_DIRECTIVES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RebootError {
    Invalid(&'static str),
    Unsupported(&'static str),
}
impl fmt::Display for RebootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(s) => write!(f, "invalid IOP reboot data: {s}"),
            Self::Unsupported(s) => write!(f, "unsupported IOP reboot data: {s}"),
        }
    }
}
impl std::error::Error for RebootError {}

fn range(bytes: &[u8], offset: usize, size: usize) -> Result<&[u8], RebootError> {
    let end = offset
        .checked_add(size)
        .ok_or(RebootError::Invalid("file range overflow"))?;
    bytes
        .get(offset..end)
        .ok_or(RebootError::Invalid("truncated file range"))
}
fn half(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn aligned_size(size: usize) -> Result<usize, RebootError> {
    size.checked_add(15)
        .map(|n| n & !15)
        .ok_or(RebootError::Invalid("aligned file size overflow"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetRequest {
    pub mode: u32,
    /// Exact arglen bytes, without inventing a terminator or normalizing paths.
    pub arguments: Vec<u8>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootRequest {
    NativeDefault,
    Udnl { images: Vec<String> },
}
impl ResetRequest {
    pub fn decode(packet: &[u8]) -> Result<Self, RebootError> {
        range(packet, 0, RESET_PACKET_BYTES)?;
        let packet_size = usize::from(packet[0]);
        if !(RESET_PACKET_BYTES..=112).contains(&packet_size) {
            return Err(RebootError::Invalid("RESET packet size"));
        }
        range(packet, 0, packet_size)?;
        if word(packet, 8) != RESET_COMMAND {
            return Err(RebootError::Invalid("RESET command ID"));
        }
        let arglen = word(packet, 16) as usize;
        if arglen > RESET_ARGUMENT_MAX {
            return Err(RebootError::Invalid("RESET argument length"));
        }
        // The EE SDK deliberately leaves dsize uninitialized for RESET. The
        // IOP handler consumes neither that field nor dest/opt: they must not
        // trigger an extra-data transfer before dispatching this command.
        Ok(Self {
            mode: word(packet, 20),
            arguments: packet[24..24 + arglen].to_vec(),
        })
    }

    /// Supported updater requests for our firmware, not emulation of arbitrary
    /// executable updater programs or MODLOAD's optional reboot flags.
    pub fn plan(&self) -> Result<BootRequest, RebootError> {
        if self.mode != 0 {
            return Err(RebootError::Unsupported("RESET mode/flags"));
        }
        if self.arguments.len() > RESET_ARGUMENT_MAX {
            return Err(RebootError::Invalid("RESET argument length"));
        }
        if self.arguments.is_empty() {
            return Ok(BootRequest::NativeDefault);
        }
        if self
            .arguments
            .iter()
            .any(|&b| !(b.is_ascii_graphic() || matches!(b, b' ' | b'\t' | b'\n')))
        {
            return Err(RebootError::Unsupported("non-text RESET arguments"));
        }
        let text = std::str::from_utf8(&self.arguments)
            .map_err(|_| RebootError::Unsupported("non-text RESET arguments"))?;
        let mut args = text.split([' ', '\t', '\n']).filter(|s| !s.is_empty());
        let updater = args
            .next()
            .ok_or(RebootError::Invalid("empty updater command"))?;
        if updater != "rom0:UDNL" {
            return Err(RebootError::Unsupported("updater executable"));
        }
        let images: Vec<String> = args.map(str::to_owned).collect();
        if images.len() > 14 {
            return Err(RebootError::Unsupported("updater argument count"));
        }
        if images.iter().any(|s| s.starts_with('-')) {
            return Err(RebootError::Unsupported("UDNL option"));
        }
        Ok(BootRequest::Udnl { images })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtInfo<'a> {
    pub kind: u8,
    pub value: u16,
    /// Retained even when unknown. UDNL rounds its low two bits down.
    pub encoded_length: u8,
    pub data: &'a [u8],
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomEntry<'a> {
    pub name: [u8; 10],
    pub offset: usize,
    pub data: &'a [u8],
    pub extinfo: Vec<ExtInfo<'a>>,
}
impl RomEntry<'_> {
    pub fn name_str(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(10);
        // parse() validates printable ASCII and zero padding.
        std::str::from_utf8(&self.name[..len]).unwrap()
    }
    /// UDNL selects the first type-2 field; absence has version zero.
    pub fn version(&self) -> Option<u16> {
        self.extinfo.iter().find(|e| e.kind == 2).map(|e| e.value)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RomImage<'a> {
    pub directory_offset: usize,
    pub entries: Vec<RomEntry<'a>>,
    source: &'a [u8],
}
impl<'a> RomImage<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, RebootError> {
        let scan_end = bytes.len().min(64 * 1024);
        let directory_offset = (0..scan_end.saturating_sub(15))
            .step_by(16)
            .find(|&at| {
                bytes[at..at + 10] == *b"RESET\0\0\0\0\0"
                    && aligned_size(word(bytes, at + 12) as usize) == Ok(at)
            })
            .ok_or(RebootError::Invalid("missing ROMDIR RESET entry"))?;
        let headers = range(bytes, directory_offset, 48)?;
        if &headers[16..26] != b"ROMDIR\0\0\0\0" || &headers[32..42] != b"EXTINFO\0\0\0" {
            return Err(RebootError::Invalid("ROMDIR required entry order"));
        }
        let table_size = word(headers, 28) as usize;
        if table_size < 64 || !table_size.is_multiple_of(16) || table_size / 16 > MAX_ROM_FILES + 1
        {
            return Err(RebootError::Invalid("ROMDIR table size"));
        }
        let table = range(bytes, directory_offset, table_size)?;
        let mut raw = Vec::new();
        let mut names = HashSet::new();
        let mut offset = 0usize;
        let mut terminated = false;
        for (index, record) in table.chunks_exact(16).enumerate() {
            if record[0] == 0 {
                if table[index * 16..].iter().any(|&b| b != 0) {
                    return Err(RebootError::Invalid("nonzero ROMDIR terminator/padding"));
                }
                terminated = true;
                break;
            }
            let name: [u8; 10] = record[..10].try_into().unwrap();
            check_name(&name)?;
            if !names.insert(name) {
                return Err(RebootError::Invalid("duplicate ROMDIR file name"));
            }
            let size = word(record, 12) as usize;
            let data = range(bytes, offset, size)?;
            raw.push((name, offset, data, half(record, 10) as usize));
            offset = offset
                .checked_add(aligned_size(size)?)
                .ok_or(RebootError::Invalid("ROMDIR data offset overflow"))?;
        }
        if !terminated || raw.len() < 3 {
            return Err(RebootError::Invalid("missing ROMDIR terminator"));
        }
        if raw[1].1 != directory_offset || raw[1].2.len() != table_size {
            return Err(RebootError::Invalid("inconsistent ROMDIR extent"));
        }
        let ext = raw[2].2;
        let mut ext_offset = 0usize;
        let mut entries = Vec::with_capacity(raw.len());
        for (name, offset, data, ext_size) in raw {
            if !ext_size.is_multiple_of(4) {
                return Err(RebootError::Invalid("unaligned EXTINFO entry size"));
            }
            let info = range(ext, ext_offset, ext_size)?;
            ext_offset = ext_offset
                .checked_add(ext_size)
                .ok_or(RebootError::Invalid("EXTINFO offset overflow"))?;
            let mut at = 0;
            let mut extinfo = Vec::new();
            while at < info.len() {
                let header = range(info, at, 4)?;
                let len = usize::from(header[2] & 0xfc);
                let data = range(info, at + 4, len)?;
                extinfo.push(ExtInfo {
                    kind: header[3],
                    value: half(header, 0),
                    encoded_length: header[2],
                    data,
                });
                at += 4 + len;
            }
            entries.push(RomEntry {
                name,
                offset,
                data,
                extinfo,
            });
        }
        if ext_offset != ext.len() {
            return Err(RebootError::Invalid("unassigned EXTINFO bytes"));
        }
        Ok(Self {
            directory_offset,
            entries,
            source: bytes,
        })
    }
    pub fn find(&self, name: &str) -> Option<&RomEntry<'a>> {
        self.entries.iter().find(|e| e.name_str() == name)
    }
    pub fn boot_config(&self) -> Result<Option<BootConfig>, RebootError> {
        self.find("IOPBTCONF")
            .map(|e| BootConfig::parse(e.data))
            .transpose()
    }

    /// Identifies the two exact captured bundles, or else an image whose every
    /// file is a standard ROM module, by its ROMDIR name and the module name
    /// its IRX declares. A familiar file name alone authorizes nothing: bytes
    /// that are not that module's IRX, any other file (IOPBTCONF, a game's own
    /// module) is refused; ROMDIR names are unique. The caller must still initialize
    /// its real native runtime before publishing BOOTEND.
    pub fn recognize_native_profile(&self) -> Result<NativeFirmwareProfile, RebootError> {
        let hash = fingerprint(self.source);
        let Some(manifest) = KNOWN_FIRMWARE_PROFILES
            .iter()
            .find(|m| m.image_bytes == self.source.len() && m.image_sha256 == hash)
        else {
            return self.recognize_standard_modules();
        };
        if self.entries.len() != manifest.modules.len() + 3 {
            return Err(RebootError::Unsupported("IOPRP profile entry count"));
        }
        for (entry, expected) in self.entries[3..].iter().zip(manifest.modules) {
            if entry.name_str() != expected.name
                || entry.version() != Some(expected.version)
                || entry.data.len() != expected.bytes
                || fingerprint(entry.data) != expected.sha256
            {
                return Err(RebootError::Unsupported(
                    "IOPRP profile module content/order/version",
                ));
            }
        }
        Ok(manifest.profile)
    }

    fn recognize_standard_modules(&self) -> Result<NativeFirmwareProfile, RebootError> {
        let unknown = RebootError::Unsupported("unknown IOPRP firmware content profile");
        let modules = self
            .entries
            .get(3..)
            .filter(|m| !m.is_empty())
            .ok_or(unknown)?;
        let mut loadfile = DEFAULT_LOADFILE_VERSION;
        for entry in modules {
            let name = entry.name_str();
            let &(_, irx_name) = STANDARD_MODULES
                .iter()
                .find(|(file, _)| *file == name)
                .ok_or(RebootError::Unsupported(
                    "IOPRP file that is not a standard ROM module",
                ))?;
            // Only the module's declared identity is read, so it is placed at 0.
            let image = crate::irx::load(entry.data, 0)
                .map_err(|_| RebootError::Unsupported("IOPRP module that is not an IRX"))?;
            if image.module.name.as_deref() != Some(irx_name) {
                return Err(RebootError::Unsupported(
                    "IOPRP module with another module's IRX name",
                ));
            }
            if name == "LOADFILE" {
                loadfile = loadfile_version(entry.data).ok_or(RebootError::Unsupported(
                    "IOPRP LOADFILE without its version tag",
                ))?;
            }
        }
        Ok(NativeFirmwareProfile::Standard {
            loadfile_version: loadfile,
        })
    }
}

/// UDNL's overlay precedence: higher EXTINFO version wins; equal versions
/// prefer the later image. This chooses bytes, not a native replacement policy.
pub fn select_overlay_file<'s, 'a>(
    images: &'s [RomImage<'a>],
    name: &str,
) -> Option<(usize, &'s RomEntry<'a>)> {
    let mut selected: Option<(usize, &RomEntry<'a>)> = None;
    for (index, image) in images.iter().enumerate() {
        if let Some(entry) = image.find(name)
            && selected
                .is_none_or(|(_, old)| entry.version().unwrap_or(0) >= old.version().unwrap_or(0))
        {
            selected = Some((index, entry));
        }
    }
    selected
}

fn check_name(name: &[u8; 10]) -> Result<(), RebootError> {
    let len = name.iter().position(|&b| b == 0).unwrap_or(10);
    if len == 0
        || name[..len].iter().any(|b| !b.is_ascii_graphic())
        || name[len..].iter().any(|&b| b != 0)
    {
        return Err(RebootError::Invalid("ROMDIR file name"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BootDirective {
    StartAddress(u32),
    /// A marker applying to the following loaded module, not a memory write.
    LoadAt(u32),
    /// Must be resolved explicitly by the caller with bounded recursion.
    Include(String),
    Module(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BootConfig {
    pub directives: Vec<BootDirective>,
}
impl BootConfig {
    pub fn parse(bytes: &[u8]) -> Result<Self, RebootError> {
        if bytes.len() > MAX_BOOT_CONFIG_BYTES {
            return Err(RebootError::Invalid("IOPBTCONF size limit"));
        }
        // Text files may have terminal NUL padding; embedded NULs must not hide
        // trailing configuration lines from validation.
        let end = bytes.iter().rposition(|&b| b != 0).map_or(0, |n| n + 1);
        let text = std::str::from_utf8(&bytes[..end])
            .map_err(|_| RebootError::Invalid("non-text IOPBTCONF"))?;
        if text
            .bytes()
            .any(|b| !(b.is_ascii_graphic() || b.is_ascii_whitespace()))
        {
            return Err(RebootError::Invalid("IOPBTCONF control character"));
        }
        let mut directives = Vec::new();
        for line in text.split(['\n', '\r']).map(str::trim_end) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let directive = if let Some(rest) = line.strip_prefix('@') {
                BootDirective::StartAddress(parse_hex(rest)?)
            } else if let Some(rest) = line.strip_prefix("!addr ") {
                BootDirective::LoadAt(parse_hex(rest)?)
            } else if let Some(rest) = line.strip_prefix("!include ") {
                BootDirective::Include(config_name(rest)?.to_owned())
            } else if line.starts_with('!') {
                return Err(RebootError::Unsupported("IOPBTCONF directive"));
            } else {
                // Module arguments are not defined by UDNL's module-list ABI;
                // accepting extra text would silently discard requirements.
                BootDirective::Module(config_name(line)?.to_owned())
            };
            if directives.len() == MAX_BOOT_DIRECTIVES {
                return Err(RebootError::Invalid("IOPBTCONF directive count"));
            }
            directives.push(directive);
        }
        Ok(Self { directives })
    }
}
fn config_name(text: &str) -> Result<&str, RebootError> {
    if text.is_empty() || text.len() > 10 || text.bytes().any(|b| !b.is_ascii_graphic()) {
        return Err(RebootError::Unsupported(
            "IOPBTCONF file name or module arguments",
        ));
    }
    Ok(text)
}
fn parse_hex(text: &str) -> Result<u32, RebootError> {
    // Canonical UDNL syntax is bare hex immediately after '@' / '!addr '.
    // Spaces or a C-style prefix would be consumed differently by UDNL.
    if text.is_empty() || text.len() > 8 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RebootError::Invalid("IOPBTCONF hexadecimal address"));
    }
    u32::from_str_radix(text, 16).map_err(|_| RebootError::Invalid("IOPBTCONF address overflow"))
}
