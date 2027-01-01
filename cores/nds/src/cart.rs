//! Slot-1 cartridge images, the data port and serial backup memory.
//!
//! Games are booted directly from the decrypted ARM9/ARM7 binaries. The
//! immutable image is shared by machine clones and is never put in a state.

use std::{fmt, sync::Arc};

use savestate::{BadState, State, state};

/// Read-only cartridge image source. Implemented for owned buffers and host
/// memory-mapped files so large games can run without being copied into RAM.
pub trait Rom: Send + Sync {
    fn bytes(&self) -> &[u8];
}

impl Rom for Vec<u8> {
    fn bytes(&self) -> &[u8] {
        self
    }
}

impl Rom for Arc<[u8]> {
    fn bytes(&self) -> &[u8] {
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidRom(&'static str),
    UnsupportedDsi,
    EncryptedSecureArea,
    BadState,
    OtherGame,
    SaveSize,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRom(reason) => write!(f, "invalid Nintendo DS image: {reason}"),
            Self::UnsupportedDsi => write!(f, "DSi-only images are not supported in DS mode"),
            Self::EncryptedSecureArea => write!(
                f,
                "the cartridge secure area must be decrypted for direct boot"
            ),
            Self::BadState => write!(
                f,
                "the save state is damaged or has an incompatible version"
            ),
            Self::OtherGame => write!(f, "the save state belongs to another cartridge"),
            Self::SaveSize => write!(
                f,
                "the backup data size does not match a supported save chip"
            ),
        }
    }
}

impl std::error::Error for Error {}
impl From<BadState> for Error {
    fn from(_: BadState) -> Self {
        Self::BadState
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub rom_offset: u32,
    pub entry_address: u32,
    pub ram_address: u32,
    pub size: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub title: String,
    pub game_code: [u8; 4],
    pub maker_code: [u8; 2],
    pub unit_code: u8,
    pub capacity: u8,
    pub arm9: Segment,
    pub arm7: Segment,
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

impl Header {
    pub fn parse(rom: &[u8]) -> Result<Self, Error> {
        if rom.len() < 0x200 || rom.len() > 0x4000_0000 {
            return Err(Error::InvalidRom("image size is outside 512 bytes..1 GiB"));
        }
        if rom[0x12] == 3 {
            return Err(Error::UnsupportedDsi);
        }
        if !matches!(rom[0x12], 0 | 2) {
            return Err(Error::InvalidRom("unrecognized console unit code"));
        }
        let segment = |offset: usize, arm9: bool| -> Result<Segment, Error> {
            let s = Segment {
                rom_offset: word(rom, offset),
                entry_address: word(rom, offset + 4),
                ram_address: word(rom, offset + 8),
                size: word(rom, offset + 12),
            };
            let rom_end = s
                .rom_offset
                .checked_add(s.size)
                .ok_or(Error::InvalidRom("binary ROM range overflows"))?;
            if s.rom_offset < 0x200 || s.size == 0 || rom_end as usize > rom.len() {
                return Err(Error::InvalidRom(
                    "binary is missing or extends beyond the image",
                ));
            }
            let end = s
                .ram_address
                .checked_add(s.size)
                .ok_or(Error::InvalidRom("binary RAM range overflows"))?;
            let main = s.ram_address >= 0x0200_0000 && end <= 0x0240_0000;
            let wram = !arm9 && s.ram_address >= 0x037f_8000 && end <= 0x0381_0000;
            if !main && !wram {
                return Err(Error::InvalidRom("binary destination is outside boot RAM"));
            }
            let entry = s.entry_address & !1;
            let instruction_bytes = if s.entry_address & 1 != 0 { 2 } else { 4 };
            if entry < s.ram_address
                || entry
                    .checked_add(instruction_bytes)
                    .is_none_or(|next| next > end)
            {
                return Err(Error::InvalidRom("entry point is outside its binary"));
            }
            if s.ram_address & 3 != 0 || (s.entry_address & 1 == 0 && entry & 3 != 0) {
                return Err(Error::InvalidRom("unaligned binary or ARM entry point"));
            }
            Ok(s)
        };
        Ok(Self {
            title: String::from_utf8_lossy(&rom[..12])
                .trim_end_matches('\0')
                .to_owned(),
            game_code: rom[12..16].try_into().unwrap(),
            maker_code: rom[16..18].try_into().unwrap(),
            unit_code: rom[0x12],
            capacity: rom[0x14],
            arm9: segment(0x20, true)?,
            arm7: segment(0x30, false)?,
        })
    }
}

/// DS headers do not identify the save chip directly. A host can override
/// the game-code lookup before boot. A raw save selects the chip by length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BackupKind {
    Eeprom512,
    Eeprom8K,
    Eeprom64K,
    Eeprom128K,
    Flash256K,
    #[default]
    Flash512K,
    Flash1M,
    Flash8M,
    Fram32K,
}

impl BackupKind {
    /// With the wrong address width a write can consume the first data byte
    /// as part of the address. Pick the chip before the first SPI command.
    /// Capacities checked against GBATEK (DS Cartridge Backup) and melonDS
    /// (src/ROMList.cpp). Most releases differ only in the region byte.
    fn for_game(code: &[u8; 4]) -> Self {
        match &code[..3] {
            b"ASM" if code[3] == b'K' => Self::Eeprom512,
            b"AH5" | b"AMF" | b"AP2" | b"AYI" => Self::Eeprom512,
            // Mario platformers, Mario & Luigi, Tetris, Kirby and Sonic Rush.
            b"ASM" | b"A2D" | b"A8T" | b"CLJ" | b"ARM" | b"AYW" | b"ATR" | b"ATK" | b"AKW"
            | b"ASC" | b"AZW" | b"ACV" | b"YR9" => Self::Eeprom8K,
            // Scribblenauts (single games), Chrono Trigger, Rune Factory,
            // Dragon Quest, Final Fantasy, Kirby Super Star Ultra and others.
            b"BSL" | b"BH2" | b"YQU" | b"ARF" | b"A6N" | b"BRF" | b"YIV" | b"YV5" | b"YVI"
            | b"YDQ" | b"AFF" | b"YF4" | b"YKW" | b"ACB" | b"A3Y" | b"A2G" | b"YG3" => {
                Self::Eeprom64K
            }
            b"C2S" => Self::Eeprom128K, // Pokémon Mystery Dungeon: Explorers of Sky
            // Mario Kart, Wild World, Metroid Prime Hunters, Nintendogs,
            // Scribblenauts Collection and Explorers of Time/Darkness.
            b"AMC" | b"ADM" | b"AMH" | b"AD2" | b"AD3" | b"AD5" | b"AD7" | b"ADG" | b"TCS"
            | b"YFT" | b"YFY" => Self::Flash256K,
            b"BKI" => Self::Flash1M,                    // Spirit Tracks
            b"VAA" if code[3] == b'V' => Self::Flash8M, // Art Academy (Europe)
            _ => Self::default(),
        }
    }

