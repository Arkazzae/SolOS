use gamecube::Memory;
use gamecube::devices::{PAD_A, PAD_START, PI_AI, PI_DI, PI_EXI, PI_SI, PI_VI};

const PI: u32 = 0xcc00_3000;
const VI: u32 = 0xcc00_2000;
const DI: u32 = 0xcc00_6000;
const SI: u32 = 0xcc00_6400;
const EXI: u32 = 0xcc00_6800;
const AI: u32 = 0xcc00_6c00;

/// A 4 KiB FIFO at 0x10000 for both the CPU (PI) and the graphics
/// processor (CP), linked, with reads enabled, as GXInit leaves it.
fn linked_fifo(memory: &mut Memory) {
    memory.write_u32(PI + 0x0c, 0x1_0000).unwrap();
    memory.write_u32(PI + 0x10, 0x1_0fe0).unwrap();
    memory.write_u32(PI + 0x14, 0x1_0000).unwrap();
    for (register, value) in [(0x20, 0x0000), (0x22, 1), (0x24, 0x0fe0), (0x26, 1), (0x28, 0x0c00), (0x2a, 0),
        (0x30, 0), (0x32, 0), (0x34, 0x0000), (0x36, 1), (0x38, 0x0000), (0x3a, 1)]
    {
        memory.write_u16(0xcc00_0000 + register, value).unwrap();
    }
    memory.write_u16(0xcc00_0002, 0x11).unwrap();
}

/// GXFlush: NOPs to push the write-gather pipe's last burst out; then the graphics processor's
/// slot comes and it reads them.
fn flush(memory: &mut Memory) {
    for _ in 0..8 {
        memory.write_u32(0xcc00_8000, 0).unwrap();
    }
    memory.tick(2000);
}

#[test]
fn gx_finish_and_token_commands_drive_masked_pe_interrupts_until_acknowledged() {
    use gamecube::devices::{PI_PE_FINISH, PI_PE_TOKEN};
    let mut memory = Memory::new();
    memory
        .write_u32(PI + 4, PI_PE_FINISH | PI_PE_TOKEN)
        .unwrap();
    linked_fifo(&mut memory);
    memory.write_u8(0xcc00_8000, 0x61).unwrap();
    memory.write_u32(0xcc00_8000, 0x4500_0002).unwrap();
    flush(&mut memory);
    assert!(
        !memory.devices.interrupt_pending(),
        "PE source starts masked"
    );
    memory.write_u16(0xcc00_100a, 2).unwrap();
    assert_eq!(memory.read_u32(PI).unwrap() & PI_PE_FINISH, PI_PE_FINISH);
    memory.write_u32(PI, PI_PE_FINISH).unwrap();
    assert!(
        memory.devices.interrupt_pending(),
        "PE level remains asserted"
    );
    memory.write_u8(0xcc00_100b, 0x0a).unwrap();
    assert_eq!(memory.read_u16(0xcc00_100a).unwrap(), 2);
    assert!(!memory.devices.interrupt_pending());
    for command in [0x4700_1234, 0x4800_5678] {
        memory.write_u8(0xcc00_8000, 0x61).unwrap();
        memory.write_u32(0xcc00_8000, command).unwrap();
    }
    flush(&mut memory);
    assert_eq!(memory.read_u16(0xcc00_100e).unwrap(), 0x5678);
    assert!(!memory.devices.interrupt_pending());
    memory.write_u16(0xcc00_100a, 1).unwrap();
    assert_eq!(memory.read_u32(PI).unwrap() & PI_PE_TOKEN, PI_PE_TOKEN);
    memory.write_u16(0xcc00_100a, 5).unwrap();
    assert!(!memory.devices.interrupt_pending());
    assert!(memory.write_u16(0xcc00_100e, 0).is_err());
}

fn dvd_read(memory: &mut Memory, address: u32) {
    memory.devices.set_disc_present(true);
    memory.write_u32(DI, 0x0a).unwrap(); // Transfer complete + error IRQ masks.
    memory.write_u32(DI + 8, 0xa800_0000).unwrap();
    memory.write_u32(DI + 12, 0x400).unwrap();
    memory.write_u32(DI + 16, 32).unwrap();
    memory.write_u32(DI + 20, address).unwrap();
    memory.write_u32(DI + 24, 32).unwrap();
    memory.write_u32(DI + 28, 3).unwrap();
}

