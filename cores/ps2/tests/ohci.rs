//! OHCI controller tests use actual RAM EDs/TDs, not completion injection.
use ps2::ohci::{Error, IOP_HZ, Ohci};

const HCCA: u32 = 0x100;
const ED: u32 = 0x400;
const TD: u32 = 0x500;
const TAIL: u32 = 0x510;
const BUFFER: u32 = 0x1000;
const MIE: u32 = 1 << 31;
const WDH: u32 = 1 << 1;
const SF: u32 = 1 << 2;
const FNO: u32 = 1 << 5;
const UE: u32 = 1 << 4;
const RHSC: u32 = 1 << 6;

fn write(hc: &mut Ohci, reg: u32, value: u32) {
    hc.write_masked(reg, value, u32::MAX).unwrap();
}
fn put(ram: &mut [u8], at: u32, value: u32) {
    ram[at as usize..at as usize + 4].copy_from_slice(&value.to_le_bytes());
}
fn get(ram: &[u8], at: u32) -> u32 {
    u32::from_le_bytes(ram[at as usize..at as usize + 4].try_into().unwrap())
}
fn setup() -> (Ohci, Vec<u8>) {
    let mut hc = Ohci::new();
    write(&mut hc, 0x18, HCCA);
    (hc, vec![0; 2 * 1024 * 1024])
}
fn endpoint(ram: &mut [u8], ed: u32, td: u32, tail: u32, next_ed: u32) {
    // Address7, endpoint0, full-speed, 8B MPS, direction from TD.
    for (i, w) in [7 | (8 << 16), tail, td | 2, next_ed]
        .into_iter()
        .enumerate()
    {
        put(ram, ed + i as u32 * 4, w);
    }
    // OUT / DI7 / DATA0 / not accessed. No device can acknowledge this.
    for (i, w) in [
        0xf000_0000 | (1 << 19) | (7 << 21),
        BUFFER,
        tail,
        BUFFER + 7,
    ]
    .into_iter()
    .enumerate()
    {
        put(ram, td + i as u32 * 4, w);
    }
    ram[BUFFER as usize..BUFFER as usize + 8].copy_from_slice(b"USB-test");
}
fn millisecond(hc: &mut Ohci, ram: &mut [u8]) {
    hc.advance(IOP_HZ / 1000, ram).unwrap();
}

#[test]
fn default_ports_are_absent_and_port_commands_report_changes_without_connecting() {
    let mut hc = Ohci::new();
    assert_eq!(hc.read(0).unwrap(), 0x10);
    assert_eq!(hc.read(0x48).unwrap() & 255, 2);
    assert_eq!(hc.read(0x54).unwrap(), 0x100);
    assert_eq!(hc.read(0x58).unwrap(), 0x100);
    write(&mut hc, 0x10, MIE | RHSC);
    assert!(!hc.irq_pending());
    for reg in [0x54, 0x58] {
        write(&mut hc, reg, (1 << 1) | (1 << 2) | (1 << 4));
        assert_eq!(hc.read(reg).unwrap(), 0x10100);
        assert!(hc.irq_pending());
        write(&mut hc, reg, 1 << 16);
        write(&mut hc, 0x0c, RHSC);
        assert_eq!(hc.read(reg).unwrap(), 0x100);
        assert!(!hc.irq_pending());
    }
    // Fixed no-switching ports remain powered when clear-power is written.
    write(&mut hc, 0x54, 1 << 9);
    assert_eq!(hc.read(0x54).unwrap(), 0x100);
}

