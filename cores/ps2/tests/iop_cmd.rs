use ps2::{
    Memory,
    iop::Bus,
    iop_cmd::{Error, prepare},
    iop_sifman::{Broker, Descriptor, TAG_BASE},
    sif_rpc::CommandHeader,
};
const PACKET: u32 = 0x50000;
const EXTRA: u32 = 0x60000;
const PEER: u32 = 0x300000;
const DATA: u32 = 0x400000;
fn memory() -> Memory {
    let mut m = Memory::new();
    m.load(0x1c000000 | PACKET, &[0xa5; 112]).unwrap();
    for (a, v) in [
        (0x1f801578, 1),
        (0x1f801570, 0x800),
        (0x1f80157c, 1),
        (0x1f8010f4, 1 << 23),
        (0x1f801574, 1 << 18),
        (0x1f801074, 8),
        (0x1f801078, 1),
    ] {
        Bus::write32(&mut m, a, v).unwrap();
    }
    m.write_u32(0x1000e000, 1).unwrap();
    m
}
fn args() -> [u32; 8] {
    [
        0x80000019, PACKET, 16, 0xfffffff1, 0xfffffff2, 0, 0x70000, 42,
    ]
}
fn arm(m: &mut Memory) {
    m.write_u32(0x1000e010, 1 << 5).unwrap();
    m.write_u32(0x1000c000, 0x184).unwrap();
}
#[test]
fn padman_shape_uses_caller_live_packet_and_preserves_opt_and_unused_bytes() {
    let mut m = memory();
    let plan = prepare(&mut m, args(), PEER).unwrap().unwrap();
    assert_eq!(plan.count, 1);
    assert_eq!(plan.callback, 0x70000);
    assert_eq!(plan.argument, 42);
    assert_eq!(
        plan.descriptors[0],
        Descriptor {
            source: PACKET,
            destination: PEER,
            size: 16,
            attributes: 4
        }
    );
    let h = CommandHeader::decode(m.read(0x1c000000 | PACKET, 16).unwrap()).unwrap();
    assert_eq!(
        (
            h.command,
            h.packet_size,
            h.data_size,
            h.destination,
            h.option
        ),
        (0x80000019, 16, 0, 0, 0xa5a5a5a5)
    );
    assert_eq!(m.read(0x1c000000 | (PACKET + 16), 96).unwrap(), [0xa5; 96]);
    let mut negative = args();
    negative[5] = u32::MAX;
    assert_eq!(prepare(&mut m, negative, PEER).unwrap().unwrap().count, 1);
}
#[test]
fn invalid_sizes_return_zero_plan_before_any_pointer_or_header_access() {
    let mut m = memory();
    let before = m.read(0x1c000000 | PACKET, 112).unwrap().to_vec();
    for n in [0, 15, 113, u32::MAX] {
        let mut a = args();
        a[1] = u32::MAX;
        a[2] = n;
        assert_eq!(prepare(&mut m, a, 0).unwrap(), None);
    }
    assert_eq!(m.read(0x1c000000 | PACKET, 112).unwrap(), before);
}
#[test]
fn physical_extra_dma_precedes_command_irq_and_callback_waits_for_full_source() {
    let mut m = memory();
    let input: Vec<u8> = (0..1024).map(|i| i as u8).collect();
    m.load(0x1c000000 | EXTRA, &input).unwrap();
    let mut a = args();
    a[3] = EXTRA;
    a[4] = DATA;
    a[5] = 1024;
    let plan = prepare(&mut m, a, PEER).unwrap().unwrap();
    let mut broker = Broker::new();
    let id = broker
        .enqueue_intr(
            &plan.descriptors[..plan.count],
            plan.callback,
            plan.argument,
            0x78000,
        )
        .unwrap();
    broker.start_next(&mut m, false).unwrap();
    for _ in 0..32 {
        m.advance(1);
        broker.observe(&m).unwrap();
    }
    assert_eq!(m.sif.fifo[0].free(), 0);
    assert_eq!(broker.dma_stat(id), 0);
    assert!(!broker.callbacks_pending());
    assert_eq!(m.read_u32(DATA).unwrap(), 0);
    assert_eq!(m.read_u32(PEER).unwrap(), 0);
    let unread = m.iop_hardware.dma.channels[9].madr;
    assert!(unread > EXTRA + 128 && unread < EXTRA + 1024);
    let mut expected = input;
    let at = (unread - EXTRA) as usize;
    expected[at..at + 4].copy_from_slice(&0xabcdef12u32.to_le_bytes());
    m.write_u32(0x1c000000 | unread, 0xabcdef12).unwrap();
    arm(&mut m);
    for _ in 0..64 {
        m.advance(1);
        assert_eq!(m.device_error, None);
        broker.observe(&m).unwrap();
        if broker.dma_stat(id) < 0 && m.read_u8(PEER).unwrap() != 0 {
            break;
        }
    }
    assert_eq!(m.read(DATA, 1024).unwrap(), expected);
    let h = CommandHeader::decode(m.read(PEER, 16).unwrap()).unwrap();
    assert_eq!(
        (h.command, h.data_size, h.destination),
        (0x80000019, 1024, DATA)
    );
    assert!(broker.callbacks_pending());
    let cb = broker.begin_callback().unwrap();
    assert_eq!(
        (cb.callback.pc, cb.callback.argument, cb.callback.gp),
        (0x70000, 42, 0x78000)
    );
    assert!(broker.begin_callback().is_none());
    broker.finish_callback(cb).unwrap();
    assert!(!broker.callbacks_pending());
}
#[test]
fn bad_ranges_are_rejected_before_header_mutation() {
    let mut m = memory();
    let before = m.read(0x1c000000 | PACKET, 112).unwrap().to_vec();
    for (index, value) in [
        (1, TAG_BASE),
        (3, 0x1f808260),
        (4, 0x1000c000),
        (5, 0x100000),
        (6, 0x70001),
    ] {
        let mut a = args();
        a[3] = EXTRA;
        a[4] = DATA;
        a[5] = 4;
        a[index] = value;
        assert!(prepare(&mut m, a, PEER).is_err());
        assert_eq!(m.read(0x1c000000 | PACKET, 112).unwrap(), before);
    }
    assert!(matches!(
        prepare(&mut m, args(), 0),
        Err(Error::PeerNotReady)
    ));
}
#[test]
fn primary_header_publication_is_visible_even_when_actual_broker_is_full() {
    let mut m = memory();
    let mut broker = Broker::new();
    let d = Descriptor {
        source: EXTRA,
        destination: DATA,
        size: 4,
        attributes: 0,
    };
    broker.enqueue(&[d; 32]).unwrap();
    let plan = prepare(&mut m, args(), PEER).unwrap().unwrap();
    assert_eq!(
        broker
            .enqueue_intr(
                &plan.descriptors[..plan.count],
                plan.callback,
                plan.argument,
                0
            )
            .unwrap(),
        0
    );
    assert_eq!(m.read_u32(0x1c000000 | (PACKET + 8)).unwrap(), 0x80000019);
    assert_eq!(broker.snapshot().requests_submitted, 1);
    assert!(!broker.callbacks_pending());
}
