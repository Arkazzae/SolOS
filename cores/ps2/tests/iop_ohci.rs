//! OHCI integration through real R3000 MMIO, native IRQ and scheduler paths.
use ps2::{
    Memory,
    iop::{Bus, Exception},
    iop_bios::{Bios, INTERRUPT_RETURN},
    iop_heap::SharedSysmem,
    iop_kernel::{self as k, ThreadConfig, ThreadState, WaitReason},
    ohci::{BASE, IOP_HZ, IRQ},
};

const MAIN: u32 = 0x1000;
const HANDLER: u32 = 0x2000;
const LOG: u32 = 0x5000;
const SEMA: u32 = 0x5800;
const HCCA: u32 = 0x20000;
const GP: u32 = 0x12345000;
fn imm(op: u32, rs: u32, rt: u32, n: u32) -> u32 {
    op << 26 | rs << 21 | rt << 16 | (n & 65535)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn jal(pc: u32) -> u32 {
    0x0c000000 | (pc >> 2)
}
fn code(m: &mut Memory, address: u32, words: &[u32]) {
    for (i, word) in words.iter().enumerate() {
        m.write_u32(0x1c000000 | (address + i as u32 * 4), *word)
            .unwrap();
    }
}
fn word(m: &Memory, address: u32) -> u32 {
    m.read_u32(0x1c000000 | address).unwrap()
}

#[test]
fn actual_ohci_frame_irq_runs_r3000_handler_and_rfe_before_a_semaphore_waiter_resumes() {
    let mut m = Memory::new();
    Bus::write32(&mut m, BASE + 0x80, 1).unwrap();
    let priority = Bus::read32(&mut m, 0x1f801570).unwrap();
    Bus::write32(&mut m, 0x1f801570, priority | 0x08000000).unwrap();
    let mut b = Bios::new(&mut m, SharedSysmem::default()).unwrap();
    let intr = |ordinal| b.native_target(*b"intrman\0", ordinal).unwrap();
    let sem = |ordinal| b.native_target(*b"thsemap\0", ordinal).unwrap();
    let (register, enable, cpu_enable) = (intr(4), intr(6), intr(9));
    let (create, wait, signal) = (sem(4), sem(8), sem(7));
    code(&mut m, SEMA, &[0, 0, 0, 1]);
    code(
        &mut m,
        MAIN,
        &[
            mov(23, 31),
            imm(9, 0, 4, SEMA),
            jal(create),
            0,
            imm(0x2b, 0, 2, LOG + 0x80),
            mov(17, 2),
            imm(9, 0, 4, 22),
            imm(9, 0, 5, 1),
            imm(9, 0, 6, HANDLER),
            imm(9, 0, 7, LOG),
            jal(register),
            0,
            imm(9, 0, 4, 22),
            jal(enable),
            0,
            jal(cpu_enable),
            0,
            imm(15, 0, 16, 0xbf80),
            imm(13, 16, 16, 0x1600),
            imm(9, 0, 8, 1),
            imm(0x2b, 16, 8, 8), // Real HCR.
            imm(15, 0, 8, HCCA >> 16),
            imm(0x2b, 16, 8, 0x18),
            imm(15, 0, 8, 0x8000),
            imm(13, 8, 8, 4),
            imm(0x2b, 16, 8, 0x10), // MIE and SOF.
            imm(9, 0, 8, 0x80),
            imm(0x2b, 16, 8, 4), // OPERATIONAL.
            imm(9, 0, 8, 1),
            imm(0x2b, 0, 8, LOG + 0x84),
            mov(4, 17),
            jal(wait),
            0,
            imm(0x2b, 0, 2, LOG + 0x88),
            0x40086000, // MFC0 t0, Status, with its real load delay.
            0,
            imm(0x2b, 0, 8, LOG + 0x8c),
            imm(9, 0, 8, 1),
            imm(0x2b, 0, 8, LOG + 0x90),
            23 << 21 | 8,
            imm(9, 0, 2, 0),
        ],
    );
    code(
        &mut m,
        HANDLER,
        &[
            mov(23, 31),
            imm(0x2b, 4, 4, 0),
            imm(0x2b, 4, 28, 4),
            0x40086000,
            0,
            imm(0x2b, 4, 8, 8),
            imm(15, 0, 16, 0xbf80),
            imm(13, 16, 16, 0x1600),
            imm(0x23, 16, 8, 0x0c),
            0,
            imm(0x2b, 4, 8, 12),
            imm(9, 0, 8, 4),
            imm(0x2b, 16, 8, 0x0c), // Actual W1C cause ACK.
            imm(0x2b, 16, 8, 0x14), // Stop subsequent SOF IRQs.
            imm(0x23, 4, 8, 16),
            0,
            imm(9, 8, 8, 1),
            imm(0x2b, 4, 8, 16),
            imm(0x23, 4, 4, 0x80), // Real waiter semaphore ID.
            0,
            jal(signal),
            0,
            imm(0x2b, 0, 2, LOG + 20),
            23 << 21 | 8,
            imm(9, 0, 2, 1),
        ],
    );
    let thread = b
        .create_thread(
            &mut m,
            ThreadConfig {
                entry: MAIN,
                gp: GP,
                stack_base: 0,
                stack_size: 1024,
                priority: 32,
                attr: k::TH_C,
                option: 0,
            },
        )
        .unwrap();
    b.start_thread(thread, 0).unwrap();
    for _ in 0..128 {
        b.advance_ticks(1).unwrap();
        b.step(&mut m).unwrap();
        if matches!(
            b.kernel().thread_status(thread).unwrap().state,
            ThreadState::Waiting(WaitReason::Semaphore(_))
        ) {
            break;
        }
    }
    let sema = word(&m, LOG + 0x80);
    assert!(sema > 0);
    assert_eq!(
        b.kernel().thread_status(thread).unwrap().state,
        ThreadState::Waiting(WaitReason::Semaphore(sema))
    );
    assert_eq!(word(&m, LOG + 0x84), 1);
    assert_eq!(word(&m, LOG + 0x90), 0);
    assert_eq!(m.ohci.read(0x3c).unwrap(), 0);
    m.advance(IOP_HZ / 1000 * 8 - 1);
    assert_eq!(m.iop_hardware.interrupt_status & IRQ, 0);
    assert_eq!(word(&m, HCCA + 0x80), 0);
    m.advance(1); // The last fractional EE/IOP device tick reaches the SOF.
    assert_eq!(m.device_error, None);
    assert_eq!(word(&m, HCCA + 0x80), 1);
    assert_eq!(m.iop_hardware.interrupt_status & IRQ, IRQ);
    let entry = b.step(&mut m).unwrap();
    assert_eq!(entry.interrupt, Some(22));
    assert_eq!(
        entry.instruction.unwrap().exception,
        Some(Exception::Interrupt)
    );
    let mut returned = false;
    for _ in 0..128 {
        assert_eq!(word(&m, LOG + 0x90), 0);
        let step = b.step(&mut m).unwrap();
        if step.interrupt_return {
            assert_eq!(step.instruction.unwrap().pc, INTERRUPT_RETURN + 4);
            assert_eq!(step.instruction.unwrap().instruction, Some(0x42000010));
            returned = true;
            break;
        }
    }
    assert!(returned);
    assert!(!b.in_interrupt());
    assert_eq!(word(&m, LOG), LOG);
    assert_eq!(word(&m, LOG + 4), GP);
    assert_eq!(word(&m, LOG + 8) & 0x3f, 4);
    assert_eq!(word(&m, LOG + 12) & 4, 4);
    assert_eq!(word(&m, LOG + 16), 1);
    assert_eq!(word(&m, LOG + 20), 0);
    for _ in 0..128 {
        if b.kernel().thread_status(thread).is_err() {
            break;
        }
        b.step(&mut m).unwrap();
    }
    assert!(b.kernel().thread_status(thread).is_err());
    assert_eq!(word(&m, LOG + 0x88), 0);
    assert_eq!(word(&m, LOG + 0x8c) & 3, 1);
    assert_eq!(word(&m, LOG + 0x90), 1);
    assert!(!m.ohci.irq_pending());
}

fn armed_controller() -> Memory {
    let mut m = Memory::new();
    Bus::write32(&mut m, BASE + 0x80, 1).unwrap();
    let priority = Bus::read32(&mut m, 0x1f801570).unwrap();
    Bus::write32(&mut m, 0x1f801570, priority | 0x08000000).unwrap();
    code(&mut m, HCCA + 4, &[0x20400]);
    code(&mut m, 0x20400, &[7 | (8 << 16), 0x20510, 0x20500, 0]);
    code(&mut m, 0x20500, &[0xf0080000, 0x21000, 0x20510, 0x21007]);
    for (reg, value) in [
        (0x18, HCCA),
        (0x20, 0x20400),
        (8, 2),
        (0x10, 0x80000006),
        (4, 0x90),
    ] {
        Bus::write32(&mut m, BASE + reg, value).unwrap();
    }
    m
}

#[test]
fn actual_memory_clock_and_dma_result_do_not_depend_on_host_clock_chunking() {
    let mut bulk = armed_controller();
    let mut chunks = armed_controller();
    let total = IOP_HZ * 8 / 100 + 3; // 10ms and a retained EE/IOP remainder.
    bulk.advance(total);
    let pattern = [1, 7, 13, 3, 4099, 1024, 17, 2003];
    let mut left = total;
    let mut i = 0;
    while left != 0 {
        let n = left.min(pattern[i % pattern.len()]);
        chunks.advance(n);
        left -= n;
        i += 1;
    }
    assert_eq!(bulk.device_error, None);
    assert_eq!(chunks.device_error, None);
    for reg in (0..=0x58).step_by(4) {
        assert_eq!(bulk.ohci.read(reg), chunks.ohci.read(reg), "OHCI {reg:#x}");
    }
    assert_eq!(
        bulk.read(0x1c020000, 0x1200).unwrap(),
        chunks.read(0x1c020000, 0x1200).unwrap()
    );
    assert_eq!(
        bulk.iop_hardware.interrupt_status,
        chunks.iop_hardware.interrupt_status
    );
    assert_eq!(word(&bulk, HCCA + 0x80), 10);
    assert_eq!(word(&bulk, HCCA + 0x84) & !15, 0x20500);
}
