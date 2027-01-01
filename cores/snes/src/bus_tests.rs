use super::*;
use savestate::State;

fn machine() -> Bus {
    let mut rom = vec![0; 0x8000];
    rom[0x7fc0..0x7fd5].fill(b' ');
    rom[0x7fd5] = 0x20;
    rom[0x7fd7] = 5;
    rom[0x7ffd] = 0x80;
    Bus::new(Cart::parse(&rom).unwrap())
}

#[test]
fn dma_all_transfer_modes_and_a_bus_wrap() {
    for (mode, offsets) in DMA_OFFSETS.iter().enumerate() {
        let mut bus = machine();
        for (i, b) in bus.wram[..8].iter_mut().enumerate() {
            *b = i as u8 + 1;
        }
        bus.dma[0] = [0; 16];
        bus.dma[0][0] = mode as u8;
        bus.dma[0][1] = 0x26;
        bus.dma[0][4] = 0x7e;
        bus.dma[0][5] = 7;
        bus.dma_pending = 1;
        while bus.step_dma() {}
        let mut expected = [0; 4];
        for i in 0..7 {
            expected[usize::from(offsets[i % offsets.len()])] = i as u8 + 1;
        }
        assert_eq!(&bus.ppu.regs[0x26..0x2a], &expected, "mode {mode}");
        assert_eq!(bus.dma[0][2], 7);
        assert_eq!(bus.dma[0][5], 0);
    }
    let mut bus = machine();
    bus.wram[0xffff] = 0x12;
    bus.wram[0] = 0x34;
    bus.wram[0x10000] = 0x56;
    bus.dma[0] = [0; 16];
    bus.dma[0][1] = 0x26;
    bus.dma[0][2] = 0xff;
    bus.dma[0][3] = 0xff;
    bus.dma[0][4] = 0x7e;
    bus.dma[0][5] = 2;
    bus.dma_pending = 1;
    while bus.step_dma() {}
    assert_eq!(bus.ppu.regs[0x26], 0x34, "source wraps within bank 7e");
    assert_eq!(bus.dma[0][2], 1);
    assert_eq!(bus.dma[0][3], 0);
}

#[test]
fn dma_zero_length_fixed_decrement_reverse_and_collision() {
    let mut bus = machine();
    bus.wram[0] = 0x81;
    bus.dma[0] = [0; 16];
    bus.dma[0][0] = 8;
    bus.dma[0][1] = 0x26;
    bus.dma[0][4] = 0x7e;
    bus.dma_pending = 1;
    while bus.step_dma() {}
    assert_eq!(bus.ppu.regs[0x26], 0x81);
    assert_eq!(&bus.dma[0][2..4], &[0, 0]);
    assert!(bus.clocks >= 65536 * 8, "a zero count transfers 64 KiB");

    bus.wram[1] = 0x22;
    bus.dma[0][0] = 0x10;
    bus.dma[0][2] = 1;
    bus.dma[0][5] = 2;
    bus.dma_pending = 1;
    while bus.step_dma() {}
    assert_eq!(bus.ppu.regs[0x26], 0x81);
    assert_eq!(&bus.dma[0][2..4], &[0xff, 0xff]);

    bus.wram[0x10000] = 0x44;
    bus.wram[0x10001] = 0x55;
    bus.waddr = 0x10000;
    bus.dma[0][0] = 0x80;
    bus.dma[0][1] = 0x80;
    bus.dma[0][2] = 0;
    bus.dma[0][3] = 0x60;
    bus.dma[0][4] = 0x70;
    bus.dma[0][5] = 2; // A-side cart ROM: writes discarded, B still advances
    bus.dma_pending = 1;
    while bus.step_dma() {}
    assert_eq!(bus.waddr, 0x10002);
    bus.waddr = 0x10000;
    bus.dma[0][4] = 0x7e;
    bus.dma[0][5] = 2;
    bus.dma_pending = 1;
    while bus.step_dma() {}
    assert_eq!(bus.waddr, 0x10000, "WRAM cannot drive both buses");
}

#[test]
fn dma_snapshots_keep_setup_and_every_b_bus_pattern_position() {
    for mode in 0..8 {
        for steps in 1..=7 {
            let mut bus = machine();
            bus.wram[..9].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9]);
            bus.dma[0] = [0; 16];
            bus.dma[0][0] = mode;
            bus.dma[0][1] = 0x26;
            bus.dma[0][4] = 0x7e;
            bus.dma[0][5] = 9;
            bus.dma_pending = 1;
            for _ in 0..steps {
                assert!(bus.step_dma());
            }
            assert!(bus.valid_state());
            let mut state = Vec::new();
            bus.save(&mut state);
            let mut fresh = machine();
            fresh.load(&mut state.as_slice()).unwrap();
            fresh.schedule_event();
            assert!(fresh.valid_state());
            while bus.step_dma() {}
            while fresh.step_dma() {}
            let mut a = Vec::new();
            let mut b = Vec::new();
            bus.save(&mut a);
            fresh.save(&mut b);
            assert_eq!(a, b, "mode {mode}, checkpoint after {steps} phases");
            assert_eq!(bus.dma[0][2], 9);
            assert_eq!(&bus.dma[0][5..7], &[0, 0]);
        }
    }
}

