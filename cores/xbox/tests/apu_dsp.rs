// The APU DSPs' MCPX peripherals: frame flags, the halt request and the DMA
// controller moving words between DSP memory and system RAM (scratch and the
// output FIFOs) in its formats.
use std::collections::BTreeMap;
use xbox::apu::{self, Error};
use xbox::apu_dsp::{self, DspIo, Memories, Windows};

#[derive(Default)]
struct Ram(BTreeMap<u32, u32>);

impl apu::Ram for Ram {
    fn read32(&mut self, address: u32) -> Result<u32, Error> {
        Ok(self.0.get(&address).copied().unwrap_or(0))
    }
    fn write32(&mut self, address: u32, value: u32) -> Result<(), Error> {
        self.0.insert(address, value);
        Ok(())
    }
}

#[test]
fn frame_flags_halt_request_and_dma_registers() {
    let mut io = DspIo::new();
    io.interrupts = apu_dsp::INTERRUPT_START_FRAME;
    io.eol = true;
    assert_eq!(io.read(apu_dsp::INTERRUPTS), Ok(0x82));
    io.write(apu_dsp::INTERRUPTS, 0x80).unwrap();
    assert_eq!(io.read(apu_dsp::INTERRUPTS), Ok(0x02));
    io.write(apu_dsp::INTERRUPTS, 0x02).unwrap();
    assert_eq!(io.read(apu_dsp::INTERRUPTS), Ok(0));
    io.write(apu_dsp::HALT, 0).unwrap();
    assert!(!io.halt_requested);
    io.write(apu_dsp::HALT, 1).unwrap();
    assert!(io.halt_requested);
    io.write(apu_dsp::DMA_NEXT_BLOCK, 0x40).unwrap();
    io.write(apu_dsp::DMA_CONFIGURATION, 2).unwrap();
    assert_eq!(io.read(apu_dsp::DMA_NEXT_BLOCK), Ok(0x40));
    assert_eq!(io.read(apu_dsp::DMA_CONTROL), Ok(0x20));
    io.write(apu_dsp::DMA_CONTROL, 1).unwrap();
    assert!(io.dma_pending);
    assert_eq!(io.read(apu_dsp::DMA_CONTROL), Ok(0x10));
    assert_eq!(io.read(apu_dsp::B3), Ok(0));
    assert!(io.read(0xff_ffc0).is_err());
    assert!(io.write(apu_dsp::DMA_CONTROL, 6).is_err());
}

struct Dsp {
    x: Vec<u32>,
    y: Vec<u32>,
    p: Vec<u32>,
}

impl Dsp {
    fn new() -> Self {
        Self {
            x: vec![0; 0x1800],
            y: vec![0; 0x800],
            p: vec![0; 0x1000],
        }
    }
    fn memories(&mut self) -> Memories<'_> {
        Memories {
            x: &mut self.x,
            y: &mut self.y,
            p: &mut self.p,
            mapping: xbox::dsp56300::Mapping::Linear,
        }
    }
}

/// Scratch: a two-page table at 0x9000 for pages 0x20000 and 0x30000.
/// FIFOs: one page at 0x40000.
fn ram() -> Ram {
    let mut ram = Ram::default();
    ram.0.insert(0x9000, 0x20000);
    ram.0.insert(0x9008, 0x30000);
    ram.0.insert(0xa000, 0x40000);
    ram
}

/// The DSP executes instructions while the controller starts; then it works.
fn run(
    io: &mut DspIo,
    memories: &mut Memories,
    windows: &mut Windows,
    ram: &mut Ram,
) -> Result<(), Error> {
    for _ in 0..apu_dsp::DMA_START_INSTRUCTIONS {
        apu_dsp::run(io, memories, windows, ram)?;
    }
    apu_dsp::run(io, memories, windows, ram)
}

fn start(io: &mut DspIo, node: u32) {
    io.write(apu_dsp::DMA_NEXT_BLOCK, node).unwrap();
    io.write(apu_dsp::DMA_CONTROL, 1).unwrap();
}

