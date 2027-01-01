use gamecube::dsp::{ARAM_SIZE, Diagnostic, Dsp};
use savestate::State;

fn write(dsp: &mut Dsp, ram: &mut [u8], offset: u32, value: u16) {
    dsp.write(offset, 2, u64::from(value), ram).unwrap();
}

fn mail(dsp: &mut Dsp, ram: &mut [u8], value: u32) {
    dsp.write(0x5000, 4, u64::from(value), ram).unwrap();
}

fn dma(dsp: &mut Dsp, ram: &mut [u8], main: u32, aram: u32, count: u32) {
    dsp.write(0x5020, 4, u64::from(main), ram).unwrap();
    dsp.write(0x5024, 4, u64::from(aram), ram).unwrap();
    dsp.write(0x5028, 4, u64::from(count), ram).unwrap();
}

#[test]
fn aram_dma_moves_bytes_both_ways_and_completes_with_masked_irq() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    for (index, byte) in ram[0x100..0x140].iter_mut().enumerate() {
        *byte = index as u8;
    }
    write(&mut dsp, &mut ram, 0x500a, 0x844); // ARAM mask, halt, init retained.
    dma(&mut dsp, &mut ram, 0x100, 0x200, 64);
    assert_eq!(dsp.aram().len(), ARAM_SIZE);
    assert_eq!(&dsp.aram()[0x200..0x240], &ram[0x100..0x140]);
    assert_eq!(dsp.read(0x5020, 4).unwrap(), 0x140);
    assert_eq!(dsp.read(0x5024, 4).unwrap(), 0x240);
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 0x200, 0x200);
    assert!(!dsp.interrupt_pending());
    dsp.tick(491, &mut ram);
    assert!(!dsp.interrupt_pending());
    dsp.tick(1, &mut ram);
    assert!(dsp.interrupt_pending());
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 0x220, 0x20);
    write(&mut dsp, &mut ram, 0x500a, 0x864); // W1C ARAM, keep mask.
    assert!(!dsp.interrupt_pending());
    dma(&mut dsp, &mut ram, 0x300, 0x200, 0x8000_0040);
    assert_eq!(&ram[0x100..0x140], &ram[0x300..0x340]);
}

#[test]
fn register_masks_and_aram_size_probe_mapping_are_preserved() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    write(&mut dsp, &mut ram, 0x5012, u16::MAX);
    assert_eq!(dsp.read(0x5012, 2).unwrap(), 0x7f);
    write(&mut dsp, &mut ram, 0x501a, u16::MAX);
    assert_eq!(dsp.read(0x501a, 2).unwrap(), 0x7ff);
    write(&mut dsp, &mut ram, 0x5016, 0);
    assert_eq!(dsp.read(0x5016, 2).unwrap(), 1);
    dsp.write(0x5020, 4, 0xffff_ffff, &mut ram).unwrap();
    assert_eq!(dsp.read(0x5020, 4).unwrap(), 0x03ff_ffe0);
    ram[0x100..0x120].fill(0xab);
    write(&mut dsp, &mut ram, 0x5012, 4);
    dma(&mut dsp, &mut ram, 0x100, 0x20, 32);
    assert_eq!(&dsp.aram()[0x20..0x40], &[0xab; 32]);
    assert_eq!(&dsp.aram()[0x400020..0x400040], &[0xab; 32]);
}

#[test]
fn invalid_dma_does_not_partially_copy_data() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0xab; 0x1000];
    dsp.write(0x5020, 4, 0xfe0, &mut ram).unwrap();
    dsp.write(0x5024, 4, 0, &mut ram).unwrap();
    assert!(dsp.write(0x5028, 4, 64, &mut ram).is_err());
    assert_eq!(&dsp.aram()[..64], &[0; 64]);
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 0x220, 0);
}

#[test]
fn size_probe_beyond_aram_retires_on_empty_expansion_bus_without_changing_data() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0xab; 0x1000];
    dsp.aram_mut()[..64].fill(0x12);
    write(&mut dsp, &mut ram, 0x500a, 0x844);
    write(&mut dsp, &mut ram, 0x5012, 0x64); // Luigi ARAM-size probe mapping.
    dma(&mut dsp, &mut ram, 0x100, 0x0100_0000, 32);
    assert_eq!(&dsp.aram()[..64], &[0x12; 64]);
    assert_eq!(dsp.read(0x5024, 4).unwrap(), 0x0100_0020);
    assert_eq!(dsp.read(0x5028, 4).unwrap(), 0);
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 0x200, 0x200);
    dsp.tick(246, &mut ram);
    assert!(dsp.interrupt_pending());
    write(&mut dsp, &mut ram, 0x500a, 0x864);
    dma(&mut dsp, &mut ram, 0x200, 0x0100_0000, 0x8000_0020);
    assert_eq!(&ram[0x200..0x220], &[0xab; 32]);
    dsp.tick(246, &mut ram);
    assert!(dsp.interrupt_pending());
    // The empty expansion port does not waive main-RAM address checks.
    dsp.write(0x5020, 4, 0xfe0, &mut ram).unwrap();
    dsp.write(0x5024, 4, 0x0100_0000, &mut ram).unwrap();
    assert!(dsp.write(0x5028, 4, 64, &mut ram).is_err());
}