#[test]
fn hcr_resets_the_controller_and_dma_lifecycle_but_preserves_root_hub_state() {
    let (mut hc, mut ram) = setup();
    endpoint(&mut ram, ED, TD, TAIL, 0);
    write(&mut hc, 0x54, 1 << 1);
    write(&mut hc, 0x20, ED);
    write(&mut hc, 0x10, MIE | WDH);
    write(&mut hc, 0x08, 2);
    write(&mut hc, 0x04, 0x80 | 0x10 | 0x100);
    millisecond(&mut hc, &mut ram);
    let before = ram.clone();
    write(&mut hc, 0x08, 1);
    assert_eq!(hc.read(8).unwrap(), 0);
    assert_eq!(hc.read(4).unwrap(), 0x1c0); // Suspend and preserved IR.
    for reg in [0x0c, 0x10, 0x18, 0x20, 0x24, 0x28, 0x2c, 0x30, 0x3c] {
        assert_eq!(hc.read(reg).unwrap(), 0, "reset register {reg:#x}");
    }
    assert_eq!(hc.read(0x54).unwrap(), 0x10100);
    assert_eq!(hc.read(0x34).unwrap(), 0x27782edf);
    hc.advance(IOP_HZ, &mut ram).unwrap();
    assert_eq!(ram, before); // No late DMA from the reset request.
    assert!(!hc.irq_pending());
}

#[test]
fn exact_usb_clock_updates_hcca_pad_and_never_generates_done_for_empty_lists() {
    let (mut hc, mut ram) = setup();
    put(&mut ram, HCCA + 0x80, u32::MAX);
    write(&mut hc, 4, 0x80);
    hc.advance(36863, &mut ram).unwrap();
    assert_eq!(hc.read(0x3c).unwrap(), 0);
    assert_eq!(get(&ram, HCCA + 0x80), u32::MAX);
    assert_eq!(hc.read(0x38).unwrap() & 0x3fff, 0);
    hc.advance(1, &mut ram).unwrap();
    assert_eq!(get(&ram, HCCA + 0x80), 1);
    assert_eq!(hc.read(0x0c).unwrap(), SF);
    // Exactly ten milliseconds, without per-instruction or host-time events.
    hc.advance(331_776, &mut ram).unwrap();
    assert_eq!(hc.read(0x3c).unwrap(), 10);
    assert_eq!(get(&ram, HCCA + 0x84), 0);
    assert_eq!(hc.read(0x30).unwrap(), 0);
    assert_eq!(hc.read(0x0c).unwrap() & WDH, 0);
    write(&mut hc, 4, 0xc0);
    hc.advance(IOP_HZ, &mut ram).unwrap();
    assert_eq!(hc.read(0x3c).unwrap(), 10);
}

#[test]
fn real_no_response_retries_update_td_then_halt_and_publish_the_error_done_queue() {
    let (mut hc, mut ram) = setup();
    endpoint(&mut ram, ED, TD, TAIL, 0);
    write(&mut hc, 0x20, ED);
    write(&mut hc, 8, 2);
    write(&mut hc, 0x10, WDH); // MIE remains disabled.
    write(&mut hc, 4, 0x90);
    for count in 1..=3 {
        millisecond(&mut hc, &mut ram);
        assert_eq!(get(&ram, TD) >> 28, 5);
        assert_eq!((get(&ram, TD) >> 26) & 3, count);
        assert_eq!(get(&ram, TD + 4), BUFFER);
        assert_eq!(&ram[BUFFER as usize..BUFFER as usize + 8], b"USB-test");
        if count < 3 {
            assert_eq!(get(&ram, ED + 8), TD | 2);
            assert_eq!(hc.read(0x30).unwrap(), 0);
        }
        assert_eq!(get(&ram, HCCA + 0x84), 0);
        assert!(!hc.irq_pending());
    }
    assert_eq!(get(&ram, ED + 8), TAIL | 3); // Halt, preserve carry.
    assert_eq!(hc.read(0x30).unwrap(), TD);
    millisecond(&mut hc, &mut ram);
    assert_eq!(get(&ram, HCCA + 0x84), TD);
    assert_eq!(hc.read(0x30).unwrap(), 0);
    assert_eq!(hc.read(0x0c).unwrap() & WDH, WDH);
    write(&mut hc, 0x10, MIE);
    assert!(hc.irq_pending());
    write(&mut hc, 0x14, WDH);
    assert!(!hc.irq_pending());
    assert_eq!(hc.read(0x10).unwrap(), MIE);
    assert_eq!(hc.read(0x14).unwrap(), MIE);
    write(&mut hc, 0x10, WDH);
    assert!(hc.irq_pending());
    write(&mut hc, 0x0c, WDH);
    assert!(!hc.irq_pending());
}

