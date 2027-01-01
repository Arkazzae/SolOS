use std::collections::BTreeMap;
use xbox::apu::{self, Apu, Error, MMIO_BASE as BASE};
use xbox::dsp56300;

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

fn boot(apu: &mut Apu, ram: &mut Ram, encode: bool, p: &[u32]) {
    let (table_reg, max_reg, table, scratch, block) = if encode {
        (0x2048, 0x20dc, 0xa000, 0x40000, 0x50000)
    } else {
        (0x2040, 0x20d4, 0x9000, 0x20000, 0x30000)
    };
    ram.0.insert(table, scratch);
    ram.0.insert(table + 8, scratch + 4096);
    for (i, word) in p.iter().enumerate() {
        ram.0.insert(scratch + i as u32 * 4, *word);
    }
    apu.write32(BASE + table_reg, table, ram).unwrap();
    apu.write32(BASE + max_reg, 1, ram).unwrap();
    apu.write32(BASE + block + 0xfffc, 3, ram).unwrap();
}

// Clear START_FRAME, ask the MCPX to halt, then branch back on the next frame.
const FRAME: &[u32] = &[0x08f485, 2, 0x08f484, 1, 0x0c0000];

#[test]
fn mcpx_boot_mode_and_vector_page_return_on_reset() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    for dsp in [&apu.gp, &apu.ep] {
        assert_eq!(dsp.cpu.sr, 0xc00300);
        assert_eq!(dsp.cpu.omr, 0x30f);
        assert_eq!(dsp.cpu.vba, 0xff0000);
    }
    boot(&mut apu, &mut ram, false, FRAME);
    apu.gp.cpu.omr = 0;
    apu.gp.cpu.vba = 0x123400;
    apu.gp.cpu.sr = 0;
    apu.write32(BASE + 0x3fffc, 1, &mut ram).unwrap();
    assert_eq!(
        (apu.gp.cpu.sr, apu.gp.cpu.omr, apu.gp.cpu.vba),
        (0xc00300, 0x30f, 0xff0000)
    );
}

#[test]
fn gp_mix_alias_is_shared_by_mmio_and_dsp_instruction_accesses() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    let gp = BASE + 0x30000;
    apu.write32(gp + 0x3000, 0xff123456, &mut ram).unwrap();
    assert_eq!(apu.read32(gp + 0x5000), Ok(0x123456));
    apu.write32(gp + 0x5004, 0xabcdef, &mut ram).unwrap();
    assert_eq!(apu.read32(gp + 0x3004), Ok(0xabcdef));
    // X:$0C00 -> X0 -> X:$1401; X:$1400 -> Y0 -> X:$0C02.
    boot(
        &mut apu,
        &mut ram,
        false,
        &[
            0x44f000, 0xc00, 0x447000, 0x1401, 0x46f000, 0x1400, 0x467000, 0xc02, 0x08f484, 1,
        ],
    );
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    apu.advance(6667, &mut ram).unwrap();
    assert_eq!(apu.gp.cpu.x[0], 0x123456);
    assert_eq!(apu.gp.cpu.y[0], 0x123456);
    for offset in [0x3004, 0x5004, 0x3008, 0x5008] {
        assert_eq!(apu.read32(gp + offset), Ok(0x123456));
    }
}

#[test]
fn gp_and_ep_frames_execute_long_and_dual_moves_in_the_shared_memories() {
    for encode in [false, true] {
        let mut apu = Apu::new();
        let mut ram = Ram::default();
        // A -> L:$20 -> X; add old X0 to A while loading X/Y through
        // separate AGU banks; halt the completed DSP frame.
        boot(
            &mut apu,
            &mut ram,
            encode,
            &[0x482000, 0x42a000, 0xf09840, 0x08f484, 1],
        );
        let base = BASE + if encode { 0x50000 } else { 0x30000 };
        let x_address = if encode { 0x30 } else { 0xc00 };
        apu.write32(base + x_address * 4, 0x654321, &mut ram)
            .unwrap();
        apu.write32(base + 0x6000 + 0x21 * 4, 0x0fedcb, &mut ram)
            .unwrap();
        let dsp = if encode { &mut apu.ep } else { &mut apu.gp };
        dsp.cpu.a[0] = 0x123456_789abc;
        dsp.cpu.r[0] = x_address;
        dsp.cpu.r[4] = 0x21;
        apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
        apu.advance(6667, &mut ram).unwrap();
        let dsp = if encode { &apu.ep } else { &apu.gp };
        assert_eq!(dsp.cpu.a[0], 0x123456_789abc + (0x789abc << 24));
        assert_eq!(dsp.cpu.x, [0x654321, 0x123456]);
        assert_eq!(dsp.cpu.y[0], 0x0fedcb);
        assert_eq!([dsp.cpu.r[0], dsp.cpu.r[4]], [x_address + 1, 0x22]);
        assert_eq!((dsp.cpu.instructions, dsp.cpu.pc), (4, 5));
        assert_eq!(apu.read32(base + 0x20 * 4), Ok(0x123456));
        assert_eq!(apu.read32(base + 0x6000 + 0x20 * 4), Ok(0x789abc));
        assert_eq!(apu.dsp_frames[usize::from(encode)], 1);
    }
}