#[test]
fn pi_registers_have_physical_aliases_and_big_endian_lanes() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, 0x1234_5678).unwrap();
    assert_eq!(memory.read_u32(0x0c00_3004).unwrap(), 0x1234_5678);
    assert_eq!(memory.read_u16(PI + 4).unwrap(), 0x1234);
    memory.write_u8(PI + 7, 0xab).unwrap();
    assert_eq!(memory.read_u32(PI + 4).unwrap(), 0x1234_56ab);
    assert_eq!(memory.read_u32(PI + 0x2c).unwrap(), 0x2465_00b1);
    assert!(memory.read_u32(PI + 8).is_err());
    assert!(memory.write_u32(PI + 0x2c, 0).is_err());
    assert_eq!(memory.read_u32(0x3004).unwrap(), 0);
}

#[test]
fn locked_cache_is_separate_and_checked_at_16k_boundary() {
    let mut memory = Memory::new();
    memory
        .write_u64(0xe000_0001, 0x0123_4567_89ab_cdef)
        .unwrap();
    assert_eq!(memory.read_u64(0xe000_0001).unwrap(), 0x0123_4567_89ab_cdef);
    assert_eq!(memory.read_u64(1).unwrap(), 0);
    memory.fill(0xe000_3fe0, 32, 0x55).unwrap();
    assert!(memory.write_u32(0xe000_3ffe, 0).is_err());
    assert_eq!(memory.read_u16(0xe000_3ffe).unwrap(), 0x5555);
    assert!(memory.read_u8(0xe000_4000).is_err());
}

#[test]
fn dvd_waits_for_real_host_bytes_and_drives_masked_level_irq() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_DI).unwrap();
    dvd_read(&mut memory, 0x200);
    assert_eq!(memory.read_u32(DI + 28).unwrap() & 1, 1);
    assert!(!memory.devices.interrupt_pending());
    let request = memory.devices.take_disc_request().unwrap();
    assert_eq!(
        (request.offset, request.address, request.length),
        (0x1000, 0x200, 32)
    );
    assert!(memory.devices.take_disc_request().is_none());
    assert_eq!(memory.read_bytes(0x200, 32).unwrap(), &[0; 32]);
    memory
        .complete_disc_read(&request, Ok(&[0x5a; 32]))
        .unwrap();
    assert_eq!(memory.read_bytes(0x200, 32).unwrap(), &[0x5a; 32]);
    // The drive reports the read after its latency and transfer time.
    assert_eq!(memory.read_u32(DI + 28).unwrap() & 1, 1);
    assert!(!memory.devices.interrupt_pending());
    memory.tick(100_000);
    assert_eq!(memory.read_u32(DI + 24).unwrap(), 0);
    assert_eq!(memory.read_u32(DI + 28).unwrap() & 1, 0);
    assert!(memory.devices.interrupt_pending());
    memory.write_u32(PI, PI_DI).unwrap();
    assert!(
        memory.devices.interrupt_pending(),
        "active DI source reasserts PI"
    );
    memory.write_u32(DI, 0x1a).unwrap(); // W1C transfer latch, retain masks.
    assert!(!memory.devices.interrupt_pending());
    assert!(memory.complete_disc_read(&request, Ok(&[1; 32])).is_err());
}

#[test]
fn dvd_io_failure_and_short_completion_do_not_fabricate_data() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_DI).unwrap();
    memory.fill(0x200, 32, 0xa5).unwrap();
    dvd_read(&mut memory, 0x200);
    let request = memory.devices.take_disc_request().unwrap();
    memory.complete_disc_read(&request, Err(())).unwrap();
    memory.tick(100_000);
    assert_eq!(memory.read_bytes(0x200, 32).unwrap(), &[0xa5; 32]);
    assert_ne!(memory.read_u32(DI).unwrap() & 4, 0);
    assert_eq!(memory.read_u32(DI).unwrap() & 16, 0);
    assert!(memory.devices.interrupt_pending());
    memory.write_u32(DI, 0x0e).unwrap();
    dvd_read(&mut memory, 0x200);
    let request = memory.devices.take_disc_request().unwrap();
    assert!(memory.complete_disc_read(&request, Ok(&[1; 16])).is_err());
    memory.tick(100_000);
    assert_eq!(memory.read_bytes(0x200, 32).unwrap(), &[0xa5; 32]);
    assert_ne!(memory.read_u32(DI).unwrap() & 4, 0);
}

