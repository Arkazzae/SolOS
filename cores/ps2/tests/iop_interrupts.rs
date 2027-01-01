use ps2::{
    Memory,
    iop::{Bus, Iop},
    iop_interrupts::{self as intr, Error, Handler, Interrupts, NativeToken},
};

const I_STAT: u32 = 0x1f80_1070;
const I_MASK: u32 = 0x1f80_1074;
const I_CTRL: u32 = 0x1f80_1078;
const DICR: u32 = 0x1f80_10f4;
const DICR2: u32 = 0x1f80_1574;
fn read(memory: &mut Memory, address: u32) -> u32 {
    Bus::read32(memory, address).unwrap()
}
fn write(memory: &mut Memory, address: u32, value: u32) {
    Bus::write32(memory, address, value).unwrap();
}
fn guest(pc: u32) -> Handler {
    Handler::Guest { pc, gp: 0x12340 }
}
fn setup() -> (Memory, Iop, Interrupts) {
    let mut memory = Memory::new();
    let manager = Interrupts::boot(&mut memory).unwrap();
    let mut cpu = Iop::new(0x10000);
    cpu.status = 0x0040_0401;
    write(&mut memory, I_CTRL, 1);
    (memory, cpu, manager)
}
fn dma_setup() -> (Memory, Iop, Interrupts) {
    let (mut memory, cpu, manager) = setup();
    write(&mut memory, 0x1f80_1578, 1);
    write(&mut memory, 0x1f80_1570, 0x8800);
    write(&mut memory, 0x1f80_157c, 1);
    (memory, cpu, manager)
}
fn send_sif0(memory: &mut Memory, irq: bool) {
    for (offset, value) in [
        (0x1000, 0x2000 | (1 << 31) | (u32::from(irq) << 30)),
        (0x1004, 4),
        (0x1008, 0x7000_0001),
        (0x100c, 0x300000),
        (0x1010, 0),
        (0x1014, 0),
        (0x2000, 0x1111_1111),
        (0x2004, 0x2222_2222),
        (0x2008, 0x3333_3333),
        (0x200c, 0x4444_4444),
    ] {
        write(memory, offset, value);
    }
    write(memory, 0x1f80_152c, 0x1000);
    write(memory, 0x1f80_1528, 0x0100_0701);
}
fn receive_sif1(memory: &mut Memory) {
    memory.sif.fifo[1]
        .write(&[0x8000_4000, 4, 0, 0, 10, 20, 30, 40])
        .unwrap();
    write(memory, 0x1f80_1538, 0x4100_0300);
}
fn advance(memory: &mut Memory) {
    memory.advance(1);
    assert_eq!(memory.device_error, None);
}

#[test]
fn boot_installs_real_dma_demultiplexer_without_enabling_or_invoking_interrupts() {
    let mut memory = Memory::new();
    write(&mut memory, I_MASK, u32::MAX);
    write(&mut memory, I_CTRL, 1);
    let manager = Interrupts::boot(&mut memory).unwrap();
    assert_eq!(manager.registered(), 1);
    assert_eq!(
        manager.handler(3).unwrap().handler,
        Handler::Native(NativeToken::DMA_DEMULTIPLEXER)
    );
    assert_eq!(memory.iop_hardware.interrupt_mask, 0);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    assert_eq!(read(&mut memory, DICR), 0);
    assert_eq!(read(&mut memory, DICR2), 0);
    assert_eq!(manager.current(), None);
}

#[test]
fn registration_retains_guest_context_and_native_identity_and_validates_before_mutation() {
    let mut manager = Interrupts::new();
    manager.register(4, 6, guest(0x80010000), 0x55000).unwrap();
    let r = manager.handler(4).unwrap();
    assert_eq!(
        (r.handler, r.argument, r.mode),
        (guest(0x80010000), 0x55000, 2)
    );
    assert_eq!(
        manager.register(4, 0, guest(0x1000), 0),
        Err(Error::AlreadyRegistered(4))
    );
    assert_eq!(manager.handler(4), Some(r));
    assert_eq!(
        manager.register(0x30, 0, guest(0x1000), 0),
        Err(Error::IllegalIrq(0x30))
    );
    assert_eq!(
        manager.register(5, 0, guest(0x1001), 0),
        Err(Error::InvalidHandler(0x1001))
    );
    assert_eq!(manager.handler(5), None);
    manager
        .register(0x2a, 3, Handler::Native(NativeToken(17)), 99)
        .unwrap();
    assert_eq!(manager.handler(0x2a).unwrap().mode, 0);
    assert_eq!(manager.release(3), Ok(()));
    assert_eq!(manager.release(3), Err(Error::NotRegistered(3)));
    assert_eq!(manager.registered(), 2);
}

