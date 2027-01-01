//! A tiny ISO with a PSP boot executable, shared with the host runtime tests.

pub const BLOCK: usize = 2048;
pub const ROOT: usize = 20;
pub const GAME: usize = 21;
pub const SYSDIR: usize = 22;
pub const EBOOT: usize = 23;
pub const BOOT: usize = 24;

pub fn both16(bytes: &mut [u8], value: u16) {
    bytes[..2].copy_from_slice(&value.to_le_bytes());
    bytes[2..4].copy_from_slice(&value.to_be_bytes());
}

pub fn both32(bytes: &mut [u8], value: u32) {
    bytes[..4].copy_from_slice(&value.to_le_bytes());
    bytes[4..8].copy_from_slice(&value.to_be_bytes());
}

pub fn record(name: &[u8], sector: usize, size: usize, directory: bool) -> Vec<u8> {
    let mut record = vec![0; 33 + name.len() + usize::from(name.len().is_multiple_of(2))];
    record[0] = record.len() as u8;
    both32(&mut record[2..10], sector as u32);
    both32(&mut record[10..18], size as u32);
    record[25] = if directory { 2 } else { 0 };
    both16(&mut record[28..32], 1);
    record[32] = name.len() as u8;
    record[33..33 + name.len()].copy_from_slice(name);
    record
}

pub fn directory(image: &mut [u8], sector: usize, entries: &[Vec<u8>]) {
    let mut offset = sector * BLOCK;
    image[offset..offset + BLOCK].fill(0);
    for entry in entries {
        image[offset..offset + entry.len()].copy_from_slice(entry);
        offset += entry.len();
    }
}

pub fn image(eboot: &[u8], boot: Option<&[u8]>) -> Vec<u8> {
    let mut image = vec![0; 64 * BLOCK];
    let pvd = &mut image[16 * BLOCK..17 * BLOCK];
    pvd[0] = 1;
    pvd[1..6].copy_from_slice(b"CD001");
    pvd[6] = 1;
    pvd[881] = 1;
    both32(&mut pvd[80..88], 64);
    both16(&mut pvd[120..124], 1);
    both16(&mut pvd[124..128], 1);
    both16(&mut pvd[128..132], BLOCK as u16);
    pvd[156..190].copy_from_slice(&record(&[0], ROOT, BLOCK, true));
    image[17 * BLOCK] = 255;
    image[17 * BLOCK + 1..17 * BLOCK + 6].copy_from_slice(b"CD001");
    image[17 * BLOCK + 6] = 1;
    directory(&mut image, ROOT, &[record(b"psp_game", GAME, BLOCK, true)]);
    directory(&mut image, GAME, &[record(b"SYSDIR", SYSDIR, BLOCK, true)]);
    let mut programs = vec![record(b"eboot.bin;1", EBOOT, eboot.len(), false)];
    image[EBOOT * BLOCK..EBOOT * BLOCK + eboot.len()].copy_from_slice(eboot);
    if let Some(boot) = boot {
        programs.push(record(b"BOOT.BIN;1", BOOT, boot.len(), false));
        image[BOOT * BLOCK..BOOT * BLOCK + boot.len()].copy_from_slice(boot);
    }
    directory(&mut image, SYSDIR, &programs);
    image
}