#[test]
fn dvd_reports_no_medium_and_unknown_commands_as_drive_errors() {
    let mut memory = Memory::new();
    memory.write_u32(DI + 8, 0xa800_0000).unwrap();
    memory.write_u32(DI + 28, 3).unwrap();
    assert_ne!(memory.read_u32(DI).unwrap() & 4, 0);
    assert!(memory.devices.take_disc_request().is_none());
    memory.write_u32(DI + 8, 0xe000_0000).unwrap();
    memory.write_u32(DI + 28, 1).unwrap();
    assert_eq!(memory.read_u32(DI + 32).unwrap(), 0x0302_3a00);
    memory.devices.set_disc_present(true);
    memory.write_u32(DI + 8, 0x5500_0000).unwrap();
    memory.write_u32(DI + 28, 1).unwrap();
    memory.write_u32(DI + 8, 0xe000_0000).unwrap();
    memory.write_u32(DI + 28, 1).unwrap();
    assert_eq!(memory.read_u32(DI + 32).unwrap(), 0x0005_2000);
}

#[test]
fn vi_beam_moves_and_programmed_retrace_irq_clears_on_status_zero() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_VI).unwrap();
    memory.write_u32(VI + 0x34, 0).unwrap(); // Disable default second IRQ.
    memory.write_u32(VI + 0x30, 0x1002_0001).unwrap(); // V=2, H=1, enable.
    // A VI sample is 36 CPU clocks with the 27 MHz VI clock.
    memory.tick(36 * 10);
    assert_eq!(memory.read_u16(VI + 0x2e).unwrap(), 11);
    memory.tick(429 * 36 * 2 - 36 * 10);
    assert_eq!(memory.read_u16(VI + 0x2c).unwrap(), 2);
    assert_ne!(memory.read_u16(VI + 0x30).unwrap() & 0x8000, 0);
    assert!(memory.devices.interrupt_pending());
    memory.write_u16(VI + 0x32, 2).unwrap();
    assert!(
        memory.devices.interrupt_pending(),
        "low half does not alter IRQ latch"
    );
    memory.write_u16(VI + 0x30, 0x1002).unwrap();
    assert!(!memory.devices.interrupt_pending());
    memory.write_u32(VI + 0x1c, 0x1000_0100).unwrap();
    assert_eq!(memory.devices.xfb_address(), 0x2000);
}

#[test]
fn si_identifies_controller_and_reports_absent_ports() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_SI).unwrap();
    memory.write_u32(SI + 0x80, 0).unwrap();
    let csr = 0x4001_0301;
    memory.write_u32(SI + 0x34, csr).unwrap();
    assert_eq!(memory.read_u32(SI + 0x80).unwrap(), 0x0900_0000);
    assert_eq!(memory.read_u32(SI + 0x34).unwrap() & 1, 0);
    assert!(memory.devices.interrupt_pending());
    memory.write_u32(SI + 0x34, 0xc001_0300).unwrap();
    assert!(!memory.devices.interrupt_pending());
    memory.write_u32(SI + 0x80, 0).unwrap();
    memory.write_u32(SI + 0x34, csr | 2).unwrap(); // Port 1 is absent.
    assert_ne!(memory.read_u32(SI + 0x34).unwrap() & (1 << 29), 0);
    assert_ne!(memory.read_u32(SI + 0x38).unwrap() & 0x0008_0000, 0);
}

