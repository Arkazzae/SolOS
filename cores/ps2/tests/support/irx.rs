//! A tiny IRX assembler for guest tests: raw MIPS words placed at chosen offsets of one loaded
//! segment, import tables with their `JR RA; ADDIU $0, $0, ordinal` stubs, and the relocations
//! the `jal`s need. The module's GP is [`GP`]; its data and scratch words sit past the code.
//! Layout of the loaded image (offsets from the module base): code and import tables below
//! `0x1000`, bss up to `0x1800`.
#![allow(dead_code)]

pub const GP: u32 = 0x800;
const LOAD: usize = 0x100;
const INFO: usize = 0x1900;
const SH: usize = 0x1940;
const REL: usize = 0x19c0;

pub fn imm(op: u32, rs: u32, rt: u32, n: i32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(n as u16)
}
pub fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
/// `addiu rt, $gp, offset - GP`: the address of a word in the module's own data.
pub fn ptr(rt: u32, offset: u32) -> u32 {
    imm(9, 28, rt, offset as i32 - GP as i32)
}
pub fn load(rt: u32, offset: u32) -> u32 {
    imm(0x23, 28, rt, offset as i32 - GP as i32)
}
pub fn save(rt: u32, offset: u32) -> u32 {
    imm(0x2b, 28, rt, offset as i32 - GP as i32)
}
pub fn jal(address: u32) -> u32 {
    0x0c00_0000 | address >> 2
}
/// `li rt, value` for a 32-bit constant (LUI then ORI).
pub fn li(rt: u32, value: u32) -> [u32; 2] {
    [
        imm(0xf, 0, rt, (value >> 16) as i32),
        imm(0xd, rt, rt, value as i32),
    ]
}
/// `jr $23; nop`: where the entry points return when they began with `mov(23, 31)`.
pub const RETURN: [u32; 2] = [23 << 21 | 8, 0];

pub struct Import {
    pub at: u32,
    pub name: [u8; 8],
    pub version: u16,
    pub ordinals: Vec<u16>,
}
impl Import {
    pub fn new(at: u32, name: &[u8], version: u16, ordinals: &[u16]) -> Self {
        let mut padded = [0; 8];
        padded[..name.len()].copy_from_slice(name);
        Self {
            at,
            name: padded,
            version,
            ordinals: ordinals.to_vec(),
        }
    }
    /// The address (offset from the module base) to `jal` for one imported ordinal.
    pub fn stub(&self, ordinal: u16) -> u32 {
        let index = self
            .ordinals
            .iter()
            .position(|&o| o == ordinal)
            .expect("ordinal not imported");
        self.at + 20 + 8 * index as u32
    }
}

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn half(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

/// An IRX whose entry point is the first word of `code[0]`'s offset 0. `data` words are
/// `(offset, value)` pairs written into the loaded image before it starts.
pub fn build(code: &[(u32, Vec<u32>)], imports: &[Import], data: &[(u32, u32)]) -> Vec<u8> {
    let mut rels = Vec::new();
    for (start, words) in code {
        for (i, &w) in words.iter().enumerate() {
            if w >> 26 == 3 {
                rels.push((start + i as u32 * 4, 4));
            }
        }
    }
    let mut b = vec![0; REL + rels.len() * 8];
    b[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut b, 16, 0xff80);
    half(&mut b, 18, 8);
    put(&mut b, 20, 1);
    put(&mut b, 28, 52);
    put(&mut b, 32, SH as u32);
    for (at, v) in [(40, 52), (42, 32), (44, 2), (46, 40), (48, 2)] {
        half(&mut b, at, v);
    }
    for (i, v) in [
        0x7000_0080,
        INFO as u32,
        0,
        0,
        24,
        24,
        4,
        4,
        1,
        LOAD as u32,
        0,
        0,
        0x1000,
        0x1800,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut b, 52 + i * 4, v);
    }
    for (i, v) in [u32::MAX, 0, GP, 0x1000, 0x100, 0x700]
        .into_iter()
        .enumerate()
    {
        put(&mut b, INFO + i * 4, v);
    }
    for (start, words) in code {
        for (i, &w) in words.iter().enumerate() {
            assert!(
                *start as usize + i * 4 < 0x1000,
                "code past the loaded segment"
            );
            put(&mut b, LOAD + *start as usize + i * 4, w);
        }
    }
    for import in imports {
        let at = LOAD + import.at as usize;
        put(&mut b, at, 0x41e0_0000);
        half(&mut b, at + 8, import.version);
        b[at + 12..at + 20].copy_from_slice(&import.name);
        for (i, &o) in import.ordinals.iter().enumerate() {
            put(&mut b, at + 20 + i * 8, 0x03e0_0008);
            put(&mut b, at + 24 + i * 8, 0x2400_0000 | u32::from(o));
        }
    }
    for &(offset, value) in data {
        put(&mut b, LOAD + offset as usize, value);
    }
    put(&mut b, SH + 44, 9);
    put(&mut b, SH + 56, REL as u32);
    put(&mut b, SH + 60, rels.len() as u32 * 8);
    put(&mut b, SH + 76, 8);
    for (i, (offset, kind)) in rels.into_iter().enumerate() {
        put(&mut b, REL + i * 8, offset);
        put(&mut b, REL + i * 8 + 4, kind);
    }
    b
}
