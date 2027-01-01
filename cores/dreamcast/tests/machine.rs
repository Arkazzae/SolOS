//! The address map and the devices the CPU reaches through it: RAM and its mirrors, video RAM's two windows, the
//! store queues, the timers, Holly's interrupts and the raster, and the BIOS's flash calls.

use dreamcast::bios::{self, FLASHROM};
use dreamcast::cpu::Bus;
use dreamcast::{Machine, Sh4};

const TMU: u32 = 0xFFD8_0000;

#[test]
fn ram_is_one_block_seen_through_p0_p1_p2_and_its_mirrors() {
    let mut m = Machine::new();
    m.write32(0x8C00_1000, 0xDEAD_BEEF).unwrap();
    for addr in [0xAC00_1000, 0x0C00_1000, 0x8D00_1000, 0xAF00_1000, 0x8C00_1000] {
        assert_eq!(m.read32(addr).unwrap(), 0xDEAD_BEEF, "{addr:#x}");
    }
    // Little-endian bytes and halfwords, and 64-bit reads.
    assert_eq!(m.read8(0x8C00_1000).unwrap(), 0xEF);
    assert_eq!(m.read16(0x8C00_1002).unwrap(), 0xDEAD);
    m.write32(0x8C00_1004, 0x0123_4567).unwrap();
    assert_eq!(m.read64(0x8C00_1000).unwrap(), 0x0123_4567_DEAD_BEEF);
    // The console has no more than 16 MB: the next 16 MB are the same.
    m.write8(0x8CFF_FFFF, 0xBA).unwrap();
    assert_eq!(m.read8(0x8DFF_FFFF).unwrap(), 0xBA);
}

#[test]
fn misaligned_accesses_are_address_errors() {
    let mut m = Machine::new();
    assert_eq!(m.read32(0x8C00_0002).unwrap_err().code, 0x0E0);
    assert_eq!(m.write16(0x8C00_0001, 0).unwrap_err().code, 0x100);
    assert_eq!(m.fetch(0x8C00_0001).unwrap_err().tea, Some(0x8C00_0001));
    assert!(m.read8(0x8C00_0001).is_ok());
}

#[test]
fn video_ram_has_a_64_bit_window_and_a_32_bit_one_that_interleaves_its_banks() {
    let mut m = Machine::new();
    // The 64-bit window is flat.
    m.write32(0xA400_0008, 0x1111_1111).unwrap();
    assert_eq!(m.read32(0xA400_0008).unwrap(), 0x1111_1111);
    // In the 32-bit window consecutive words land eight bytes apart, and the second 4 MB bank fills the gaps.
    m.write32(0xA500_0000, 0xAAAA_AAAA).unwrap();
    m.write32(0xA500_0004, 0xBBBB_BBBB).unwrap();
    m.write32(0xA540_0000, 0xCCCC_CCCC).unwrap();
    assert_eq!(m.read32(0xA400_0000).unwrap(), 0xAAAA_AAAA);
    assert_eq!(m.read32(0xA400_0008).unwrap(), 0xBBBB_BBBB);
    assert_eq!(m.read32(0xA400_0004).unwrap(), 0xCCCC_CCCC);
    assert_eq!(m.read32(0xA500_0004).unwrap(), 0xBBBB_BBBB);
}

#[test]
fn a_store_queue_flush_writes_32_bytes_where_qacr_points() {
    let mut m = Machine::new();
    // QACR0 bits 4:2 are address bits 28:26 of the target: area 3, main RAM.
    m.write32(0xFF00_0038, 3 << 2).unwrap();
    for i in 0..8 {
        m.write32(0xE000_0000 + 4 * i, 0x100 + i).unwrap();
    }
    m.pref(0xE000_0000);
    for i in 0..8 {
        assert_eq!(m.read32(0x8C00_0000 + 4 * i).unwrap(), 0x100 + i);
    }
    // The second queue is the one whose address has bit 5 set; the target's low bits come from the address.
    m.write32(0xFF00_003C, 3 << 2).unwrap();
    m.write32(0xE000_0020, 0x77).unwrap();
    m.pref(0xE000_0060);
    assert_eq!(m.read32(0x8C00_0060).unwrap(), 0x77);
}