#[test]
fn dma_memory_upload_batches_equal_single_bytes_across_events_and_wraps() {
    for (mode, port, bank, addr, bytes) in [
        (1, 0x18, 0x7f, 0xffd5u16, 173u16), // odd VRAM phase at bank wrap
        (1, 0x18, 0x40, 0x7ffd, 0),        // full 64 KiB from ROM
        (0, 0x22, 0x7e, 0x1feb, 519),      // CGRAM latch and wrap
        (0, 4, 0, 0x1fd5, 544),            // mirror into the I/O page
        (0, 0x80, 0x40, 0x8041, 221),      // WRAM port address wraps
        (0, 0x80, 0x7e, 0, 513),           // WRAM collision
    ] {
        let mut bus = machine();
        for (i, b) in bus.wram.iter_mut().enumerate() {
            *b = (i ^ (i >> 8)) as u8;
        }
        bus.waddr = 0x1fffc;
        bus.ppu.write(0, 0x80);
        bus.ppu.write(0x15, 0x80);
        bus.dma[0] = [0; 16];
        bus.dma[0][0] = mode;
        bus.dma[0][1] = port;
        [bus.dma[0][2], bus.dma[0][3]] = addr.to_le_bytes();
        bus.dma[0][4] = bank;
        [bus.dma[0][5], bus.dma[0][6]] = bytes.to_le_bytes();
        bus.dma_pending = 1;
        // Force a refresh partway through the first batch and an HDMA
        // write on the following H-blank.
        bus.v = 1;
        bus.h = REFRESH - 111;
        bus.wram[0x100..0x103].copy_from_slice(&[0x81, 0x99, 0]);
        bus.dma[1] = [0; 16];
        bus.dma[1][1] = 0x18;
        bus.dma[1][3] = 1;
        bus.dma[1][4] = 0x7e;
        bus.hdma_enable = 2;
        bus.hdma_init();
        bus.schedule_event();
        let mut single = bus.clone();
        while bus.step_dmas::<true>() {
            while single.clocks < bus.clocks {
                assert!(single.step_dma());
            }
            assert_eq!(single.clocks, bus.clocks);
            assert_eq!(single.dma, bus.dma);
            assert_eq!(single.dma_index, bus.dma_index);
            assert_eq!(single.event_h, bus.event_h);
            assert_eq!(single.open, bus.open);
        }
        assert!(!single.step_dma());
        let mut a = Vec::new();
        let mut b = Vec::new();
        bus.save(&mut a);
        single.save(&mut b);
        assert!(a == b, "port {port:x}, source {bank:x}:{addr:04x}");
    }
}

#[test]
fn hdma_preempts_after_the_complete_dma_byte_then_dma_resumes() {
    let mut bus = machine();
    bus.wram[..2].copy_from_slice(&[0x11, 0x22]);
    bus.wram[0x100..0x103].copy_from_slice(&[0x81, 0x99, 0]);
    bus.dma[1] = [0; 16];
    bus.dma[1][1] = 0x26;
    bus.dma[1][3] = 1;
    bus.dma[1][4] = 0x7e;
    bus.hdma_enable = 2;
    bus.hdma_init();
    bus.dma[0] = [0; 16];
    bus.dma[0][1] = 0x26;
    bus.dma[0][4] = 0x7e;
    bus.dma[0][5] = 2;
    bus.dma_pending = 1;
    assert!(bus.step_dma());
    assert!(bus.step_dma());
    bus.v = 1;
    bus.h = HBLANK - 2;
    bus.schedule_event();
    assert!(bus.step_dma());
    assert_eq!(
        bus.ppu.regs[0x26], 0x99,
        "HDMA writes after DMA's first byte"
    );
    assert_eq!(bus.dma[0][2], 1);
    assert_eq!(bus.dma[0][5], 1);
    assert_eq!(
        bus.dma_active, 1,
        "a different HDMA channel only pauses DMA"
    );
    assert!(bus.step_dma());
    assert_eq!(bus.ppu.regs[0x26], 0x22);
    assert!(!bus.step_dma());
}