#[test]
fn si_poll_uses_real_pad_input_and_reads_acknowledge_data_irq() {
    let mut memory = Memory::new();
    memory.devices.pad.buttons = PAD_A | PAD_START;
    memory.devices.pad.stick_x = 200;
    memory.devices.pad.trigger_r = 77;
    memory.write_u32(PI + 4, PI_SI).unwrap();
    memory.write_u32(SI, 0x0040_0300).unwrap();
    memory.write_u32(SI + 0x30, 0x0007_0080).unwrap();
    memory.write_u32(SI + 0x34, 1 << 27).unwrap();
    memory.write_u32(SI + 0x38, 1 << 31).unwrap();
    assert!(memory.devices.interrupt_pending());
    assert_eq!(memory.read_u32(SI + 4).unwrap(), 0x1180_c880);
    assert_eq!(memory.read_u32(SI + 8).unwrap(), 0x8080_004d);
    assert!(!memory.devices.interrupt_pending());
    memory.tick(14 * 429 * 36);
    assert!(
        memory.devices.interrupt_pending(),
        "next scheduled poll raises new data"
    );
}

#[test]
fn exi_empty_card_is_absent_and_ipl_sram_has_a_real_transaction_cursor() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_EXI).unwrap();
    memory.write_u32(EXI, 0x84).unwrap(); // Empty card slot, TC mask.
    memory.write_u32(EXI + 12, 0x31).unwrap(); // Read four immediate bytes.
    assert_eq!(memory.read_u32(EXI + 16).unwrap(), u32::MAX);
    assert_eq!(memory.read_u32(EXI).unwrap() & 0x1000, 0);
    assert!(memory.devices.interrupt_pending());
    memory.write_u32(EXI, 0x10c).unwrap(); // Select motherboard IPL; clear TC.
    assert!(!memory.devices.interrupt_pending());
    memory.write_u32(EXI + 16, 0x2000_0100).unwrap(); // SRAM byte address 4.
    memory.write_u32(EXI + 12, 0x35).unwrap(); // Send command.
    memory.write_u32(EXI + 12, 0x31).unwrap(); // Read first SRAM word.
    assert_eq!(memory.read_u32(EXI + 16).unwrap(), 0x000c_fff0);
    memory.write_u32(EXI + 12, 0x31).unwrap();
    assert_eq!(memory.read_u32(EXI + 16).unwrap(), 0); // Cursor advanced to EAD.
}

#[test]
fn missing_ipl_rom_is_an_explicit_error_and_not_zero_firmware() {
    let mut memory = Memory::new();
    memory.write_u32(EXI, 0x100).unwrap();
    memory.write_u32(EXI + 16, 0).unwrap();
    memory.write_u32(EXI + 12, 0x35).unwrap();
    assert!(
        memory
            .write_u32(EXI + 12, 0x31)
            .unwrap_err()
            .to_string()
            .contains("no firmware")
    );
}

#[test]
fn dsp_mmio_bus_passes_the_full_flipper_offset() {
    let mut memory = Memory::new();
    memory.write_u16(0xcc00_500a, 0).unwrap();
    let value = memory.read_u16(0xcc00_500a).unwrap();
    assert_eq!(value as u64, memory.devices.dsp.read(0x500a, 2).unwrap());
    assert_eq!(memory.read_u16(0x0c00_500a).unwrap(), value);
}

#[test]
fn snapshots_keep_locked_cache_beam_and_pending_real_disc_read() {
    let mut memory = Memory::new();
    memory.write_u32(0xe000_0000, 0x1234_abcd).unwrap();
    dvd_read(&mut memory, 0x200);
    let request = memory.devices.take_disc_request().unwrap();
    memory.tick(1000);
    let mut bytes = Vec::new();
    memory.save_extra(&mut bytes);
    let mut restored = Memory::new();
    let mut input = bytes.as_slice();
    restored.load_extra(&mut input).unwrap();
    assert!(input.is_empty());
    assert_eq!(restored.read_u32(0xe000_0000).unwrap(), 0x1234_abcd);
    assert_eq!(
        restored.read_u16(VI + 0x2e).unwrap(),
        memory.read_u16(VI + 0x2e).unwrap()
    );
    assert_eq!(restored.devices.take_disc_request().unwrap(), request);
    restored
        .complete_disc_read(&request, Ok(&[0x55; 32]))
        .unwrap();
    assert_eq!(restored.read_bytes(0x200, 32).unwrap(), &[0x55; 32]);
}