#[test]
fn pending_done_head_is_not_overwritten_and_new_completions_stay_lifo() {
    let (mut hc, mut ram) = setup();
    endpoint(&mut ram, ED, TD, TAIL, 0);
    write(&mut hc, 0x28, ED);
    write(&mut hc, 8, 4);
    write(&mut hc, 4, 0xa0);
    for _ in 0..4 {
        millisecond(&mut hc, &mut ram);
    }
    assert_eq!(get(&ram, HCCA + 0x84), TD);
    let ed2 = 0x600;
    let td2 = 0x700;
    let ed3 = 0x800;
    let td3 = 0x900;
    endpoint(&mut ram, ed2, td2, td2 + 16, ed3);
    endpoint(&mut ram, ed3, td3, td3 + 16, 0);
    write(&mut hc, 0x28, ed2);
    write(&mut hc, 8, 4);
    for _ in 0..4 {
        millisecond(&mut hc, &mut ram);
    }
    assert_eq!(get(&ram, HCCA + 0x84), TD);
    assert_eq!(hc.read(0x30).unwrap(), td3);
    assert_eq!(get(&ram, td3 + 8), td2);
    assert_eq!(get(&ram, td2 + 8), 0);
    write(&mut hc, 0x0c, WDH);
    millisecond(&mut hc, &mut ram);
    assert_eq!(get(&ram, HCCA + 0x84), td3);
    assert_eq!(hc.read(0x30).unwrap(), 0);
}

#[test]
fn periodic_ed_is_selected_from_the_actual_hcca_frame_slot_and_skip_is_respected() {
    let (mut hc, mut ram) = setup();
    endpoint(&mut ram, ED, TD, TAIL, 0);
    put(&mut ram, HCCA + 2 * 4, ED);
    write(&mut hc, 4, 0x84);
    millisecond(&mut hc, &mut ram);
    assert_eq!(get(&ram, TD) >> 28, 15);
    millisecond(&mut hc, &mut ram);
    assert_eq!((get(&ram, TD) >> 26) & 3, 1);
    let flags = get(&ram, ED);
    put(&mut ram, ED, flags | (1 << 14));
    for slot in 0..32 {
        put(&mut ram, HCCA + slot * 4, ED);
    }
    hc.advance(368_640, &mut ram).unwrap();
    assert_eq!((get(&ram, TD) >> 26) & 3, 1);
    assert_eq!(get(&ram, ED + 8), TD | 2);
}

#[test]
fn bad_dma_and_later_bad_ed_do_not_partially_edit_a_descriptor_chain() {
    for bad in [0x00200000, 0x80000400, 0xa0000400, 0xfffffff0] {
        let (mut hc, mut ram) = setup();
        endpoint(&mut ram, ED, TD, TAIL, bad);
        let before = ram.clone();
        write(&mut hc, 0x20, ED);
        write(&mut hc, 8, 2);
        write(&mut hc, 0x10, MIE | UE);
        write(&mut hc, 4, 0x90);
        assert!(matches!(
            hc.advance(36864, &mut ram),
            Err(Error::Dma { .. })
        ));
        assert_eq!(ram, before);
        assert_eq!(hc.read(0x0c).unwrap(), UE);
        assert!(hc.irq_pending());
        assert_eq!(hc.read(4).unwrap() & 0xc0, 0xc0);
    }
}

#[test]
fn cross_page_and_zero_length_packets_are_real_no_response_transactions() {
    for (cbp, end) in [(0x1ffd, 0x4004), (0, 0)] {
        let (mut hc, mut ram) = setup();
        endpoint(&mut ram, ED, TD, TAIL, 0);
        put(&mut ram, TD + 4, cbp);
        put(&mut ram, TD + 12, end);
        let before = ram[0x1000..0x5000].to_vec();
        write(&mut hc, 0x24, ED); // Software can resume a CurrentED directly.
        write(&mut hc, 4, 0x90); // No new ControlListFilled command.
        for _ in 0..3 {
            millisecond(&mut hc, &mut ram);
        }
        assert_eq!(get(&ram, ED + 8), TAIL | 3);
        assert_eq!(get(&ram, TD + 4), cbp);
        assert_eq!(ram[0x1000..0x5000], before);
    }
    let (mut hc, mut ram) = setup();
    endpoint(&mut ram, ED, TD, TAIL, 0);
    put(&mut ram, TD + 4, 0x1ffffc);
    put(&mut ram, TD + 12, 0x80000003);
    let before = ram.clone();
    write(&mut hc, 0x20, ED);
    write(&mut hc, 8, 2);
    write(&mut hc, 4, 0x90);
    assert!(matches!(
        hc.advance(36864, &mut ram),
        Err(Error::Dma { .. })
    ));
    assert_eq!(ram, before);
}

