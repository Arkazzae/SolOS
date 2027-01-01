//! A waiting EE idles until an unmasked interrupt that time will bring, as a
//! console does; only a wait nothing can end stops the run as `Waiting`.
use ps2::{Ps2, StopReason};

const BASE: u32 = 0x0010_0000;
const HANDLER: u32 = BASE + 0x400;
const STATE: u32 = BASE + 0x800;
const SEMAPHORE: u32 = BASE + 0x880;
const ARGUMENTS: u32 = BASE + 0x900;
const IMAGE_BYTES: usize = 0x1000;
/// EE timer 0 in KSEG1: COUNT, MODE and COMP.
const TIMER0: u32 = 0xb000_0000;
const TIM0: u32 = 9;

const V0: u32 = 2;
const V1: u32 = 3;
const A0: u32 = 4;
const A1: u32 = 5;
const A2: u32 = 6;
const A3: u32 = 7;
const T0: u32 = 8;
const T1: u32 = 9;
const S1: u32 = 17;

#[derive(Default)]
struct Program(Vec<u32>);
impl Program {
    fn immediate(&mut self, reg: u32, value: u32) {
        if value <= 0x7fff {
            self.0.push(0x2400_0000 | reg << 16 | value);
        } else {
            self.0.push(0x3c00_0000 | reg << 16 | value >> 16);
            self.0
                .push(0x3400_0000 | reg << 21 | reg << 16 | value & 0xffff);
        }
    }
    fn copy(&mut self, destination: u32, source: u32) {
        self.0.push(source << 21 | destination << 11 | 0x21);
    }
    fn load(&mut self, rt: u32, base: u32, offset: u16) {
        self.0
            .push(0x8c00_0000 | base << 21 | rt << 16 | u32::from(offset));
    }
    fn store(&mut self, rt: u32, base: u32, offset: u16) {
        self.0
            .push(0xac00_0000 | base << 21 | rt << 16 | u32::from(offset));
    }
    fn syscall(&mut self, number: i32) {
        self.immediate(V1, number as u32);
        self.0.push(0x0000_000c);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WakeSource {
    None,
    Timer,
    Vblank,
}

/// Main: CreateSema(0 of 1), then with TIMER or VBLANK, an INTC handler that signals it;
/// WaitSema; a flag; Exit(0).
fn elf_with_source(source: WakeSource) -> Vec<u8> {
    let mut main = Program::default();
    for (reg, value) in [
        (A0, 0),
        (A1, u32::MAX),
        (A2, 0x10000),
        (A3, ARGUMENTS),
        (T0, 0),
    ] {
        main.immediate(reg, value);
    }
    main.syscall(0x3c); // SetupThread, as crt0 does.
    main.copy(29, V0);
    main.immediate(T0, STATE);
    main.immediate(A0, SEMAPHORE);
    main.syscall(0x40); // CreateSema
    main.copy(S1, V0);
    main.store(S1, T0, 4);
    match source {
        WakeSource::None => {}
        WakeSource::Timer => {
            for (reg, value) in [(A0, TIM0), (A1, HANDLER), (A2, u32::MAX), (A3, 0)] {
                main.immediate(reg, value);
            }
            main.syscall(0x10); // AddIntcHandler
            main.immediate(A0, TIM0);
            main.syscall(0x14); // EnableIntc
            main.immediate(T1, TIMER0);
            main.immediate(A0, 64);
            main.store(A0, T1, 0x20); // COMP
            main.store(0, T1, 0); // COUNT
            main.immediate(A0, 0x1c0); // CUE, CMPE, ZRET; bus clock
            main.store(A0, T1, 0x10); // MODE
        }
        WakeSource::Vblank => {
            for (reg, value) in [(A0, 2), (A1, HANDLER), (A2, u32::MAX), (A3, 0)] {
                main.immediate(reg, value);
            }
            main.syscall(0x10); // AddIntcHandler
            main.immediate(A0, 2);
            main.syscall(0x14); // EnableIntc
        }
    }
    main.copy(A0, S1);
    main.syscall(0x44); // WaitSema
    main.immediate(T0, STATE);
    main.immediate(A0, 1);
    main.store(A0, T0, 0);
    main.immediate(A0, 0);
    main.syscall(0x04); // Exit(0)

    // The handler stops the source, signals the semaphore and returns 0.
    let mut handler = Program::default();
    if source == WakeSource::Timer {
        handler.immediate(T1, TIMER0);
        handler.store(0, T1, 0x10);
    } else if source == WakeSource::Vblank {
        handler.immediate(A0, 2);
        handler.syscall(0x15); // DisableIntc(2)
    }
    handler.immediate(T0, STATE);
    handler.load(A0, T0, 4);
    handler.syscall(-0x43); // iSignalSema
    handler.0.extend([0x0000_1021, 0x03e0_0008, 0]);

    let mut image = vec![0u8; IMAGE_BYTES];
    for (start, words) in [(BASE, &main.0), (HANDLER, &handler.0)] {
        for (i, word) in words.iter().enumerate() {
            let at = (start - BASE) as usize + i * 4;
            image[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }
    // CreateSema's parameters: max_count 1, init_count 0.
    let semaphore = (SEMAPHORE - BASE) as usize;
    image[semaphore + 4..semaphore + 8].copy_from_slice(&1u32.to_le_bytes());

    let mut bytes = vec![0; 0x100 + IMAGE_BYTES];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&8u16.to_le_bytes());
    let put = |bytes: &mut [u8], at: usize, value: u32| {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    put(&mut bytes, 20, 1);
    put(&mut bytes, 24, BASE);
    put(&mut bytes, 28, 52);
    bytes[40..42].copy_from_slice(&52u16.to_le_bytes());
    bytes[42..44].copy_from_slice(&32u16.to_le_bytes());
    bytes[44..46].copy_from_slice(&1u16.to_le_bytes());
    let size = IMAGE_BYTES as u32;
    for (i, value) in [1, 0x100, BASE, BASE, size, size, 7, 16]
        .into_iter()
        .enumerate()
    {
        put(&mut bytes, 52 + i * 4, value);
    }
    bytes[0x100..].copy_from_slice(&image);
    bytes
}

fn elf(timer: bool) -> Vec<u8> {
    elf_with_source(if timer {
        WakeSource::Timer
    } else {
        WakeSource::None
    })
}

#[test]
fn a_waiting_ee_idles_until_its_timer_interrupt_wakes_it() {
    let mut machine = Ps2::boot_elf(&elf(true), b"idle\0").unwrap();
    let result = machine.run(100_000).unwrap();
    assert_eq!(result.reason, StopReason::Exited { status: 0 });
    assert_eq!(machine.memory().read_u32(STATE).unwrap(), 1);
}

#[test]
fn a_waiting_ee_idles_until_vblank_interrupt_wakes_it() {
    let mut machine = Ps2::boot_elf(&elf_with_source(WakeSource::Vblank), b"vblank\0").unwrap();
    machine.set_default_video_mode(ps2::video_timing::VideoMode::NTSC);
    let result = machine.run(10_000_000).unwrap();
    assert_eq!(result.reason, StopReason::Exited { status: 0 });
    assert_eq!(machine.memory().read_u32(STATE).unwrap(), 1);
    assert!(machine.video_timing().fields() >= 1);
}

#[test]
fn a_wait_nothing_can_end_still_stops_as_waiting() {
    let mut machine = Ps2::boot_elf(&elf(false), b"deadlock\0").unwrap();
    let result = machine.run(100_000).unwrap();
    assert_eq!(result.reason, StopReason::Waiting);
    assert_eq!(machine.memory().read_u32(STATE).unwrap(), 0);
}

fn running(words: &[u32]) -> Ps2 {
    let mut machine = Ps2::boot_elf(&elf(false), b"timing\0").unwrap();
    for (i, &word) in words.iter().enumerate() {
        machine
            .memory_mut()
            .write_u32(BASE + i as u32 * 4, word)
            .unwrap();
    }
    machine.memory_mut().write_u32(TIMER0 + 0x20, 13).unwrap();
    machine
        .memory_mut()
        .write_u32(TIMER0 + 0x10, 0x1c0)
        .unwrap();
    machine.memory_mut().hardware.intc_mask = 1 << TIM0;
    machine
}

fn same_timing(a: &mut Ps2, b: &mut Ps2) {
    assert_eq!(a.instructions(), b.instructions());
    assert_eq!(a.cpu(), b.cpu());
    assert_eq!(a.memory().hardware.timers, b.memory().hardware.timers);
    assert_eq!(a.memory().hardware.intc_stat, b.memory().hardware.intc_stat);
    assert_eq!(a.memory().read_u32(STATE), b.memory().read_u32(STATE));
    for i in 0..2 {
        assert_eq!(a.memory().vu[i].cycles(), b.memory().vu[i].cycles());
    }
    for i in 0..6 {
        assert_eq!(
            a.memory().iop_hardware.timers.snapshot(i),
            b.memory().iop_hardware.timers.snapshot(i)
        );
    }
    assert_eq!(
        a.iop_hle().unwrap().snapshot(),
        b.iop_hle().unwrap().snapshot()
    );
    assert_eq!(a.video_timing().lines(), b.video_timing().lines());
    assert_eq!(
        a.video_timing().next_event_clocks(),
        b.video_timing().next_event_clocks()
    );
    assert_eq!(a.drain_audio(), b.drain_audio());
}

#[test]
fn running_ee_matches_single_steps_across_mmio_interrupts_and_short_budgets() {
    let words = [
        0x3c08_b000, // lui t0,0xb000 (timer 0)
        0x3c09_0010, // lui t1,0x10
        0x8d2a_0800, // lw t2,STATE
        0x254a_0001, // addiu t2,t2,1
        0x8d0b_0000, // lw t3,COUNT(t0)
        0x014b_5021, // addu t2,t2,t3
        0x1000_fffb, // b loop
        0xad2a_0800, // sw t2,STATE (delay slot)
    ];
    let (mut batched, mut single) = (running(&words), running(&words));
    for budget in [2, 1, 5, 7, 9, 17, 6144, 19501, 133] {
        let result = batched.run(budget).unwrap();
        assert_eq!(result.reason, StopReason::BudgetExhausted);
        assert_eq!(result.instructions, budget);
        for _ in 0..budget {
            single.step().unwrap();
        }
        same_timing(&mut batched, &mut single);
    }
}

#[test]
fn a_fault_in_a_batch_advances_devices_only_for_successful_instructions() {
    let words = [0, 0, 0, 0, 0x8c08_0001]; // unaligned lw
    let (mut batched, mut single) = (running(&words), running(&words));
    let error = batched.run(8).unwrap_err();
    for _ in 0..4 {
        single.step().unwrap();
    }
    assert_eq!(error, single.step().unwrap_err());
    assert_eq!(batched.instructions(), 4);
    same_timing(&mut batched, &mut single);
}

#[test]
fn polling_intc_exits_at_the_exact_timer_match_even_inside_a_batch() {
    let code = [
        0x3c08_1001, // lui t0,0x1001
        0x8d09_f000, // lw t1,INTC_STAT
        0x3129_0200, // andi t1,t1,TIM0
        0,
        0,
        0,
        0x1120_fffa, // beq t1,zero,poll
        0,
        0x254a_0001, // count cycles after the match
        0x1000_fffe,
        0,
    ];
    let (mut batched, mut single) = (running(&code), running(&code));
    for machine in [&mut batched, &mut single] {
        machine.memory_mut().hardware.intc_mask = 0;
        machine
            .memory_mut()
            .write_u32(TIMER0 + 0x20, 15_007)
            .unwrap();
    }
    for budget in [4, 17, 6133, 18417, 5442, 1, 5, 23, 76] {
        assert_eq!(batched.run(budget).unwrap().instructions, budget);
        for _ in 0..budget {
            single.step().unwrap();
        }
        same_timing(&mut batched, &mut single);
    }
    assert!(batched.cpu().r[10] > 0);
}

#[test]
fn intc_timer_edge_in_a_poll_branch_keeps_the_delay_slot_and_irq_order() {
    // The setup tick places the branch exactly on the TIM0 edge. With the
    // IRQ masked, the next LW must observe it. Otherwise the kernel must
    // defer acknowledgment until the delay slot has completed.
    let code = [
        0,
        0x3c09_1001, // lui t1,0x1001
        0x8d29_f000, // lw t1,INTC_STAT
        0x3129_0200, // andi t1,t1,TIM0
        0,
        0,
        0,
        0x1120_fff9, // beq t1,zero,poll
        0,
        0x254a_0001, // increment t2 after the loop
        0x1000_fffe,
        0,
    ];
    for enabled in [false, true] {
        let (mut batched, mut single) = (running(&code), running(&code));
        for machine in [&mut batched, &mut single] {
            machine.memory_mut().hardware.intc_mask = u32::from(enabled) << TIM0;
            machine.memory_mut().write_u32(TIMER0 + 0x20, 4096).unwrap();
            machine.cpu_mut().r[9] = 0x1234_5678u128 << 64;
        }
        let mut elapsed = 0;
        for budget in [8191, 1, 1, 1, 1, 23] {
            assert_eq!(batched.run(budget).unwrap().instructions, budget);
            elapsed += budget;
            for _ in 0..budget {
                single.step().unwrap();
            }
            same_timing(&mut batched, &mut single);
            let raised = batched.memory().hardware.intc_stat & (1 << TIM0) != 0;
            assert_eq!(raised, elapsed >= 8192 && (!enabled || elapsed < 8194));
            assert_eq!(batched.cpu().r[9] >> 64, 0x1234_5678);
            if elapsed == 8192 {
                assert!(batched.cpu().in_delay_slot());
                assert_eq!(batched.cpu().next_pc, BASE + 4);
                assert_eq!(batched.cpu().cop0.interrupt_pending(), enabled);
            }
        }
        assert_eq!(batched.cpu().r[10] > 0, !enabled);
    }
}

#[test]
fn polling_ram_rechecks_the_data_and_code_at_each_boundary() {
    let code = [
        0x3c08_0010, // lui t0,0x10
        0x8d09_0800, // lw t1,STATE
        0x1520_fffe, // bne t1,zero,poll
        0x2409_0007, // overwrite t1 in the delay slot
        0x254a_0001,
        0x1000_fffe,
        0,
    ];
    let (mut batched, mut single) = (running(&code), running(&code));
    for machine in [&mut batched, &mut single] {
        machine.memory_mut().hardware.intc_mask = 0;
        machine.memory_mut().write_u32(TIMER0 + 0x10, 0).unwrap();
        machine.memory_mut().write_u32(STATE, 1).unwrap();
    }
    for (budget, delay, data) in [
        (24574, 0x2409_0007, 1),
        (870, 0x2409_0009, 1),
        (300, 0x2409_0009, 0),
    ] {
        for machine in [&mut batched, &mut single] {
            machine.memory_mut().write_u32(BASE + 12, delay).unwrap();
            machine.memory_mut().write_u32(STATE, data).unwrap();
        }
        assert_eq!(batched.run(budget).unwrap().instructions, budget);
        for _ in 0..budget {
            single.step().unwrap();
        }
        same_timing(&mut batched, &mut single);
    }
    assert_eq!(batched.cpu().r[9], 9);
    assert!(batched.cpu().r[10] > 0);
}

fn polling_vu1() -> Ps2 {
    let mut m = running(&[
        0x3c08_1001, // lui t0,0x1001
        0x8d09_f000, // lw t1,INTC_STAT
        0x3129_0080, // andi t1,t1,VU1
        0x1120_fffd, // beq t1,zero,poll
        0,
        0x254a_0001, // count cycles after the VU1 D interrupt
        0x1000_fffe,
        0,
    ]);
    let bus = m.memory_mut();
    bus.hardware.intc_mask = 0;
    bus.write_u32(TIMER0 + 0x10, 0).unwrap();
    bus.write_vu_control(28, 0x400).unwrap();
    for index in 0..96 {
        // A chain of dependent ADDs repeatedly stalls the micro pipeline.
        let (lo, hi): (u32, u32) = match index {
            60 => (0x8000_06fc, 0x2ff),       // XGKICK vi0
            94 => (0x8000_03bc, 0x4000_02ff), // DIV with E
            95 => (0x8000_033c, 0x1000_02ff), // D interrupt after Q
            _ => (0x8000_033c, 0x01e1_0868),
        };
        bus.write_u32(0x1100_8000 + index * 8, lo).unwrap();
        bus.write_u32(0x1100_8004 + index * 8, hi).unwrap();
    }
    bus.write_u128(0x1100_c000, 1 << 15).unwrap(); // EOP
    bus.vu[1].start_micro(0).unwrap();
    bus.vif[1].push_word(0x1100_0000).unwrap(); // FLUSH
    bus.vif[1].push_word(0x0700_5678).unwrap(); // MARK
    m
}

#[test]
fn polling_ee_matches_single_ticks_through_vif_wait_and_vu1_irq() {
    let (mut batched, mut single) = (polling_vu1(), polling_vu1());
    for budget in [19, 62, 1, 150, 18, 110, 8, 2, 1, 5, 6, 40] {
        assert_eq!(batched.run(budget).unwrap().instructions, budget);
        for _ in 0..budget {
            single.step().unwrap();
        }
        same_timing(&mut batched, &mut single);
        assert_eq!(batched.memory().vu, single.memory().vu);
        assert_eq!(batched.memory().vu_busy(1), single.memory().vu_busy(1));
        for offset in [0, 0x30, 0x80] {
            assert_eq!(
                batched.memory().vif[1].read_register(offset),
                single.memory().vif[1].read_register(offset)
            );
        }
    }
    assert_eq!(batched.memory().vif[1].read_register(0x30), Ok(0x5678));
    assert_ne!(batched.cpu().r[10], 0);
}

#[test]
fn vu1_fault_stops_at_the_same_ee_instruction_with_or_without_polling() {
    for polling in [true, false] {
        let (mut batched, mut single) = (polling_vu1(), polling_vu1());
        for machine in [&mut batched, &mut single] {
            let bus = machine.memory_mut();
            if !polling {
                // A changing accumulator and RAM store rule out loop skipping.
                for (i, word) in [0x254a_0001, 0x3c08_0010, 0xad0a_0800, 0x1000_fffc, 0]
                    .into_iter()
                    .enumerate()
                {
                    bus.write_u32(BASE + i as u32 * 4, word).unwrap();
                }
            }
            bus.write_u32(0x1100_8000 + 37 * 8, 0xfe00_0000).unwrap();
        }
        let error = batched.run(500).unwrap_err();
        let other = (0..500).find_map(|_| single.step().err()).unwrap();
        assert_eq!(error, other);
        assert!(batched.instructions() > 100);
        same_timing(&mut batched, &mut single);
        assert_eq!(batched.memory().vu, single.memory().vu);
    }
}

#[test]
fn idle_and_uploading_vif_match_single_ticks_until_vu1_stops() {
    for upload in [false, true] {
        let (mut batched, mut single) = (polling_vu1(), polling_vu1());
        for machine in [&mut batched, &mut single] {
            let vif = &mut machine.memory_mut().vif[1];
            *vif = ps2::vif::Vif::new(1);
            if upload {
                for word in [0x4a01_0000, 0x8000_033c, 0x4000_02ff] {
                    vif.push_word(word).unwrap();
                }
            }
        }
        for budget in [16, 102, 213, 65, 50] {
            batched.run(budget).unwrap();
            for _ in 0..budget {
                single.step().unwrap();
            }
            same_timing(&mut batched, &mut single);
            assert_eq!(batched.memory().vu, single.memory().vu);
            for bus in [batched.memory(), single.memory()] {
                assert_eq!(
                    bus.read_u32(0x1100_8004).unwrap() == 0x4000_02ff,
                    upload && !bus.vu_busy(1)
                );
            }
        }
        assert!(!batched.memory().vu_busy(1));
    }
}