#[test]
fn transfer_starting_in_aram_wraps_at_installed_memory_end_in_both_directions() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    for (index, byte) in ram[0x100..0x140].iter_mut().enumerate() {
        *byte = index as u8;
    }
    dma(&mut dsp, &mut ram, 0x100, 0x00ff_ffe0, 64);
    assert_eq!(&dsp.aram()[ARAM_SIZE - 32..], &ram[0x100..0x120]);
    assert_eq!(&dsp.aram()[..32], &ram[0x120..0x140]);
    dma(&mut dsp, &mut ram, 0x200, 0x00ff_ffe0, 0x8000_0040);
    assert_eq!(&ram[0x100..0x140], &ram[0x200..0x240]);
}

#[test]
fn mailbox_mail_is_hidden_when_halted_and_acknowledged_by_low_read() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 32];
    assert_eq!(dsp.read(0x5004, 2).unwrap(), 0);
    write(&mut dsp, &mut ram, 0x500a, 0x800); // release halt, retain INIT.
    assert_eq!(dsp.read(0x5004, 2).unwrap(), 0x8071);
    assert_eq!(dsp.read(0x5004, 2).unwrap(), 0x8071);
    assert_eq!(dsp.read(0x5006, 2).unwrap(), 0xfeed);
    assert_eq!(dsp.read(0x5004, 2).unwrap(), 0x71);
    mail(&mut dsp, &mut ram, 0x1234_5678); // real ROM invalid-command response.
    assert_eq!(dsp.read(0x5000, 4).unwrap(), 0x1234_5678);
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xfeee_5678);
    assert_eq!(dsp.read(0x5004, 2).unwrap() & 0x8000, 0);
}

#[test]
fn initialization_ack_requires_control_transition_and_reset_returns_to_rom() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 32];
    write(&mut dsp, &mut ram, 0x500a, 0); // INIT falling edge starts init ucode.
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 0x400, 0x400);
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0x8054_4348);
    dsp.tick(1559, &mut ram);
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 0x400, 0x400);
    dsp.tick(1, &mut ram);
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 0x400, 0);
    mail(&mut dsp, &mut ram, 0xabcd_1234);
    assert_eq!(dsp.read(0x5004, 2).unwrap() & 0x8000, 0); // no arbitrary success.
    write(&mut dsp, &mut ram, 0x500a, 0x801);
    assert_eq!(dsp.read(0x500a, 2).unwrap() & 1, 0); // reset self clears.
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0x8071_feed);
}

#[test]
fn halted_incoming_mail_retains_full_status_until_dsp_can_consume_it() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 32];
    mail(&mut dsp, &mut ram, 0x1234_5678);
    assert_eq!(dsp.read(0x5000, 2).unwrap(), 0x9234);
    write(&mut dsp, &mut ram, 0x500a, 0x800);
    assert_eq!(dsp.read(0x5000, 2).unwrap(), 0x9234);
    dsp.tick(1, &mut ram);
    assert_eq!(dsp.read(0x5000, 2).unwrap(), 0x1234);
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0x8071_feed);
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xfeee_5678);
}

#[test]
fn rom_upload_identifies_unsupported_ucode_without_fabricated_done_mail() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    ram[0x100..0x104].copy_from_slice(&[1, 2, 3, 4]);
    write(&mut dsp, &mut ram, 0x500a, 0x800);
    dsp.read(0x5004, 4).unwrap();
    for (command, value) in [
        (0x80f3_a001, 0x8000_0100),
        (0x80f3_c002, 0),
        (0x80f3_a002, 4),
        (0x80f3_b002, 0),
        (0x80f3_d001, 0x10),
    ] {
        mail(&mut dsp, &mut ram, command);
        mail(&mut dsp, &mut ram, value);
    }
    assert_eq!(
        dsp.diagnostics(),
        &[Diagnostic::UnsupportedTask {
            address: 0x8000_0100,
            length: 4,
            entry: 0x10,
            hash: 0x14e0,
        }]
    );
    assert_eq!(dsp.read(0x5004, 2).unwrap() & 0x8000, 0);
    assert!(!dsp.interrupt_pending());
}