#[test]
fn ordinary_irq_acknowledges_only_selected_bit_and_waits_for_real_handler_result() {
    let (mut memory, mut cpu, mut manager) = setup();
    manager.register(4, 1, guest(0x11000), 0x77000).unwrap();
    manager.register(5, 0, guest(0x12000), 0).unwrap();
    manager.enable(&mut memory, 4).unwrap();
    manager.enable(&mut memory, 5).unwrap();
    memory.iop_hardware.interrupt_status = (1 << 4) | (1 << 5);
    let invocation = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!(invocation.irq, 4);
    assert_eq!(invocation.registration.argument, 0x77000);
    assert_eq!(invocation.registration.handler, guest(0x11000));
    assert_eq!(read(&mut memory, I_STAT), 1 << 5);
    assert_eq!(memory.iop_hardware.interrupt_mask, 1 << 5);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    assert_eq!(
        (cpu.pc, cpu.next_pc, cpu.steps, cpu.r[4]),
        (0x10000, 0x10004, 0, 0)
    );
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    assert_eq!(manager.release(4), Err(Error::IllegalContext));
    manager
        .finish(&mut cpu, &mut memory, invocation, 0)
        .unwrap();
    assert_eq!(memory.iop_hardware.interrupt_mask, 1 << 5);
    let next = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!(next.irq, 5);
    manager.finish(&mut cpu, &mut memory, next, 1).unwrap();
    assert_eq!(memory.iop_hardware.interrupt_mask, 1 << 5);
    assert_eq!(
        manager.finish(&mut cpu, &mut memory, next, 1),
        Err(Error::StaleInvocation)
    );
}

#[test]
fn controller_gate_cpu_mask_and_software_dispatch_do_not_consume_pending_events() {
    let (mut memory, mut cpu, mut manager) = setup();
    manager.register(4, 0, guest(0x11000), 0).unwrap();
    manager.enable(&mut memory, 4).unwrap();
    memory.iop_hardware.interrupt_status = 1 << 4;
    for status in [0x400, 1] {
        cpu.status = status;
        assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
        assert_eq!(memory.iop_hardware.interrupt_status, 1 << 4);
    }
    cpu.status = 0x401;
    write(&mut memory, I_CTRL, 0);
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    assert_eq!(memory.iop_hardware.interrupt_status, 1 << 4);
    write(&mut memory, I_CTRL, 1);
    manager.disable_dispatch(4).unwrap();
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    assert_eq!(memory.iop_hardware.interrupt_status, 1 << 4);
    manager.enable_dispatch(4).unwrap();
    let invocation = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    memory.iop_hardware.interrupt_status |= 1 << 4; // A new hardware event during callback.
    manager
        .finish(&mut cpu, &mut memory, invocation, 1)
        .unwrap();
    assert_ne!(cpu.cause & 0x400, 0);
    assert_eq!(
        manager.begin(&mut cpu, &mut memory).unwrap().unwrap().irq,
        4
    );
}

#[test]
fn missing_handler_masks_and_acknowledges_without_manufacturing_an_invocation() {
    let (mut memory, mut cpu, mut manager) = setup();
    manager.enable(&mut memory, 6).unwrap();
    memory.iop_hardware.interrupt_status = 1 << 6;
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    assert_eq!(memory.iop_hardware.interrupt_status, 0);
    assert_eq!(memory.iop_hardware.interrupt_mask, 0);
    assert!(!manager.in_interrupt());
}

#[test]
fn missing_handlers_do_not_hide_a_later_registered_interrupt_in_the_same_poll() {
    let (mut memory, mut cpu, mut manager) = setup();
    manager.register(5, 0, guest(0x12000), 77).unwrap();
    manager.enable(&mut memory, 4).unwrap();
    manager.enable(&mut memory, 5).unwrap();
    cpu.status |= 0x300;
    cpu.cause |= 0x300; // Both software IRQs have no handler.
    memory.iop_hardware.interrupt_status = (1 << 4) | (1 << 5);
    let invocation = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!((invocation.irq, invocation.registration.argument), (5, 77));
    assert_eq!(cpu.cause & 0x300, 0);
    assert_eq!(memory.iop_hardware.interrupt_status, 0);
    assert_eq!(memory.iop_hardware.interrupt_mask, 0);
    manager
        .finish(&mut cpu, &mut memory, invocation, 1)
        .unwrap();
    assert_eq!(memory.iop_hardware.interrupt_mask, 1 << 5);
}

