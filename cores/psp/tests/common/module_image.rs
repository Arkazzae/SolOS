pub fn word(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
pub fn half(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

pub fn image(
    address: u32,
    relocatable: bool,
    name: &str,
    library: Option<&str>,
    nid: u32,
) -> Vec<u8> {
    let mut bytes = vec![0; 0x500];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, if relocatable { 0xffa0 } else { 2 });
    half(&mut bytes, 18, 8);
    word(&mut bytes, 20, 1);
    word(&mut bytes, 24, address);
    word(&mut bytes, 28, 52);
    word(&mut bytes, 32, 0x400);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, if relocatable { 2 } else { 1 });
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 3);
    half(&mut bytes, 50, 1);
    for (at, value) in [
        (52, 1),
        (56, 0x100),
        (60, address),
        (64, 0x140),
        (68, 0x200),
        (72, 0x300),
        (76, 7),
        (80, 256),
    ] {
        word(&mut bytes, at, value);
    }
    word(&mut bytes, 0x100, 0x0000_000d);
    assert!(name.len() < 28);
    bytes[0x144..0x144 + name.len()].copy_from_slice(name.as_bytes());
    word(&mut bytes, 0x160, address + 0x150); // GP.
    word(&mut bytes, 0x164, address + 0x80);
    word(&mut bytes, 0x168, address + 0x90); // Exports.
    bytes[0x188] = 4;
    half(&mut bytes, 0x18a, 1);
    word(&mut bytes, 0x18c, address + 0xc0);
    if let Some(library) = library {
        assert!(library.len() < 32);
        word(&mut bytes, 0x180, address + 0xa0);
        bytes[0x1a0..0x1a0 + library.len()].copy_from_slice(library.as_bytes());
    }
    word(&mut bytes, 0x1c0, nid);
    word(&mut bytes, 0x1c4, address);
    let names = b"\0.shstrtab\0.rodata.sceModuleInfo\0";
    bytes[0x480..0x480 + names.len()].copy_from_slice(names);
    word(&mut bytes, 0x428, 1);
    word(&mut bytes, 0x42c, 3);
    word(&mut bytes, 0x438, 0x480);
    word(&mut bytes, 0x43c, names.len() as u32);
    word(&mut bytes, 0x450, 11);
    word(&mut bytes, 0x454, 1);
    word(&mut bytes, 0x458, 2);
    word(&mut bytes, 0x45c, address + 0x40);
    word(&mut bytes, 0x460, 0x140);
    word(&mut bytes, 0x464, 52);
    if relocatable {
        let mut relocations = vec![0x60u32, 0x64, 0x68, 0x8c, 0xc4];
        if library.is_some() {
            relocations.push(0x80);
        }
        word(&mut bytes, 84, 0x7000_00a0);
        word(&mut bytes, 88, 0x300);
        word(&mut bytes, 100, relocations.len() as u32 * 8);
        for (index, offset) in relocations.into_iter().enumerate() {
            word(&mut bytes, 0x300 + index * 8, offset);
            word(&mut bytes, 0x304 + index * 8, 2);
        }
    }
    bytes
}
