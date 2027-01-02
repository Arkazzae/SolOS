//! A small original HuC6280 ROM for standalone homebrew. Its reset code
//! sets up the IPL parameters and calls a guest CD_READ routine through
//! the normal $E009 entry. Every byte crosses the emulated SCSI interface.
use super::SECTOR;
use crate::cart::Cart;

const RESET: u16 = 0xe100;
const SEND: u16 = 0xe200;
const ACK: u16 = SEND + 3;
const READ: u16 = 0xe300;
const DINFO: u16 = 0xeb00;
const IDENTIFIER: &[u8] = b"PC Engine CD-ROM SYSTEM";

pub(crate) fn boot_card(image: &[u8]) -> Result<Cart, String> {
    if !image.len().is_multiple_of(SECTOR) || !(2..449850).contains(&(image.len() / SECTOR)) {
        return Err("expected one PC Engine CD data track with 2048-byte sectors".into());
    }
    let h = &image[SECTOR..2 * SECTOR];
    if &h[32..32 + IDENTIFIER.len()] != IDENTIFIER {
        return Err("missing PC Engine CD-ROM SYSTEM header in sector 1".into());
    }
    let sector = u32::from_be_bytes([0, h[0], h[1], h[2]]) as usize;
    let count = usize::from(h[3]);
    let load = usize::from(u16::from_le_bytes([h[4], h[5]]));
    let entry = usize::from(u16::from_le_bytes([h[6], h[7]]));
    let end = load + count * SECTOR;
    if count == 0 || sector + count > image.len() / SECTOR {
        return Err("PC Engine CD boot sectors extend beyond the data track".into());
    }
    if load < 0x2300 || end > 0xe000 || !(load..end).contains(&entry) {
        return Err("PC Engine CD boot code must load and start within $2300–$DFFF".into());
    }
    for page in (load >> 13).max(2)..=((end - 1) >> 13) {
        if !(0x68..=0x87).contains(&h[page + 6]) {
            return Err(format!("PC Engine CD boot page {page} must map to expansion RAM"));
        }
    }

    let mut rom = vec![0xea; 8192];
    let mut put = |at: u16, bytes: &[u8]| {
        let start = usize::from(at - 0xe000);
        rom[start..start + bytes.len()].copy_from_slice(bytes);
    };

    // Unsupported service calls return a nonzero error.
    for n in 0..85 {
        put(0xe000 + 3 * n, &[0xa9, 1, 0x60]);
    }
    put(0xe000, &jump(RESET));
    put(0xe003, &jump(0xe210)); // CD_RESET
    put(0xe009, &jump(READ));
    put(0xe00f, &jump(0xe220)); // CD_EXEC
    put(0xe021, &jump(DINFO));
    put(0xe030, &jump(0xe230)); // AD_RESET
    put(0xe042, &jump(0xe240)); // AD_STOP
    put(0xe045, &jump(0xe250)); // AD_STAT

    let mut reset = vec![
        0x78, 0xd8, 0xd4, 0xa2, 0xff, 0x9a, // SEI, CLD, CSH, LDX #$ff, TXS
        0xa9, 0xff, 0x53, 1, 0xa9, 0xf8, 0x53, 2, // I/O and work RAM
        0x20, 3, 0xe0, // CD_RESET
    ];
    for (i, &bank) in h[8..13].iter().enumerate() {
        reset.extend([0xa9, bank, 0x53, 4 << i]);
    }
    for (zp, value) in [(0xf8, h[3]), (0xfa, h[4]), (0xfb, h[5]), (0xfc, h[0]), (0xfd, h[1]), (0xfe, h[2]), (0xff, 1)] {
        reset.extend([0xa9, value, 0x85, zp]);
    }
    reset.extend([0x20, 9, 0xe0, 0xd0, 0xfe, 0x4c, h[6], h[7]]);
    put(RESET, &reset);

    // SEND and ACK. Drive ACK high and then low for each byte.
    put(SEND, &[0x8d, 1, 0x18, 0xa9, 0x80, 0x8d, 2, 0x18, 0x9c, 2, 0x18, 0x60]);
    put(0xe210, &[0xa9, 2, 0x8d, 4, 0x18, 0x9c, 4, 0x18, 0xa9, 0, 0x60]);
    put(0xe220, &[0x20, 9, 0xe0, 0xd0, 6, 0xa2, 0xff, 0x9a, 0x6c, 0xfa, 0x20, 0x60]);
    put(0xe230, &[0xa9, 0x80, 0x8d, 13, 0x18, 0xa9, 0, 0x60]);
    put(0xe240, &[0x9c, 13, 0x18, 0xa9, 0, 0x60]);
    put(0xe250, &[0xad, 12, 0x18, 0x29, 8, 0x60]);

    // Dispatch by DH. Each destination has a separate copy of the loop
    // because TAM/TMA use immediate page masks on the HuC6280.
    let mut entry = vec![0xa5, 0xff];
    for (index, mode) in [1, 2, 3, 4, 5, 6, 0xff].into_iter().enumerate() {
        let address = 0xe400 + 256 * index as u16;
        entry.extend([0xc9, mode, 0xd0, 3]);
        entry.extend(jump(address));
        put(address, &read_loop(mode));
    }
    entry.extend([0xa9, 1, 0x60]);
    put(READ, &entry);
    put(DINFO, &directory());

    // Reserve the first four RAM vectors for the program's interrupt handlers.
    for i in 0..4 {
        let stub = 0xec00 + u16::from(i) * 3;
        put(stub, &[0x6c, 2 * i, 0x22]); // JMP ($2200 + vector offset)
        put(0xfff6 + u16::from(i) * 2, &stub.to_le_bytes());
    }
    put(0xfff4, &[0x68, 0x80]); // start of each expansion RAM region
    put(0xfffe, &RESET.to_le_bytes());

    let mut cart = Cart::parse(&rom).map_err(|e| e.to_string())?;
    cart.hash = Cart::hash(image);
    Ok(cart)
}