#[test]
fn retail_suspend_is_nested_read_disable_and_cp0_syscalls_are_separate() {
    let (mut memory, mut cpu, _) = setup();
    let status = cpu.status;
    let (result, outer) = intr::cpu_suspend(&mut memory).unwrap();
    assert_eq!((result, outer), (0, 1));
    assert_eq!(intr::cpu_suspend(&mut memory).unwrap(), (-102, 0));
    assert_eq!(cpu.status, status);
    intr::cpu_resume(&mut memory, 0).unwrap();
    assert_eq!(memory.iop_hardware.interrupt_control, 0);
    intr::cpu_resume(&mut memory, outer).unwrap();
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    assert_eq!(intr::cpu_disable(&mut memory).unwrap(), 0);
    assert_eq!(intr::cpu_disable(&mut memory).unwrap(), -102);
    cpu.status = 0x0040_0000;
    intr::cpu_enable(&mut cpu, &mut memory).unwrap();
    assert_eq!(cpu.status, 0x0040_0401);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    cpu.status = 0x0040_0414;
    let saved = intr::status_suspend(&mut cpu);
    assert_eq!(saved, 0x414);
    assert_eq!(cpu.status, 0x0040_0010);
    intr::status_resume(&mut cpu, saved);
    assert_eq!(cpu.status, 0x0040_0414);
}

#[test]
fn software_irq_preserves_other_cause_bits_and_does_not_touch_controller_masks() {
    let (mut memory, mut cpu, mut manager) = setup();
    manager
        .register(0x3e, 2, Handler::Native(NativeToken(7)), 0xabcdef)
        .unwrap();
    manager.register(0x3f, 0, guest(0x13000), 9).unwrap();
    cpu.status |= 0x300;
    cpu.cause = 0x8000_0300;
    let first = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!(
        (first.irq, first.registration.handler),
        (0x3e, Handler::Native(NativeToken(7)))
    );
    assert_eq!(cpu.cause, 0x8000_0200);
    manager.finish(&mut cpu, &mut memory, first, 0).unwrap();
    let second = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!(second.irq, 0x3f);
    manager.finish(&mut cpu, &mut memory, second, 1).unwrap();
    assert_eq!(cpu.cause, 0x8000_0000);
    assert_eq!(memory.iop_hardware.interrupt_mask, 0);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    assert_eq!(
        manager.enable(&mut memory, 0x3e),
        Err(Error::IllegalIrq(0x3e))
    );
}

#[test]
fn enable_disable_roundtrip_retains_iqe_and_never_w1c_acknowledges_pending_dma() {
    let (mut memory, _, mut manager) = dma_setup();
    manager.enable(&mut memory, 0x22a).unwrap();
    assert_eq!(
        read(&mut memory, DICR2) & ((1 << 9) | (1 << 18)),
        (1 << 9) | (1 << 18)
    );
    assert_ne!(read(&mut memory, DICR) & (1 << 23), 0);
    assert_ne!(memory.iop_hardware.interrupt_mask & 8, 0);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    send_sif0(&mut memory, true);
    advance(&mut memory);
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    let saved = manager.disable(&mut memory, 0x2a).unwrap();
    assert_eq!(saved, 0x22a);
    let dicr = read(&mut memory, DICR2);
    assert_eq!(dicr & (1 << 18), 0);
    assert_ne!(dicr & (1 << 9), 0);
    assert_ne!(dicr & (1 << 26), 0);
    assert_eq!(
        manager.disable(&mut memory, 0x2a),
        Err(Error::Disabled(0x2a))
    );
    manager.enable(&mut memory, saved).unwrap();
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
}

#[test]
fn real_sif_dma_demultiplexes_each_flag_and_zero_result_disables_only_completion() {
    let (mut memory, mut cpu, mut manager) = dma_setup();
    manager.register(0x2a, 1, guest(0x14000), 11).unwrap();
    manager
        .register(0x2b, 1, Handler::Native(NativeToken(8)), 22)
        .unwrap();
    manager.enable(&mut memory, 0x22a).unwrap();
    manager.enable(&mut memory, 0x22b).unwrap();
    send_sif0(&mut memory, true);
    receive_sif1(&mut memory);
    advance(&mut memory);
    assert_eq!(read(&mut memory, DICR2) >> 24 & 0x3f, 12);
    assert_eq!(read(&mut memory, 0x4000), 10);
    let first = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!((first.irq, first.registration.argument), (0x2a, 11));
    assert_eq!(read(&mut memory, DICR2) >> 24 & 0x3f, 8);
    assert_eq!(memory.iop_hardware.interrupt_mask & 8, 0);
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    manager.finish(&mut cpu, &mut memory, first, 0).unwrap();
    let dicr = read(&mut memory, DICR2);
    assert_eq!(dicr & (1 << 18), 0);
    assert_ne!(dicr & (1 << 19), 0);
    assert_eq!(dicr & 0x600, 0x600); // IQE controls are independent.
    let second = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!((second.irq, second.registration.argument), (0x2b, 22));
    assert_eq!(second.registration.handler, Handler::Native(NativeToken(8)));
    assert_eq!(read(&mut memory, DICR2) >> 24 & 0x3f, 0);
    manager.finish(&mut cpu, &mut memory, second, 1).unwrap();
    assert_ne!(read(&mut memory, DICR2) & (1 << 19), 0);
    assert_eq!(memory.iop_hardware.interrupt_status & 8, 0);
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
}

