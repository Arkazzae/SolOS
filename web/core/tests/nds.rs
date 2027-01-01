//! Exercise the same entry points that the browser uses, without a commercial game.

use solweb::{pad::*, *};

fn cartridge() -> Vec<u8> {
    let mut rom = vec![0; 0x208];
    rom[..16].copy_from_slice(b"SOL NDS TESTTSTE");
    for (header, offset, base) in [(0x20, 0x200, 0x0200_0000), (0x30, 0x204, 0x0380_0000)] {
        let fields = [offset as u32, base, base, 4];
        for (dest, word) in rom[header..].chunks_exact_mut(4).zip(fields) {
            dest.copy_from_slice(&word.to_le_bytes());
        }
        rom[offset..offset + 4].copy_from_slice(&0xef06_0000u32.to_le_bytes()); // Halt
    }
    rom
}

fn input(bytes: &[u8]) -> *mut u8 {
    let ptr = alloc(bytes.len());
    unsafe { ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len()) };
    ptr
}

fn output(n: usize) -> Vec<u8> {
    assert_eq!(n, out_len());
    unsafe { std::slice::from_raw_parts(out(), n) }.to_vec()
}

#[test]
fn web_touch_gamepad_resume_and_audio_match_the_ds() {
    let rom = cartridge();
    assert_eq!(unsafe { open_nds(input(&rom), rom.len()) }, 0);
    assert_eq!((width(), height()), (256, 384));
    assert_eq!((audio_stereo(), sample_hz()), (1, nds::SAMPLE_HZ));
    let mut reference = nds::Nds::new(&rom).unwrap();
    reference.set_render_threads(false);
    reference.set_clock(1_700_003_600);
    set_clock(1_700_000_000.0, 3600);
    // A touch and release in the time between two frames must register.
    stylus(254, 1);
    stylus(-1, -1);
    for (pad, held, touch) in [
        (SOUTH, nds::B, Some((254, 1))),
        (LEFT, nds::LEFT, None),
        (L2 | RIGHT | UP | R2 | EAST, nds::A, Some((255, 0))),
        (L2 | DOWN | R2, 0, Some((255, 2))),
        (START, nds::START, None),
    ] {
        run_frame(pad, 0, 0, 0);
        assert_eq!(fault(), 0);
        reference.set_touch(touch);
        reference.run_frame(held);
        assert_eq!(audio_len(), reference.audio().len());
        assert!(output(save_state()) == reference.save_state());
    }
    let pixels = unsafe { std::slice::from_raw_parts(picture(), 256 * 384 * 4) };
    let cursor = ((192 + 2) * 256 + 255) * 4;
    assert_eq!(&pixels[cursor..cursor + 4], &[255; 4]);
    let saved = output(save_state());
    run_frame(0, 0, 0, 0);
    let ptr = input(&saved);
    assert_eq!(unsafe { load_state(ptr, saved.len()) }, 0);
    unsafe { free(ptr, saved.len()) };
    assert!(output(save_state()) == saved);
    close();
}

#[test]
fn web_save_and_boot_errors_are_reported() {
    assert_eq!(unsafe { open_nds(input(&[0; 16]), 16) }, -1);
    assert!(out_len() > 0);
    let mut rom = cartridge();
    rom[0x200..0x204].copy_from_slice(&0xefff_0000u32.to_le_bytes());
    assert_eq!(unsafe { open_nds(input(&rom), rom.len()) }, 0);
    for len in [8192, 1] {
        let ptr = input(&vec![0x5a; len]);
        unsafe {
            load_sram(ptr, len);
            free(ptr, len);
        }
        assert_eq!(fault() > 0, len == 1);
        assert_eq!(output(sram() as usize), vec![0x5a; 8192]);
    }
    close();
    assert_eq!(unsafe { open_nds(input(&rom), rom.len()) }, 0);
    run_frame(0, 0, 0, 0);
    assert!(String::from_utf8(output(fault())).unwrap().contains("UnsupportedBios"));
    close();
}