fn jump(address: u16) -> [u8; 3] {
    let [lo, hi] = address.to_le_bytes();
    [0x4c, lo, hi]
}

fn call(address: u16) -> [u8; 3] {
    let [lo, hi] = address.to_le_bytes();
    [0x20, lo, hi]
}

fn branch(code: &mut Vec<u8>, opcode: u8, target: usize) {
    let distance = target as isize - (code.len() + 2) as isize;
    code.extend([opcode, i8::try_from(distance).unwrap() as u8]);
}

// PHP, SEI, drop DMA and IRQ enables, select drive. Each operand
// represents LDA immediate or LDA zp, followed by a byte handshake.
fn command(operands: &[(u8, u8)]) -> Vec<u8> {
    let mut code = vec![0x08, 0x78, 0x9c, 11, 0x18, 0x9c, 2, 0x18, 0x9c, 0, 0x18];
    for &(op, octet) in operands {
        code.extend([op, octet]);
        code.extend(call(SEND));
    }
    code
}

fn finish(code: &mut Vec<u8>) {
    code.extend([0xae, 1, 0x18]); // LDX status
    code.extend(call(ACK)); // accept status
    code.extend(call(ACK)); // accept message
    code.extend([0x28, 0x8a, 0x60]); // PLP, TXA, RTS
}

fn directory() -> Vec<u8> {
    let mut args = [(0xa9, 0); 10];
    args[0].1 = 0xde;
    args[1] = (0xa5, 0xf8);
    args[2] = (0xa5, 0xf9);
    let mut code = command(&args);
    code.extend([0xad, 0, 0x18, 0xc9, 0xc8, 0xd0, 12]); // skip DATA on error
    code.extend([0xa0, 0, 0xad, 8, 0x18, 0x91, 0xfa, 0xc8, 0xc0, 4, 0xd0, 0xf6]);
    finish(&mut code);
    code
}

fn read_loop(mode: u8) -> Vec<u8> {
    // READ(6) with the three-byte LBA in CL:CH:DL and the count in AL.
    let mut code = command(&[(0xa9, 8), (0xa5, 0xfc), (0xa5, 0xfd), (0xa5, 0xfe), (0xa5, 0xf8), (0xa9, 0)]);
    let banked = (2..=6).contains(&mode);
    if mode == 0xff {
        // VDC MAWR = BX, then select VWR.
        code.extend([3, 0, 0xa5, 0xfa, 0x8d, 2, 0, 0xa5, 0xfb, 0x8d, 3, 0, 3, 2]);
    } else {
        code.extend([0xa5, 0xfa, 0x48, 0xa5, 0xfb, 0x48]); // preserve BX
        if banked {
            code.extend([0x43, 1 << mode, 0x48, 0xa5, 0xfa, 0x53, 1 << mode]); // save and set MPR
            code.extend([0x64, 0xfa, 0xa9, mode << 5, 0x85, 0xfb]); // BX = window start
        }
    }
    let wait = code.len();
    code.extend([0xad, 0, 0x18, 0xc9, 0xc8, 0xf0, 0, 0xc9, 0xd8]);
    let data_branch = wait + 6;
    branch(&mut code, 0xd0, wait); // no data and no status yet
    if banked {
        code.extend([0x68, 0x53, 1 << mode]);
    }
    if mode != 0xff {
        code.extend([0x68, 0x85, 0xfb, 0x68, 0x85, 0xfa]);
    }
    finish(&mut code);
    code[data_branch] = (code.len() - data_branch - 1) as u8;

    code.extend([0xa0, 0, 0xa2, 8]); // eight 256-byte pages per sector
    let page = code.len();
    code.extend([0xad, 8, 0x18]); // LDA $1808 with automatic handshake
    if mode == 0xff {
        code.extend([0x8d, 2, 0, 0xad, 8, 0x18, 0x8d, 3, 0, 0xc8]); // two bytes per word
    } else {
        code.extend([0x91, 0xfa]); // STA (BX),Y
    }
    code.push(0xc8);
    branch(&mut code, 0xd0, page);
    if mode != 0xff {
        code.extend([0xe6, 0xfb]); // INC BH
    }
    code.push(0xca);
    branch(&mut code, 0xd0, page);
    if banked {
        code.extend([0xa5, 0xfb, 0xc9, (mode + 1) << 5]);
        branch(&mut code, 0xd0, wait);
        code.extend([0x43, 1 << mode, 0x1a, 0x53, 1 << mode]); // advance physical bank
        code.extend([0xa9, mode << 5, 0x85, 0xfb]);
    }
    branch(&mut code, 0x80, wait);
    code
}
