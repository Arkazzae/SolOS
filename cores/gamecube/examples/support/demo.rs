//! Original RAM-only diagnostic; no SDK, firmware or external ROM needed.

pub const ENTRY: u32 = 0x8000_3100;
pub const RESULT: u32 = 0x8000_4000;
pub const STEPS: u64 = 42;

pub fn dol() -> Vec<u8> {
    let words: [u32; 17] = [
        0x3c60_8000, // lis   r3,0x8000
        0x6063_4000, // ori   r3,r3,0x4000
        0x3880_000a, // li    r4,10
        0x7c89_03a6, // mtctr r4
        0x38a0_0000, // li    r5,0
        0x7ca5_2214, // add   r5,r5,r4
        0x3884_ffff, // addi  r4,r4,-1
        0x4200_fff8, // bdnz  -8
        0x90a3_0000, // stw   r5,0(r3)
        0x80c3_0000, // lwz   r6,0(r3)
        0x2c06_0037, // cmpwi r6,55
        0x4082_000c, // bne   failed
        0x38e0_0001, // li    r7,1
        0x4800_0008, // b     store_status
        0x38e0_ffff, // failed: li r7,-1
        0x90e3_0004, // store_status: stw r7,4(r3)
        0x4800_0000, // b     . (budget is a host limit, not a guest halt)
    ];
    let mut image = vec![0; 0x100];
    put(&mut image, 0x00, 0x100); // text0 file offset
    put(&mut image, 0x48, ENTRY); // text0 address
    put(&mut image, 0x90, (words.len() * 4) as u32);
    put(&mut image, 0xd8, RESULT); // BSS: sum and status
    put(&mut image, 0xdc, 8);
    put(&mut image, 0xe0, ENTRY);
    for word in words {
        image.extend_from_slice(&word.to_be_bytes());
    }
    image
}

fn put(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}
