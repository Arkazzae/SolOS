//! Each console's memory as RetroAchievements addresses it (rcheevos's rc_consoleinfo.c): a set's
//! address is in one of the console's regions, which says where that memory is on the console itself
//! (its real address, as a libretro core's memory descriptors name it) and what it is. The game host
//! reads a real address from its core's memory; mirrors lead to what they mirror, so a set that reads
//! the NES's RAM at $0800 reads it at $0000.

/// What a region of memory is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    SystemRam,
    SaveRam,
    VideoRam,
    ReadOnly,
    HardwareController,
    /// Another region seen again (a mirror, echo RAM).
    VirtualRam,
    Unused,
}

/// A range of RetroAchievements' addresses, first to last, and the real address of its first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Region {
    pub start: u32,
    pub end: u32,
    pub real: u32,
    pub kind: Kind,
    pub name: &'static str,
}

const fn r(start: u32, end: u32, real: u32, kind: Kind, name: &'static str) -> Region {
    Region { start, end, real, kind, name }
}

use Kind::*;

/// https://wiki.nesdev.com/w/index.php/CPU_memory_map
const NES: [Region; 11] = [
    r(0x0000, 0x07FF, 0x0000, SystemRam, "System RAM"),
    r(0x0800, 0x0FFF, 0x0000, VirtualRam, "Mirror RAM"),
    r(0x1000, 0x17FF, 0x0000, VirtualRam, "Mirror RAM"),
    r(0x1800, 0x1FFF, 0x0000, VirtualRam, "Mirror RAM"),
    r(0x2000, 0x2007, 0x2000, HardwareController, "PPU Register"),
    r(0x2008, 0x3FFF, 0x2008, VirtualRam, "Mirrored PPU Register"),
    r(0x4000, 0x4017, 0x4000, HardwareController, "APU and I/O register"),
    r(0x4018, 0x401F, 0x4018, HardwareController, "APU and I/O test register"),
    r(0x4020, 0x5FFF, 0x4020, ReadOnly, "Cartridge data"),
    r(0x6000, 0x7FFF, 0x6000, SaveRam, "Cartridge RAM"),
    r(0x8000, 0xFFFF, 0x8000, ReadOnly, "Cartridge ROM"),
];

/// Save RAM and the SA-1's I-RAM are placed past the 24-bit bus, as they may be anywhere on it.
const SNES: [Region; 3] = [
    r(0x000000, 0x01FFFF, 0x7E0000, SystemRam, "System RAM"),
    r(0x020000, 0x09FFFF, 0x1000000, SaveRam, "Cartridge RAM"),
    r(0x0A0000, 0x0A07FF, 0x1080000, SystemRam, "I-RAM (SA-1)"),
];

/// The Game Boy Color's, which the Game Boy's folder uses too: it may hold .gbc games, and the core goes by the
/// cartridge's header, not the folder. Work RAM's banks 2-7 and the cartridge RAM's banks 1-15 are past the bus;
/// a monochrome game has no banks 2-7, which read as 0.
const GBC: [Region; 18] = [
    r(0x000000, 0x0000FF, 0x000000, HardwareController, "Interrupt vector"),
    r(0x000100, 0x00014F, 0x000100, ReadOnly, "Cartridge header"),
    r(0x000150, 0x003FFF, 0x000150, ReadOnly, "Cartridge ROM (fixed)"),
    r(0x004000, 0x007FFF, 0x004000, ReadOnly, "Cartridge ROM (paged)"),
    r(0x008000, 0x0097FF, 0x008000, VideoRam, "Tile RAM"),
    r(0x009800, 0x009BFF, 0x009800, VideoRam, "BG1 map data"),
    r(0x009C00, 0x009FFF, 0x009C00, VideoRam, "BG2 map data"),
    r(0x00A000, 0x00BFFF, 0x00A000, SaveRam, "Cartridge RAM (bank 0)"),
    r(0x00C000, 0x00CFFF, 0x00C000, SystemRam, "System RAM (bank 0)"),
    r(0x00D000, 0x00DFFF, 0x00D000, SystemRam, "System RAM (bank 1)"),
    r(0x00E000, 0x00FDFF, 0x00C000, VirtualRam, "Echo RAM"),
    r(0x00FE00, 0x00FE9F, 0x00FE00, VideoRam, "Sprite RAM"),
    r(0x00FEA0, 0x00FEFF, 0x00FEA0, Unused, ""),
    r(0x00FF00, 0x00FF7F, 0x00FF00, HardwareController, "Hardware I/O"),
    r(0x00FF80, 0x00FFFE, 0x00FF80, SystemRam, "Quick RAM"),
    r(0x00FFFF, 0x00FFFF, 0x00FFFF, HardwareController, "Interrupt enable"),
    r(0x010000, 0x015FFF, 0x010000, SystemRam, "System RAM (banks 2-7)"),
    r(0x016000, 0x033FFF, 0x016000, SaveRam, "Cartridge RAM (banks 1-15)"),
];

/// http://problemkaputt.de/gbatek-gba-memory-map.htm
const GBA: [Region; 3] = [
    r(0x000000, 0x007FFF, 0x03000000, SystemRam, "System RAM"),
    r(0x008000, 0x047FFF, 0x02000000, SystemRam, "System RAM"),
    r(0x048000, 0x057FFF, 0x0E000000, SaveRam, "Save RAM"),
];

