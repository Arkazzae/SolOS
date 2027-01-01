use ps2::{
    Cpu, Executable, Memory,
    elf::LoadedSegment,
    kernel::{Kernel, KernelError},
};

const DESCRIPTORS: u32 = 0x2000;
const SOURCE: u32 = 0x10000;
const TX: u32 = 0x1000_c400;

fn boot() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(0);
    let mut memory = Memory::new();
    let executable = Executable {
        entry: 0x100000,
        flags: 0,
        gp: None,
        segments: vec![LoadedSegment {
            address: 0x100000,
            file_size: 4,
            memory_size: 4096,
            flags: 7,
        }],
    };
    let kernel = Kernel::boot(&mut cpu, &mut memory, &executable, b"").unwrap();
    (kernel, cpu, memory)
}

fn call(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    number: i32,
    args: &[u32],
) -> Result<u32, KernelError> {
    cpu.r[3] = number as i64 as u64 as u128;
    for (index, &argument) in args.iter().enumerate() {
        cpu.r[index + 4] = u128::from(argument);
    }
    kernel.invoke(cpu, memory)?;
    Ok(cpu.r[2] as u32)
}

fn descriptor(memory: &mut Memory, index: u32, source: u32, dest: u32, size: u32, attr: u32) {
    for (offset, value) in [source, dest, size, attr].into_iter().enumerate() {
        memory
            .write_u32(DESCRIPTORS + index * 16 + offset as u32 * 4, value)
            .unwrap();
    }
}

fn submit(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, count: u32) -> u32 {
    call(kernel, cpu, memory, 0x77, &[DESCRIPTORS, count]).unwrap()
}

fn status(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, id: u32) -> i32 {
    call(kernel, cpu, memory, 0x76, &[id]).unwrap() as i32
}

fn drain(memory: &mut Memory) -> Vec<u32> {
    let mut words = vec![0; memory.sif.fifo[1].len()];
    memory.sif.fifo[1].read(&mut words).unwrap();
    words
}

fn tx_registers(memory: &Memory) -> [u32; 4] {
    let channel = memory.hardware.dma[6];
    [channel.chcr, channel.madr, channel.qwc, channel.tadr]
}

#[test]
fn small_transfer_uses_real_refe_and_rounded_source_bytes_without_rpc_completion() {
    let (mut kernel, mut cpu, mut memory) = boot();
    let bytes: Vec<_> = (0..32).collect();
    memory.load(SOURCE, &bytes).unwrap();
    descriptor(&mut memory, 0, SOURCE, 0x1c00_4000, 17, 0x46);
    let id = submit(&mut kernel, &mut cpu, &mut memory, 1);
    assert_eq!(id, 1); // generation0, start0, one EE tag
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), 0);
    assert!(memory.sif.fifo[1].is_empty()); // Global DMAE remains disabled.
    let tag_address = memory.hardware.dma[6].tadr;
    let tag = memory.read_u128(tag_address).unwrap();
    assert_eq!(tag as u32, 0x8000_0003); // REFE, INT_I, header+2QW
    assert_eq!((tag >> 64) as u64, 0);
    assert_eq!(memory.hardware.dma[6].chcr, 0x184); // TTE0, fixed DIR0
    let staging = (tag >> 32) as u32;
    assert_eq!(memory.read_u128(staging).unwrap(), 0x0000_0008_c000_4000);
    // Small packets are snapshotted at enqueue time, including rounded bytes.
    memory.load(SOURCE, &[0xee; 32]).unwrap();
    memory.write_u32(0x1000_e000, 1).unwrap();
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), -1);
    let words = drain(&mut memory);
    assert_eq!(&words[..4], &[0xc000_4000, 8, 0, 0]);
    let payload: Vec<_> = words[4..]
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    assert_eq!(payload, bytes);
    assert_ne!(memory.hardware.dma_stat & (1 << 6), 0);
    assert_eq!(memory.read_u128(0x1c00_4000).unwrap(), 0); // IOP DMA not running.
    assert_eq!(memory.read_u32(0x1000_f230).unwrap(), 0);
}