#[test]
fn dma_moves_words_to_and_from_linear_scratch() {
    let mut dsp = Dsp::new();
    let mut ram = ram();
    let mut fifos = [[0u32; 3]; 4];
    let mut windows = Windows {
        scratch_table: 0x9000,
        scratch_entries: 1,
        fifo_table: 0xa000,
        fifo_entries: 0,
        output_fifos: &mut fifos,
        wrap_past_end: false,
    };
    // Node at X:0x100: 3 words of X:0x200 to linear scratch at 0xff8 + 4,
    // 24-bit format, writing the offset back; then a node at Y:0x10
    // (0x1810) reading 2 16-bit samples from scratch 0x1000 into P:0x20.
    dsp.x[0x200..0x203].copy_from_slice(&[0x11_2233, 0x44_5566, 0x77_8899]);
    let to = (0x6 << 10) | (0xf << 5) | 0x10 | 0x2;
    dsp.x[0x100..0x107].copy_from_slice(&[0x1810, to, 3, 0x200, 4, 0xff8, 0]);
    let from = (0x1 << 10) | (0xf << 5);
    dsp.y[0x10..0x17].copy_from_slice(&[1 << 14, from, 2, 0x2820, 0, 0x1000, 0]);
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    ram.0.insert(0x30000, 0xbeef_1234);
    run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
    // 0xffc in page 0, then 0x1000 and 0x1004 in page 1.
    assert_eq!(ram.0[&0x20ffc], 0x11_2233);
    assert_eq!(ram.0[&0x30000], 0x44_5566);
    assert_eq!(ram.0[&0x30004], 0x77_8899);
    assert_eq!(dsp.x[0x104], 16);
    // The read node ran after the write: 0x445566 as samples 0x5566, 0x0044.
    assert_eq!(&dsp.p[0x20..0x22], &[0x55_6600, 0x00_4400]);
    assert!(io.eol);
    assert_eq!(io.read(apu_dsp::DMA_CONTROL), Ok(0x20));
    assert_eq!(io.nodes, 2);
    // A frozen controller does nothing; a reserved control bit stops.
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    io.write(apu_dsp::DMA_CONTROL, 3).unwrap();
    run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
    assert_eq!(io.nodes, 0);
    dsp.x[0x101] = to | 0x4;
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    assert!(run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).is_err());
}

#[test]
fn interleaved_samples_fill_an_output_fifo_ring() {
    let mut dsp = Dsp::new();
    let mut ram = ram();
    // FIFO 0: base 0x10, end 0x20, current 0x18.
    let mut fifos = [[0x10, 0x20, 0x18], [0; 3], [0; 3], [0; 3]];
    // Two channels of two 16-bit samples at X:0x300 (left) and X:0x302
    // (right), interleaved into the FIFO: L0 R0 L1 R1 = 8 bytes, wrapping.
    dsp.x[0x300..0x304].copy_from_slice(&[0x00_0100, 0x00_0200, 0x00_0a00, 0x00_0b00]);
    let control = (0x1 << 10) | 0x2 | 1;
    dsp.x[0x100..0x107].copy_from_slice(&[1 << 14, control, (2 << 4) | 1, 0x300, 0, 0, 0]);
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    {
        let mut windows = Windows {
            scratch_table: 0x9000,
            scratch_entries: 1,
            fifo_table: 0xa000,
            fifo_entries: 0,
            output_fifos: &mut fifos,
            wrap_past_end: false,
        };
        run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
    }
    assert_eq!(ram.0[&0x40018], 0x000a_0001);
    assert_eq!(ram.0[&0x4001c], 0x000b_0002);
    assert_eq!(fifos[0][2], 0x10);
    // Past its end the GP's FIFO stops the run; the EP's wraps.
    fifos[0][2] = 0x24;
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    let mut windows = Windows {
        scratch_table: 0x9000,
        scratch_entries: 1,
        fifo_table: 0xa000,
        fifo_entries: 0,
        output_fifos: &mut fifos,
        wrap_past_end: false,
    };
    assert!(run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).is_err());
    windows.wrap_past_end = true;
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
    assert_eq!(windows.output_fifos[0][2], 0x18);
}

#[test]
fn circular_scratch_wraps_at_its_size() {
    let mut dsp = Dsp::new();
    let mut ram = ram();
    let mut fifos = [[0u32; 3]; 4];
    let mut windows = Windows {
        scratch_table: 0x9000,
        scratch_entries: 1,
        fifo_table: 0xa000,
        fifo_entries: 0,
        output_fifos: &mut fifos,
        wrap_past_end: false,
    };
    // A 12-byte ring at scratch 0x100, offset 8: two words wrap to 0x100.
    dsp.x[0x200..0x202].copy_from_slice(&[5, 6]);
    let control = (0x6 << 10) | (0xe << 5) | 0x10 | 0x2;
    dsp.x[0x100..0x107].copy_from_slice(&[1 << 14, control, 2, 0x200, 8, 0x100, 11]);
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
    assert_eq!(ram.0[&0x20108], 5);
    assert_eq!(ram.0[&0x20100], 6);
    assert_eq!(dsp.x[0x104], 4);
    // Reading the ring back from offset 8.
    let control = (0x6 << 10) | (0xe << 5);
    dsp.x[0x100..0x107].copy_from_slice(&[1 << 14, control, 2, 0x400, 8, 0x100, 11]);
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
    assert_eq!(&dsp.x[0x400..0x402], &[5, 6]);
}