#[test]
fn hdma_on_the_same_channel_cancels_dma_without_decrementing_shared_das() {
    for indirect in [false, true] {
        let mut bus = machine();
        bus.wram[..3].copy_from_slice(&[0x11, 0x22, 0x99]);
        bus.wram[0x100..0x103].copy_from_slice(if indirect {
            &[0x82, 0, 2]
        } else {
            &[0x82, 0x99, 0]
        });
        bus.dma[0] = [0; 16];
        bus.dma[0][0] = if indirect { 0x40 } else { 0 };
        bus.dma[0][1] = 0x26;
        bus.dma[0][3] = 1;
        bus.dma[0][4] = 0x7e;
        bus.dma[0][7] = 0x7e;
        bus.hdma_enable = 1;
        bus.hdma_init();
        bus.dma[0][3] = 0; // A1T changes; HDMA retains its independent A2A
        // DAS is also the indirect HDMA pointer. Arming DMA replaces it.
        [bus.dma[0][5], bus.dma[0][6]] = 2u16.to_le_bytes();
        bus.dma_pending = 1;
        assert!(bus.step_dma());
        assert!(bus.step_dma());
        bus.v = 1;
        bus.h = HBLANK - 2;
        bus.schedule_event();
        assert!(bus.step_dma());
        assert_eq!(bus.ppu.regs[0x26], 0x99);
        assert_eq!(bus.dma[0][2], 1, "the transferred byte advances A1T");
        assert_eq!(
            &bus.dma[0][5..7],
            &[if indirect { 3 } else { 2 }, 0],
            "HDMA advances its pointer; cancelled DMA does not decrement DAS"
        );
        assert_eq!(bus.dma_active, 0);
        assert!(!bus.step_dma());
    }
}

#[test]
fn frame_setup_cancels_a_later_dma_channel_before_it_starts() {
    let mut bus = machine();
    bus.wram[0] = 0x11;
    bus.wram[0x100..0x103].copy_from_slice(&[0x81, 0x99, 0]);
    for channel in 0..2 {
        bus.dma[channel] = [0; 16];
        bus.dma[channel][1] = 0x26;
        bus.dma[channel][3] = channel as u8;
        bus.dma[channel][4] = 0x7e;
        bus.dma[channel][5] = 1;
    }
    bus.dma_pending = 3;
    assert!(bus.step_dma());
    assert!(bus.step_dma());
    bus.hdma_enable = 2;
    bus.v = 261;
    bus.h = LINE_CLOCKS - 2;
    bus.schedule_event();
    assert!(bus.step_dma());
    assert_eq!(bus.frames, 1);
    assert_eq!(bus.dma_active, 0);
    assert_eq!(
        &bus.dma[1][2..4],
        &[0, 1],
        "future DMA channel never transfers"
    );
    assert_eq!(bus.dma[1][5], 1);
    assert!(!bus.step_dma());
}

#[test]
fn invalid_dma_engine_state_is_rejected_before_replacing_the_machine() {
    let mut snes = crate::Snes {
        cpu: cpu::Cpu::new(),
        bus: machine(),
        wait: crate::wait::Wait::new(),
    };
    snes.cpu.r.pc = 0x8000;
    snes.bus.dma[0] = [0; 16];
    snes.bus.dma[0][1] = 0x26;
    snes.bus.dma[0][4] = 0x7e;
    snes.bus.dma[0][5] = 8;
    snes.bus.dma_pending = 1;
    snes.step();
    snes.step();
    snes.step();
    let intact = snes.save_state();
    for case in 0..6 {
        let mut invalid = snes.clone();
        match case {
            0 => invalid.bus.dma_phase = 3,
            1 => invalid.bus.dma_channel = 8,
            2 => invalid.bus.dma_active = 0,
            3 => invalid.bus.dma_index = 4,
            4 => invalid.bus.hdma_pending = 1,
            _ => invalid.bus.dma_pending = 1,
        }
        assert_eq!(
            snes.load_state(&invalid.save_state()),
            Err(crate::Error::BadState)
        );
        assert_eq!(snes.save_state(), intact);
    }
}

#[test]
fn hdma_direct_repeating_and_indirect_tables() {
    let mut bus = machine();
    bus.wram[..8].copy_from_slice(&[0x82, 3, 7, 2, 11, 0, 0, 0]);
    bus.dma[0] = [0; 16];
    bus.dma[0][1] = 0x26;
    bus.dma[0][4] = 0x7e;
    bus.hdma_enable = 1;
    bus.hdma_init();
    for expected in [3, 7, 11, 11] {
        bus.hdma_line();
        assert_eq!(bus.ppu.regs[0x26], expected);
    }
    assert_eq!(bus.hdma_completed, 1);

    bus.wram[..4].copy_from_slice(&[0x81, 0x00, 0x01, 0]);
    bus.wram[0x100] = 0xa5;
    bus.dma[0][0] = 0x40;
    bus.dma[0][7] = 0x7e;
    bus.hdma_init();
    bus.hdma_line();
    assert_eq!(bus.ppu.regs[0x26], 0xa5);
    assert_eq!(bus.hdma_completed, 1);
}