    pub fn size(self) -> usize {
        match self {
            Self::Eeprom512 => 512,
            Self::Eeprom8K => 8 * 1024,
            Self::Eeprom64K => 64 * 1024,
            Self::Eeprom128K => 128 * 1024,
            Self::Flash256K => 256 * 1024,
            Self::Flash512K => 512 * 1024,
            Self::Flash1M => 1024 * 1024,
            Self::Flash8M => 8 * 1024 * 1024,
            Self::Fram32K => 32 * 1024,
        }
    }

    fn address_bytes(self) -> u8 {
        match self {
            Self::Eeprom512 => 1,
            Self::Eeprom8K | Self::Eeprom64K | Self::Fram32K => 2,
            _ => 3,
        }
    }

    fn page_size(self) -> usize {
        match self {
            Self::Eeprom512 => 16,
            Self::Eeprom8K => 32,
            Self::Eeprom64K | Self::Eeprom128K => 128,
            Self::Fram32K => self.size(),
            _ => 256,
        }
    }

    fn flash(self) -> bool {
        matches!(
            self,
            Self::Flash256K | Self::Flash512K | Self::Flash1M | Self::Flash8M
        )
    }
}

impl State for BackupKind {
    fn save(&self, out: &mut Vec<u8>) {
        (*self as u8).save(out);
    }
    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut n = 0u8;
        n.load(input)?;
        *self = match n {
            0 => Self::Eeprom512,
            1 => Self::Eeprom8K,
            2 => Self::Eeprom64K,
            3 => Self::Eeprom128K,
            4 => Self::Flash256K,
            5 => Self::Flash512K,
            6 => Self::Flash1M,
            7 => Self::Flash8M,
            8 => Self::Fram32K,
            _ => return Err(BadState),
        };
        Ok(())
    }
}

#[derive(Clone)]
pub struct Backup {
    pub kind: BackupKind,
    pub memory: Vec<u8>,
    status: u8,
    selected: bool,
    command: u8,
    count: u32,
    address: u32,
    page: u32,
    wrote: bool,
    infrared_prefix: bool,
}

