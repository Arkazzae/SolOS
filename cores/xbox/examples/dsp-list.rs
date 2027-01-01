//! Lists a DSP56300 image of little-endian, DWORD-padded 24-bit words.
use xbox::dsp56300::decode;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).ok_or("usage: dsp-list IMAGE")?;
    let bytes = std::fs::read(path)?;
    if bytes.len() % 4 != 0 {
        return Err("image must contain DWORD-padded words".into());
    }
    let words: Vec<_> = bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()) & 0xff_ffff)
        .collect();
    let mut pc = 0;
    while pc < words.len() {
        let word = words[pc];
        match decode(word, words.get(pc + 1).copied().unwrap_or(0)) {
            Ok(insn) => {
                println!("{pc:06x} {word:06x} {insn}");
                pc += insn.words as usize;
            }
            Err(error) => {
                println!("{pc:06x} {word:06x} {error:?}");
                pc += 1;
            }
        }
    }
    Ok(())
}