#[test]
fn hdma_can_start_midframe_from_software_initialized_table_and_counter() {
    let mut bus = machine();
    bus.hdma_init(); // all channels disabled at the frame's setup event
    bus.wram[0x200..0x204].copy_from_slice(&[0x82, 0x21, 0x23, 0]);
    for (addr, value) in [
        (0x4300, 0),
        (0x4301, 0x32),
        (0x4304, 0x7e),
        (0x4308, 0),
        (0x4309, 2),
        (0x430a, 1),
        (0x420c, 1),
    ] {
        bus.write_raw(addr, value);
    }
    bus.hdma_line(); // software's count 1 expires, loading the first descriptor
    assert_eq!(bus.ppu.regs[0x32], 0);
    bus.hdma_line();
    assert_eq!(
        bus.ppu.regs[0x32], 0x21,
        "newly enabled channel must run this field"
    );
    bus.hdma_line();
    assert_eq!(bus.ppu.regs[0x32], 0x23);
    assert_eq!(bus.dma[0][10], 0);
    assert!(
        !bus.hdma_transfer[0],
        "a terminator clears the transfer latch"
    );
    // Finishing a table is distinct from merely disabling its channel.
    bus.write_raw(0x420c, 0);
    bus.write_raw(0x430a, 1);
    bus.write_raw(0x4308, 0);
    bus.write_raw(0x4309, 2);
    bus.write_raw(0x420c, 1);
    assert_eq!(
        bus.hdma_line(),
        0,
        "HDMAEN cannot restart a terminated table"
    );
}

#[test]
fn hdma_disable_and_reenable_preserves_an_unfinished_transfer() {
    let mut bus = machine();
    bus.wram[..5].copy_from_slice(&[0x83, 0x21, 0x22, 0x23, 0]);
    bus.dma[0] = [0; 16];
    bus.dma[0][1] = 0x32;
    bus.dma[0][4] = 0x7e;
    bus.write_raw(0x420c, 1);
    bus.hdma_init();
    bus.hdma_line();
    assert_eq!(bus.ppu.regs[0x32], 0x21);
    let channel = bus.dma[0];
    bus.write_raw(0x420c, 0);
    for _ in 0..8 {
        assert_eq!(bus.hdma_line(), 0);
    }
    assert_eq!(
        bus.dma[0], channel,
        "a disabled channel neither advances nor terminates"
    );
    bus.write_raw(0x420c, 1);
    bus.hdma_line();
    assert_eq!(bus.ppu.regs[0x32], 0x22);
    bus.hdma_line();
    assert_eq!(bus.ppu.regs[0x32], 0x23);
    assert_eq!(bus.hdma_line(), 0);
}

#[test]
fn wram_port_and_ppu_prefetch_preserve_their_latches() {
    let mut bus = machine();
    for (a, v) in [
        (0x2181, 0xff),
        (0x2182, 0xff),
        (0x2183, 1),
        (0x2180, 0x12),
        (0x2180, 0x34),
    ] {
        bus.write_raw(a, v);
    }
    assert_eq!(bus.wram[0x1ffff], 0x12);
    assert_eq!(bus.wram[0], 0x34);
    bus.write_raw(0x2181, 0xff);
    bus.write_raw(0x2182, 0xff);
    bus.write_raw(0x2183, 1);
    assert_eq!(bus.read_raw(0x2180), 0x12);
    assert_eq!(bus.read_raw(0x2180), 0x34);
    // $80 enables increment after the high byte. Read prefetch happens
    // BEFORE increment, so the first word is deliberately returned twice.
    bus.ppu.vram[..4].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
    bus.write_raw(0x2115, 0x80);
    bus.write_raw(0x2116, 0);
    bus.write_raw(0x2117, 0);
    let mut values = Vec::new();
    for _ in 0..3 {
        values.push(bus.read_raw(0x2139));
        values.push(bus.read_raw(0x213a));
    }
    assert_eq!(values, [0x12, 0x34, 0x12, 0x34, 0x56, 0x78]);
}