impl State for Backup {
    fn save(&self, out: &mut Vec<u8>) {
        self.kind.save(out);
        self.memory.save(out);
        self.status.save(out);
        self.selected.save(out);
        self.command.save(out);
        self.count.save(out);
        self.address.save(out);
        self.page.save(out);
        self.wrote.save(out);
        self.infrared_prefix.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        self.kind.load(input)?;
        self.memory.resize(self.kind.size(), 0xff);
        self.memory.load(input)?;
        self.status.load(input)?;
        self.selected.load(input)?;
        self.command.load(input)?;
        self.count.load(input)?;
        self.address.load(input)?;
        self.page.load(input)?;
        self.wrote.load(input)?;
        self.infrared_prefix.load(input)?;
        if self.address as usize >= self.memory.len() || self.page as usize >= self.memory.len() {
            return Err(BadState);
        }
        Ok(())
    }
}

impl Backup {
    pub fn new(kind: BackupKind) -> Self {
        Self {
            kind,
            memory: vec![0xff; kind.size()],
            status: 0,
            selected: false,
            command: 0,
            count: 0,
            address: 0,
            page: 0,
            wrote: false,
            infrared_prefix: false,
        }
    }

    pub fn deselect(&mut self) {
        if self.selected
            && self.kind.flash()
            && matches!(self.command, 0xc7 | 0x60)
            && self.status & 0x0e == 2
        {
            self.memory.fill(0xff);
            self.wrote = true;
        }
        if self.wrote {
            self.status &= !2;
        }
        self.selected = false;
        self.wrote = false;
        self.infrared_prefix = false;
    }

    /// Exchanges one SPI byte. Writes complete at chip deselection; the
    /// model does not impose a host-time delay for EEPROM programming.
    pub fn transfer(&mut self, value: u8) -> u8 {
        if !self.selected {
            self.selected = true;
            self.command = value;
            self.count = 0;
            self.address = 0;
            self.page = 0;
            self.wrote = false;
            if value == 0 && self.kind.flash() {
                // Pokemon's infrared carts prefix FLASH commands by 00h.
                self.infrared_prefix = true;
                return 0xff;
            }
            match value {
                6 => self.status |= 2,
                4 => self.status &= !2,
                _ => {}
            }
            return 0xff;
        }
        if self.infrared_prefix {
            self.selected = false;
            self.infrared_prefix = false;
            return self.transfer(value);
        }
        let n = self.count;
        self.count = self.count.wrapping_add(1);
        match self.command {
            5 => {
                self.status
                    | if self.kind == BackupKind::Eeprom512 {
                        0xf0
                    } else {
                        0
                    }
            }
            0x9f => {
                if !self.kind.flash() {
                    return 0xff;
                }
                let capacity = self.kind.size().trailing_zeros() as u8;
                [0x20, 0x40, capacity][n as usize % 3]
            }
            1 => {
                if self.status & 2 != 0 {
                    self.status = (self.status & 2) | (value & 0x8c);
                    self.wrote = true;
                }
                0xff
            }
            // WRHI/RDHI exist only on the 512-byte EEPROM. Larger
            // EEPROMs and FRAM must ignore these FLASH command bytes.
            0x0a | 0x0b if self.kind != BackupKind::Eeprom512 && !self.kind.flash() => 0xff,
            0x02 | 0x03 | 0x0a | 0x0b | 0x20 | 0xd8 | 0xdb => {
                let address_bytes = self.kind.address_bytes();
                if n < u32::from(address_bytes) {
                    self.address = self.address << 8 | u32::from(value);
                    if n + 1 == u32::from(address_bytes) {
                        if self.kind == BackupKind::Eeprom512 {
                            self.address |= u32::from(self.command & 8 != 0) << 8;
                        }
                        self.address &= (self.memory.len() - 1) as u32;
                        self.page = self.address & !(self.kind.page_size() as u32 - 1);
                        if self.kind.flash()
                            && matches!(self.command, 0x20 | 0xd8 | 0xdb)
                            && self.status & 2 != 0
                        {
                            let size = if self.command == 0xd8 {
                                0x10000
                            } else if self.command == 0xdb {
                                256
                            } else {
                                0x1000
                            };
                            let start = self.address as usize & !(size - 1);
                            let end = (start + size).min(self.memory.len());
                            if self.writable(start) {
                                self.memory[start..end].fill(0xff);
                                self.wrote = true;
                            }
                        }
                    }
                    return 0xff;
                }
                if matches!(self.command, 3 | 0x0b) {
                    // FLASH 0Bh has an extra dummy byte; EEPROM 0Bh is RDHI.
                    if self.command == 0x0b && self.kind.flash() && n == u32::from(address_bytes) {
                        return 0xff;
                    }
                    let out = self.memory[self.address as usize];
                    self.address = (self.address + 1) & (self.memory.len() - 1) as u32;
                    return out;
                }
                if matches!(self.command, 2 | 0x0a) && self.status & 2 != 0 {
                    let i = self.address as usize;
                    if self.writable(i) {
                        if self.kind.flash() && self.command == 2 {
                            self.memory[i] &= value;
                        } else {
                            self.memory[i] = value;
                        }
                        self.wrote = true;
                    }
                    let mask = self.kind.page_size() as u32 - 1;
                    self.address = self.page | (self.address + 1) & mask;
                }
                0xff
            }
            _ => 0xff,
        }
    }