#[test]
fn timer_0_counts_down_flags_its_underflow_and_asks_for_an_interrupt() {
    let mut m = Machine::new();
    m.write32(TMU + 0x08, 100).unwrap(); // TCOR0
    m.write32(TMU + 0x0C, 100).unwrap(); // TCNT0
    m.write16(TMU + 0x10, 0x20).unwrap(); // TCR0: underflow interrupt, Pφ/4
    m.write16(0xFFD0_0004, 0x8000).unwrap(); // IPRA: TMU0 at level 8
    m.write8(TMU + 0x04, 1).unwrap(); // TSTR
    // Pφ/4 is 16 CPU cycles a count.
    m.cycles = 16 * 40;
    assert_eq!(m.read32(TMU + 0x0C).unwrap(), 60);
    assert_eq!(m.irq(), None);
    m.cycles = 16 * 101;
    assert_eq!(m.read16(TMU + 0x10).unwrap() & 0x100, 0x100);
    assert_eq!(m.read32(TMU + 0x0C).unwrap(), 100, "reloaded from TCOR");
    assert_eq!(m.irq(), Some((8, 0x400)));
    // Clearing the flag withdraws the request.
    m.write16(TMU + 0x10, 0x20).unwrap();
    assert_eq!(m.irq(), None);
    // A stopped timer holds its count.
    m.write8(TMU + 0x04, 0).unwrap();
    m.cycles += 100_000;
    assert_eq!(m.read32(TMU + 0x0C).unwrap(), 100);
}

#[test]
fn holly_raises_vblank_and_the_mask_routes_it_to_a_level() {
    let mut m = Machine::new();
    // 480i NTSC: 263 lines of 858 pixels at 13.5 MHz, VBlank in at line 260.
    let line = 200_000_000 * 858 / 13_500_000;
    m.cycles = line * 261;
    m.tick();
    assert_eq!(m.holly.istnrm & (1 << 3), 1 << 3);
    assert_eq!(m.irq(), None, "masked by default");
    m.write32(0xA05F_6930, 1 << 3).unwrap(); // SB_IML6NRM
    assert_eq!(m.irq(), Some((6, 0x320)));
    m.write32(0xA05F_6920, 1 << 3).unwrap(); // SB_IML4NRM
    assert_eq!(m.irq(), Some((6, 0x320)), "the highest level wins");
    // Writing a one acknowledges it.
    m.write32(0xA05F_6900, 1 << 3).unwrap();
    assert_eq!(m.read32(0xA05F_6900).unwrap() & (1 << 3), 0);
    assert_eq!(m.irq(), None);
    // The raster wraps into a new frame.
    m.cycles = line * 264;
    m.tick();
    assert_eq!(m.holly.frames, 1);
}

#[test]
fn the_pvr_and_system_ids_read_as_the_console_does() {
    let mut m = Machine::new();
    assert_eq!(m.read32(0xA05F_8000).unwrap(), 0x17FD_11DB);
    assert_eq!(m.read32(0xA05F_689C).unwrap(), 0x0B);
    // A register nothing models reads back what was written, and is counted.
    m.write32(0xA05F_6C80, 0x1234).unwrap();
    assert_eq!(m.read32(0xA05F_6C80).unwrap(), 0x1234);
    assert_eq!(m.unmodeled[&0x005F_6C80].writes, 1);
}