#[test]
fn active_and_queued_ids_wait_for_fifo_acceptance_and_honor_global_suspend() {
    let (mut kernel, mut cpu, mut memory) = boot();
    memory.load(SOURCE, &[0x11; 16]).unwrap();
    descriptor(&mut memory, 0, SOURCE, 0x4000, 16, 0x40);
    let first = submit(&mut kernel, &mut cpu, &mut memory, 1);
    memory.load(SOURCE, &[0x22; 16]).unwrap();
    let second = submit(&mut kernel, &mut cpu, &mut memory, 1);
    assert_eq!((first, second), (1, 0x101));
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, first), 0);
    assert!(status(&mut kernel, &mut cpu, &mut memory, second) > 0);
    memory.sif.fifo[1].write(&[0xfeed; 128]).unwrap();
    memory.write_u32(0x1000_f590, 1 << 16).unwrap(); // CPND
    memory.write_u32(0x1000_e000, 1).unwrap();
    drain(&mut memory);
    memory.advance(20);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, first), 0);
    assert_eq!(memory.hardware.dma_stat & (1 << 6), 0);
    assert!(memory.sif.fifo[1].is_empty());
    memory.sif.fifo[1].write(&[0xfeed; 128]).unwrap();
    memory.write_u32(0x1000_f590, 0).unwrap();
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, first), 0);
    assert_eq!(memory.hardware.dma[6].qwc, 2);
    drain(&mut memory);
    memory.advance(1);
    kernel.advance_sif_dma(&mut memory).unwrap();
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, first), -1);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, second), -1);
    let words = drain(&mut memory);
    assert_eq!(&words[4..8], &[0x1111_1111; 4]);
    assert_eq!(&words[12..16], &[0x2222_2222; 4]);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, 0), -1);
}

#[test]
fn large_transfer_has_snapshot_prefix_live_reference_and_scratchpad_address_bit() {
    for source in [SOURCE | 0x8000_0000, 0x7000_0100] {
        let (mut kernel, mut cpu, mut memory) = boot();
        memory.load(source, &[0x12; 144]).unwrap();
        descriptor(&mut memory, 0, source, 0x4000, 129, 0x40);
        let id = submit(&mut kernel, &mut cpu, &mut memory, 1);
        assert_eq!(id, 2);
        let first_address = memory.hardware.dma[6].tadr;
        let first = memory.read_u128(first_address).unwrap();
        let second = memory.read_u128(first_address + 16).unwrap();
        assert_eq!(first as u32, 0x3000_0008);
        assert_eq!(second as u32, 2);
        let physical = if source == 0x7000_0100 {
            0x8000_0170
        } else {
            SOURCE + 112
        };
        assert_eq!((second >> 32) as u32, physical);
        memory.load(source, &[0x34; 144]).unwrap();
        memory.write_u32(0x1000_e000, 1).unwrap();
        assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), -1);
        let words = drain(&mut memory);
        assert_eq!(&words[..4], &[0x8000_4000, 36, 0, 0]);
        assert_eq!(&words[4..32], &[0x1212_1212; 28]);
        assert_eq!(&words[32..40], &[0x3434_3434; 8]);
    }
}

#[test]
fn intermediate_int_i_is_a_real_interrupt_and_does_not_complete_the_whole_list() {
    let (mut kernel, mut cpu, mut memory) = boot();
    memory.load(SOURCE, &[0x11; 16]).unwrap();
    memory.load(SOURCE + 16, &[0x22; 16]).unwrap();
    descriptor(&mut memory, 0, SOURCE, 0x4000, 16, 2);
    descriptor(&mut memory, 1, SOURCE + 16, 0x5000, 16, 0x44);
    let id = submit(&mut kernel, &mut cpu, &mut memory, 2);
    let first_address = memory.hardware.dma[6].tadr;
    memory.write_u32(0x1000_e000, 1).unwrap();
    assert_eq!(memory.hardware.dma[6].chcr >> 28, 0xb);
    assert_eq!(memory.hardware.dma[6].chcr & 0x100, 0);
    assert_eq!(memory.sif.fifo[1].len(), 8);
    assert_ne!(memory.hardware.dma_stat & (1 << 6), 0);
    memory.sif.fifo[1].write(&[0; 120]).unwrap();
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), 0);
    assert_ne!(memory.hardware.dma[6].chcr & 0x100, 0);
    assert_eq!(memory.hardware.dma[6].tadr, first_address + 32);
    assert_eq!(memory.hardware.dma[6].qwc, 2); // Next tag fetched; payload blocked.
    drain(&mut memory);
    memory.advance(1);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), -1);
    assert_eq!(
        drain(&mut memory),
        [
            0xc000_5000,
            4,
            0,
            0,
            0x2222_2222,
            0x2222_2222,
            0x2222_2222,
            0x2222_2222
        ]
    );
}