#[test]
fn pads_shift_in_wire_order_and_auto_read_latches_two_controllers() {
    let mut bus = machine();
    bus.buttons = [
        crate::B | crate::A | crate::L,
        crate::Y | crate::START | crate::RIGHT,
    ];
    bus.write_raw(0x4016, 1);
    bus.write_raw(0x4016, 0);
    for i in 0..2 {
        let mut result = 0;
        for _ in 0..16 {
            result = (result << 1) | u16::from(bus.read_raw(0x4016 + i as u32) & 1);
        }
        assert_eq!(result, bus.buttons[i]);
        assert_eq!(bus.read_raw(0x4016 + i as u32) & 1, 1);
    }
    bus.nmitimen = 1;
    bus.v = 224;
    bus.h = 1360;
    bus.schedule_event();
    bus.advance(4);
    assert_eq!(bus.read_raw(0x4212) & 0x81, 0x81);
    bus.advance(4224);
    assert_eq!(bus.read_raw(0x4212) & 1, 0);
    for i in 0..2 {
        let lo = bus.read_raw(0x4218 + i as u32 * 2);
        let hi = bus.read_raw(0x4219 + i as u32 * 2);
        assert_eq!(u16::from_le_bytes([lo, hi]), bus.buttons[i]);
    }
}

/// The automatic read clocks all 16 bits out of both pads, so reading by
/// hand afterwards without a new latch gets a standard pad's 1s. SMAS reads
/// $4016/$4017 so after it to find which ports have a pad; when port 1 read
/// 0 it gave the first player port 2, and Start there no longer paused.
#[test]
fn reads_by_hand_after_the_automatic_read_find_both_pads() {
    let mut bus = machine();
    bus.buttons = [crate::B | crate::START, crate::A];
    bus.write_raw(0x4016, 1);
    bus.write_raw(0x4016, 0);
    assert_eq!(bus.read_raw(0x4016) & 1, 1, "B, the first bit of a fresh latch");
    bus.nmitimen = 1;
    bus.v = 224;
    bus.h = 1360;
    bus.schedule_event();
    bus.advance(4 + 4224);
    assert_eq!(bus.read_raw(0x4219), ((crate::B | crate::START) >> 8) as u8);
    for _ in 0..3 {
        assert_eq!(bus.read_raw(0x4016) & 3, 1);
        assert_eq!(bus.read_raw(0x4017) & 3, 1);
    }
}

/// HDMA runs on line 0 as on every shown line: its first transfer is in
/// place before the first line is drawn (bsnes' hdmaPosition, Snes9x and
/// bsnes agree on SMAS's sky gradient line for line).
#[test]
fn hdma_transfers_on_line_zero_before_the_first_line_is_drawn() {
    let mut bus = machine();
    // Fixed colour red: 1 line of 3, 1 line of 7, then 11.
    bus.wram[..8].copy_from_slice(&[1, 0x23, 1, 0x27, 1, 0x2b, 0, 0]);
    bus.dma[0] = [0; 16];
    bus.dma[0][1] = 0x32;
    bus.dma[0][4] = 0x7e;
    bus.write_raw(0x420c, 1);
    bus.ppu.write(0x00, 0x0f);
    bus.ppu.write(0x31, 0x20);
    bus.ppu.write(0x32, 0xe0);
    // The tables start with the next field.
    while bus.frames < 2 {
        bus.advance(64);
    }
    let red = |row: usize| bus.ppu.picture[row * bus.ppu.output_width] & 31;
    assert_eq!([red(0), red(1), red(2), red(3)], [3, 7, 11, 11]);
}

/// Reads n bits from one of port 2's lines (0 or 1), the first one highest.
fn port2_bits(bus: &mut Bus, line: u8, n: usize) -> u16 {
    (0..n).fold(0, |v, _| (v << 1) | u16::from(bus.read_raw(0x4017) >> line & 1))
}

/// A Super Multitap is found as fullsnes says games find it: with the latch
/// high, port 2's second line reads FFh; low, the first byte of pad 3,
/// which cannot be FFh. Without one, both bytes are 00h.
#[test]
fn multitap_is_found_by_its_second_line() {
    for plugged in [true, false] {
        let mut bus = machine();
        bus.tap.plugged = plugged;
        bus.tap.buttons = [crate::B | crate::UP, 0, 0];
        bus.write_raw(0x4016, 1);
        let a = port2_bits(&mut bus, 1, 8);
        bus.write_raw(0x4016, 0);
        let b = port2_bits(&mut bus, 1, 8);
        assert_eq!((a, b), if plugged { (0xff, 0b1000_1000) } else { (0, 0) });
    }
}

