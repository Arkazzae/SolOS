use ps2::cop0::{EIE, EXL};
use ps2::video_timing::{VideoMode, VideoStandard, VideoTiming};
use ps2::{Memory, MemoryError, Ps2};

#[test]
fn horizontal_clock_counts_real_edges_and_fractional_lines_do_not_drift() {
    let mut memory = Memory::new();
    memory.write_u32(0x1000_0010, 0x83).unwrap(); // Count HBLANK rising edges.
    let mut video = VideoTiming::new(VideoMode::NTSC);
    video.advance(&mut memory, 15_684).unwrap();
    assert_eq!(memory.hardware.timers[0].count, 0);
    assert_eq!(memory.gs.read_hw(0x1000).unwrap() & 4, 0);
    video.advance(&mut memory, 1).unwrap();
    assert_eq!(memory.hardware.timers[0].count, 1);
    assert_eq!(memory.gs.read_hw(0x1000).unwrap() & 4, 4);
    assert!(video.in_horizontal_blank());
    // Exactly 1000 nominal NTSC lines take ceil(18,743,296 EE cycles).
    // Rounding each scanline separately would instead take 18,744,000 cycles.
    video.advance(&mut memory, 18_743_296 - 15_685).unwrap();
    assert_eq!(memory.hardware.timers[0].count, 1000);
    assert_eq!(video.lines(), 1000);
    assert!(!video.in_horizontal_blank());
}

#[test]
fn vertical_irq_gate_and_delayed_gs_status_have_distinct_meaningful_edges() {
    let mut memory = Memory::new();
    memory.write_u32(0x1000_0810, 0x8c).unwrap(); // BUSCLK, count while V gate low.
    memory.write_u32(0x1000_f010, 4).unwrap();
    let mut video = VideoTiming::new(VideoMode::NTSC);
    video.advance(&mut memory, 4_498_391).unwrap();
    assert_eq!(memory.hardware.intc_stat & 12, 0);
    assert_eq!(memory.hardware.irq_lines(), 0);
    video.advance(&mut memory, 1).unwrap(); // End of 240 active lines.
    assert_eq!(memory.hardware.intc_stat & 12, 4);
    assert_eq!(memory.hardware.irq_lines(), 1 << 10);
    assert!(video.in_vertical_blank());
    let gated = memory.hardware.timers[1].count;
    assert_eq!(memory.gs.read_hw(0x1000).unwrap() & ((1 << 13) | 8), 0);
    video.advance(&mut memory, 4_563_992 - 4_498_392).unwrap();
    assert_eq!(memory.hardware.timers[1].count, gated);
    assert_eq!(memory.gs.read_hw(0x1000).unwrap() & 8, 0);
    video.advance(&mut memory, 1).unwrap(); // GS CSR: 3.5 lines after EE VBLANK_S.
    assert_eq!(
        memory.gs.read_hw(0x1000).unwrap() & ((1 << 13) | 8),
        (1 << 13) | 8
    );
    video.advance(&mut memory, 4_920_115 - 4_563_993).unwrap();
    assert_eq!(memory.hardware.timers[1].count, gated);
    assert_eq!(memory.hardware.intc_stat & 12, 4);
    video.advance(&mut memory, 1).unwrap(); // End of 22.5 blank lines.
    assert_eq!(memory.hardware.intc_stat & 12, 12);
    assert!(!video.in_vertical_blank());
    video.advance(&mut memory, 4).unwrap();
    assert_eq!(memory.hardware.timers[1].count, gated.wrapping_add(2));
    memory.write_u32(0x1000_f000, 4).unwrap();
    assert_eq!(memory.hardware.intc_stat & 12, 8);
    assert_eq!(memory.hardware.irq_lines(), 0);
}

#[test]
fn programmed_pal_mode_overrides_boot_profile_and_noninterlace_keeps_field_fixed() {
    for (interlace, gs_event, field_end) in
        [(true, 5_492_442, 5_898_240), (false, 5_520_753, 5_926_552)]
    {
        let mut memory = Memory::new();
        memory.gs.write_hw(0x10, 3 << 13).unwrap();
        memory.gs.write_hw(0x20, u64::from(interlace)).unwrap();
        let mut video = VideoTiming::new(VideoMode::NTSC);
        video.advance(&mut memory, 5_435_817).unwrap();
        assert_eq!(
            video.mode(),
            Some(VideoMode {
                standard: VideoStandard::Pal,
                interlaced: interlace
            })
        );
        assert_eq!(memory.hardware.intc_stat & 12, 0);
        video.advance(&mut memory, 1).unwrap();
        assert_eq!(memory.hardware.intc_stat & 12, 4);
        video.advance(&mut memory, gs_event - 5_435_818).unwrap();
        let csr = memory.gs.read_hw(0x1000).unwrap();
        assert_eq!(csr & 8, 8);
        assert_eq!(csr & (1 << 13), if interlace { 1 << 13 } else { 0 });
        video.advance(&mut memory, field_end - gs_event).unwrap();
        assert_eq!(memory.hardware.intc_stat & 12, 12);
        assert!(!video.in_vertical_blank());
    }
}