#[test]
fn ai_uses_hardware_clock_dividers_and_w1c_comparator_irq() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_AI).unwrap();
    memory.write_u16(VI + 2, 0).unwrap(); // Audio clock is independent of VI.
    memory.write_u32(AI + 12, 3).unwrap();
    memory.write_u32(AI, 0x47).unwrap(); // Play, stream48k, IRQ mask, DMA32k.
    memory.tick(10_116 * 2);
    assert_eq!(memory.read_u32(AI + 8).unwrap(), 2);
    assert!(!memory.devices.interrupt_pending());
    memory.tick(10_116);
    assert_eq!(memory.read_u32(AI + 8).unwrap(), 3);
    assert!(memory.devices.interrupt_pending());
    memory.write_u32(AI, 0x4f).unwrap();
    assert!(!memory.devices.interrupt_pending());
    memory.write_u32(AI + 8, u32::MAX - 1).unwrap();
    memory.write_u32(AI + 12, 0).unwrap();
    memory.tick(10_116 * 2);
    assert_eq!(memory.read_u32(AI + 8).unwrap(), 0);
    assert!(memory.devices.interrupt_pending());
    memory.write_u32(AI, 0x6d).unwrap(); // Clear IRQ and counter, 32k stream.
    assert_eq!(memory.read_u32(AI).unwrap() & 0x28, 0);
    memory.tick(15_173);
    assert_eq!(memory.read_u32(AI + 8).unwrap(), 0);
    memory.tick(1);
    assert_eq!(memory.read_u32(AI + 8).unwrap(), 1);
}

#[test]
fn ai_counter_stops_when_paused_and_valid_bit_freezes_comparator_status() {
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_AI).unwrap();
    memory.write_u32(AI + 12, 1).unwrap();
    memory.write_u32(AI, 0x57).unwrap(); // AIINTVLD holds old IRQ value.
    memory.tick(10_116);
    assert_eq!(memory.read_u32(AI + 8).unwrap(), 1);
    assert!(!memory.devices.interrupt_pending());
    memory.write_u32(AI, 0x56).unwrap();
    memory.tick(10_116 * 3);
    assert_eq!(memory.read_u32(AI + 8).unwrap(), 1);
}

#[test]
fn ipl_uart_transmits_real_bytes_and_host_drains_the_output_queue() {
    let mut memory = Memory::new();
    memory.write_u32(EXI, 0x100).unwrap();
    memory.write_u32(EXI + 16, 0xa001_0000).unwrap(); // UART FIFO write command.
    memory.write_u32(EXI + 12, 0x35).unwrap();
    memory.write_u32(EXI + 16, 0x4869_0d00).unwrap();
    memory.write_u32(EXI + 12, 0x25).unwrap(); // Three data bytes.
    assert_eq!(memory.devices.take_debug_output(), b"Hi\r");
    assert!(memory.devices.take_debug_output().is_empty());
    memory.write_u32(EXI, 0).unwrap();
    memory.write_u32(EXI, 0x100).unwrap();
    memory.write_u32(EXI + 16, 0x2001_0000).unwrap(); // Read queue length.
    memory.write_u32(EXI + 12, 0x35).unwrap();
    memory.write_u32(EXI + 12, 0x01).unwrap();
    assert_eq!(memory.read_u32(EXI + 16).unwrap() >> 24, 0);
    assert!(memory.devices.take_debug_output().is_empty());
}