#[test]
fn the_flash_calls_read_programs_and_erase() {
    let mut m = Machine::new();
    m.flash = dreamcast::flash::generate(b'1', dreamcast::flash::ENGLISH, 0);
    let mut cpu = Sh4::new();
    cpu.pc = bios::stub(FLASHROM);
    // INFO of partition 0.
    cpu.r[4] = 0;
    cpu.r[5] = 0x8C00_2000;
    cpu.r[7] = 0;
    m.syscall(&mut cpu, FLASHROM);
    assert_eq!((cpu.r[0], m.read32(0x8C00_2000).unwrap(), m.read32(0x8C00_2004).unwrap()), (0, 0x1A000, 0x2000));
    // READ the region digits.
    cpu.r[4] = 0x1A000;
    cpu.r[5] = 0x8C00_2100;
    cpu.r[6] = 5;
    cpu.r[7] = 1;
    m.syscall(&mut cpu, FLASHROM);
    assert_eq!(cpu.r[0], 0);
    assert_eq!((0..5).map(|i| m.read8(0x8C00_2100 + i).unwrap()).collect::<Vec<_>>(), b"00110");
    // WRITE can only clear bits; DELETE of a partition sets them all.
    m.write8(0x8C00_2200, 0x0F).unwrap();
    cpu.r[4] = 0x1C000 + 64 * 4;
    cpu.r[5] = 0x8C00_2200;
    cpu.r[6] = 1;
    cpu.r[7] = 2;
    m.syscall(&mut cpu, FLASHROM);
    assert_eq!(m.flash[0x1C000 + 64 * 4], 0x0F);
    m.write8(0x8C00_2200, 0xF3).unwrap();
    m.syscall(&mut cpu, FLASHROM);
    assert_eq!(m.flash[0x1C000 + 64 * 4], 0x03, "bits only go down");
    cpu.r[4] = 0x1C000;
    cpu.r[7] = 3;
    m.syscall(&mut cpu, FLASHROM);
    assert!(m.flash[0x1C000..0x20000].iter().all(|&b| b == 0xFF));
    // A partition that does not exist is an error.
    cpu.r[4] = 9;
    cpu.r[7] = 0;
    m.syscall(&mut cpu, FLASHROM);
    assert_eq!(cpu.r[0], u32::MAX);
}

#[test]
fn maple_dma_answers_a_controller_and_reports_an_empty_port() {
    use dreamcast::maple::{A, Pad, START};
    let mut m = Machine::new();
    m.pads[0] = Pad { connected: true, buttons: A | START, right_trigger: 200, stick: [10, 250], ..Pad::default() };
    // Two commands at 0x8C001000: a device request to port A, then a get-condition to port B (nothing there).
    // Each is a descriptor, the address for the reply and a frame of one header word (length 0).
    let list = 0x8C00_1000;
    for (i, w) in [
        0x0000_0000u32,       // descriptor: port A
        0x0C00_2000,          // reply here
        1 | 0x20 << 8,        // DEVICE_REQUEST to the main device
        0x8001_0000,          // last descriptor: port B
        0x0C00_2400,
        9 | (0x40 | 0x20) << 8, // GET_CONDITION to port B's main device
    ]
    .iter()
    .enumerate()
    {
        m.write32(list + 4 * i as u32, *w).unwrap();
    }
    m.write32(0xA05F_6C04, 0x0C00_1000).unwrap(); // SB_MDSTAR
    m.write32(0xA05F_6C18, 1).unwrap(); // SB_MDST: go
    assert_eq!(m.read32(0xA05F_6C18).unwrap(), 0, "the DMA is over at once");
    assert_ne!(m.holly.istnrm & (1 << 12), 0, "and says so");
    // Port A's reply: DEVICE_INFO (5) from 0x20, 28 words, the controller function first.
    let header = m.read32(0x8C00_2000).unwrap();
    assert_eq!((header & 0xFF, (header >> 16) & 0xFF, header >> 24), (5, 0x20, 28));
    assert_eq!(m.read32(0x8C00_2004).unwrap(), 1 << 24);
    // Port B has no controller: no reply.
    assert_eq!(m.read32(0x8C00_2400).unwrap(), 0xFFFF_FFFF);
    // Asking port A for its condition gives the buttons as clear bits and the triggers and sticks.
    m.write32(list, 0x8000_0000).unwrap();
    m.write32(list + 4, 0x0C00_2800).unwrap();
    m.write32(list + 8, 9 | 0x20 << 8).unwrap();
    m.write32(0xA05F_6C18, 1).unwrap();
    let reply = (0..4).map(|i| m.read32(0x8C00_2800 + 4 * i).unwrap()).collect::<Vec<_>>();
    assert_eq!(reply[0] & 0xFF, 8, "DATA_TRANSFER");
    assert_eq!(reply[1], 1 << 24);
    assert_eq!(reply[2] & 0xFFFF, !(A | START) as u32 & 0xFFFF);
    assert_eq!(reply[2] >> 16, 200, "the right trigger");
    assert_eq!(reply[3] & 0xFFFF, 10 | 250 << 8, "the stick");
}