/// RDRAM, then the Expansion Pak's.
const N64: [Region; 3] = [
    r(0x000000, 0x1FFFFF, 0x80000000, SystemRam, "System RAM"),
    r(0x200000, 0x3FFFFF, 0x80200000, SystemRam, "System RAM"),
    r(0x400000, 0x7FFFFF, 0x80400000, SystemRam, "System RAM"),
];

// RetroAchievements gives DTCM a fixed address independent of the ARM9's CP15 mapping.
const NDS: [Region; 3] = [
    r(0, 0x003FFFFF, 0x02000000, SystemRam, "System RAM"),
    r(0x00400000, 0x00FFFFFF, 0x02400000, Unused, "DSi only"),
    r(0x01000000, 0x01003FFF, 0x0E000000, SystemRam, "Data TCM"),
];

const PS1: [Region; 3] = [
    r(0x000000, 0x00FFFF, 0x00000000, SystemRam, "Kernel RAM"),
    r(0x010000, 0x1FFFFF, 0x00010000, SystemRam, "System RAM"),
    r(0x200000, 0x2003FF, 0x1F800000, SystemRam, "Scratchpad RAM"),
];

/// A console's regions, by Sol's name for it; none for a console RetroAchievements has no map of.
pub fn regions(sys: &str) -> &'static [Region] {
    match sys {
        "nes" => &NES,
        "snes" => &SNES,
        "gb" | "gbc" => &GBC,
        "gba" => &GBA,
        "n64" => &N64,
        "nds" => &NDS,
        "ps1" => &PS1,
        _ => &[],
    }
}

/// RetroAchievements' number for a console (rc_consoles.h), by Sol's name for it.
pub fn id(sys: &str) -> Option<u32> {
    Some(match sys {
        "n64" => 2,
        "snes" => 3,
        "gb" => 4,
        "gba" => 5,
        "gbc" => 6,
        "nes" => 7,
        "ps1" => 12,
        "nds" => 18,
        _ => return None,
    })
}

/// The real address of a RetroAchievements address and its region's kind, None outside every region.
/// A mirror of a few bytes repeated over a larger range (the NES's PPU registers, every 8 bytes) leads
/// to the same bytes each time round.
pub fn real(sys: &str, address: u32) -> Option<(u32, Kind)> {
    let regions = regions(sys);
    let i = regions.partition_point(|r| r.end < address);
    let region = regions.get(i).filter(|r| r.start <= address)?;
    let offset = address - region.start;
    let real = match (sys, region.kind, region.real) {
        ("nes", VirtualRam, 0x0000) => offset % 0x800,
        ("nes", VirtualRam, 0x2008) => 0x2000 + (address - 0x2000) % 8,
        _ => region.real + offset,
    };
    Some((real, region.kind))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_in_order_and_whole() {
        for sys in ["nes", "snes", "gb", "gbc", "gba", "nds", "n64", "ps1"] {
            let regions = regions(sys);
            assert_eq!(regions[0].start, 0, "{sys}");
            for pair in regions.windows(2) {
                assert_eq!(pair[0].end + 1, pair[1].start, "{sys}: {:?}", pair[1]);
            }
            assert!(id(sys).is_some());
        }
        assert!(regions("pico8").is_empty());
    }

    #[test]
    fn real_addresses() {
        assert_eq!(real("nes", 0x0042), Some((0x0042, SystemRam)));
        assert_eq!(real("nes", 0x0842), Some((0x0042, VirtualRam)));
        assert_eq!(real("nes", 0x1FFF), Some((0x07FF, VirtualRam)));
        assert_eq!(real("nes", 0x200A), Some((0x2002, VirtualRam)));
        assert_eq!(real("nes", 0x6001), Some((0x6001, SaveRam)));
        assert_eq!(real("nes", 0x10000), None);
        assert_eq!(real("snes", 0x01FFFF), Some((0x7FFFFF, SystemRam)));
        assert_eq!(real("snes", 0x020010), Some((0x1000010, SaveRam)));
        assert_eq!(real("gb", 0xE010), Some((0xC010, VirtualRam)));
        assert_eq!(real("gbc", 0x010000), Some((0x010000, SystemRam)));
        // A Color game kept in the Game Boy's folder is read with the same map.
        assert_eq!(real("gb", 0x015FFF), Some((0x015FFF, SystemRam)));
        assert_eq!(real("gb", 0x016000), Some((0x016000, SaveRam)));
        assert_eq!(regions("gb"), regions("gbc"));
        assert_eq!(real("gba", 0x008004), Some((0x02000004, SystemRam)));
        assert_eq!(real("gba", 0x048000), Some((0x0E000000, SaveRam)));
        assert_eq!(real("nds", 0x003FFFFF), Some((0x023FFFFF, SystemRam)));
        assert_eq!(real("nds", 0x00400000), Some((0x02400000, Unused)));
        assert_eq!(real("nds", 0x01003FFF), Some((0x0E003FFF, SystemRam)));
        assert_eq!(real("nds", 0x01004000), None);
        assert_eq!(real("n64", 0x200000), Some((0x80200000, SystemRam)));
        assert_eq!(real("ps1", 0x200010), Some((0x1F800010, SystemRam)));
    }
}