#[test]
fn tag_iqe_can_deliver_without_completion_enable_and_dispatch_mask_does_not_ack_it() {
    let (mut memory, mut cpu, mut manager) = dma_setup();
    manager.register(0x2a, 0, guest(0x14000), 0).unwrap();
    manager.enable(&mut memory, 0x22a).unwrap();
    manager.disable(&mut memory, 0x2a).unwrap();
    manager.disable_dispatch(0x2a).unwrap();
    send_sif0(&mut memory, true);
    advance(&mut memory);
    assert_eq!(read(&mut memory, DICR2) & (1 << 18), 0);
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    manager.enable_dispatch(0x2a).unwrap();
    let invocation = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!(invocation.irq, 0x2a);
    manager
        .finish(&mut cpu, &mut memory, invocation, 0)
        .unwrap();
    assert_eq!(read(&mut memory, DICR2) & (1 << 18), 0);
    assert_ne!(read(&mut memory, DICR2) & (1 << 9), 0);
}

#[test]
fn dma_software_mask_does_not_starve_an_unrelated_pending_controller_handler() {
    let (mut memory, mut cpu, mut manager) = dma_setup();
    manager.register(5, 0, guest(0x12000), 0).unwrap();
    manager.register(0x2a, 0, guest(0x14000), 0).unwrap();
    manager.enable(&mut memory, 0x2a).unwrap();
    manager.enable(&mut memory, 5).unwrap();
    manager.disable_dispatch(0x2a).unwrap();
    send_sif0(&mut memory, false);
    advance(&mut memory);
    memory.iop_hardware.interrupt_status |= 1 << 5;
    let invocation = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!(invocation.irq, 5);
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    manager
        .finish(&mut cpu, &mut memory, invocation, 1)
        .unwrap();
    manager.enable_dispatch(0x2a).unwrap();
    assert_eq!(
        manager.begin(&mut cpu, &mut memory).unwrap().unwrap().irq,
        0x2a
    );
}

#[test]
fn original_dma_bank_preserves_encoded_controls_and_controller_suspend_state() {
    let (mut memory, _, mut manager) = setup();
    write(&mut memory, I_CTRL, 0);
    for channel in 0..7 {
        manager.enable(&mut memory, 0x120 + channel).unwrap();
        assert_eq!(memory.iop_hardware.interrupt_control, 0);
        let register = read(&mut memory, DICR);
        assert_ne!(register & (1 << channel), 0);
        assert_ne!(register & (1 << (16 + channel)), 0);
        assert_eq!(
            manager.disable(&mut memory, 0x20 + channel),
            Ok(0x120 + channel)
        );
        let register = read(&mut memory, DICR);
        assert_ne!(register & (1 << channel), 0);
        assert_eq!(register & (1 << (16 + channel)), 0);
        assert_eq!(memory.iop_hardware.interrupt_control, 0);
    }
}

#[test]
fn missing_dma_callback_acknowledges_real_event_without_reporting_delivery() {
    let (mut memory, mut cpu, mut manager) = dma_setup();
    manager.enable(&mut memory, 0x2a).unwrap();
    send_sif0(&mut memory, false);
    advance(&mut memory);
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    assert_eq!(read(&mut memory, DICR2) & ((1 << 26) | (1 << 18)), 0);
    assert!(!manager.in_interrupt());
    assert_eq!(memory.iop_hardware.interrupt_status & 8, 0);
}

#[test]
fn dma_bus_error_is_acknowledged_without_treating_it_as_a_channel_completion() {
    let (mut memory, mut cpu, mut manager) = dma_setup();
    manager.register(0x27, 0, guest(0x15000), 55).unwrap();
    manager.enable(&mut memory, 3).unwrap();
    write(&mut memory, DICR, 1 << 15);
    assert!(Bus::irq_pending(&memory));
    let invocation = manager.begin(&mut cpu, &mut memory).unwrap().unwrap();
    assert_eq!(
        (invocation.irq, invocation.registration.argument),
        (0x27, 55)
    );
    assert_eq!(read(&mut memory, DICR) & (1 << 15), 0);
    manager
        .finish(&mut cpu, &mut memory, invocation, 0)
        .unwrap();
    assert_ne!(memory.iop_hardware.interrupt_mask & 8, 0);
    assert_eq!(manager.begin(&mut cpu, &mut memory).unwrap(), None);
    assert_eq!(
        manager.enable(&mut memory, 0x27),
        Err(Error::IllegalIrq(0x27))
    );
}