#[test]
fn audio_dma_reads_live_big_endian_stereo_and_automatically_relatches() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    dsp.write(0x5030, 4, 0x100, &mut ram).unwrap();
    write(&mut dsp, &mut ram, 0x500a, 0x814); // audio interrupt mask.
    write(&mut dsp, &mut ram, 0x5036, 0x8001);
    assert_eq!(dsp.read(0x503a, 2).unwrap(), 0); // zero based blocks-left.
    dsp.tick(200, &mut ram);
    assert!(dsp.interrupt_pending()); // start interrupt precedes samples.
    write(&mut dsp, &mut ram, 0x500a, 0x81c); // acknowledge AID.
    ram[0x100..0x104].copy_from_slice(&[0x12, 0x34, 0xfe, 0xdc]);
    dsp.tick(121_300, &mut ram);
    assert_eq!(&dsp.audio()[..2], &[0x1234, -292]);
    assert_eq!(dsp.audio().len(), 16);
    assert!(dsp.interrupt_pending());
    ram[0x100..0x104].copy_from_slice(&[0, 1, 0, 2]);
    dsp.tick(121_500, &mut ram);
    assert_eq!(&dsp.audio()[16..18], &[1, 2]);
    assert_eq!(dsp.take_audio().len(), 32);
    assert!(dsp.audio().is_empty());
    write(&mut dsp, &mut ram, 0x5036, 0);
    dsp.tick(121_500, &mut ram);
    assert!(dsp.audio().is_empty());
}

#[test]
fn enabled_audio_register_updates_wait_until_current_buffer_finishes() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    ram[0x100..0x120].fill(1);
    ram[0x120..0x140].fill(2);
    ram[0x200..0x220].fill(3);
    dsp.write(0x5030, 4, 0x100, &mut ram).unwrap();
    write(&mut dsp, &mut ram, 0x5036, 0x8002);
    dsp.tick(121_500, &mut ram);
    dsp.write(0x5030, 4, 0x200, &mut ram).unwrap();
    write(&mut dsp, &mut ram, 0x5036, 0x8001);
    dsp.tick(121_500, &mut ram);
    dsp.tick(121_500, &mut ram);
    assert_eq!(dsp.audio()[0], 0x0101);
    assert_eq!(dsp.audio()[16], 0x0202);
    assert_eq!(dsp.audio()[32], 0x0303);
}

#[test]
fn snapshot_restores_aram_dma_timing_mailbox_and_protocol() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    write(&mut dsp, &mut ram, 0x500a, 0x840);
    dma(&mut dsp, &mut ram, 0x100, 0x200, 32);
    dsp.tick(100, &mut ram);
    let mut bytes = Vec::new();
    dsp.save(&mut bytes);
    let mut restored = Dsp::new();
    let mut input = bytes.as_slice();
    restored.load(&mut input).unwrap();
    assert!(input.is_empty());
    assert_eq!(restored, dsp);
    restored.tick(146, &mut ram);
    assert!(restored.interrupt_pending());
    assert_eq!(restored.read(0x5004, 4).unwrap(), 0x8071_feed);
    let mut short = &bytes[..100];
    let before = restored.clone();
    assert!(restored.load(&mut short).is_err());
    assert_eq!(restored, before);
}