#[test]
fn graphics_fifo_stops_at_its_breakpoint_with_a_cp_interrupt_until_disabled() {
    use gamecube::devices::PI_CP;
    let mut memory = Memory::new();
    memory.write_u32(PI + 4, PI_CP).unwrap();
    linked_fifo(&mut memory);
    // Breakpoint at the second burst; breakpoint and its interrupt enabled.
    memory.write_u16(0xcc00_003c, 0x0020).unwrap();
    memory.write_u16(0xcc00_003e, 1).unwrap();
    memory.write_u16(0xcc00_0002, 0x33).unwrap();
    // First burst: a PE token; it runs. Second burst: another token; the
    // graphics processor stops before it.
    for token in [0x4800_0011u32, 0x4800_0022] {
        memory.write_u8(0xcc00_8000, 0x61).unwrap();
        memory.write_u32(0xcc00_8000, token).unwrap();
        for _ in 0..27 {
            memory.write_u8(0xcc00_8000, 0).unwrap();
        }
    }
    // The graphics processor runs behind the CPU: nothing is read before its slot.
    assert_eq!(memory.read_u16(0xcc00_100e).unwrap(), 0);
    memory.tick(2000);
    assert_eq!(memory.read_u16(0xcc00_100e).unwrap(), 0x11);
    assert_ne!(memory.read_u16(0xcc00_0000).unwrap() & 0x10, 0, "breakpoint status");
    assert!(memory.devices.interrupt_pending());
    // The SDK's interrupt handler turns only the breakpoint off: its status and the interrupt
    // clear, but the reading stays stopped.
    memory.write_u16(0xcc00_0002, 0x13).unwrap();
    assert_eq!(memory.read_u16(0xcc00_0000).unwrap() & 0x10, 0);
    assert!(!memory.devices.interrupt_pending());
    memory.tick(2000);
    assert_eq!(memory.read_u16(0xcc00_100e).unwrap(), 0x11);
    // GXDisableBreakPt turns its interrupt off too, and the read goes on in the next slot.
    memory.write_u16(0xcc00_0002, 0x11).unwrap();
    assert_eq!(memory.read_u16(0xcc00_0000).unwrap() & 0x10, 0);
    assert!(!memory.devices.interrupt_pending());
    memory.tick(2000);
    assert_eq!(memory.read_u16(0xcc00_100e).unwrap(), 0x22);
}

/// Audio streaming from the disc: a track starts, its status reads back, its position moves a
/// 32-byte block for every 28 samples the audio interface streams at 48 kHz (reported at 32 KiB),
/// and it stops.
#[test]
fn dvd_audio_streaming_plays_a_track_and_reports_its_status() {
    let mut memory = Memory::new();
    memory.devices.set_disc_present(true);
    let command = |memory: &mut Memory, words: [u32; 3]| -> u32 {
        memory.write_u32(DI + 8, words[0]).unwrap();
        memory.write_u32(DI + 12, words[1]).unwrap();
        memory.write_u32(DI + 16, words[2]).unwrap();
        memory.write_u32(DI + 28, 1).unwrap();
        memory.read_u32(DI + 32).unwrap()
    };
    command(&mut memory, [0xe100_0000, 0x10_0000 >> 2, 0x1_0000]);
    assert_eq!(command(&mut memory, [0xe200_0000, 0, 0]), 1);
    assert_eq!(command(&mut memory, [0xe202_0000, 0, 0]), 0x10_0000 >> 2);
    assert_eq!(command(&mut memory, [0xe203_0000, 0, 0]), 0x1_0000);
    assert_eq!(command(&mut memory, [0xe201_0000, 0, 0]), 0x10_0000 >> 2);
    memory.write_u32(AI, 3).unwrap();
    memory.tick(10_116 * 28 * 1100);
    assert_eq!(command(&mut memory, [0xe201_0000, 0, 0]), 0x10_8000 >> 2);
    command(&mut memory, [0xe101_0000, 0, 0]);
    assert_eq!(command(&mut memory, [0xe200_0000, 0, 0]), 0);
}

/// The stream's blocks come from the host as it asks, ahead of the position, and decode into the
/// audio: nibbles of 1 at scale 0 and no filter are 4096, at volume 255 of 256.
#[test]
fn dvd_audio_stream_decodes_the_blocks_the_host_reads() {
    let mut memory = Memory::new();
    memory.devices.set_disc_present(true);
    memory.write_u32(DI + 8, 0xe100_0000).unwrap();
    memory.write_u32(DI + 12, 0x1_0000 >> 2).unwrap();
    memory.write_u32(DI + 16, 0x1000).unwrap();
    memory.write_u32(DI + 28, 1).unwrap();
    memory.write_u32(AI + 4, 0xffff).unwrap();
    memory.write_u32(AI, 3).unwrap();
    memory.tick(10_116 * 28);
    let (offset, length) = memory.devices.take_stream_request().expect("a read ahead");
    assert_eq!(offset, 0x1_0020);
    let mut data = vec![0x11u8; length];
    for block in data.chunks_exact_mut(32) {
        block[..4].fill(0);
    }
    memory.devices.complete_stream_read(offset, &data);
    memory.devices.take_audio();
    memory.tick(10_116 * 28 * 4);
    // A frame of the silence from before the read is left, then the blocks.
    let audio = memory.devices.take_audio();
    assert!(audio.len() > 100);
    assert!(audio[2..].iter().all(|&sample| sample == 4080), "{audio:?}");
}