#[test]
fn ring_capacity_generation_and_a_two_tag_transfer_wrap_through_actual_next() {
    let (mut kernel, mut cpu, mut memory) = boot();
    for index in 0..30 {
        descriptor(&mut memory, index, 0, 0x4000, 0, 0x40);
    }
    let first = submit(&mut kernel, &mut cpu, &mut memory, 30);
    assert_eq!(first, 30);
    let tag_base = memory.hardware.dma[6].tadr;
    memory.load(SOURCE, &[0x56; 128]).unwrap();
    descriptor(&mut memory, 0, SOURCE, 0x5000, 128, 0x40);
    assert_eq!(submit(&mut kernel, &mut cpu, &mut memory, 1), 0); // Needs2, free1.
    memory.write_u32(0x1000_e000, 1).unwrap();
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, first), -1);
    assert_eq!(drain(&mut memory).len(), 120);
    memory.write_u32(0x1000_e000, 0).unwrap();
    let wrapped = submit(&mut kernel, &mut cpu, &mut memory, 1);
    assert_eq!(wrapped, 0x1e02); // Starts30 in generation0; second tag0 is gen1.
    assert_eq!(memory.hardware.dma[6].tadr, tag_base + 30 * 16);
    assert_eq!(
        memory.read_u128(tag_base + 31 * 16).unwrap(),
        (2u128 << 28) | u128::from(tag_base) << 32
    );
    memory.write_u32(0x1000_e000, 1).unwrap();
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, wrapped), -1);
    assert_eq!(memory.hardware.dma[6].tadr, tag_base + 16);
    let words = drain(&mut memory);
    assert_eq!(words.len(), 36);
    assert_eq!(&words[4..], &[0x5656_5656; 32]);
    descriptor(&mut memory, 0, 0, 0x6000, 0, 0x40);
    let next = submit(&mut kernel, &mut cpu, &mut memory, 1);
    assert_eq!(next, 0x0001_0101);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, first), -1);
}

#[test]
fn malformed_descriptors_are_atomic_and_the_interrupt_safe_variants_use_the_same_engine() {
    let (mut kernel, mut cpu, mut memory) = boot();
    memory.load(SOURCE, &[0x77; 16]).unwrap();
    let boot_base = cpu.r[4] as u32;
    let ring_before = memory.read(boot_base + 0x2000, 0x1200).unwrap().to_vec();
    let channel_before = tx_registers(&memory);
    for (source, size, attr) in [
        (SOURCE + 1, 1, 0),
        (0x01ff_fff0, 17, 0),
        (SOURCE, u32::MAX, 0),
        (SOURCE, 16, 0x20),
    ] {
        descriptor(&mut memory, 0, SOURCE, 0x4000, 16, 0);
        descriptor(&mut memory, 1, source, 0x5000, size, attr);
        cpu.r[2] = 0x1234_5678_9abc_def0_1234_5678_9abc_def0;
        let before = cpu.r[2];
        assert!(call(&mut kernel, &mut cpu, &mut memory, 0x77, &[DESCRIPTORS, 2]).is_err());
        assert_eq!(cpu.r[2], before);
        assert_eq!(kernel.syscalls(), 0);
        assert_eq!(tx_registers(&memory), channel_before);
        assert_eq!(
            memory.read(boot_base + 0x2000, 0x1200).unwrap(),
            ring_before
        );
        assert!(memory.sif.fifo[1].is_empty());
    }
    descriptor(&mut memory, 0, SOURCE, 0x4000, 16, 0x40);
    cpu.r[2] = 0x1122u128 << 64;
    let id = call(&mut kernel, &mut cpu, &mut memory, -0x77, &[DESCRIPTORS, 1]).unwrap();
    assert_eq!(id, 1);
    assert_eq!(cpu.r[2] >> 64, 0x1122);
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, -0x76, &[id]).unwrap(),
        0
    );
    assert_eq!(submit(&mut kernel, &mut cpu, &mut memory, 0), 0);
}