#[test]
fn ax_switches_to_card_microcode_and_resumes_ax() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    // Old AX microcode bytes that hash to 0x4e8a_8b21.
    ram[0x100..0x10c].copy_from_slice(&[178, 0, 5, 1, 6, 4, 2, 5, 0, 0, 0, 0]);
    write(&mut dsp, &mut ram, 0x500a, 0x900); // enable DSP IRQ mask (0x100) and retain INIT (0x800).
    dsp.read(0x5004, 4).unwrap(); // ack 0x8071_feed.

    // Boot AX via ROM bootstrap.
    for (command, value) in [
        (0x80f3_a001, 0x8000_0100),
        (0x80f3_c002, 0),
        (0x80f3_a002, 12),
        (0x80f3_b002, 0),
        (0x80f3_d001, 0x10),
    ] {
        mail(&mut dsp, &mut ram, command);
        mail(&mut dsp, &mut ram, value);
    }
    // AX boots and sends DSP_INIT.
    assert!(dsp.interrupt_pending());
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xdcd1_0000);
    write(&mut dsp, &mut ram, 0x500a, 0x980); // W1C DSP IRQ.

    // AX yields with MAIL_NEW_UCODE (e.g. game switches to memory card ucode).
    mail(&mut dsp, &mut ram, 0xcdd1_0001);
    // 4 dummy task bytes for the CARD ucode at 0x8000_0300.
    ram[0x300..0x304].copy_from_slice(&[1, 2, 3, 4]);
    // 10 upload words describing the CARD task.
    for word in [
        0, 0, 0,
        0x8000_0300, // iram_address
        4,           // iram_size
        0,
        0x8000_0380, // dram_address
        0,
        0,
        0x42,        // entry
    ] {
        mail(&mut dsp, &mut ram, word);
    }

    // DSP signals task completion with DSP_DONE (0xdcd1_0003) and raises DSP IRQ.
    assert!(dsp.interrupt_pending());
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xdcd1_0003);
    assert_eq!(
        dsp.diagnostics(),
        &[Diagnostic::UnsupportedTask {
            address: 0x8000_0300,
            length: 4,
            entry: 0x42,
            hash: 0x14e0,
        }]
    );
    write(&mut dsp, &mut ram, 0x500a, 0x980); // W1C DSP IRQ.

    // CPU resumes AX with MAIL_RESUME.
    mail(&mut dsp, &mut ram, 0xcdd1_0000);
    assert!(dsp.interrupt_pending());
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xdcd1_0001); // DSP_RESUME.
}

#[test]
fn ax_switches_microcode_to_another_ax_and_resets_to_rom() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    ram[0x100..0x10c].copy_from_slice(&[178, 0, 5, 1, 6, 4, 2, 5, 0, 0, 0, 0]); // OLD_AX
    ram[0x200..0x20c].copy_from_slice(&[57, 4, 7, 4, 2, 0, 4, 6, 6, 0, 0, 0]); // AX 0xe213_6399
    write(&mut dsp, &mut ram, 0x500a, 0x900);
    dsp.read(0x5004, 4).unwrap();

    for (command, value) in [
        (0x80f3_a001, 0x8000_0100),
        (0x80f3_c002, 0),
        (0x80f3_a002, 12),
        (0x80f3_b002, 0),
        (0x80f3_d001, 0x10),
    ] {
        mail(&mut dsp, &mut ram, command);
        mail(&mut dsp, &mut ram, value);
    }
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xdcd1_0000);

    // Switch microcode to the second AX.
    mail(&mut dsp, &mut ram, 0xcdd1_0001);
    for word in [
        0, 0, 0,
        0x8000_0200, // iram_address (AX 0xe213_6399)
        12,          // iram_size
        0,
        0,
        0,
        0,
        0x20,        // entry
    ] {
        mail(&mut dsp, &mut ram, word);
    }

    // Second AX boots and sends DSP_INIT.
    assert!(dsp.interrupt_pending());
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xdcd1_0000);
    write(&mut dsp, &mut ram, 0x500a, 0x980);

    // Reset back to ROM.
    mail(&mut dsp, &mut ram, 0xcdd1_0002);
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0x8071_feed);
}

#[test]
fn ax_switches_microcode_to_zelda() {
    let mut dsp = Dsp::new();
    let mut ram = vec![0; 0x1000];
    ram[0x100..0x10c].copy_from_slice(&[178, 0, 5, 1, 6, 4, 2, 5, 0, 0, 0, 0]); // OLD_AX
    ram[0x200..0x20c].copy_from_slice(&[172, 2, 1, 0, 2, 7, 5, 4, 4, 0, 0, 0]); // LUIGI_HASH 0x42f6_4ac4
    write(&mut dsp, &mut ram, 0x500a, 0x900);
    dsp.read(0x5004, 4).unwrap();

    for (command, value) in [
        (0x80f3_a001, 0x8000_0100),
        (0x80f3_c002, 0),
        (0x80f3_a002, 12),
        (0x80f3_b002, 0),
        (0x80f3_d001, 0x10),
    ] {
        mail(&mut dsp, &mut ram, command);
        mail(&mut dsp, &mut ram, value);
    }
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0xdcd1_0000);

    // Switch microcode to Zelda (Luigi's Mansion).
    mail(&mut dsp, &mut ram, 0xcdd1_0001);
    for word in [
        0, 0, 0,
        0x8000_0200, // iram_address (Zelda LUIGI_HASH)
        12,          // iram_size
        0,
        0,
        0,
        0,
        0x10,        // entry
    ] {
        mail(&mut dsp, &mut ram, word);
    }

    // Zelda boots and sends HANDSHAKE (0x8888_1111).
    assert_eq!(dsp.read(0x5004, 4).unwrap(), 0x8888_1111);
}