#[test]
fn dma_nodes_and_data_obey_the_gp_mix_alias_in_both_directions() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    boot(
        &mut apu,
        &mut ram,
        false,
        &[0x08f494, 0xc00, 0x08f496, 1, 0x0cc507, 0, 0x08f484, 1],
    );
    let format = (6 << 10) | (15 << 5);
    let nodes = [
        0xc07,
        format | 2,
        1,
        0xc10,
        0,
        0x1000,
        0,
        0x4000,
        format,
        1,
        0xc11,
        0,
        0x1000,
        0,
    ];
    for (index, value) in nodes.into_iter().enumerate() {
        apu.write32(BASE + 0x33000 + index as u32 * 4, value, &mut ram)
            .unwrap();
    }
    apu.write32(BASE + 0x35040, 0xabcdef, &mut ram).unwrap();
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    apu.advance(6667, &mut ram).unwrap();
    assert_eq!(ram.0[&0x21000], 0xabcdef);
    assert_eq!(apu.read32(BASE + 0x33044), Ok(0xabcdef));
    assert_eq!(apu.read32(BASE + 0x35044), Ok(0xabcdef));
    assert_eq!(apu.gp.io.nodes, 2);
}

#[test]
fn gp_gap_and_ep_past_x_ram_are_unmapped() {
    for (encode, address) in [(false, 0x1000), (true, 0xc00)] {
        let mut apu = Apu::new();
        let mut ram = Ram::default();
        boot(&mut apu, &mut ram, encode, &[0x44f000, address]);
        apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
        assert!(matches!(apu.advance(6667,&mut ram),Err(Error::Dsp {
            encode:e,error:dsp56300::Error::Bus { address:a,write:false,.. }
        }) if e==encode && a==address));
    }
}

#[test]
fn gp_runs_every_32_samples_and_ep_every_eight_frames() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    boot(&mut apu, &mut ram, false, FRAME);
    boot(&mut apu, &mut ram, true, FRAME);
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    assert_eq!(apu.next_event(), Some(6667));
    apu.advance(6666, &mut ram).unwrap();
    assert_eq!(apu.dsp_frames, [0, 0]);
    apu.advance(6667, &mut ram).unwrap();
    assert_eq!(apu.dsp_frames, [1, 1]);
    assert_eq!(apu.gp.io.interrupts & 2, 0);
    assert!(apu.gp.io.halt_requested);
    assert_eq!(apu.gp.cpu.pc, 4);
    apu.advance(60_000, &mut ram).unwrap();
    assert_eq!(apu.dsp_frames, [9, 2]);
    assert_eq!(apu.gp.cpu.instructions, 26);
    assert_eq!(apu.ep.cpu.instructions, 5);
}

#[test]
fn held_reset_and_stopped_sample_clock_do_not_execute() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    boot(&mut apu, &mut ram, false, FRAME);
    apu.advance(6667, &mut ram).unwrap();
    assert_eq!(apu.gp.cpu.instructions, 0);
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    apu.advance(13334, &mut ram).unwrap();
    assert_eq!(apu.gp.cpu.instructions, 2);
    apu.write32(BASE + 0x3fffc, 1, &mut ram).unwrap();
    assert!(!apu.gp.started);
    assert!(!apu.gp.booted);
    assert_eq!(apu.gp.cpu.pc, 0);
    assert_eq!(apu.gp.cpu.instructions, 0);
    assert!(!apu.gp.io.halt_requested);
    apu.advance(20000, &mut ram).unwrap();
    assert_eq!(apu.gp.cpu.instructions, 0);
}