    fn writable(&self, address: usize) -> bool {
        let first_protected = match self.status >> 2 & 3 {
            0 => self.memory.len(),
            1 => self.memory.len() * 3 / 4,
            2 => self.memory.len() / 2,
            _ => 0,
        };
        address < first_protected
    }
}

#[derive(Clone)]
pub struct Cart {
    pub header: Header,
    pub rom: Arc<dyn Rom>,
    pub overlay: Option<(u32, [u8; 8])>,
    pub hash: u64,
    pub backup: Backup,
    aux_control: u16,
    aux_data: u8,
    control: u32,
    command: [u8; 8],
    address: u32,
    remaining: u32,
    transfer_kind: u8,
    pub irq_pending: bool,
}

state!(Cart {
    backup,
    aux_control,
    aux_data,
    control,
    command,
    address,
    remaining,
    transfer_kind,
    irq_pending
});

fn fold_chunks(mut hash: u64, data: &[u8]) -> u64 {
    for chunk in data.chunks(8) {
        let mut bytes = [0; 8];
        bytes[..chunk.len()].copy_from_slice(chunk);
        hash = (hash ^ u64::from_le_bytes(bytes)).wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// FNV-1a hash over length, header and 64 sampled 4 KiB blocks plus the last
/// 4 KiB, avoiding a full read of large images on startup.
pub fn hash_rom(rom: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    hash = fold_chunks(hash, &(rom.len() as u64).to_le_bytes());
    let header_len = 0x200.min(rom.len());
    hash = fold_chunks(hash, &rom[..header_len]);
    let step = rom.len() / 64;
    for i in 0..64 {
        let start = i * step;
        let end = (start + 4096).min(rom.len());
        if start < end {
            hash = fold_chunks(hash, &rom[start..end]);
        }
    }
    let last_start = rom.len().saturating_sub(4096);
    fold_chunks(hash, &rom[last_start..])
}

impl Cart {
    #[allow(dead_code)]
    pub fn parse(rom: &[u8]) -> Result<Self, Error> {
        Self::with_rom(Arc::new(rom.to_vec()))
    }

    pub fn with_rom(rom: Arc<dyn Rom>) -> Result<Self, Error> {
        let bytes = rom.bytes();
        let header = Header::parse(bytes)?;
        // Official retail secure data begins with two replacement UDFs in
        // dumps with the KEY1 layer removed. Do not execute encrypted code.
        let secure = header.arm9.rom_offset as usize;
        let secure_id = bytes.get(secure..secure + 8);
        let replacement_id = [0xff, 0xde, 0xff, 0xe7, 0xff, 0xde, 0xff, 0xe7];
        if header.arm9.rom_offset == 0x4000
            && bytes[0x15c..0x15e] == [0x56, 0xcf]
            && secure_id.is_some_and(|b| b != replacement_id && b != b"encryObj" && b != [0; 8])
        {
            return Err(Error::EncryptedSecureArea);
        }
        let hash = hash_rom(bytes);
        let overlay = (header.arm9.rom_offset == 0x4000 && secure_id == Some(b"encryObj"))
            .then_some((secure as u32, replacement_id));
        let backup = Backup::new(BackupKind::for_game(&header.game_code));
        Ok(Self {
            header,
            rom,
            overlay,
            hash,
            backup,
            aux_control: 0,
            aux_data: 0,
            control: 0x2000_0000,
            command: [0; 8],
            address: 0,
            remaining: 0,
            transfer_kind: 0xff,
            irq_pending: false,
        })
    }

    /// Reads one byte from ROM, consulting the secure-area overlay if present.
    pub fn read_rom(&self, address: usize) -> u8 {
        if let Some((offset, patch)) = self.overlay {
            let offset = offset as usize;
            if (offset..offset + patch.len()).contains(&address) {
                return patch[address - offset];
            }
        }
        self.rom.bytes().get(address).copied().unwrap_or(0xff)
    }

    pub fn binary(&self, arm9: bool) -> Vec<u8> {
        let s = if arm9 {
            self.header.arm9
        } else {
            self.header.arm7
        };
        let start = s.rom_offset as usize;
        let len = s.size as usize;
        let mut data = vec![0xff; len];
        let rom = self.rom.bytes();
        if start < rom.len() {
            let available = (rom.len() - start).min(len);
            data[..available].copy_from_slice(&rom[start..start + available]);
        }
        if let Some((offset, patch)) = self.overlay {
            let offset = offset as usize;
            let patch_end = offset + patch.len();
            let end = start + len;
            if offset < end && patch_end > start {
                let overlap_start = offset.max(start);
                let overlap_end = patch_end.min(end);
                let dest = overlap_start - start..overlap_end - start;
                let src = overlap_start - offset..overlap_end - offset;
                data[dest].copy_from_slice(&patch[src]);
            }
        }
        data
    }

    pub fn set_backup_kind(&mut self, kind: BackupKind) {
        if self.backup.kind != kind {
            self.backup = Backup::new(kind);
        }
    }

    pub fn save_data(&self) -> &[u8] {
        &self.backup.memory
    }

    pub fn load_save_data(&mut self, data: &[u8]) -> Result<(), Error> {
        let kind = match data.len() {
            512 => BackupKind::Eeprom512,
            8192 => BackupKind::Eeprom8K,
            32768 => BackupKind::Fram32K,
            65536 => BackupKind::Eeprom64K,
            131072 => BackupKind::Eeprom128K,
            262144 => BackupKind::Flash256K,
            524288 => BackupKind::Flash512K,
            1048576 => BackupKind::Flash1M,
            8388608 => BackupKind::Flash8M,
            _ => return Err(Error::SaveSize),
        };
        self.set_backup_kind(kind);
        self.backup.memory.copy_from_slice(data);
        Ok(())
    }

    pub fn data_ready(&self) -> bool {
        self.remaining != 0
    }
    pub fn transfer_active(&self) -> bool {
        self.control & 0x8000_0000 != 0
    }

    pub fn read_register(&self, reg: u32) -> u8 {
        match reg & 0xfff {
            0x1a0..=0x1a1 => (self.aux_control >> ((reg & 1) * 8)) as u8,
            0x1a2 => self.aux_data,
            0x1a4..=0x1a7 => (self.control >> ((reg & 3) * 8)) as u8,
            _ => 0,
        }
    }

    pub fn write_register(&mut self, reg: u32, value: u8) {
        match reg & 0xfff {
            0x1a0..=0x1a1 => {
                let shift = (reg & 1) * 8;
                self.aux_control =
                    (self.aux_control & !(0xff << shift) | u16::from(value) << shift) & 0xe043;
                if self.aux_control & 0x8000 == 0 {
                    self.backup.deselect();
                }
            }
            0x1a2 => {
                if self.aux_control & 0xa000 == 0xa000 {
                    self.aux_data = self.backup.transfer(value);
                    if self.aux_control & 0x40 == 0 {
                        self.backup.deselect();
                    }
                }
            }
            0x1a4..=0x1a7 => {
                let shift = (reg & 3) * 8;
                let reset = self.control & 0x2000_0000;
                self.control =
                    (self.control & !(0xff << shift) | u32::from(value) << shift) & !0x0080_8000;
                self.control |= reset;
                if self.remaining != 0 {
                    self.control |= 0x0080_0000;
                }
                if reg & 0xfff == 0x1a7 && value & 0x80 != 0 {
                    self.start_transfer();
                }
            }
            0x1a8..=0x1af => self.command[(reg & 7) as usize] = value,
            _ => {}
        }
    }

    fn start_transfer(&mut self) {
        self.irq_pending = false;
        let size = self.control >> 24 & 7;
        self.remaining = match size {
            0 => 0,
            7 => 4,
            n => 0x100 << n,
        };
        self.transfer_kind = self.command[0];
        self.address = u32::from_be_bytes(self.command[1..5].try_into().unwrap());
        if self.transfer_kind == 0xb7 && self.address < 0x8000 {
            self.address = 0x8000 | self.address & 0x1ff;
        }
        if self.remaining != 0 {
            self.control |= 0x8080_0000;
        } else {
            self.finish_transfer();
        }
    }

    fn finish_transfer(&mut self) {
        self.control &= !0x8080_0000;
        self.irq_pending |= self.aux_control & 0x4000 != 0;
    }

    fn chip_size(&self) -> usize {
        let declared = 0x20000usize
            .checked_shl(u32::from(self.header.capacity))
            .unwrap_or(0);
        declared
            .min(0x4000_0000)
            .max(self.rom.bytes().len().next_power_of_two())
    }

    pub fn chip_id(&self) -> u32 {
        let megabytes = self.chip_size().div_ceil(1024 * 1024).max(1);
        let size_code = if megabytes >= 256 {
            0x100 - megabytes / 256
        } else {
            megabytes - 1
        };
        0xc2 | ((size_code as u32 & 0xff) << 8) | if megabytes > 64 { 0x8000_0000 } else { 0 }
    }

    /// One 32-bit data-port read consumes one ready word. Transfer timing
    /// is supplied by the machine scheduler, not by the host wall clock.
    pub fn read_data(&mut self) -> u32 {
        if self.remaining == 0 {
            return 0xffff_ffff;
        }
        let data = match self.transfer_kind {
            0x90 | 0xb8 => self.chip_id(),
            0x00 | 0xb7 => {
                let bytes = std::array::from_fn(|n| {
                    let mut address = self.address.wrapping_add(n as u32) as usize;
                    if self.transfer_kind == 0 {
                        address &= 0x1ff;
                    } else {
                        // Retail ROM transfers wrap inside their 4 KiB page.
                        address = (self.address as usize & !0xfff) | (address & 0xfff);
                        address &= self.chip_size() - 1;
                        if address < 0x8000 {
                            address = 0x8000 | address & 0x1ff;
                        }
                    }
                    self.read_rom(address)
                });
                u32::from_le_bytes(bytes)
            }
            _ => 0xffff_ffff,
        };
        self.address = (self.address & !0xfff) | self.address.wrapping_add(4) & 0xfff;
        self.remaining = self.remaining.saturating_sub(4);
        if self.remaining == 0 {
            self.finish_transfer();
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        let mut rom = vec![0; 0x9000];
        rom[..4].copy_from_slice(b"TEST");
        for (offset, value) in [
            (0x20, 0x4000u32),
            (0x24, 0x0200_0000),
            (0x28, 0x0200_0000),
            (0x2c, 4),
            (0x30, 0x8000),
            (0x34, 0x0380_0000),
            (0x38, 0x0380_0000),
            (0x3c, 4),
        ] {
            rom[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        rom[0x8000..0x8008].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        rom
    }

    #[test]
    fn validates_binaries_without_requiring_a_copyrighted_logo() {
        let rom = image();
        let h = Header::parse(&rom).unwrap();
        assert_eq!(h.title, "TEST");
        assert_eq!(h.arm7.ram_address, 0x0380_0000);
        let mut bad = rom.clone();
        bad[0x2c..0x30].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Header::parse(&bad).is_err());
        bad = rom.clone();
        bad[0x28..0x2c].copy_from_slice(&0x0400_0000u32.to_le_bytes());
        assert!(Header::parse(&bad).is_err());
        bad = rom.clone();
        bad[0x24..0x28].copy_from_slice(&0x0200_1000u32.to_le_bytes());
        assert!(Header::parse(&bad).is_err());
        bad = rom.clone();
        bad[0x2c..0x30].copy_from_slice(&3u32.to_le_bytes());
        assert!(Header::parse(&bad).is_err());
        assert!(Header::parse(&rom[..0x1ff]).is_err());
    }

    #[test]
    fn dsi_enhanced_is_allowed_and_dsi_only_is_explicit() {
        let mut rom = image();
        rom[0x12] = 2;
        assert!(Cart::parse(&rom).is_ok());
        rom[0x12] = 3;
        assert!(matches!(Cart::parse(&rom), Err(Error::UnsupportedDsi)));
    }

    #[test]
    fn direct_boot_accepts_and_destroys_an_unencrypted_secure_id() {
        let mut rom = image();
        rom[0x15c..0x15e].copy_from_slice(&[0x56, 0xcf]);
        rom[0x4000..0x4008].copy_from_slice(b"encryObj");
        let cart = Cart::parse(&rom).unwrap();
        assert_eq!(
            (0x4000..0x4008).map(|a| cart.read_rom(a)).collect::<Vec<_>>(),
            [0xff, 0xde, 0xff, 0xe7, 0xff, 0xde, 0xff, 0xe7]
        );
        assert_eq!(&cart.rom.bytes()[0x4000..0x4008], b"encryObj");
        assert_eq!(
            &cart.binary(true)[..],
            &[0xff, 0xde, 0xff, 0xe7]
        );
        rom[0x4000] = 1;
        assert!(matches!(Cart::parse(&rom), Err(Error::EncryptedSecureArea)));
    }

    fn spi(backup: &mut Backup, bytes: &[u8]) -> Vec<u8> {
        let out = bytes.iter().map(|&b| backup.transfer(b)).collect();
        backup.deselect();
        out
    }

    #[test]
    fn fresh_saves_use_the_game_code_until_the_host_or_a_save_selects_a_chip() {
        let mut rom = image();
        for (code, size) in [
            (b"ASMK", 512),
            (b"ASME", 8192),
            (b"BSLP", 65536),
            (b"C2SE", 131072),
            (b"TCSE", 262144),
            (b"AMCJ", 262144),
            (b"IREO", 524288),
            (b"BKIP", 1048576),
            (b"TEST", 524288),
        ] {
            rom[12..16].copy_from_slice(code);
            assert_eq!(Cart::parse(&rom).unwrap().save_data().len(), size);
        }
        rom[12..16].copy_from_slice(b"TCSE");
        let mut cart = Cart::parse(&rom).unwrap();
        cart.set_backup_kind(BackupKind::Fram32K);
        assert_eq!(cart.save_data().len(), 32768);
        let old_save = vec![0x5a; 524288];
        cart.load_save_data(&old_save).unwrap();
        assert_eq!(cart.save_data(), old_save);
        assert_eq!(cart.backup.kind, BackupKind::Flash512K);
    }

    #[test]
    fn auxspi_round_trips_the_first_write_on_a_two_byte_address_cart() {
        let mut rom = image();
        rom[12..16].copy_from_slice(b"A2DE");
        let mut cart = Cart::parse(&rom).unwrap();
        cart.write_register(0x1a1, 0xa0);
        cart.write_register(0x1a2, 6);
        cart.write_register(0x1a0, 0x40);
        for byte in [2, 0x12, 0x34, 0x56] {
            cart.write_register(0x1a2, byte);
        }
        cart.write_register(0x1a0, 0);
        cart.write_register(0x1a2, 0x78);
        assert_eq!(&cart.save_data()[0x1234..0x1236], &[0x56, 0x78]);

        let mut reboot = Cart::parse(&rom).unwrap();
        reboot.load_save_data(cart.save_data()).unwrap();
        assert_eq!(
            &spi(&mut reboot.backup, &[3, 0x12, 0x34, 0, 0])[3..],
            &[0x56, 0x78]
        );
    }

    #[test]
    fn regular_eeprom_ignores_flash_and_small_eeprom_commands() {
        let mut b = Backup::new(BackupKind::Eeprom8K);
        spi(&mut b, &[0, 6]);
        assert_eq!(spi(&mut b, &[5, 0])[1], 0);
        spi(&mut b, &[6]);
        spi(&mut b, &[0x0a, 0, 0, 1, 2]);
        assert_eq!(b.memory[..2], [0xff, 0xff]);
        spi(&mut b, &[2, 0, 0, 3]);
        assert_eq!(spi(&mut b, &[0x0b, 0, 0, 0])[3], 0xff);
        assert_eq!(spi(&mut b, &[3, 0, 0, 0])[3], 3);
    }

    #[test]
    fn eeprom_requires_write_enable_and_wraps_inside_a_page() {
        let mut b = Backup::new(BackupKind::Eeprom512);
        spi(&mut b, &[2, 15, 0x11]);
        assert_eq!(b.memory[15], 0xff);
        spi(&mut b, &[6]);
        spi(&mut b, &[2, 15, 0x12, 0x34]);
        assert_eq!(b.memory[15], 0x12);
        assert_eq!(b.memory[0], 0x34);
        assert_eq!(spi(&mut b, &[5, 0])[1], 0xf0);
        spi(&mut b, &[6]);
        spi(&mut b, &[0x0a, 3, 0xab]);
        assert_eq!(spi(&mut b, &[0x0b, 3, 0])[2], 0xab);
    }

    #[test]
    fn flash_program_erase_and_ir_prefix() {
        let mut b = Backup::new(BackupKind::Flash512K);
        spi(&mut b, &[0, 6]);
        spi(&mut b, &[0, 2, 0, 1, 2, 0x0f]);
        assert_eq!(spi(&mut b, &[0, 3, 0, 1, 2, 0])[5], 0x0f);
        spi(&mut b, &[6]);
        spi(&mut b, &[2, 0, 1, 2, 0xf0]);
        assert_eq!(b.memory[0x102], 0);
        spi(&mut b, &[6]);
        spi(&mut b, &[0x20, 0, 1, 2]);
        assert_eq!(b.memory[0x102], 0xff);
    }

    #[test]
    fn data_port_completes_and_raises_a_single_block_irq() {
        let mut c = Cart::parse(&image()).unwrap();
        c.write_register(0x1a1, 0xc0);
        for (n, b) in [0xb7, 0, 0, 0x80, 0, 0, 0, 0].into_iter().enumerate() {
            c.write_register(0x1a8 + n as u32, b);
        }
        c.write_register(0x1a7, 0x87);
        assert!(c.data_ready());
        assert_eq!(c.read_data(), 0x0403_0201);
        assert!(!c.data_ready());
        assert!(!c.transfer_active());
        assert!(c.irq_pending);
    }

    #[test]
    fn data_port_mirrors_rom_and_wraps_within_the_selected_page() {
        let mut rom = image();
        rom[0x8ffc..0x9000].copy_from_slice(&[9, 10, 11, 12]);
        let mut c = Cart::parse(&rom).unwrap();
        for (n, b) in [0xb7, 0, 2, 0x8f, 0xfc, 0, 0, 0].into_iter().enumerate() {
            c.write_register(0x1a8 + n as u32, b);
        }
        c.write_register(0x1a7, 0x81);
        assert_eq!(c.read_data(), 0x0c0b_0a09);
        assert_eq!(c.read_data(), 0x0403_0201);
    }

    #[test]
    fn backup_states_restore_their_chip_size_before_loading_memory() {
        let mut small = Backup::new(BackupKind::Eeprom512);
        small.memory[5] = 0x34;
        let mut bytes = Vec::new();
        small.save(&mut bytes);
        let mut restored = Backup::new(BackupKind::Flash512K);
        restored.load(&mut bytes.as_slice()).unwrap();
        assert_eq!(restored.kind, BackupKind::Eeprom512);
        assert_eq!(restored.memory.len(), 512);
        assert_eq!(restored.memory[5], 0x34);
    }

    #[test]
    fn clones_share_rom_and_states_exclude_it() {
        let c = Cart::parse(&image()).unwrap();
        assert!(Arc::ptr_eq(&c.rom, &c.clone().rom));
        let mut state = Vec::new();
        c.save(&mut state);
        assert!(state.len() < c.backup.memory.len() + 256);
    }

    struct MockRom(Vec<u8>);
    impl Rom for MockRom {
        fn bytes(&self) -> &[u8] {
            &self.0
        }
    }

    #[test]
    fn rom_trait_and_with_rom_preserves_pointer_without_copying() {
        let v = vec![1u8, 2, 3];
        assert_eq!(v.bytes(), &[1, 2, 3]);
        let a: Arc<[u8]> = Arc::from([4u8, 5, 6].as_slice());
        assert_eq!(a.bytes(), &[4, 5, 6]);

        let raw = image();
        let mock = Arc::new(MockRom(raw));
        let expected_ptr = mock.0.as_ptr();
        let cart = Cart::with_rom(mock).unwrap();
        assert_eq!(cart.rom.bytes().as_ptr(), expected_ptr);
    }

    #[test]
    fn hash_rom_samples_blocks_and_ignores_unsampled_bytes() {
        let mut base = vec![0u8; 1024 * 1024];
        let raw_hdr = image();
        base[..raw_hdr.len()].copy_from_slice(&raw_hdr);
        let h0 = hash_rom(&base);

        // Byte 5000 is between block 0 (0..4096) and block 1 (16384..20480); unsampled.
        let mut unsampled = base.clone();
        unsampled[5000] ^= 0x55;
        assert_eq!(hash_rom(&unsampled), h0);

        // Byte 16384 is the start of sampled block 1.
        let mut sampled = base.clone();
        sampled[16384] ^= 0x55;
        assert_ne!(hash_rom(&sampled), h0);

        // Header byte (0x10) is sampled.
        let mut header_change = base.clone();
        header_change[0x10] ^= 0x55;
        assert_ne!(hash_rom(&header_change), h0);

        // Last 4 KiB block is sampled.
        let mut tail_change = base.clone();
        let tail_idx = base.len() - 1;
        tail_change[tail_idx] ^= 0x55;
        assert_ne!(hash_rom(&tail_change), h0);

        // Length is sampled.
        let mut len_change = base.clone();
        len_change.push(0);
        assert_ne!(hash_rom(&len_change), h0);
    }

    #[test]
    fn secure_area_overlay_replaces_marker_without_modifying_underlying_rom() {
        let mut raw = image();
        raw[0x15c..0x15e].copy_from_slice(&[0x56, 0xcf]);
        raw[0x4000..0x4008].copy_from_slice(b"encryObj");
        let mock = Arc::new(MockRom(raw));
        let cart = Cart::with_rom(mock.clone()).unwrap();

        // The mock's backing storage remains untouched.
        assert_eq!(&mock.0[0x4000..0x4008], b"encryObj");
        assert_eq!(&cart.rom.bytes()[0x4000..0x4008], b"encryObj");

        // Overlay is registered and consulted by reads.
        assert_eq!(
            cart.overlay,
            Some((0x4000, [0xff, 0xde, 0xff, 0xe7, 0xff, 0xde, 0xff, 0xe7]))
        );
        let read: Vec<u8> = (0x4000..0x4008).map(|a| cart.read_rom(a)).collect();
        assert_eq!(read, [0xff, 0xde, 0xff, 0xe7, 0xff, 0xde, 0xff, 0xe7]);
    }
}