#[test]
fn kernel_descriptors_reach_iop_ram_through_both_real_dma_controllers() {
    let (mut kernel, mut cpu, mut memory) = boot();
    let payload: Vec<_> = (0..32).collect();
    memory.load(SOURCE, &payload).unwrap();
    descriptor(&mut memory, 0, SOURCE, 0x4000, 17, 0x44);
    for (address, value) in [
        (0x1f80_1570, 8 << 12),
        (0x1f80_1578, 1),
        (0x1f80_157c, 1),
        (0x1f80_10f4, 1 << 23),
        (0x1f80_1574, 1 << 19),
        (0x1f80_1538, 0x4100_0300),
    ] {
        ps2::iop::Bus::write32(&mut memory, address, value).unwrap();
    }
    memory.write_u32(0x1000_e000, 1).unwrap();
    let id = submit(&mut kernel, &mut cpu, &mut memory, 1);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), -1);
    assert_eq!(memory.read(0x1c00_4000, 32).unwrap(), &[0; 32]);
    memory.advance(1);
    assert_eq!(memory.device_error, None);
    assert_eq!(memory.read(0x1c00_4000, 32).unwrap(), payload);
    assert_eq!(memory.iop_hardware.dma.channels[10].chcr & (1 << 24), 0);
    assert_ne!(
        ps2::iop::Bus::read32(&mut memory, 0x1f80_1574).unwrap() & (1 << 27),
        0
    );
    assert!(memory.sif.fifo[1].is_empty());
}

#[test]
fn externally_stopped_partial_transfer_does_not_become_completed() {
    let (mut kernel, mut cpu, mut memory) = boot();
    memory.load(SOURCE, &[0x99; 1024]).unwrap();
    descriptor(&mut memory, 0, SOURCE, 0x4000, 1024, 0x40);
    memory.write_u32(0x1000_e000, 1).unwrap();
    let id = submit(&mut kernel, &mut cpu, &mut memory, 1);
    let control = memory.hardware.dma[6].chcr;
    assert_ne!(memory.hardware.dma[6].qwc, 0);
    memory.write_u32(TX, control & !0x100).unwrap();
    drain(&mut memory);
    memory.advance(10);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), 0);
    assert!(memory.sif.fifo[1].is_empty());
    memory.write_u32(TX, control | 0x100).unwrap();
    for _ in 0..3 {
        drain(&mut memory);
        memory.advance(1);
    }
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), -1);
}

#[test]
fn receive_stop_and_restart_discard_outstanding_rx_count_without_touching_tx() {
    let (mut kernel, mut cpu, mut memory) = boot();
    descriptor(&mut memory, 0, 0, 0x4000, 0, 0x40);
    let id = submit(&mut kernel, &mut cpu, &mut memory, 1);
    let tx = tx_registers(&memory);
    memory.write_u32(0x1000_c020, 7).unwrap();
    cpu.r[2] = 0x1234;
    call(&mut kernel, &mut cpu, &mut memory, 0x6b, &[]).unwrap();
    assert_eq!(cpu.r[2], 0x1234);
    assert_eq!(memory.hardware.dma[5].qwc, 0);
    assert_eq!(memory.hardware.dma[5].chcr, 0);
    memory.write_u32(0x1000_c020, 9).unwrap();
    call(&mut kernel, &mut cpu, &mut memory, 0x78, &[]).unwrap();
    assert_eq!(memory.hardware.dma[5].qwc, 0);
    assert_eq!(memory.hardware.dma[5].chcr, 0x184);
    assert_eq!(tx_registers(&memory), tx);
    assert_eq!(status(&mut kernel, &mut cpu, &mut memory, id), 0);
}