#[test]
fn si_motors_follow_each_connected_and_enabled_ports_command() {
    use gamecube::{GameCube, devices::PadInput};
    let mut gc = GameCube::new();
    let memory = gc.memory_mut();
    let mut pads = [PadInput::default(); 4];
    pads[2].connected = false;
    memory.devices.set_pads(pads);
    for port in 0..4 {
        memory.write_u32(SI + 12 * port, 0x0040_0301).unwrap();
    }
    memory.write_u32(SI + 0x30, 0xb0).unwrap();
    assert_eq!(memory.devices.pad_motors(), [true, false, false, true]);
    memory.write_u32(SI, 0x0040_0302).unwrap();
    memory.write_u32(SI + 36, 0x0040_0300).unwrap();
    assert_eq!(memory.devices.pad_motors(), [false; 4]);
}

#[test]
fn si_four_ports_keep_separate_modes_data_and_interrupt_acknowledgements() {
    use gamecube::{GameCube, devices::PadInput};
    let mut gc = GameCube::new();
    let memory = gc.memory_mut();
    let pads = std::array::from_fn(|i| PadInput {
        buttons: 1 << (8 + i),
        stick_x: 100 + i as u8,
        trigger_r: 40 + i as u8,
        analog_b: 20 + i as u8,
        ..PadInput::default()
    });
    memory.devices.set_pads(pads);
    for port in 0..4 {
        memory.write_u32(SI + 0x80, 0).unwrap();
        memory.write_u32(SI + 0x34, 0x0001_0301 | port << 1).unwrap();
        assert_eq!(memory.read_u32(SI + 0x80).unwrap(), 0x0900_0000);
        // Direct transfer selects mode 3 (triggers) or 4 (analog buttons).
        memory.write_u32(SI + 0x80, 0x4000_0000 | (3 + port % 2) << 16).unwrap();
        memory.write_u32(SI + 0x34, 0x0003_0801 | port << 1).unwrap();
        assert_eq!(memory.read_u32(SI + 0x84).unwrap() & 255, if port % 2 == 0 { 40 } else { 20 } + port);
    }
    let mut restored = GameCube::new();
    restored.load_state(&gc.save_state()).unwrap();
    let memory = restored.memory_mut();
    memory.write_u32(PI + 4, PI_SI).unwrap();
    memory.write_u32(SI + 0x30, 0xf0).unwrap();
    memory.write_u32(SI + 0x34, 1 << 27).unwrap();
    memory.write_u32(SI + 0x38, 1 << 31).unwrap();
    assert_eq!(memory.read_u32(SI + 0x38).unwrap(), 0x2020_2020);
    for port in 0..4 {
        assert!(memory.devices.interrupt_pending());
        let base = SI + 12 * port;
        assert_eq!(memory.read_u32(base + 4).unwrap(), (1 << (24 + port)) | 0x0080_6480 | (port << 8));
        assert_eq!(memory.read_u32(base + 8).unwrap() & 255, if port % 2 == 0 { 40 } else { 20 } + port);
    }
    assert!(!memory.devices.interrupt_pending());
}

#[test]
fn resuming_during_dvd_latency_does_not_repeat_the_dma() {
    let mut gc = gamecube::GameCube::new();
    let memory = gc.memory_mut();
    dvd_read(memory, 0x200);
    let request = memory.devices.take_disc_request().unwrap();
    memory.complete_disc_read(&request, Ok(&[0x5a; 32])).unwrap();
    memory.tick(50_000);
    let mut restored = gamecube::GameCube::new();
    restored.load_state(&gc.save_state()).unwrap();
    let memory = restored.memory_mut();
    assert!(memory.devices.take_disc_request().is_none());
    assert_eq!(memory.read_bytes(0x200, 32).unwrap(), &[0x5a; 32]);
    assert_eq!(memory.read_u32(DI + 28).unwrap() & 1, 1);
    memory.tick(32 * 40);
    assert_eq!(memory.read_u32(DI + 28).unwrap() & 1, 0);
    assert_ne!(memory.read_u32(DI).unwrap() & 0x10, 0);
}