#[test]
fn exception_registers_follow_the_cpu_into_the_bus() {
    let mut m = Machine::new();
    let mut cpu = Sh4::new();
    cpu.vbr = 0x8C00_1000;
    cpu.set_sr(dreamcast::cpu::SR_MD);
    cpu.raise_interrupt(&mut m, 0x320);
    assert_eq!(m.read32(0xFF00_0028).unwrap(), 0x320);
    assert_eq!(cpu.pc, 0x8C00_1600);
}

#[test]
fn istnrm_summarises_the_external_and_error_status_in_its_top_bits() {
    let mut m = Machine::new();
    assert_eq!(m.read32(0xA05F_6900).unwrap() >> 30, 0);
    m.holly.istext = 1 << 1; // the AICA
    assert_eq!(m.read32(0xA05F_6900).unwrap() >> 30, 1, "bit 30 is the external summary");
    m.holly.isterr = 1;
    assert_eq!(m.read32(0xA05F_6900).unwrap() >> 30, 3, "bit 31 is the error summary");
    // Writing the summary bits does nothing; the status is the device's to clear.
    m.write32(0xA05F_6900, 0xC000_0000).unwrap();
    assert_eq!(m.read32(0xA05F_6900).unwrap() >> 30, 3);
    // The external status routes through its own mask, not through the summary.
    m.write32(0xA05F_6934, 1 << 1).unwrap(); // SB_IML6EXT
    assert_eq!(m.irq(), Some((6, 0x320)));
}

/// Runs one Maple command to `port` and returns the reply's words (header first).
fn maple(m: &mut Machine, port: u32, recipient: u32, command: u32, payload: &[u32]) -> Vec<u32> {
    let list = 0x8C00_1000;
    m.write32(list, 1 << 31 | port << 16 | payload.len() as u32).unwrap();
    m.write32(list + 4, 0x0C00_2000).unwrap();
    m.write32(list + 8, command | recipient << 8 | (payload.len() as u32) << 24).unwrap();
    for (i, w) in payload.iter().enumerate() {
        m.write32(list + 12 + 4 * i as u32, *w).unwrap();
    }
    m.write32(0xA05F_6C04, 0x0C00_1000).unwrap();
    m.write32(0xA05F_6C18, 1).unwrap();
    let header = m.read32(0x8C00_2000).unwrap();
    let words = if header == 0xFFFF_FFFF { 0 } else { header >> 24 };
    (0..=words).map(|i| m.read32(0x8C00_2000 + 4 * i).unwrap()).collect()
}

