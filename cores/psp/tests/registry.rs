use psp::kernel::Kernel;
use psp::{Cpu, Import, Memory};

const ENTRY: u32 = 0x0880_4000;
const NAME: u32 = 0x0880_8000;
const OUT: u32 = 0x0880_9000;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut c = Cpu::new(ENTRY);
    let mut m = Memory::new();
    let k = Kernel::boot(&mut c, &mut m, &[], 0).unwrap();
    (k, c, m)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, library: &str, nid: u32, args: &[u32]) -> u32 {
    c.r[4..10].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import { library: library.into(), nid, stub: ENTRY };
    assert!(Kernel::supports(&import), "{library} {nid:#x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

fn reg(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    call(k, c, m, "sceReg", nid, args)
}

fn name(m: &mut Memory, text: &str) -> u32 {
    m.load(NAME, format!("{text}\0").as_bytes()).unwrap();
    NAME
}

#[test]
fn the_registry_answers_the_system_settings_and_reads_back_what_a_game_writes() {
    let (mut k, mut c, mut m) = setup();
    // Cross confirms and the language is English, as sceImpose sets them.
    assert_eq!(call(&mut k, &mut c, &mut m, "sceImpose", 0x36aa_6e91, &[1, 1]), 0);
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x92e4_1280, &[0, 2, OUT]), 0);
    assert_eq!(m.read_u32(OUT).unwrap(), 0, "one registry, handle 0");
    let path = name(&mut m, "/CONFIG/SYSTEM/XMB");
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x1d8a_762e, &[0, path, 2, OUT]), 0);
    let xmb = m.read_u32(OUT).unwrap();
    for (key, expected) in [("language", 1), ("button_assign", 1)] {
        let key = name(&mut m, key);
        assert_eq!(reg(&mut k, &mut c, &mut m, 0xd447_5aa8, &[xmb, key, OUT, OUT + 4, OUT + 8]), 0);
        assert_eq!((m.read_u32(OUT + 4).unwrap(), m.read_u32(OUT + 8).unwrap()), (2, 4), "an int");
        let handle = m.read_u32(OUT).unwrap();
        assert_eq!(reg(&mut k, &mut c, &mut m, 0x28a8_e98a, &[xmb, handle, OUT + 12, 4]), 0);
        assert_eq!(m.read_u32(OUT + 12).unwrap(), expected);
    }
    let missing = name(&mut m, "no_such_key");
    assert_eq!(reg(&mut k, &mut c, &mut m, 0xd447_5aa8, &[xmb, missing, OUT, OUT + 4, OUT + 8]), u32::MAX);
    // A string, by name, and written back.
    let date = name(&mut m, "/CONFIG/DATE");
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x1d8a_762e, &[0, date, 2, OUT]), 0);
    let date = m.read_u32(OUT).unwrap();
    let area = name(&mut m, "time_zone_area");
    assert_eq!(reg(&mut k, &mut c, &mut m, 0xc576_8d02, &[date, area, OUT, OUT + 4]), 0);
    assert_eq!((m.read_u32(OUT).unwrap(), m.read_u32(OUT + 4).unwrap()), (3, 15));
    m.load(OUT + 0x100, b"poland\0").unwrap();
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x1776_8e14, &[date, area, OUT + 0x100, 7]), 0);
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x30be_0259, &[date, area, OUT + 0x200, 32]), 0);
    assert_eq!(m.read_copy(OUT + 0x200, 7).unwrap(), b"poland\0");
    // The system fonts are Sony's: their category is not there.
    let font = name(&mut m, "/DATA/FONT");
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x1d8a_762e, &[0, font, 2, OUT]), 0x8008_2718);
    assert_eq!(m.read_u32(OUT).unwrap(), u32::MAX);
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x1d8a_762e, &[1, path, 2, OUT]), 0x8008_2715, "no registry 1");
    let root = name(&mut m, "/");
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x1d8a_762e, &[0, root, 2, OUT]), 0x8008_2716);
    assert_eq!(reg(&mut k, &mut c, &mut m, 0x0cae_832b, &[xmb]), 0);
    assert_eq!(reg(&mut k, &mut c, &mut m, 0xfa8a_5739, &[1]), 0x8008_2715);
    assert_eq!(reg(&mut k, &mut c, &mut m, 0xfa8a_5739, &[0]), 0);
}

#[test]
fn the_nickname_system_parameter_is_the_registry_owner_and_must_fit_with_its_terminator() {
    let (mut k, mut c, mut m) = setup();
    m.load(OUT, &[0x55; 16]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, "sceUtility", 0x34b7_8343, &[1, OUT, 8]), 0);
    assert_eq!(m.read_copy(OUT, 9).unwrap(), b"Sol\0\0\0\0\0\x55", "zeroed to the buffer's size");
    assert_eq!(call(&mut k, &mut c, &mut m, "sceUtility", 0x34b7_8343, &[1, OUT, 3]), 0x8011_0102, "no room for the terminator");
    assert_eq!(call(&mut k, &mut c, &mut m, "sceUtility", 0x34b7_8343, &[2, OUT, 8]), 0x8011_0103, "no other string");
    assert_eq!(call(&mut k, &mut c, &mut m, "sceUtility", 0x34b7_8343, &[1, 0, 8]), u32::MAX, "no buffer");
}
