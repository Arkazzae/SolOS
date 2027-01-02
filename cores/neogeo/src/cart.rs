//! NeoSD v1. The six sizes describe contiguous regions, starting on page 1.
//! See https://pkg.go.dev/github.com/bodgit/terraonion/neo.
const MIB: usize = 1 << 20;
const HEADER: usize = 4096;

pub struct Cart {
    pub id: u32,
    pub program: Vec<u8>,
    pub fix: Vec<u8>,
    pub music: Vec<u8>,
    pub samples: [Vec<u8>; 2],
    pub sprites: Vec<u8>,
}

impl Cart {
    pub fn parse(image: &[u8]) -> Result<Self, String> {
        if image.len() < HEADER || !image.starts_with(b"NEO\x01") {
            return Err("Neo Geo requires a .neo v1 cartridge".into());
        }
        let mut data = &image[HEADER..];
        let mut sizes = image[4..28].chunks_exact(4);
        let mut region = |name, limit, alignment| {
            let size = u32::from_le_bytes(sizes.next().unwrap().try_into().unwrap()) as usize;
            if size > limit || size > data.len() || !size.is_multiple_of(alignment) {
                return Err(format!("invalid Neo Geo {name} ROM size"));
            }
            let (part, rest) = data.split_at(size);
            data = rest;
            Ok(part)
        };
        let program = region("P", 9 * MIB, 2)?;
        let fix = region("S", 128 * 1024, 32)?;
        let music = region("M1", 4 * MIB, 1)?;
        let a = region("V1", 16 * MIB, 1)?;
        let b = region("V2", 16 * MIB, 1)?;
        let sprites = region("C", 128 * MIB, 128)?;
        if !data.is_empty() || program.len() < 10 {
            return Err("inconsistent Neo Geo cartridge size".into());
        }

        // Accept a natural big-endian program as well as a raw, word-swapped
        // P chip dump. A freestanding diagnostic doesn't need a game header.
        let mut program = program.to_vec();
        if !has_entry(&program) {
            for word in program.chunks_exact_mut(2) {
                word.swap(0, 1);
            }
            if !has_entry(&program) {
                return Err("expected plain Neo Geo code with a reset vector or USER jump".into());
            }
        }
        Ok(Self {
            id: crc32fast::hash(image),
            program,
            fix: fix.to_vec(),
            music: music.to_vec(),
            samples: [a.to_vec(), b.to_vec()],
            sprites: sprites.to_vec(),
        })
    }

    pub fn read(&self, addr: u32, bank: u8) -> u8 {
        let mut offset = addr as usize & (MIB - 1);
        if addr >= 0x200000 && self.program.len() > MIB {
            offset += (1 + bank as usize) * MIB;
        }
        self.program.get(offset).copied().unwrap_or(0xff)
    }
}

fn has_entry(program: &[u8]) -> bool {
    let long = |at| u32::from_be_bytes(program[at..at + 4].try_into().unwrap());
    let in_rom = |pc: u32| pc & 1 == 0 && (8..program.len().min(MIB)).contains(&(pc as usize));
    let stack = long(0);
    stack & 1 == 0
        && (0x100000..=0x200000).contains(&stack)
        && (in_rom(long(4))
            || (long(4) == 0xc00402
                && program.len() >= 0x128
                && &program[0x100..0x107] == b"NEO-GEO"
                && program[0x122..0x124] == [0x4e, 0xf9]
                && in_rom(long(0x124))))
}