#[test]
fn full_counts_and_both_24_bit_alignments_follow_the_bus_bytes() {
    // DSP memory and DMA examples: https://xboxdevwiki.net/DSP . Count 3
    // means three words; only interleaved mode packs blocks above bit 3.
    for (format, bus) in [
        (2, [0x12345600, 0xabcdef00, 0x10203000]),
        (6, [0x00123456, 0x00abcdef, 0x00102030]),
    ] {
        let mut dsp = Dsp::new();
        let mut ram = ram();
        let mut fifos = [[0u32; 3]; 4];
        let mut windows = Windows {
            scratch_table: 0x9000,
            scratch_entries: 1,
            fifo_table: 0xa000,
            fifo_entries: 0,
            output_fifos: &mut fifos,
            wrap_past_end: false,
        };
        let input = [0x123456, 0xabcdef, 0x102030];
        dsp.x[0x200..0x203].copy_from_slice(&input);
        let control = (format << 10) | (15 << 5);
        dsp.x[0x100..0x107].copy_from_slice(&[0x4000, control | 2, 3, 0x200, 0x80, 0, 0]);
        let mut io = DspIo::new();
        start(&mut io, 0x100);
        run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
        for (i, value) in bus.iter().enumerate() {
            assert_eq!(ram.0[&(0x20080 + i as u32 * 4)], *value);
        }
        // Change the padding bytes; the DSP discards them on the way in.
        for i in 0..3 {
            let value = ram.0.get_mut(&(0x20080 + i * 4)).unwrap();
            *value |= if format == 2 { 0x55 } else { 0x55000000 };
        }
        dsp.x[0x100..0x107].copy_from_slice(&[0x4000, control, 3, 0x300, 0x80, 0, 0]);
        start(&mut io, 0x100);
        run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
        assert_eq!(&dsp.x[0x300..0x303], &input);
        assert_eq!(dsp.x[0x303], 0);
    }
}

#[test]
fn the_microcode_sequence_for_the_unknown_b_block_is_accepted_and_nothing_else() {
    // GP microcode at P:$23: $FFFFFF to B2, then 1 to B0 and 1 to B1; later B3 is read.
    let mut io = DspIo::new();
    io.write(apu_dsp::B2, 0xff_ffff).unwrap();
    io.write(apu_dsp::B0, 1).unwrap();
    io.write(apu_dsp::B1, 1).unwrap();
    assert_eq!(io.b, [1, 1, 0xff_ffff]);
    assert_eq!(io.read(apu_dsp::B3), Ok(0));
    assert_eq!(io.read(apu_dsp::B3), Ok(0));
    // Other values, other directions and the rest of the range stop the run.
    for (address, value) in [
        (apu_dsp::B0, 0),
        (apu_dsp::B0, 2),
        (apu_dsp::B1, 0),
        (apu_dsp::B2, 0xff_fffe),
    ] {
        assert_eq!(
            io.write(address, value),
            Err(apu_dsp::unknown(address, true))
        );
    }
    assert!(io.write(apu_dsp::B3, 0).is_err());
    for address in [apu_dsp::B0, apu_dsp::B1, apu_dsp::B2, 0xff_ffb4, 0xff_ffaf] {
        assert_eq!(io.read(address), Err(apu_dsp::unknown(address, false)));
    }
    assert!(io.write(0xff_ffb4, 1).is_err());
    assert_eq!(io.b, [1, 1, 0xff_ffff]);
}

#[test]
fn a_started_controller_shows_running_until_it_has_worked() {
    let mut dsp = Dsp::new();
    let mut ram = ram();
    let mut fifos = [[0u32; 3]; 4];
    let mut windows = Windows {
        scratch_table: 0x9000,
        scratch_entries: 1,
        fifo_table: 0xa000,
        fifo_entries: 0,
        output_fifos: &mut fifos,
        wrap_past_end: false,
    };
    dsp.x[0x200] = 0x11_2233;
    let to = (0x6 << 10) | (0xf << 5) | 0x2;
    dsp.x[0x100..0x107].copy_from_slice(&[1 << 14, to, 1, 0x200, 0, 0xff8, 0]);
    let mut io = DspIo::new();
    start(&mut io, 0x100);
    // RUNNING is what BRCLR #4,X:$FFFFD6 waits for after a START: it shows
    // after the instruction that wrote it, and stays until the list is done.
    for _ in 0..apu_dsp::DMA_START_INSTRUCTIONS {
        apu_dsp::run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
        assert_eq!(io.read(apu_dsp::DMA_CONTROL), Ok(0x10));
        assert!(!io.eol);
        assert_eq!(io.nodes, 0);
        assert!(!ram.0.contains_key(&0x20ff8));
    }
    apu_dsp::run(&mut io, &mut dsp.memories(), &mut windows, &mut ram).unwrap();
    assert_eq!(io.read(apu_dsp::DMA_CONTROL), Ok(0x20));
    assert!(io.eol);
    assert_eq!(io.nodes, 1);
    assert_eq!(ram.0[&0x20ff8], 0x11_2233);
}

#[test]
fn the_ep_microcode_zero_write_to_ca_is_taken_and_nothing_else() {
    let mut io = DspIo::new();
    io.write(apu_dsp::CA, 0).unwrap();
    io.write(apu_dsp::CA, 0).unwrap();
    assert_eq!(io.ca_writes, 2);
    assert_eq!(
        io.write(apu_dsp::CA, 1),
        Err(apu_dsp::unknown(apu_dsp::CA, true))
    );
    assert_eq!(
        io.read(apu_dsp::CA),
        Err(apu_dsp::unknown(apu_dsp::CA, false))
    );
    assert_eq!(io.ca_writes, 2);
}