#[test]
fn starting_dma_shows_running_then_changes_system_ram_a_few_instructions_later() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    // As the GP microcode does: set the node, START, wait for the end-of-list
    // flag in X:$FFFFC5 (BRCLR #7), then ask the MCPX to halt.
    boot(
        &mut apu,
        &mut ram,
        false,
        &[0x08f494, 0x100, 0x08f496, 1, 0x0cc507, 0, 0x08f484, 1],
    );
    // One X-memory word to linear scratch at byte offset 0x1000.
    apu.gp.x[0x100..0x107].copy_from_slice(&[
        0x4000,
        (6 << 10) | (15 << 5) | 2,
        1,
        0x200,
        0,
        0x1000,
        0,
    ]);
    apu.gp.x[0x200] = 0x123456;
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    apu.advance(6667, &mut ram).unwrap();
    assert_eq!(ram.0[&0x21000], 0x123456);
    assert_eq!(apu.gp.io.nodes, 1);
    assert_eq!(apu.gp.cpu.pc, 8);
    // Two instructions to start it, the START's ten, one that sees the flag, the halt.
    assert_eq!(
        apu.gp.cpu.instructions,
        2 + u64::from(xbox::apu_dsp::DMA_START_INSTRUCTIONS) + 2
    );
}

#[test]
fn unsupported_dsp_access_reports_core_pc_space_and_address() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    boot(&mut apu, &mut ram, false, &[0x44f000, 0xffff80]);
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    assert!(matches!(
        apu.advance(6667, &mut ram),
        Err(Error::Dsp {
            encode: false,
            error: dsp56300::Error::Bus {
                pc: 0,
                address: 0xffff80,
                write: false,
                ..
            }
        })
    ));
    assert_eq!(apu.gp.cpu.pc, 0);
    assert_eq!(apu.gp.cpu.instructions, 0);
    let mut memory = xbox::memory::Memory::new();
    memory.enable_apu();
    *memory.apu_mut().unwrap() = apu;
    assert!(memory.advance_apu(13334).is_err());
    assert_eq!(memory.apu().unwrap().gp.cpu.pc, 0);
}

#[test]
fn runaway_program_is_bounded_and_never_reported_as_a_completed_frame() {
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    boot(&mut apu, &mut ram, false, &[0x0c0000]);
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    assert!(matches!(
        apu.advance(6667, &mut ram),
        Err(Error::DspBudget {
            encode: false,
            pc: 0
        })
    ));
    assert_eq!(apu.gp.cpu.instructions, 100_000);
    assert_eq!(apu.dsp_frames, [0, 0]);
}

#[test]
fn output_fifo_registers_sit_at_0x24_into_each_dsps_block() {
    // A GP node copies two X words into output FIFO 0, which the driver set up
    // as DirectSound does: base, end and current at 0x3024, 0x3028 and 0x302c.
    let mut apu = Apu::new();
    let mut ram = Ram::default();
    boot(
        &mut apu,
        &mut ram,
        false,
        &[0x08f494, 0x100, 0x08f496, 1, 0x0cc507, 0, 0x08f484, 1],
    );
    ram.0.insert(0xb000, 0x60000);
    apu.write32(BASE + 0x2044, 0xb000, &mut ram).unwrap();
    apu.write32(BASE + 0x20d8, 1, &mut ram).unwrap();
    for (offset, value) in [(0x3024, 0), (0x3028, 0x100), (0x302c, 0x10)] {
        apu.write32(BASE + offset, value, &mut ram).unwrap();
    }
    apu.gp.x[0x100..0x107].copy_from_slice(&[0x4000, (6 << 10) | 2, 2, 0x200, 0, 0, 0]);
    apu.gp.x[0x200..0x202].copy_from_slice(&[0x123456, 0x654321]);
    apu.write32(BASE + apu::reg::SECTL, 8, &mut ram).unwrap();
    apu.advance(6667, &mut ram).unwrap();
    assert_eq!(ram.0[&0x60010], 0x123456);
    assert_eq!(ram.0[&0x60014], 0x654321);
    assert_eq!(apu.read32(BASE + 0x302c), Ok(0x18));
    // The registers before 0x3024 (the first output FIFO) are not its.
    assert_eq!(apu.read32(BASE + 0x3008), Ok(0));
}
