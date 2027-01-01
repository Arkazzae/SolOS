use ps2::{
    Memory,
    iop::Iop,
    iop_heap::SharedSysmem,
    iop_secrman::{Action, Error, RX_OFFSET, Secrman, TX_OFFSET},
};
fn setup() -> (Memory, SharedSysmem, Secrman) {
    let heap = SharedSysmem::new(0x40000).unwrap();
    let secr = Secrman::new(heap.clone());
    (Memory::new(), heap, secr)
}
fn invoke(action: Action) -> (u64, u32, [u32; 3]) {
    let Action::Invoke {
        token, pc, args, ..
    } = action
    else {
        panic!("expected real guest callback");
    };
    (token, pc, args)
}
#[test]
fn no_registered_transport_is_a_distinct_failure_without_heap_or_sio2_effects() {
    let (mut m, heap, mut s) = setup();
    let before = heap.snapshot();
    let sio = m.iop_hardware.sio2.snapshot();
    assert_eq!(
        s.begin_auth(&mut m, -99, -77, -1).unwrap(),
        Action::Return(0)
    );
    assert_eq!(heap.snapshot(), before);
    assert_eq!(m.iop_hardware.sio2.snapshot(), sio);
    assert_eq!(s.pending(), 0);
}
#[test]
fn handler_registration_is_stateful_and_inflight_jobs_pin_the_original_handler() {
    let (mut m, heap, mut s) = setup();
    s.set_command_handler(0x80050000, 0x58000).unwrap();
    s.set_device_id_handler(0x60000, 0x68000).unwrap();
    assert!(s.references_range(0x50000, 4));
    assert!(s.references_range(0x68000, 4));
    let action = s.begin_auth(&mut m, 3, 7, -42).unwrap();
    let (token, pc, args) = invoke(action);
    assert_eq!(pc, 0x80050000);
    assert_eq!(&args[..2], &[3, 7]);
    assert!(
        heap.snapshot()
            .allocations
            .iter()
            .any(|b| b.address == args[2])
    );
    s.set_command_handler(0, 0).unwrap();
    assert!(s.references_range(0x50000, 4));
    assert_eq!(s.begin_auth(&mut m, 2, 0, 0).unwrap(), Action::Return(0));
    assert_eq!(
        s.callback_return(token, 0, &mut m).unwrap(),
        Action::Return(0)
    );
    assert!(!s.references_range(0x50000, 4));
    assert!(heap.snapshot().allocations.is_empty());
    let old = s.device_id_handler();
    assert!(s.set_device_id_handler(0x60001, 0).is_err());
    assert_eq!(s.device_id_handler(), old);
}
#[test]
fn auth_packet_has_exact_primary_32bit_layout_and_keeps_real_memory_until_return() {
    let (mut m, heap, mut s) = setup();
    s.set_command_handler(0x80000, 0x88000).unwrap();
    let (token, _, args) = invoke(s.begin_auth(&mut m, 2, 3, 19).unwrap());
    let p = args[2];
    let w = |at| m.read_u32(0x1c000000 | (p + at)).unwrap();
    assert_eq!(
        (w(12), w(28), w(40), w(44)),
        (0xff060505, 0x3ffff, 0x140542, 0)
    );
    assert_eq!(
        (w(108), w(112), w(116), w(120)),
        (5, 5, p + TX_OFFSET, p + RX_OFFSET)
    );
    assert_eq!((w(124), w(136)), (0, 0));
    assert_eq!(
        m.read(0x1c000000 | (p + TX_OFFSET), 5).unwrap(),
        [0x81, 0xf3, 0, 0, 0]
    );
    assert_eq!(s.pending(), 1);
    assert_eq!(heap.snapshot().allocations.len(), 1);
    assert!(s.references_range(p, 173));
    assert_eq!(
        s.callback_return(token, 0, &mut m).unwrap(),
        Action::Return(0)
    );
    assert!(matches!(
        s.callback_return(token, 0, &mut m),
        Err(Error::UnknownToken(_))
    ));
    assert!(heap.snapshot().allocations.is_empty());
}
fn driver() -> Vec<u32> {
    // A real registered MC callback driving PIO SIO2 from its actual argument
    // packet. It polls the device, copies real status/replies, and returns1 to
    // mean transport execution completed, even though the card is absent.
    let mut v = vec![
        0x3c08bf80, 0x35088200, 0x8cc90028, 0, 0xad090000, 0xad000004, 0x8cc9000c, 0, 0xad090050,
        0x8cc9001c, 0, 0xad090054, 0x8cca0074, 0x8ccb0078, 0,
    ];
    for i in 0..5 {
        v.extend([0x914c0000 | i, 0, 0xa10c0060]);
    }
    v.extend([0x24090001, 0xad090068]);
    let retry = v.len();
    v.extend([0x8d090080, 0]);
    let at = v.len();
    v.extend([
        0x11200000 | ((retry as i32 - at as i32 - 1) as u16 as u32),
        0,
        0x8d09006c,
        0,
        0xacc90000,
    ]);
    for i in 0..5 {
        v.extend([0x91090064, 0, 0xa1690000 | i]);
    }
    v.extend([0x24020001, 0x03e00008, 0]);
    v
}
#[test]
fn actual_r3000a_mc_callback_observes_disconnected_sio2_then_auth_fails() {
    let (mut m, heap, mut s) = setup();
    let pc = 0x80000;
    for (i, w) in driver().into_iter().enumerate() {
        m.write_u32(0x1c000000 | (pc + i as u32 * 4), w).unwrap();
    }
    s.set_command_handler(pc, 0x88000).unwrap();
    let (token, entry, args) = invoke(s.begin_auth(&mut m, 2, 0, 4).unwrap());
    let before = m.iop_hardware.sio2.snapshot();
    let mut cpu = Iop::new(entry);
    cpu.r[4..7].copy_from_slice(&args);
    cpu.r[31] = 0x1000;
    for _ in 0..256 {
        if cpu.pc == 0x1000 {
            break;
        }
        let out = cpu.step(&mut m);
        assert_eq!((out.exception, out.unsupported), (None, None));
        m.advance(1);
        assert_eq!(m.device_error, None);
    }
    assert_eq!(cpu.pc, 0x1000);
    assert_eq!(cpu.r[2], 1);
    let after = m.iop_hardware.sio2.snapshot();
    assert_eq!(after.wire_bytes - before.wire_bytes, 5);
    assert_eq!(after.completed_batches - before.completed_batches, 1);
    assert_ne!(m.iop_hardware.interrupt_status & (1 << 17), 0);
    assert_eq!(
        m.read(0x1c000000 | (args[2] + RX_OFFSET), 5).unwrap(),
        [0xff; 5]
    );
    assert_ne!(m.read_u32(0x1c000000 | args[2]).unwrap() & 0xe000, 0);
    assert_eq!(
        s.callback_return(token, cpu.r[2] as i32, &mut m).unwrap(),
        Action::Return(0)
    );
    assert!(heap.snapshot().allocations.is_empty());
}
#[test]
fn a_card_framed_answer_to_the_first_step_authenticates_the_card() {
    let (mut m, heap, mut s) = setup();
    s.set_command_handler(0x80000, 0).unwrap();
    let (token, _, args) = invoke(s.begin_auth(&mut m, 3, 2, 0x77).unwrap());
    m.write_u32(0x1c000000 | args[2], 0x1000).unwrap();
    m.load(
        0x1c000000 | (args[2] + RX_OFFSET),
        &[0xff, 0xff, 0xff, 0x2b, 0x5a],
    )
    .unwrap();
    assert_eq!(
        s.callback_return(token, 1, &mut m).unwrap(),
        Action::Return(1)
    );
    assert!(heap.snapshot().allocations.is_empty());
    assert_eq!(s.pending(), 0);
}
#[test]
fn an_unframed_reply_never_authenticates() {
    let (mut m, heap, mut s) = setup();
    s.set_command_handler(0x80000, 0).unwrap();
    let (token, _, args) = invoke(s.begin_auth(&mut m, 3, 2, 0x77).unwrap());
    m.write_u32(0x1c000000 | args[2], 0x1000).unwrap();
    m.load(
        0x1c000000 | (args[2] + RX_OFFSET),
        &[0xff, 0xff, 0xff, 0xff, 0xff],
    )
    .unwrap();
    assert_eq!(
        s.callback_return(token, 1, &mut m).unwrap(),
        Action::Return(0)
    );
    assert!(heap.snapshot().allocations.is_empty());
    assert_eq!(s.pending(), 0);
}
#[test]
fn concurrent_packets_and_cancellation_keep_allocator_generation_owned() {
    let (mut m, heap, mut s) = setup();
    s.set_command_handler(0x80000, 0).unwrap();
    let (_, _, a) = invoke(s.begin_auth(&mut m, 2, 0, 1).unwrap());
    let (_, _, b) = invoke(s.begin_auth(&mut m, 3, 1, 2).unwrap());
    assert_ne!(a[2], b[2]);
    assert_eq!(heap.snapshot().allocations.len(), 2);
    s.cancel_all().unwrap();
    assert!(heap.snapshot().allocations.is_empty());
    assert_eq!(s.pending(), 0);
    s.begin_auth(&mut m, 2, 0, 0).unwrap();
    heap.invalidate();
    s.cancel_all().unwrap();
    assert_eq!(s.pending(), 0);
}
#[test]
fn invalid_registered_arguments_do_not_allocate_or_modify_sio2() {
    let (mut m, heap, mut s) = setup();
    s.set_command_handler(0x80000, 0).unwrap();
    let before = heap.snapshot();
    for (port, slot) in [(-1, 0), (4, 0), (2, -1)] {
        assert!(s.begin_auth(&mut m, port, slot, 0).is_err());
    }
    assert_eq!(heap.snapshot(), before);
    assert_eq!(m.iop_hardware.sio2.snapshot().wire_bytes, 0);
}