/// Pads 2 and 3 on port 2's two lines with IOBit set, 4 and 5 with it
/// clear; each pair shifts only while it is chosen, and gives 1s past its
/// sixteen bits.
#[test]
fn multitap_reads_two_pads_at_a_time() {
    let mut bus = machine();
    bus.tap.plugged = true;
    bus.buttons = [crate::A, crate::B | crate::START];
    bus.tap.buttons = [crate::Y | crate::LEFT, crate::X | crate::R, crate::SELECT | crate::DOWN];
    bus.write_raw(0x4016, 1);
    bus.write_raw(0x4016, 0);
    bus.write_raw(0x4201, 0x80);
    assert_eq!(port2_bits(&mut bus, 0, 4), (crate::B | crate::START) >> 12);
    // Pads 4 and 5 in between, from their first bit.
    bus.write_raw(0x4201, 0x00);
    let both = |bus: &mut Bus, n: usize| {
        (0..n).fold((0u16, 0u16), |(d0, d1), _| {
            let v = bus.read_raw(0x4017);
            ((d0 << 1) | u16::from(v & 1), (d1 << 1) | u16::from(v >> 1 & 1))
        })
    };
    assert_eq!(both(&mut bus, 16), (crate::X | crate::R, crate::SELECT | crate::DOWN));
    assert_eq!(bus.read_raw(0x4017) & 3, 3);
    // Pads 2 and 3 go on where they were.
    bus.write_raw(0x4201, 0x80);
    assert_eq!(both(&mut bus, 12), ((crate::B | crate::START) & 0x0fff, (crate::Y | crate::LEFT) & 0x0fff));
    assert_eq!(port2_bits(&mut bus, 0, 4), 0xf);
}

/// The automatic read through the multitap: pad 2 in JOY2, pad 3 in JOY4,
/// nothing in JOY3; pads 4 and 5 are then read by hand with no new latch,
/// as games do.
#[test]
fn multitap_auto_read_and_the_rest_by_hand() {
    let mut bus = machine();
    bus.tap.plugged = true;
    bus.buttons = [crate::A, crate::B];
    bus.tap.buttons = [crate::Y, crate::X | crate::L, crate::START];
    bus.write_raw(0x4201, 0x80);
    bus.nmitimen = 1;
    bus.v = 224;
    bus.h = 1360;
    bus.schedule_event();
    bus.advance(4 + 4224);
    let joy = |bus: &mut Bus, n: u32| u16::from_le_bytes([bus.read_raw(0x4218 + n * 2), bus.read_raw(0x4219 + n * 2)]);
    assert_eq!([joy(&mut bus, 0), joy(&mut bus, 1), joy(&mut bus, 2), joy(&mut bus, 3)], [crate::A, crate::B, 0, crate::Y]);
    bus.write_raw(0x4201, 0x00);
    let (p4, p5) = (0..16).fold((0u16, 0u16), |(p4, p5), _| {
        let v = bus.read_raw(0x4017);
        ((p4 << 1) | u16::from(v & 1), (p5 << 1) | u16::from(v >> 1 & 1))
    });
    assert_eq!((p4, p5), (crate::X | crate::L, crate::START));
    // Unplugged, JOY4 stays empty and port 2 is one pad.
    bus.tap.plugged = false;
    bus.v = 224;
    bus.h = 1360;
    bus.schedule_event();
    bus.advance(4 + 4224);
    assert_eq!(joy(&mut bus, 3), 0);
}

#[test]
fn waitstates_refresh_math_and_interrupt_acknowledgements() {
    use crate::cpu::Bus as _;
    let mut bus = machine();
    bus.read(0x008000);
    assert_eq!(bus.clocks, 8);
    bus.fast = true;
    bus.read(0x808000);
    assert_eq!(bus.clocks, 14);
    bus.read(0x801000);
    assert_eq!(bus.clocks, 22);
    bus.read(0x004016);
    assert_eq!(bus.clocks, 34);
    bus.write_raw(0x4202, 17);
    bus.write_raw(0x4203, 13);
    bus.advance(47);
    assert_eq!(bus.product, 0);
    bus.advance(1);
    assert_eq!(bus.product, 221);
    assert_eq!(bus.quotient, 13, "a multiply leaves WRMPYB in RDDIV (fullsnes)");
    bus.write_raw(0x4204, 0x34);
    bus.write_raw(0x4205, 0x12);
    bus.write_raw(0x4206, 0);
    bus.advance(96);
    assert_eq!(bus.quotient, 0xffff);
    assert_eq!(bus.product, 0x1234);
    bus.h = 530;
    bus.schedule_event();
    let before = bus.clocks;
    bus.advance(8);
    assert_eq!(bus.clocks - before, 48);
    bus.h = 0;
    bus.htime = 8;
    bus.nmitimen = 0x10;
    bus.schedule_event();
    bus.advance(46);
    assert!(bus.irq);
    assert_ne!(bus.read_raw(0x4211) & 0x80, 0);
    assert!(!bus.irq);
    bus.nmi_flag = true;
    bus.nmitimen = 0;
    bus.write_raw(0x4200, 0x80);
    assert!(bus.nmi_pending);
    assert_ne!(bus.read_raw(0x4210) & 0x80, 0);
    assert!(!bus.nmi_flag);
}