#[test]
fn a_vmu_in_slot_1_is_announced_by_the_controller_and_describes_itself() {
    use dreamcast::maple::{Pad, Vmu};
    let mut m = Machine::new();
    m.pads[0] = Pad { connected: true, ..Pad::default() };
    // With no card the controller's address has no sub-device bit and slot 1 does not answer.
    assert_eq!((maple(&mut m, 0, 0x20, 1, &[])[0] >> 16) & 0xFF, 0x20);
    assert_eq!(maple(&mut m, 0, 0x01, 1, &[]), [0xFFFF_FFFF]);
    m.vmus[0] = Some(Vmu::formatted());
    assert_eq!((maple(&mut m, 0, 0x20, 1, &[])[0] >> 16) & 0xFF, 0x21, "slot 1 is occupied");
    let info = maple(&mut m, 0, 0x01, 1, &[]);
    assert_eq!((info[0] & 0xFF, (info[0] >> 16) & 0xFF, info[0] >> 24), (5, 0x01, 28));
    assert_eq!(info[1], 0x0E00_0000, "storage, screen and clock");
    assert_eq!(&info.iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>()[22..30], b"Visual M");
    // Another port with no card stays silent.
    m.pads[1] = Pad { connected: true, ..Pad::default() };
    assert_eq!(maple(&mut m, 1, 0x41, 1, &[]), [0xFFFF_FFFF]);
}

#[test]
fn a_formatted_vmu_reads_back_its_root_block_and_takes_writes() {
    use dreamcast::maple::{Pad, Vmu};
    let mut m = Machine::new();
    m.pads[0] = Pad { connected: true, ..Pad::default() };
    m.vmus[0] = Some(Vmu::formatted());
    assert_eq!(m.vmus[0].as_ref().unwrap().free_blocks(), 200);
    // GET_MEMORY_INFO: the structures' places.
    let info = maple(&mut m, 0, 0x01, 10, &[0x0200_0000]);
    assert_eq!(info[1], 0x0200_0000);
    assert_eq!((info[2] & 0xFFFF, info[3] & 0xFFFF, info[3] >> 16), (255, 255, 254), "last block, root, FAT");
    // BLOCK_READ of the root block: the whole 512 bytes, the formatted marker first. The location word is
    // partition 0, phase 0, block 255 big-endian: bytes 00 00 00 FF.
    let location = 0xFF00_0000u32;
    let read = maple(&mut m, 0, 0x01, 11, &[0x0200_0000, location]);
    assert_eq!(read[0] & 0xFF, 8);
    assert_eq!(read.len(), 1 + 2 + 128);
    assert_eq!(&read[3..7], &[0x5555_5555; 4]);
    assert_eq!(read[3 + 0x44 / 4], 255 | 254 << 16, "the root's own block and the FAT's, at 0x44 and 0x46");
    // BLOCK_WRITE four phases of block 7, then read one back.
    let block7 = |phase: u32| phase << 8 | 7 << 24;
    for phase in 0..4u32 {
        let mut payload = vec![0x0200_0000, block7(phase)];
        payload.extend((0..32).map(|i| 0x1000_0000 * (phase + 1) + i));
        let ack = maple(&mut m, 0, 0x01, 12, &payload);
        assert_eq!(ack[0] & 0xFF, 7);
    }
    assert_eq!(maple(&mut m, 0, 0x01, 13, &[0x0200_0000, block7(0)])[0] & 0xFF, 7);
    let back = maple(&mut m, 0, 0x01, 11, &[0x0200_0000, block7(0)]);
    assert_eq!(back.len(), 1 + 2 + 128);
    assert_eq!(back[3 + 64], 0x3000_0000, "phase 2 is the third 128 bytes of the block");
    assert_eq!(back[3 + 64 + 31], 0x3000_001F);
    assert_eq!(back[3], 0x1000_0000, "and phase 0 the first");
    assert!(m.vmus[0].as_ref().unwrap().dirty);
    // The screen takes a bitmap.
    let mut lcd = vec![0x0400_0000, 0];
    lcd.extend(std::iter::repeat_n(0xF0F0_F0F0, 48));
    assert_eq!(maple(&mut m, 0, 0x01, 12, &lcd)[0] & 0xFF, 7);
    assert_eq!(m.vmus[0].as_ref().unwrap().lcd[..4], [0xF0; 4]);
}
