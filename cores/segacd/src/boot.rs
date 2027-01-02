//! Direct CD boot for homebrew. No ROM image is mapped. The small reset
//! and interrupt handlers below only set up the guest's entry points.
use crate::main_bus::Main;

pub const UNHANDLED: u32 = 0x180;
pub const CDBIOS: u32 = 0x5f22;

fn long(bytes: &[u8], offset: usize) -> usize {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize
}

fn write_long(bytes: &mut [u8], offset: usize, n: u32) {
    bytes[offset..offset + 4].copy_from_slice(&n.to_be_bytes());
}

fn code(bytes: &mut [u8], offset: usize, words: &[u16]) {
    for (i, w) in words.iter().enumerate() {
        let at = offset + i * 2;
        bytes[at..at + 2].copy_from_slice(&w.to_be_bytes());
    }
}

fn program(area: &[u8], at: usize) -> Result<(&[u8], usize), String> {
    let addr = long(area, at);
    let len = long(area, at + 4);
    let entry = long(area, at + 8);
    if addr < 0x200
        || addr > area.len()
        || len > area.len() - addr
        || entry >= len
        || (entry | addr | len) & 1 != 0
    {
        return Err("invalid offset or length in Sega CD boot area".into());
    }
    Ok((&area[addr..addr + len], entry))
}

pub fn install(bus: &mut Main) -> Result<(), String> {
    let area = bus.cd.disc.boot_area();
    let regions = &area[0x1f0..0x200];
    bus.version = if regions.contains(&b'U') {
        0x80
    } else if regions.contains(&b'E') {
        0xc0
    } else if regions.contains(&b'J') {
        0
    } else {
        0x80
    };

    // The first sector has $600 bytes for the IP. The extended layout
    // names its continuation in the header, starting at sector one.
    let (ip, entry) = program(&area, 0x30)?;
    let prefix = if long(&area, 0x30) >= 0x800 { 0x600 } else { 0 };
    bus.work[..prefix].copy_from_slice(&area[0x200..0x200 + prefix]);
    bus.work[prefix..prefix + ip.len()].copy_from_slice(ip);
    bus.cd.word[..prefix + ip.len()].copy_from_slice(&bus.work[..prefix + ip.len()]);
    let start = if prefix != 0 && (entry != 0 || bus.work[..prefix].iter().all(|&b| b == 0)) {
        prefix + entry
    } else {
        entry
    };

    let vectors = &mut bus.vectors;
    for vector in 2..64 {
        write_long(vectors, vector * 4, UNHANDLED);
    }
    write_long(vectors, 0, 0xfffd00);
    write_long(vectors, 4, 0xff0000 + start as u32);
    write_long(vectors, 0x78, 0xfffd06); // V-INT
    write_long(vectors, 0x70, 0xfffd0c); // H-INT
    code(
        &mut bus.work,
        0xfd06,
        &[0x4ef9, 0, 0x0100, 0x4ef9, 0, 0x010a],
    );
    // The default vertical interrupt requests a level 2 on the sub CPU.
    code(vectors, 0x100, &[0x13fc, 1, 0x00a1, 0x2000, 0x4e73, 0x4e73]);

    if long(&area, 0x44) == 0 {
        // A main-only image can still install its own sub CPU vectors
        // through the program window and release reset.
        bus.cd.control = 2;
        bus.cd.reset = true;
        return Ok(());
    }
    let (sp, offset) = program(&area, 0x40)?;
    let module = &sp[offset..];
    if module.len() < 0x26 {
        return Err("truncated Sega CD subprogram header".into());
    }
    let table = long(module, 0x18);
    if table < 0x20 || table & 1 != 0 || table > module.len() - 6 {
        return Err("invalid Sega CD subprogram entry table".into());
    }
    let mut addr = [0x0300; 3]; // optional slots return immediately
    for (i, slot) in addr.iter_mut().enumerate() {
        let pos = table + i * 2;
        let rel = u16::from_be_bytes([module[pos], module[pos + 1]]) as i16;
        if rel == 0 && i != 1 {
            continue;
        }
        let target = table.wrapping_add_signed(rel as isize);
        if rel == 0 || target & 1 != 0 || target < 0x20 || target >= module.len() {
            return Err("invalid Sega CD subprogram callback".into());
        }
        *slot = 0x6000 + (offset + target) as u16;
    }

    let ram = &mut bus.cd.prg;
    ram[0x6000..0x6000 + sp.len()].copy_from_slice(sp);
    for vector in 2..64 {
        write_long(ram, vector * 4, UNHANDLED);
    }
    write_long(ram, 0, 0x5e00);
    write_long(ram, 4, 0x200);
    for level in 1..=7 {
        let dispatch = 0x5f76 + (level - 1) * 6;
        write_long(ram, (24 + level) * 4, dispatch as u32);
        code(ram, dispatch, &[0x4e73]); // RTE
    }
    // init(), unmask interrupts, main(0), sleep until interrupt, repeat.
    code(
        ram,
        0x200,
        &[
            0x4eb9, 0, addr[0], 0x46fc, 0x2000, 0x7000, 0x4eb9, 0, addr[1], 0x4e72, 0x2000, 0x60f2,
        ],
    );
    // Preserve all registers across the level 2 callback, which uses RTS.
    code(ram, 0x5f7c, &[0x4ef9, 0, 0x240]);
    code(
        ram,
        0x240,
        &[0x48e7, 0xfffe, 0x4eb9, 0, addr[2], 0x4cdf, 0x7fff, 0x4e73],
    );
    code(ram, 0x300, &[0x4e75]);
    code(ram, CDBIOS as usize, &[0x4e75]);
    Ok(())
}