#[test]
fn bulk_and_partitioned_time_preserve_edges_counter_gates_and_field_parity() {
    fn configured() -> (VideoTiming, Memory) {
        let mut memory = Memory::new();
        memory.write_u32(0x1000_0010, 0x83).unwrap();
        memory.write_u32(0x1000_0810, 0x9c).unwrap(); // V rising resets/count starts.
        (VideoTiming::new(VideoMode::NTSC), memory)
    }
    let (mut whole, mut a) = configured();
    let (mut split, mut b) = configured();
    whole.advance(&mut a, 15_000_007).unwrap();
    for ticks in [1, 15_683, 2_000_003, 4_000_000, 8_000_000, 984_320] {
        split.advance(&mut b, ticks).unwrap();
    }
    assert_eq!(whole.fields(), split.fields());
    assert_eq!(whole.lines(), split.lines());
    assert_eq!(whole.in_vertical_blank(), split.in_vertical_blank());
    assert_eq!(whole.in_horizontal_blank(), split.in_horizontal_blank());
    assert_eq!(a.hardware.timers, b.hardware.timers);
    assert_eq!(a.hardware.intc_stat, b.hardware.intc_stat);
    assert_eq!(a.gs.read_hw(0x1000).unwrap(), b.gs.read_hw(0x1000).unwrap());
}

#[test]
fn sync_reset_suppresses_edges_and_unknown_digital_mode_is_explicit() {
    let mut memory = Memory::new();
    memory.gs.write_hw(0x10, (2 << 13) | (1 << 17)).unwrap();
    memory.gs.write_hw(0x20, 1).unwrap();
    let mut video = VideoTiming::new(VideoMode::PAL);
    video.advance(&mut memory, 10_000_000).unwrap();
    assert_eq!(memory.hardware.intc_stat, 0);
    assert_eq!(memory.gs.read_hw(0x1000).unwrap() & 12, 0);
    memory.gs.write_hw(0x10, 2 << 13).unwrap();
    video.advance(&mut memory, 4_498_392).unwrap();
    assert_eq!(memory.hardware.intc_stat & 4, 4);
    memory.gs.write_hw(0x10, 1 << 36).unwrap(); // CMOD0/VHP: digital timing.
    assert!(matches!(
        video.advance(&mut memory, 1),
        Err(MemoryError::Device {
            address: 0x1200_0010,
            ..
        })
    ));
}

#[test]
fn elapsed_clock_irq_reaches_cause_before_the_next_guest_instruction() {
    let mut machine = Ps2::with_bios(&vec![0; ps2::memory::BIOS_SIZE]).unwrap();
    machine.cpu_mut().jump(0x8000_1000);
    machine.cpu_mut().cop0.r[12] = 1 | EIE | (1 << 10);
    machine.memory_mut().write_u32(0x1000, 0x2442_0001).unwrap(); // ADDIU v0,v0,1.
    machine.memory_mut().write_u32(0x1000_0020, 1).unwrap();
    machine.memory_mut().write_u32(0x1000_0010, 0x180).unwrap();
    machine.memory_mut().write_u32(0x1000_f010, 1 << 9).unwrap();
    machine.advance_clocks(2).unwrap();
    assert_eq!(machine.cpu().cop0.r[13] & (1 << 10), 1 << 10);
    machine.step().unwrap();
    assert_eq!(machine.cpu().pc, 0x8000_0200);
    assert_eq!(machine.cpu().cop0.r[14], 0x8000_1000);
    assert_ne!(machine.cpu().cop0.r[12] & EXL, 0);
    assert_eq!(machine.cpu().r[2], 0);
}

#[test]
fn host_profile_generates_vblank_even_without_retired_instructions_or_drawing() {
    let mut machine = Ps2::new(0x8000_1000);
    machine.set_default_video_mode(VideoMode::PAL);
    machine.memory_mut().write_u32(0x1000_f010, 4).unwrap();
    machine.advance_clocks(5_435_818).unwrap();
    assert_eq!(machine.instructions(), 0);
    assert_eq!(machine.memory().gs.draws(), 0);
    assert_eq!(machine.memory().hardware.intc_stat & 4, 4);
    assert_eq!(machine.cpu().cop0.r[13] & (1 << 10), 1 << 10);
    assert_eq!(machine.video_timing().fields(), 1);
}

#[test]
fn zero_elapsed_time_refreshes_pending_devices_without_generating_blank_edges() {
    let mut machine = Ps2::new(0x1000);
    machine.set_default_video_mode(VideoMode::NTSC);
    machine.memory_mut().gs.hblank();
    machine.memory_mut().gs.write_hw(0x1010, 0).unwrap();
    machine.memory_mut().write_u32(0x1000_f010, 1).unwrap();
    machine.advance_clocks(0).unwrap();
    assert_eq!(machine.cpu().cop0.r[13] & (1 << 10), 1 << 10);
    assert_eq!(machine.memory().hardware.intc_stat, 1);
    assert_eq!(machine.video_timing().lines(), 0);
    assert_eq!(machine.video_timing().fields(), 0);
    assert_eq!(machine.instructions(), 0);
}
