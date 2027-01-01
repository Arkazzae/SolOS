#[path = "common/module_image.rs"]
mod module_image;

use psp::ge::{framebuffer_rgb565, framebuffer_rgba};
use psp::memory::{USER_END, VRAM_BASE, VRAM_SIZE};
use psp::{Memory, Psp};

/// The previous host conversion from the RGBA scanout, including the PSP's
/// bit replication in the packed formats.
fn compare(out: &[u16], rgba: &[u8]) {
    assert_eq!(rgba.len(), 4 * out.len());
    for (i, p) in rgba.chunks_exact(4).enumerate() {
        let expected = (u16::from(p[0]) >> 3) << 11 | (u16::from(p[1]) >> 2) << 5 | u16::from(p[2]) >> 3;
        assert_eq!(out[i], expected, "pixel {i}");
    }
}

#[test]
fn all_packed_colors_match_rgba() {
    let mut memory = Memory::new();
    let colors: Vec<u8> = (0..=u16::MAX).flat_map(u16::to_le_bytes).collect();
    memory.load(VRAM_BASE, &colors).unwrap();
    let mut out = vec![0; 256 * 256];
    for format in 0..=2 {
        framebuffer_rgb565(&memory, VRAM_BASE, 256, 256, 256, format, &mut out).unwrap();
        compare(&out, &framebuffer_rgba(&memory, VRAM_BASE, 256, 256, 256, format).unwrap());
    }
}

#[test]
fn padded_rows_in_a_translated_mirror_and_at_the_end_of_ram() {
    let mut memory = Memory::new();
    let translated = VRAM_BASE + 3 * VRAM_SIZE as u32 + 28;
    for format in 0..=3 {
        let bpp = if format == 3 { 4 } else { 2 };
        // Two 17-pixel rows separated by three pixels of padding, no trailing padding.
        let bytes: Vec<u8> = (0..37 * bpp).map(|i| (i * 73) as u8).collect();
        for start in [translated, USER_END - bytes.len() as u32] {
            memory.load(start, &bytes).unwrap();
            let mut out = [0; 34];
            framebuffer_rgb565(&memory, start, 20, 17, 2, format, &mut out).unwrap();
            compare(&out, &framebuffer_rgba(&memory, start, 20, 17, 2, format).unwrap());
        }
    }
}

#[test]
fn invalid_scanout_leaves_the_previous_picture_intact() {
    let memory = Memory::new();
    let mut out = [0x1234; 4];
    for (address, stride, width, format) in [
        (VRAM_BASE, 2, 2, 4),
        (VRAM_BASE + 2, 2, 2, 3),
        (VRAM_BASE, 1, 2, 3),
        (VRAM_BASE, usize::MAX, usize::MAX, 3),
        (VRAM_BASE, 2, 1, 3),
        (USER_END - 8, 2, 2, 3),
    ] {
        assert!(framebuffer_rgb565(&memory, address, stride, width, 2, format, &mut out).is_err());
        assert_eq!(out, [0x1234; 4]);
    }
    framebuffer_rgb565(&memory, VRAM_BASE, 0, 0, 1, 3, &mut []).unwrap();
}

#[test]
fn lcd_reuses_the_host_buffer_and_ignores_stencil() {
    let mut out = vec![0xabcd; 480 * 272];
    assert!(!Psp::new(0).frame_rgb565(&mut out).unwrap());
    assert!(out.iter().all(|&pixel| pixel == 0xabcd));
    let elf = module_image::image(0x0880_4000, false, "lcd", None, 0xd632_acdb);
    let mut psp = Psp::boot_elf(&elf).unwrap();
    for alpha in [0, 0xff00_0000] {
        psp.memory_mut().write_u32(VRAM_BASE, alpha | 0x0000_00ff).unwrap();
        psp.memory_mut().write_u32(VRAM_BASE + 4 * (271 * 512 + 479), alpha | 0x00ff_0000).unwrap();
        assert!(psp.frame_rgb565(&mut out).unwrap());
        assert_eq!((out[0], out[out.len() - 1]), (0xf800, 0x001f));
        compare(&out, &psp.frame().unwrap().unwrap().rgba);
    }
}
