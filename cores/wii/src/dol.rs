//! A DOL has 7 executable and 11 initialized data sections. Validate
//! addresses after resolving all aliases, then seed sparse RAM directly.

use crate::memory::{MEM1, MEM2, Ram, main_range};
use std::ops::Range;

struct Section {
    range: Range<usize>,
    file: Range<usize>,
    text: bool,
}

pub fn load(image: &[u8], ram: &mut Ram) -> Result<u32, String> {
    if !(0x104..=96 << 20).contains(&image.len()) {
        return Err("invalid size for a Wii homebrew DOL".into());
    }
    let word = |at: usize| u32::from_be_bytes(image[at..at + 4].try_into().unwrap());
    let pc = word(0xe0);
    let entry = main_range(pc, 4)
        .filter(|_| pc & 3 == 0)
        .ok_or("invalid Wii DOL entry address")?;
    let mut sections: Vec<Section> = Vec::new();
    for i in 0..18 {
        let size = word(0x90 + 4 * i) as usize;
        if size == 0 {
            continue;
        }
        let offset = word(4 * i) as usize;
        let address = word(0x48 + 4 * i);
        let text = i < 7;
        if offset < 0x100 || offset > image.len() || size > image.len() - offset {
            return Err(format!("DOL section {i} outside file"));
        }
        let range = main_range(address, size).ok_or_else(|| format!("DOL section {i} outside RAM"))?;
        if text && (range.start | size) & 3 != 0 {
            return Err(format!("unaligned DOL text section {i}"));
        }
        if sections
            .iter()
            .any(|s| s.range.start < range.end && range.start < s.range.end)
        {
            return Err(format!("overlapping DOL section {i}"));
        }
        sections.push(Section {
            range,
            file: offset..offset + size,
            text,
        });
    }
    if !sections
        .iter()
        .any(|s| s.text && s.range.start <= entry.start && s.range.end >= entry.end)
    {
        return Err("DOL entry point outside executable text".into());
    }
    let bss = match word(0xdc) {
        0 => 0..0,
        len => main_range(word(0xd8), len as usize).ok_or("DOL BSS outside RAM")?,
    };
    // These are the loader's low-memory parameters. Fresh RAM already
    // provides the zero BSS, including holes between initialized sections.
    for (offset, value) in [
        (0x28, MEM1 as u32),
        (0xf0, MEM1 as u32),
        (0xf8, 243_000_000),
        (0xfc, 729_000_000),
        (0x3100, MEM1 as u32),
        (0x3104, MEM1 as u32),
        (0x310c, 0x8000_4000),
        (0x3110, 0x8180_0000),
        (0x3118, MEM2 as u32),
        (0x311c, MEM2 as u32),
        (0x3120, 0x9340_0000),
        (0x3124, 0x9000_0800),
        (0x3128, 0x933e_0000),
        (0x3138, 0x11),
    ] {
        if offset + 4 <= bss.start || bss.end <= offset {
            ram.write(offset, &value.to_be_bytes());
        }
    }
    for s in sections {
        ram.write(s.range.start, &image[s.file]);
    }
    ram.freeze();
    Ok(pc)
}
