//! Checked parsing of original Xbox executables, without loading guest memory.
//!
//! Layout and XOR keys: <https://xboxdevwiki.net/Xbe> and Caustik's XBE
//! format description. These checks establish structural validity only: neither
//! the RSA signature nor the section SHA-1 digests are authenticated here.

use std::fmt;

const MIN_HEADER: u32 = 0x178;
const SECTION_HEADER: u32 = 0x38;
const MIN_CERTIFICATE: u32 = 0x1d0;
const IMAGE_LIMIT: u32 = 64 << 20;
const MAX_SECTIONS: u32 = 4096;
const MAX_TABLE_ENTRIES: usize = 4096;

pub const SECTION_WRITABLE: u32 = 1;
pub const SECTION_PRELOAD: u32 = 2;
pub const SECTION_EXECUTABLE: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Kind {
    Retail,
    Debug,
}

impl Kind {
    fn keys(self) -> (u32, u32) {
        match self {
            Self::Retail => (0xa8fc_57ab, 0x5b6d_40b6),
            Self::Debug => (0x9485_9d4b, 0xefb1_f152),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Executable {
    pub base: u32,
    pub header_size: u32,
    pub image_size: u32,
    pub entry: u32,
    pub stack_size: u32,
    pub kernel_thunk: u32,
    /// Ordinals in thunk-table order, excluding its terminating zero.
    pub kernel_imports: Vec<u32>,
    pub sections: Vec<Section>,
    pub tls: Option<Tls>,
    pub certificate: Option<Certificate>,
    pub kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Section {
    pub flags: u32,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Certificate {
    pub title_id: u32,
    pub title_name: String,
    pub region: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Tls {
    pub raw_data_start: u32,
    pub raw_data_end: u32,
    pub index_address: u32,
    pub callbacks_address: u32,
    pub zero_fill_size: u32,
    pub characteristics: u32,
    pub callbacks: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    BadMagic,
    Truncated(&'static str),
    Invalid(&'static str),
    Overflow(&'static str),
    OutOfRange(&'static str),
    Limit(&'static str),
    Encoding(&'static str),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => f.write_str("not an XBE executable (expected XBEH)"),
            Self::Truncated(what) => write!(f, "truncated XBE {what}"),
            Self::Invalid(what) => write!(f, "invalid XBE {what}"),
            Self::Overflow(what) => write!(f, "XBE {what} overflows"),
            Self::OutOfRange(what) => write!(f, "XBE {what} is outside its mapped range"),
            Self::Limit(what) => write!(f, "XBE {what} exceeds the supported limit"),
            Self::Encoding(what) => write!(f, "invalid XBE {what} encoding"),
        }
    }
}

impl std::error::Error for LoadError {}

fn end(start: u32, size: u32, what: &'static str) -> Result<u32, LoadError> {
    start.checked_add(size).ok_or(LoadError::Overflow(what))
}

fn file_slice<'a>(
    bytes: &'a [u8],
    offset: u32,
    size: u32,
    what: &'static str,
) -> Result<&'a [u8], LoadError> {
    let end = end(offset, size, what)?;
    bytes
        .get(offset as usize..end as usize)
        .ok_or(LoadError::Truncated(what))
}

fn word(bytes: &[u8], offset: u32, what: &'static str) -> Result<u32, LoadError> {
    let b = file_slice(bytes, offset, 4, what)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn contains(start: u32, size: u32, address: u32, len: u32) -> bool {
    address >= start
        && address
            .checked_add(len)
            .zip(start.checked_add(size))
            .is_some_and(|(a, b)| a <= b)
}

impl Executable {
    /// Resolve initialized guest bytes back to this XBE's file. Zero-filled
    /// tails and gaps have no file representation and are rejected.
    pub fn raw_bytes<'a>(
        &self,
        bytes: &'a [u8],
        address: u32,
        len: u32,
    ) -> Result<&'a [u8], LoadError> {
        let (offset, remaining) = self.raw_location(address)?;
        if len > remaining {
            return Err(LoadError::OutOfRange("initialized data"));
        }
        file_slice(bytes, offset, len, "initialized data")
    }

    fn raw_location(&self, address: u32) -> Result<(u32, u32), LoadError> {
        if contains(self.base, self.header_size, address, 1) {
            let offset = address - self.base;
            return Ok((offset, self.header_size - offset));
        }
        for section in &self.sections {
            if contains(section.virtual_address, section.raw_size, address, 1) {
                let offset = address - section.virtual_address;
                return Ok((
                    end(section.raw_offset, offset, "raw address")?,
                    section.raw_size - offset,
                ));
            }
        }
        Err(LoadError::OutOfRange("initialized address"))
    }

    fn mapped(&self, address: u32, len: u32) -> bool {
        contains(self.base, self.header_size, address, len)
            || self
                .sections
                .iter()
                .any(|s| contains(s.virtual_address, s.virtual_size, address, len))
    }

    fn executable(&self, address: u32) -> bool {
        self.sections.iter().any(|s| {
            s.flags & SECTION_EXECUTABLE != 0 && contains(s.virtual_address, s.raw_size, address, 1)
        })
    }

    fn c_string(&self, bytes: &[u8], address: u32) -> Result<String, LoadError> {
        let (offset, remaining) = self.raw_location(address)?;
        let data = file_slice(bytes, offset, remaining.min(256), "section name")?;
        let len = data
            .iter()
            .position(|&b| b == 0)
            .ok_or(LoadError::Invalid("unterminated section name"))?;
        let data = &data[..len];
        if !data.is_ascii() {
            return Err(LoadError::Encoding("section name"));
        }
        String::from_utf8(data.to_vec()).map_err(|_| LoadError::Encoding("section name"))
    }

    fn address_table(
        &self,
        bytes: &[u8],
        address: u32,
        imports: bool,
    ) -> Result<Vec<u32>, LoadError> {
        if address == 0 {
            return Ok(Vec::new());
        }
        if address & 3 != 0 {
            return Err(LoadError::Invalid("unaligned pointer table"));
        }
        let (offset, remaining) = self.raw_location(address)?;
        let count = (remaining as usize / 4).min(MAX_TABLE_ENTRIES + 1);
        let mut result = Vec::new();
        for n in 0..count {
            let value = word(
                bytes,
                end(offset, (n * 4) as u32, "pointer table")?,
                "pointer table",
            )?;
            if value == 0 {
                return Ok(result);
            }
            if result.len() == MAX_TABLE_ENTRIES {
                return Err(LoadError::Limit("pointer table"));
            }
            if imports {
                // Xbox kernel imports carry the high-bit ordinal flag. Keep
                // the documented nine-bit ordinal, not a patched host pointer.
                if value & !0x1ff != 0x8000_0000 || value & 0x1ff == 0 {
                    return Err(LoadError::Invalid("kernel import ordinal"));
                }
                result.push(value & 0x1ff);
            } else {
                if !self.executable(value) {
                    return Err(LoadError::OutOfRange("TLS callback"));
                }
                result.push(value);
            }
        }
        Err(LoadError::Invalid("unterminated pointer table"))
    }
}

/// Parse a structurally checked XBE for the initial 64 MiB retail machine.
/// Retail/debug classification uses both the entry and thunk address; XOR is
/// format encoding, not signature or integrity verification.
pub fn parse(bytes: &[u8]) -> Result<Executable, LoadError> {
    if bytes.get(..4) != Some(b"XBEH") {
        return Err(if bytes.len() < 4 {
            LoadError::Truncated("magic")
        } else {
            LoadError::BadMagic
        });
    }
    file_slice(bytes, 0, MIN_HEADER, "image header")?;
    let base = word(bytes, 0x104, "base")?;
    let header_size = word(bytes, 0x108, "header size")?;
    let image_size = word(bytes, 0x10c, "image size")?;
    let image_header_size = word(bytes, 0x110, "image header size")?;
    if base == 0
        || base & 0xfff != 0
        || image_header_size < MIN_HEADER
        || image_header_size > header_size
        || header_size > image_size
    {
        return Err(LoadError::Invalid("image layout"));
    }
    if image_size > IMAGE_LIMIT || end(base, image_size, "image address")? > IMAGE_LIMIT {
        return Err(LoadError::Limit("64 MiB image address space"));
    }
    file_slice(bytes, 0, header_size, "headers")?;
    let count = word(bytes, 0x11c, "section count")?;
    if count == 0 || count > MAX_SECTIONS {
        return Err(LoadError::Limit("section count"));
    }
    let table = word(bytes, 0x120, "section headers address")?;
    let table_size = count
        .checked_mul(SECTION_HEADER)
        .ok_or(LoadError::Overflow("section table"))?;
    if !contains(base, header_size, table, table_size) {
        return Err(LoadError::OutOfRange("section headers"));
    }
    let stack_size = word(bytes, 0x130, "stack size")?;
    if stack_size > IMAGE_LIMIT {
        return Err(LoadError::Limit("stack size"));
    }
    let mut executable = Executable {
        base,
        header_size,
        image_size,
        stack_size,
        entry: 0,
        kernel_thunk: 0,
        kernel_imports: Vec::new(),
        sections: Vec::with_capacity(count as usize),
        tls: None,
        certificate: None,
        kind: Kind::Retail,
    };
    let mut names = Vec::with_capacity(count as usize);
    for n in 0..count {
        let at = table - base + n * SECTION_HEADER;
        let section = Section {
            flags: word(bytes, at, "section flags")?,
            virtual_address: word(bytes, at + 4, "section address")?,
            virtual_size: word(bytes, at + 8, "section size")?,
            raw_offset: word(bytes, at + 12, "section raw offset")?,
            raw_size: word(bytes, at + 16, "section raw size")?,
            name: String::new(),
        };
        if section.virtual_size == 0 || section.raw_size > section.virtual_size {
            return Err(LoadError::Invalid("section size"));
        }
        end(
            section.virtual_address,
            section.virtual_size,
            "section address",
        )?;
        if !contains(
            base,
            image_size,
            section.virtual_address,
            section.virtual_size,
        ) || section.virtual_address < base + header_size
        {
            return Err(LoadError::OutOfRange("section virtual range"));
        }
        if section.raw_size != 0 {
            if section.raw_offset < header_size {
                return Err(LoadError::OutOfRange("section raw range overlaps headers"));
            }
            file_slice(bytes, section.raw_offset, section.raw_size, "section data")?;
        }
        for previous in &executable.sections {
            if section.virtual_address < previous.virtual_address + previous.virtual_size
                && previous.virtual_address < section.virtual_address + section.virtual_size
            {
                return Err(LoadError::Invalid("overlapping sections"));
            }
        }
        names.push(word(bytes, at + 20, "section name address")?);
        executable.sections.push(section);
    }
    for (n, address) in names.into_iter().enumerate() {
        executable.sections[n].name = executable.c_string(bytes, address)?;
    }
    let encoded_entry = word(bytes, 0x128, "encoded entry")?;
    let encoded_thunk = word(bytes, 0x158, "encoded kernel thunk")?;
    let mut decoded = None;
    for kind in [Kind::Retail, Kind::Debug] {
        let (entry_key, thunk_key) = kind.keys();
        let entry = encoded_entry ^ entry_key;
        let thunk = encoded_thunk ^ thunk_key;
        if executable.executable(entry) {
            // Decode entry and thunk with the same build's keys.
            let imports = executable.address_table(bytes, thunk, true)?;
            if decoded.is_some() {
                return Err(LoadError::Invalid("ambiguous retail/debug encoding"));
            }
            decoded = Some((kind, entry, thunk, imports));
        }
    }
    let (kind, entry, thunk, imports) =
        decoded.ok_or(LoadError::Invalid("retail/debug entry encoding"))?;
    executable.kind = kind;
    executable.entry = entry;
    executable.kernel_thunk = thunk;
    executable.kernel_imports = imports;

    let certificate = word(bytes, 0x118, "certificate address")?;
    if certificate != 0 {
        if !contains(base, header_size, certificate, 4) {
            return Err(LoadError::OutOfRange("certificate"));
        }
        let at = certificate - base;
        let size = word(bytes, at, "certificate size")?;
        if size < MIN_CERTIFICATE || !contains(base, header_size, certificate, size) {
            return Err(LoadError::OutOfRange("certificate size"));
        }
        let title = file_slice(bytes, at + 12, 80, "title name")?;
        let units: Vec<u16> = title
            .chunks_exact(2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
            .take_while(|&w| w != 0)
            .collect();
        executable.certificate = Some(Certificate {
            title_id: word(bytes, at + 8, "title ID")?,
            title_name: String::from_utf16(&units)
                .map_err(|_| LoadError::Encoding("title name"))?,
            region: word(bytes, at + 0xa0, "region")?,
        });
    }

    let tls_address = word(bytes, 0x12c, "TLS address")?;
    if tls_address != 0 {
        let data = executable.raw_bytes(bytes, tls_address, 24)?;
        let mut tls = Tls {
            raw_data_start: word(data, 0, "TLS data start")?,
            raw_data_end: word(data, 4, "TLS data end")?,
            index_address: word(data, 8, "TLS index")?,
            callbacks_address: word(data, 12, "TLS callbacks")?,
            zero_fill_size: word(data, 16, "TLS zero fill")?,
            characteristics: word(data, 20, "TLS characteristics")?,
            callbacks: Vec::new(),
        };
        let initialized = tls
            .raw_data_end
            .checked_sub(tls.raw_data_start)
            .ok_or(LoadError::Invalid("reversed TLS data range"))?;
        if initialized == 0 {
            if tls.raw_data_start != 0 && !executable.mapped(tls.raw_data_start, 0) {
                return Err(LoadError::OutOfRange("TLS data"));
            }
        } else {
            executable.raw_bytes(bytes, tls.raw_data_start, initialized)?;
        }
        if end(initialized, tls.zero_fill_size, "TLS allocation")? > IMAGE_LIMIT {
            return Err(LoadError::Limit("TLS allocation"));
        }
        if tls.index_address == 0 || !executable.mapped(tls.index_address, 4) {
            return Err(LoadError::OutOfRange("TLS index"));
        }
        tls.callbacks = executable.address_table(bytes, tls.callbacks_address, false)?;
        executable.tls = Some(tls);
    }
    Ok(executable)
}