#[test]
fn frame_number_overflow_occurs_at_each_msb_transition() {
    let (mut hc, mut ram) = setup();
    write(&mut hc, 4, 0x80);
    hc.advance(IOP_HZ * 32768 / 1000, &mut ram).unwrap();
    assert_eq!(hc.read(0x3c).unwrap(), 0x8000);
    assert_eq!(get(&ram, HCCA + 0x80), 0x8000);
    assert_eq!(hc.read(0x0c).unwrap() & (1 << 5), 1 << 5);
    write(&mut hc, 0x0c, 1 << 5);
    hc.advance(IOP_HZ * 32768 / 1000, &mut ram).unwrap();
    assert_eq!(hc.read(0x3c).unwrap(), 0);
    assert_eq!(get(&ram, HCCA + 0x80), 0);
    assert_eq!(hc.read(0x0c).unwrap() & (1 << 5), 1 << 5);
}

#[test]
fn active_isochronous_or_cyclic_lists_stop_explicitly_without_fake_done() {
    for iso in [false, true] {
        let (mut hc, mut ram) = setup();
        endpoint(&mut ram, ED, TD, TAIL, if iso { 0 } else { ED });
        if iso {
            let flags = get(&ram, ED);
            put(&mut ram, ED, flags | (1 << 15));
        }
        let before = ram.clone();
        write(&mut hc, 0x20, ED);
        write(&mut hc, 8, 2);
        write(&mut hc, 4, 0x98);
        let result = hc.advance(36864, &mut ram);
        assert!(matches!(
            result,
            Err(Error::Unsupported(_) | Error::Invalid(_))
        ));
        assert_eq!(ram, before);
        assert_eq!(hc.read(0x30).unwrap(), 0);
        assert_eq!(hc.read(0x0c).unwrap() & WDH, 0);
    }
}

#[test]
fn interval_toggle_latches_at_a_boundary_and_w1_masks_do_not_touch_other_lanes() {
    let (mut hc, mut ram) = setup();
    write(&mut hc, 4, 0x80);
    hc.advance(18432, &mut ram).unwrap(); // Half a nominal frame.
    write(&mut hc, 0x34, 0x8000176f); // Next frame: 6000 bit times = 0.5ms.
    assert_eq!(hc.read(0x38).unwrap() >> 31, 0);
    hc.advance(18432, &mut ram).unwrap();
    assert_eq!(hc.read(0x38).unwrap() >> 31, 1);
    assert_eq!(hc.read(0x3c).unwrap(), 1);
    hc.advance(18432, &mut ram).unwrap();
    assert_eq!(hc.read(0x3c).unwrap(), 2);
    hc.write_masked(0x10, MIE | SF, 0xff).unwrap();
    assert_eq!(hc.read(0x10).unwrap(), SF);
    assert!(!hc.irq_pending());
    hc.write_masked(0x10, MIE, 0xff000000).unwrap();
    assert!(hc.irq_pending());
    hc.write_masked(0x0c, u32::MAX, 0xff000000).unwrap();
    assert!(hc.irq_pending());
    write(&mut hc, 0x0c, SF);
    assert!(!hc.irq_pending());
    assert!(matches!(
        hc.read(0x80),
        Err(Error::Register { offset: 0x80 })
    ));
    assert!(matches!(
        hc.read(0x15),
        Err(Error::Register { offset: 0x15 })
    ));
}