#[test]
fn video_fields_have_ntsc_short_pal_long_and_interlace_extra_lines() {
    let mut bus = machine();
    bus.ppu.begin_frame();
    assert!(bus.ppu.field());
    bus.v = 240;
    bus.h = 1358;
    bus.schedule_event();
    bus.advance(2);
    assert_eq!((bus.v, bus.h), (241, 0));
    bus.ppu.regs[0x33] = 1;
    bus.ppu.begin_frame();
    assert!(!bus.ppu.field());
    assert_eq!(bus.lines(), 263);
    bus.ppu.begin_frame();
    assert_eq!(bus.lines(), 262);
    bus.cart.info.region = Region::Pal;
    assert_eq!(bus.lines(), 312);
    bus.v = 311;
    bus.h = 1360;
    bus.schedule_event();
    let before = bus.clocks;
    bus.advance(8);
    assert_eq!(bus.clocks - before, 8);
    assert_eq!((bus.v, bus.h), (0, 0));
    assert_eq!(bus.lines(), 313);
}

#[test]
fn event_deadlines_are_independent_of_clock_chunking_with_pending_math_and_joypad() {
    use savestate::State;
    for (region, setini) in [(Region::Ntsc, 0), (Region::Ntsc, 1), (Region::Pal, 5)] {
        for mode in [0, 0x10, 0x20, 0x30] {
            let mut bulk = machine();
            bulk.cart.info.region = region;
            bulk.ppu.regs[0x33] = setini;
            bulk.ppu.begin_frame();
            bulk.buttons = [crate::A | crate::LEFT, crate::B];
            for (addr, value) in [
                (0x4207, 127),
                (0x4208, 0),
                (0x4209, 64),
                (0x420a, 0),
                (0x4200, mode | 0x81),
                (0x4204, 0x34),
                (0x4205, 0x12),
                (0x4206, 13),
            ] {
                bulk.write_raw(addr, value);
            }
            let mut fine = bulk.clone();
            bulk.advance(900_000);
            for _ in 0..900_000 {
                fine.advance(1);
            }
            let (mut a, mut b) = (Vec::new(), Vec::new());
            bulk.save(&mut a);
            fine.save(&mut b);
            assert_eq!(a, b, "{region:?}, SETINI={setini}, IRQ={mode:x}");
        }
    }
}

#[test]
fn sdd1_zero_dma_count_streams_64k_into_wram_and_clears_the_request() {
    let mut rom = vec![0; 0x20000];
    rom[0x7fc0..0x7fd5].fill(b' ');
    rom[0x7fd5] = 0x32;
    rom[0x7fd6] = 0x43;
    rom[0x7fd7] = 7;
    rom[0x7ffd] = 0x80;
    let mut bus = Bus::new(Cart::parse(&rom).unwrap());
    bus.wram.fill(0xa5);
    // Channel 3, fixed source C1:0000, count zero = 65536 bytes.
    for (reg, value) in [
        (0x4330, 8),
        (0x4331, 0x80),
        (0x4332, 0),
        (0x4333, 0),
        (0x4334, 0xc1),
        (0x4335, 0),
        (0x4336, 0),
        (0x4800, 8),
        (0x4801, 8),
        (0x420b, 8),
    ] {
        bus.write_raw(reg, value);
    }
    while bus.step_dma() {}
    assert!(bus.wram[..65536].iter().all(|&b| b == 0));
    assert!(bus.wram[65536..].iter().all(|&b| b == 0xa5));
    assert_eq!(bus.read_raw(0x4800), 8);
    assert_eq!(bus.read_raw(0x4801), 0);
    assert_eq!(bus.waddr, 65536);
    assert_eq!(&bus.dma[3][5..7], &[0, 0]);
}

/// The multitap is saved after the rest of a state: one saved before it was
/// (no multitap at its end) still loads, unplugged and empty, and a whole
/// one brings the multitap back as it was.
#[test]
fn states_from_before_the_multitap_still_load() {
    let mut snes = crate::Snes { cpu: cpu::Cpu::new(), bus: machine(), wait: crate::wait::Wait::new() };
    snes.cpu.r.pc = 0x8000;
    snes.set_multitap(true);
    snes.bus.tap.buttons = [crate::A, 0, 0];
    snes.bus.write_raw(0x4016, 1);
    snes.bus.write_raw(0x4016, 0);
    let whole = snes.save_state();
    let mut tail = Vec::new();
    savestate::State::save(&snes.bus.tap, &mut tail);
    savestate::State::save(&snes.bus.mouse, &mut tail);
    let old = &whole[..whole.len() - tail.len()];
    let mut other = snes.clone();
    other.set_multitap(false);
    other.bus.tap.buttons = [0; 3];
    assert_eq!(other.load_state(old), Ok(()));
    assert!(!other.bus.tap.plugged && other.bus.tap.shift == [0; 4]);
    assert_eq!(other.load_state(&whole), Ok(()));
    assert_eq!(other.save_state(), whole);
}