#[test]
fn closed_ps2_dma_gate_counts_frames_without_even_reading_invalid_dma_addresses() {
    let mut hc = Ohci::new();
    let mut ram = vec![0xa5; 2 * 1024 * 1024];
    write(&mut hc, 0x18, 0x400000); // invalid HCCA must not be fetched while gated
    write(&mut hc, 0x20, 0x500000);
    write(&mut hc, 8, 2);
    write(&mut hc, 0x10, MIE | SF | FNO);
    write(&mut hc, 4, 0x90);
    let before = ram.clone();
    hc.advance_with_dma(IOP_HZ / 1000 * 2 + 10, &mut ram, false)
        .unwrap();
    assert_eq!(ram, before);
    assert_eq!(hc.read(0x3c).unwrap(), 2);
    assert_eq!(hc.read(0x0c).unwrap(), SF);
    assert_eq!(hc.read(8).unwrap() & 2, 2);
    assert_eq!(hc.read(0x24).unwrap(), 0);
    assert_eq!(hc.read(0x30).unwrap(), 0);
    assert!(hc.irq_pending()); // the DMA gate does not gate the SF source
    assert_eq!(
        hc.advance_with_dma(IOP_HZ / 1000, &mut ram, true),
        Err(Error::Dma {
            address: 0x400000,
            length: 256
        })
    );
    assert_eq!(hc.read(0x3c).unwrap(), 2); // failed DMA frame did not commit
    assert_ne!(hc.read(0x0c).unwrap() & UE, 0);
    assert_eq!(ram, before);
}

#[test]
fn ps2_dma_gate_preserves_retired_td_until_a_real_enabled_done_head_writeback() {
    let (mut hc, mut ram) = setup();
    endpoint(&mut ram, ED, TD, TAIL, 0);
    write(&mut hc, 0x20, ED);
    write(&mut hc, 8, 2);
    write(&mut hc, 0x10, MIE | WDH);
    write(&mut hc, 4, 0x90);
    hc.advance(IOP_HZ / 1000 * 3, &mut ram).unwrap();
    assert_eq!(get(&ram, TD) >> 26 & 3, 3);
    assert_eq!(get(&ram, TD) >> 28, 5);
    assert_eq!(hc.read(0x30).unwrap(), TD);
    assert_eq!(get(&ram, HCCA + 0x84), 0);
    assert_eq!(hc.read(0x0c).unwrap() & WDH, 0);
    let stopped = ram.clone();
    hc.advance_with_dma(IOP_HZ / 1000 * 100, &mut ram, false)
        .unwrap();
    assert_eq!(ram, stopped);
    assert_eq!(hc.read(0x3c).unwrap(), 103);
    assert_eq!(hc.read(0x30).unwrap(), TD);
    assert_eq!(hc.read(0x0c).unwrap() & WDH, 0);
    assert!(!hc.irq_pending()); // WDH has not been fabricated by elapsed time
    hc.advance_with_dma(IOP_HZ / 1000, &mut ram, true).unwrap();
    assert_eq!(get(&ram, HCCA + 0x80), 104);
    assert_eq!(get(&ram, HCCA + 0x84) & !15, TD);
    assert_eq!(hc.read(0x30).unwrap(), 0);
    assert_eq!(hc.read(0x0c).unwrap() & WDH, WDH);
    assert!(hc.irq_pending());
}

#[test]
fn ps2_dma_gate_internal_clock_wrap_and_phase_are_chunking_invariant_without_ram() {
    let mut bulk = Ohci::new();
    write(&mut bulk, 4, 0x80);
    let mut chunks = bulk.clone();
    let mut untouched: [u8; 0] = [];
    let elapsed = IOP_HZ / 1000 * 32768 + 71;
    bulk.advance_with_dma(elapsed, &mut untouched, false)
        .unwrap();
    for clocks in [1, 70, elapsed - 71] {
        chunks
            .advance_with_dma(clocks, &mut untouched, false)
            .unwrap();
    }
    for offset in [4, 8, 0x0c, 0x38, 0x3c, 0x30] {
        assert_eq!(bulk.read(offset), chunks.read(offset));
    }
    assert_eq!(bulk.read(0x3c).unwrap(), 0x8000);
    assert_eq!(bulk.read(0x0c).unwrap(), SF | FNO);
}