/// Reads n bits from port 1's first line, the first one highest.
fn port1_bits(bus: &mut Bus, n: usize) -> u32 {
    (0..n).fold(0, |v, _| (v << 1) | u32::from(bus.read_raw(0x4016) & 1))
}

/// A mouse in port 1: the automatic read puts its buttons, sensitivity and
/// ID 0001 in JOY1; the game then reads each axis's direction and count by
/// hand (as Mario Paint does), and 1s after the 32 bits.
#[test]
fn mouse_buttons_and_id_by_the_automatic_read_then_motion_by_hand() {
    let mut bus = machine();
    bus.mouse.port = Some(0);
    bus.mouse.left = true;
    (bus.mouse.x, bus.mouse.y) = (5, -3);
    bus.nmitimen = 1;
    bus.v = 224;
    bus.h = 1360;
    bus.schedule_event();
    bus.advance(4 + 4224);
    assert_eq!([bus.read_raw(0x4218), bus.read_raw(0x4219)], [0x41, 0x00], "left button, speed 0, ID 0001");
    assert_eq!(port1_bits(&mut bus, 8), 0x83, "up, 3");
    assert_eq!(port1_bits(&mut bus, 8), 0x05, "right, 5");
    assert_eq!(port1_bits(&mut bus, 4), 0xf);
    // Counted motion is gone; the right button shows in the 9th bit.
    bus.mouse.left = false;
    bus.mouse.right = true;
    bus.write_raw(0x4016, 1);
    bus.write_raw(0x4016, 0);
    assert_eq!(port1_bits(&mut bus, 32), 0x0081_0000);
}

/// A clock while the latch is high steps the sensitivity, 2 wraps to 0; the
/// counts scale by 1.5 and 2 and stop at 127.
#[test]
fn mouse_sensitivity_steps_with_a_clock_while_latched_and_scales_the_counts() {
    let mut bus = machine();
    bus.mouse.port = Some(1);
    bus.buttons[0] = crate::B;
    let step = |bus: &mut Bus| {
        bus.write_raw(0x4016, 1);
        assert_eq!(bus.read_raw(0x4017) & 3, 0, "nothing reads while latched");
        bus.write_raw(0x4016, 0);
    };
    let read = |bus: &mut Bus, x: i32, y: i32| {
        (bus.mouse.x, bus.mouse.y) = (x, y);
        bus.write_raw(0x4016, 1);
        bus.write_raw(0x4016, 0);
        (0..32).fold(0u32, |v, _| (v << 1) | u32::from(bus.read_raw(0x4017) & 1))
    };
    step(&mut bus);
    assert_eq!(read(&mut bus, -10, 4), 0x0011_068f, "speed 1: 10 → 15 left, 4 → 6 down");
    step(&mut bus);
    assert_eq!(read(&mut bus, 100, 0), 0x0021_007f, "speed 2: 200 stops at 127");
    step(&mut bus);
    assert_eq!(read(&mut bus, 1, 1), 0x0001_0101, "back to speed 0");
    assert_eq!(bus.read_raw(0x4016) & 1, 1, "port 1 keeps its pad");
}

/// The mouse is saved after the multitap: a state from before it loads
/// with the mouse unplugged, and a whole one brings it back.
#[test]
fn states_from_before_the_mouse_still_load() {
    let mut snes = crate::Snes { cpu: cpu::Cpu::new(), bus: machine(), wait: crate::wait::Wait::new() };
    snes.cpu.r.pc = 0x8000;
    snes.set_mouse(Some(0));
    snes.move_mouse(3, 4, true, false);
    snes.bus.write_raw(0x4016, 1);
    let whole = snes.save_state();
    let mut tail = Vec::new();
    savestate::State::save(&snes.bus.mouse, &mut tail);
    let old = &whole[..whole.len() - tail.len()];
    let mut other = snes.clone();
    other.set_mouse(None);
    assert_eq!(other.load_state(old), Ok(()));
    assert!(other.bus.mouse.port.is_none());
    assert_eq!(other.load_state(&whole), Ok(()));
    assert_eq!(other.save_state(), whole);
    assert_eq!(other.bus.mouse.port, Some(0));
}
