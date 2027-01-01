use ps2::{
    Memory,
    iop::Bus,
    iop_sifman::{Broker, Descriptor, Error, INT_I, INT_O, InitState, TAG_BASE},
};
const SOURCE: u32 = 0x2000;
const DESTINATION: u32 = 0x300000;
const DESCRIPTORS: u32 = 0x40000;
const DMA9: u32 = 0x1f80_1520;
const DICR2: u32 = 0x1f80_1574;
fn write(memory: &mut Memory, address: u32, value: u32) {
    Bus::write32(memory, address, value).unwrap();
}
fn read(memory: &mut Memory, address: u32) -> u32 {
    Bus::read32(memory, address).unwrap()
}
fn setup(receive: bool) -> Memory {
    let mut memory = Memory::new();
    for (a, v) in [
        (0x1f80_1578, 1),
        (0x1f80_1570, 0x800),
        (0x1f80_157c, 1),
        (0x1f80_10f4, 1 << 23),
        (DICR2, 1 << 18),
        (0x1f80_1074, 8),
        (0x1f80_1078, 1),
    ] {
        write(&mut memory, a, v);
    }
    memory.write_u32(0x1000_e000, 1).unwrap();
    if receive {
        arm(&mut memory);
    }
    memory
}
fn arm(memory: &mut Memory) {
    memory.write_u32(0x1000_e010, 1 << 5).unwrap();
    memory.write_u32(0x1000_c000, 0x184).unwrap();
}
fn advance(memory: &mut Memory) {
    memory.advance(1);
    assert_eq!(memory.device_error, None);
}
fn descriptor(size: i32) -> Descriptor {
    Descriptor {
        source: SOURCE,
        destination: DESTINATION,
        size,
        attributes: INT_O,
    }
}
fn records(memory: &mut Memory, descriptors: &[Descriptor]) {
    for (i, d) in descriptors.iter().enumerate() {
        for (n, v) in [d.source, d.destination, d.size as u32, d.attributes]
            .into_iter()
            .enumerate()
        {
            write(memory, DESCRIPTORS + i as u32 * 16 + n as u32 * 4, v);
        }
    }
}
fn complete(memory: &mut Memory, broker: &mut Broker) {
    for _ in 0..4096 {
        advance(memory);
        if broker.observe(memory).unwrap().is_some() {
            return;
        }
    }
    panic!("SIF source did not complete: {:?}", broker.snapshot());
}

#[test]
fn guest_descriptor_is_snapshotted_but_rounded_payload_words_are_live_ram() {
    let mut memory = setup(true);
    let mut broker = Broker::new();
    for (i, word) in [0x0403_0201, 0x8877_6655].into_iter().enumerate() {
        write(&mut memory, SOURCE + i as u32 * 4, word);
    }
    let d = Descriptor {
        source: SOURCE | 0xa000_0000,
        destination: DESTINATION | 0x8000_0003,
        size: 5,
        attributes: INT_O,
    };
    records(&mut memory, &[d]);
    let id = broker
        .set_dma(&memory, DESCRIPTORS | 0x8000_0000, 1)
        .unwrap();
    assert_eq!(id, 1);
    assert_eq!(broker.dma_stat(id), 1);
    // Neither changing the caller's descriptor nor its metadata lifetime may
    // redirect a queued DMA. Source data itself deliberately remains live.
    records(
        &mut memory,
        &[Descriptor {
            destination: 0x400000,
            source: 0x5000,
            ..d
        }],
    );
    write(&mut memory, SOURCE, 0x4433_2211);
    assert!(broker.start_next(&mut memory, false).unwrap());
    assert_eq!(broker.dma_stat(id), 0);
    write(&mut memory, SOURCE + 4, 0xccbb_aa99);
    assert_eq!(memory.read_u32(DESTINATION).unwrap(), 0);
    complete(&mut memory, &mut broker);
    for _ in 0..4 {
        advance(&mut memory);
    }
    assert_eq!(
        memory.read(DESTINATION, 8).unwrap(),
        &[0x11, 0x22, 0x33, 0x44, 0x99, 0xaa, 0xbb, 0xcc]
    );
    assert_eq!(memory.read_u32(0x400000).unwrap(), 0);
    assert_eq!(broker.dma_stat(id), -1);
    assert_eq!(broker.snapshot().source_bytes_accepted, 8); // ceil4, not five invented bytes.
    assert!(!broker.references_range(SOURCE, 8));
}

#[test]
fn small_tail_uses_real_fifo_latch_and_completion_precedes_ee_destination_completion() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    write(&mut memory, SOURCE, 0xdead_beef);
    let id = broker.enqueue(&[descriptor(1)]).unwrap();
    broker.start_next(&mut memory, false).unwrap();
    assert_eq!(broker.dma_stat(id), 0);
    assert_eq!(read(&mut memory, DICR2) & (1 << 26), 0);
    complete(&mut memory, &mut broker);
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    assert_eq!(broker.dma_stat(id), -1);
    assert_eq!(memory.read_u32(DESTINATION).unwrap(), 0);
    assert_eq!(memory.sif.fifo[0].len(), 8); // Actual EE tag plus payload quad.
    arm(&mut memory);
    for _ in 0..4 {
        advance(&mut memory);
    }
    assert_eq!(memory.read_u32(DESTINATION).unwrap(), 0xdead_beef);
    // One source word leaves lanes1..3 from the previous complete link quad:
    // the EE tag's address and the two native tag-bank lookahead words.
    assert_eq!(memory.read_u32(DESTINATION + 4).unwrap(), DESTINATION);
    assert_eq!(memory.read(DESTINATION + 8, 8).unwrap(), &[0; 8]);
}

#[test]
fn fifo_backpressure_keeps_stat_active_and_unread_large_payload_is_not_snapshotted() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    let mut payload: Vec<u32> = (0..256).map(|i| i ^ 0x5511_aa00).collect();
    for (i, &v) in payload.iter().enumerate() {
        write(&mut memory, SOURCE + i as u32 * 4, v);
    }
    let id = broker.enqueue(&[descriptor(1024)]).unwrap();
    assert!(!broker.start_next(&mut memory, true).unwrap()); // Real RPC owner holds channel.
    assert_eq!(read(&mut memory, DMA9 + 8) & (1 << 24), 0);
    broker.start_next(&mut memory, false).unwrap();
    for _ in 0..16 {
        advance(&mut memory);
        assert_eq!(broker.observe(&memory).unwrap(), None);
    }
    assert_eq!(memory.sif.fifo[0].free(), 0);
    assert_eq!(broker.dma_stat(id), 0);
    assert_eq!(broker.snapshot().requests_completed, 0);
    let next = read(&mut memory, DMA9);
    let offset = (next - SOURCE) as usize / 4;
    assert!(offset > 32 && offset < payload.len());
    payload[offset] = 0x1234_9876;
    write(&mut memory, next, payload[offset]);
    for _ in 0..4 {
        advance(&mut memory);
        assert_eq!(read(&mut memory, DMA9), next);
    }
    arm(&mut memory);
    complete(&mut memory, &mut broker);
    for _ in 0..8 {
        advance(&mut memory);
    }
    for (i, v) in payload.into_iter().enumerate() {
        assert_eq!(memory.read_u32(DESTINATION + i as u32 * 4).unwrap(), v);
    }
    assert_eq!(broker.snapshot().requests_completed, 1);
}

#[test]
fn two_banks_preserve_batch_id_index_count_and_reject_full_queue_atomically() {
    let mut memory = setup(true);
    let mut broker = Broker::new();
    write(&mut memory, SOURCE, 0x1122_3344);
    let first: Vec<_> = (0..32)
        .map(|i| Descriptor {
            destination: DESTINATION + i * 16,
            attributes: if i == 31 { INT_O } else { 0 },
            ..descriptor(4)
        })
        .collect();
    let a = broker.enqueue(&first[..16]).unwrap();
    let b = broker.enqueue(&first[16..]).unwrap();
    assert_eq!((a, b), (16, 0x1010));
    assert_eq!(broker.set_dma(&memory, u32::MAX, 1).unwrap(), 0);
    broker.start_next(&mut memory, false).unwrap();
    let second: Vec<_> = first
        .iter()
        .map(|d| Descriptor {
            destination: d.destination + 0x1000,
            ..*d
        })
        .collect();
    let c = broker.enqueue(&second).unwrap();
    assert_eq!(c, 0x1_0020);
    assert_eq!(
        (broker.dma_stat(a), broker.dma_stat(b), broker.dma_stat(c)),
        (0, 0, 1)
    );
    assert_eq!(broker.enqueue(&[descriptor(4)]).unwrap(), 0);
    for _ in 0..4096 {
        if memory.hardware.dma[5].chcr & 0x100 == 0 {
            arm(&mut memory);
        }
        advance(&mut memory);
        broker.observe(&memory).unwrap();
        if !broker.owns_channel() {
            broker.start_next(&mut memory, false).unwrap();
        }
        if !broker.owns_channel() && !broker.has_pending() && memory.sif.fifo[0].is_empty() {
            break;
        }
    }
    assert_eq!(
        (broker.dma_stat(a), broker.dma_stat(b), broker.dma_stat(c)),
        (-1, -1, -1)
    );
    assert_eq!(broker.snapshot().requests_completed, 3);
    assert_eq!(broker.snapshot().source_bytes_accepted, 256);
    for i in 0..32 {
        assert_eq!(memory.read_u32(DESTINATION + i * 16).unwrap(), 0x1122_3344);
        assert_eq!(
            memory.read_u32(DESTINATION + 0x1000 + i * 16).unwrap(),
            0x1122_3344
        );
    }
}

#[test]
fn an_int_i_hardware_event_before_the_last_tag_is_not_batch_completion() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    write(&mut memory, DICR2, (1 << 9) | (1 << 18));
    let id = broker
        .enqueue(&[
            Descriptor {
                attributes: INT_I,
                ..descriptor(16)
            },
            Descriptor {
                source: 0x5000,
                destination: DESTINATION + 16,
                ..descriptor(1024)
            },
        ])
        .unwrap();
    broker.start_next(&mut memory, false).unwrap();
    for _ in 0..16 {
        advance(&mut memory);
    }
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    assert_ne!(read(&mut memory, DMA9 + 8) & (1 << 24), 0);
    assert_eq!(broker.observe(&memory).unwrap(), None);
    assert_eq!(broker.dma_stat(id), 0);
    arm(&mut memory);
    complete(&mut memory, &mut broker);
    assert_eq!(broker.dma_stat(id), -1);
}

#[test]
fn validation_is_atomic_for_every_descriptor_and_does_not_read_mmio_as_guest_ram() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    for bad in [
        Descriptor {
            attributes: 8,
            ..descriptor(4)
        },
        Descriptor {
            source: 0x1f80_1078,
            ..descriptor(4)
        },
        Descriptor {
            size: -1,
            ..descriptor(4)
        },
        Descriptor {
            size: 0x10_0000,
            ..descriptor(4)
        },
        Descriptor {
            source: TAG_BASE,
            ..descriptor(4)
        },
        Descriptor {
            destination: 0x1000_0000,
            ..descriptor(4)
        },
    ] {
        records(&mut memory, &[descriptor(4), bad]);
        assert!(broker.set_dma(&memory, DESCRIPTORS, 2).is_err());
        assert_eq!(broker.snapshot().requests_submitted, 0);
        assert!(!broker.has_pending());
        assert_eq!(memory.iop_hardware.interrupt_control, 1);
        assert_eq!(
            memory.read(0x1c00_0000 | TAG_BASE, 0x420).unwrap(),
            vec![0; 0x420]
        );
    }
    for count in [0, -1] {
        assert_eq!(
            broker.set_dma(&memory, 0x1f80_1078, count),
            Err(Error::InvalidCount(count))
        );
    }
    assert_eq!(broker.set_dma(&memory, u32::MAX, 33).unwrap(), 0);
    assert_eq!(broker.dma_stat(0xffff_ffff), -1);
}

#[test]
fn source_wraps_real_iop_mirrors_and_ee_direct_aliases_reach_the_same_ram() {
    for alias in [0, 0x2000_0000, 0x3000_0000, 0x8000_0000, 0xa000_0000] {
        let mut memory = setup(true);
        let mut broker = Broker::new();
        write(&mut memory, 0x1f_fffc, 0xaabb_ccdd);
        write(&mut memory, 0, 0x1122_3344);
        let id = broker
            .enqueue(&[Descriptor {
                source: 0xa01f_fffc,
                destination: DESTINATION | alias,
                ..descriptor(8)
            }])
            .unwrap();
        assert!(broker.references_range(0x1f_fffc, 4));
        assert!(broker.references_range(0, 4));
        assert!(!broker.references_range(DESCRIPTORS, 16));
        broker.start_next(&mut memory, false).unwrap();
        complete(&mut memory, &mut broker);
        for _ in 0..4 {
            advance(&mut memory);
        }
        assert_eq!(memory.read_u64(DESTINATION).unwrap(), 0x1122_3344_aabb_ccdd);
        assert_eq!(broker.dma_stat(id), -1);
    }
}

#[test]
fn cancellation_retires_ids_without_completion_and_never_stops_a_foreign_owner() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    let id = broker.enqueue(&[descriptor(1024)]).unwrap();
    broker.start_next(&mut memory, false).unwrap();
    for _ in 0..8 {
        advance(&mut memory);
    }
    let fifo_words = memory.sif.fifo[0].len();
    broker.cancel(&mut memory).unwrap();
    assert_eq!(broker.dma_stat(id), -1);
    assert_eq!(broker.snapshot().requests_completed, 0);
    assert_eq!(broker.snapshot().requests_cancelled, 1);
    assert_eq!(memory.sif.fifo[0].len(), fifo_words);
    assert_eq!(read(&mut memory, DICR2) & (1 << 26), 0);
    let queued = broker.enqueue(&[descriptor(16)]).unwrap();
    assert_ne!(queued, id);
    write(&mut memory, DMA9 + 8, 0x0100_0701); // An external RPC owner.
    broker.cancel(&mut memory).unwrap();
    assert_ne!(read(&mut memory, DMA9 + 8) & (1 << 24), 0);
    assert_eq!(broker.dma_stat(queued), -1);
}

#[test]
fn externally_aborted_channel_cannot_manufacture_a_successful_completion() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    let id = broker.enqueue(&[descriptor(1024)]).unwrap();
    broker.start_next(&mut memory, false).unwrap();
    advance(&mut memory);
    write(&mut memory, DMA9 + 8, 0);
    assert!(matches!(
        broker.observe(&memory),
        Err(Error::IncompleteSource { .. })
    ));
    assert_eq!(broker.snapshot().requests_completed, 0);
    assert_eq!(broker.dma_stat(id), 0);
    assert!(matches!(
        broker.start_next(&mut memory, true),
        Err(Error::ConcurrentOwner)
    ));
}

#[test]
fn zero_size_still_requires_real_tag_acceptance_and_raises_only_actual_dma_event() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    let id = broker
        .enqueue(&[Descriptor {
            source: 0,
            ..descriptor(0)
        }])
        .unwrap();
    broker.start_next(&mut memory, false).unwrap();
    assert_eq!(broker.observe(&memory).unwrap(), None);
    assert_eq!(broker.dma_stat(id), 0);
    assert_eq!(read(&mut memory, DICR2) & (1 << 26), 0);
    advance(&mut memory);
    let completion = broker.observe(&memory).unwrap().unwrap();
    assert_eq!(completion.source_bytes, 0);
    assert_eq!(memory.sif.fifo[0].len(), 4);
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    assert_eq!(broker.dma_stat(id), -1);
}

#[test]
fn init_is_pending_until_the_shared_transport_owner_confirms_real_setup() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    let before = [
        read(&mut memory, DMA9 + 8),
        read(&mut memory, 0x1f80_1538),
        read(&mut memory, 0x1f80_1570),
        read(&mut memory, DICR2),
        memory.iop_hardware.interrupt_control,
    ];
    assert_eq!(broker.request_init(), InitState::Pending);
    assert_eq!(broker.check_init(), 0);
    broker.complete_init();
    broker.complete_init();
    assert_eq!(broker.request_init(), InitState::Ready);
    assert_eq!(broker.check_init(), 1);
    assert_eq!(
        before,
        [
            read(&mut memory, DMA9 + 8),
            read(&mut memory, 0x1f80_1538),
            read(&mut memory, 0x1f80_1570),
            read(&mut memory, DICR2),
            memory.iop_hardware.interrupt_control,
        ]
    );
    // Requesting native init does not steal the already initialized hardware.
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
}

#[test]
fn callback_waits_for_source_acceptance_not_ee_destination_completion() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    records(&mut memory, &[descriptor(4)]);
    let id = broker
        .set_dma_intr(
            &memory,
            DESCRIPTORS,
            1,
            0x8000_6000,
            0xa000_7000,
            0x8000_8000,
        )
        .unwrap();
    assert_eq!(broker.begin_callback(), None);
    assert!(broker.references_range(SOURCE, 4));
    assert!(broker.references_range(0x6003, 1));
    assert!(!broker.references_range(0x6004, 1));
    assert!(broker.references_range(0x7000, 1));
    assert!(broker.references_range(0x8000, 1));
    broker.start_next(&mut memory, false).unwrap();
    assert_eq!(broker.begin_callback(), None);
    complete(&mut memory, &mut broker);
    assert_eq!(memory.read_u32(DESTINATION).unwrap(), 0);
    assert!(!memory.sif.fifo[0].is_empty());
    assert!(!broker.references_range(SOURCE, 4));
    assert_eq!(broker.dma_stat(id), -1);
    assert!(broker.callbacks_pending());
    let invocation = broker.begin_callback().unwrap();
    assert_eq!(invocation.callback.pc, 0x8000_6000);
    assert_eq!(invocation.callback.argument, 0xa000_7000);
    assert_eq!(invocation.callback.gp, 0x8000_8000);
    assert_eq!(invocation.callback.request_id, id);
    assert_eq!(broker.begin_callback(), None);
    assert!(broker.references_range(0x6000, 4));
    assert!(broker.references_range(0x7000, 1));
    assert!(broker.references_range(0x8000, 1));
    let irq = read(&mut memory, DICR2);
    assert_ne!(irq & (1 << 26), 0);
    broker.finish_callback(invocation).unwrap();
    assert_eq!(read(&mut memory, DICR2), irq);
    assert!(!broker.callbacks_pending());
    assert!(!broker.references_range(0x6000, 4));
    assert!(!broker.references_range(0x7000, 1));
    assert!(!broker.references_range(0x8000, 1));
    assert_eq!(broker.snapshot().callbacks_completed, 1);
}

#[test]
fn callbacks_are_fifo_per_request_and_block_the_next_bank_until_actual_return() {
    let mut memory = setup(true);
    let mut broker = Broker::new();
    let d = Descriptor {
        attributes: 0,
        ..descriptor(4)
    };
    let a = broker
        .enqueue_intr(&[d, d], 0x6000, 0x7000, 0x8000)
        .unwrap();
    broker.enqueue(&[d]).unwrap();
    let b = broker
        .enqueue_intr(&[descriptor(4)], 0x6100, 0x7100, 0x8100)
        .unwrap();
    broker.start_next(&mut memory, false).unwrap();
    let c = broker.enqueue_intr(&[d], 0x6200, 0x7200, 0x8200).unwrap();
    complete(&mut memory, &mut broker);
    assert_eq!(broker.snapshot().ready_callbacks, 2);
    assert_eq!(broker.snapshot().queued_callbacks, 1);
    assert!(!broker.start_next(&mut memory, false).unwrap());
    let first = broker.begin_callback().unwrap();
    assert_eq!(first.callback.request_id, a);
    // A callback can submit more work; it joins the waiting bank, never the
    // completed bank whose callback list is currently being drained.
    let e = broker
        .enqueue_intr(&[descriptor(4)], 0x6300, 0x7300, 0x8300)
        .unwrap();
    broker.finish_callback(first).unwrap();
    assert!(!broker.start_next(&mut memory, false).unwrap());
    let second = broker.begin_callback().unwrap();
    assert_eq!(second.callback.request_id, b);
    assert!(!broker.start_next(&mut memory, false).unwrap());
    broker.finish_callback(second).unwrap();
    assert!(!broker.callbacks_pending());
    arm(&mut memory);
    assert!(broker.start_next(&mut memory, false).unwrap());
    assert_eq!(broker.begin_callback(), None);
    complete(&mut memory, &mut broker);
    for id in [c, e] {
        let invocation = broker.begin_callback().unwrap();
        assert_eq!(invocation.callback.request_id, id);
        broker.finish_callback(invocation).unwrap();
    }
    assert_eq!(broker.begin_callback(), None);
    assert_eq!(broker.snapshot().callbacks_submitted, 4);
    assert_eq!(broker.snapshot().callbacks_completed, 4);
    assert_eq!(broker.snapshot().requests_completed, 5);
}

#[test]
fn full_bank_and_invalid_callback_leave_metadata_and_callback_queue_atomic() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    for i in 0..32 {
        broker
            .enqueue_intr(&[descriptor(0)], 0x6000 + i * 4, i, 0x8000)
            .unwrap();
    }
    let before = broker.snapshot();
    assert_eq!(
        broker
            .set_dma_intr(&memory, u32::MAX, 1, u32::MAX, u32::MAX, u32::MAX)
            .unwrap(),
        0
    );
    assert_eq!(broker.snapshot(), before);
    broker.cancel(&mut memory).unwrap();
    let before = broker.snapshot();
    for pc in [1, 0x6002, 0x1f80_1078, 0x8080_0000] {
        assert_eq!(
            broker.enqueue_intr(&[descriptor(4)], pc, 0, 0),
            Err(Error::InvalidPointer {
                address: pc,
                bytes: 4,
            })
        );
        assert_eq!(broker.snapshot(), before);
    }
    assert!(
        broker
            .enqueue_intr(
                &[
                    descriptor(4),
                    Descriptor {
                        size: -1,
                        ..descriptor(4)
                    },
                ],
                0x6000,
                0x7000,
                0x8000,
            )
            .is_err()
    );
    assert_eq!(broker.snapshot(), before);
}

#[test]
fn null_callback_is_plain_dma_and_userdata_is_an_opaque_value() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    broker
        .enqueue_intr(&[descriptor(0)], 0, 0x7000, 0x8000)
        .unwrap();
    assert!(!broker.references_range(0x7000, 1));
    assert!(!broker.references_range(0x8000, 1));
    broker.start_next(&mut memory, false).unwrap();
    complete(&mut memory, &mut broker);
    assert_eq!(broker.begin_callback(), None);
    assert!(!broker.callbacks_pending());
    broker
        .enqueue_intr(&[descriptor(0)], 0x6000, 0xffff_ffff, 0x8000)
        .unwrap();
    broker.start_next(&mut memory, false).unwrap();
    complete(&mut memory, &mut broker);
    let invocation = broker.begin_callback().unwrap();
    assert_eq!(invocation.callback.argument, u32::MAX);
    broker.finish_callback(invocation).unwrap();
}

#[test]
fn cancellation_drops_all_callback_banks_and_rejects_stale_return_tokens() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    broker
        .enqueue_intr(&[descriptor(0)], 0x6000, 0x7000, 0x8000)
        .unwrap();
    broker.cancel(&mut memory).unwrap();
    assert_eq!(broker.snapshot().callbacks_cancelled, 1);
    broker
        .enqueue_intr(&[descriptor(1024)], 0x6000, 0x7000, 0x8000)
        .unwrap();
    broker.start_next(&mut memory, false).unwrap();
    advance(&mut memory);
    broker.cancel(&mut memory).unwrap();
    assert_eq!(broker.snapshot().callbacks_cancelled, 2);
    // The reset owner clears the old actual stream before another request.
    memory.sif.fifo[0].clear();
    for _ in 0..2 {
        broker
            .enqueue_intr(&[descriptor(0)], 0x6000, 0x7000, 0x8000)
            .unwrap();
    }
    broker.start_next(&mut memory, false).unwrap();
    complete(&mut memory, &mut broker);
    let stale = broker.begin_callback().unwrap();
    assert_eq!(broker.snapshot().ready_callbacks, 1);
    broker
        .enqueue_intr(&[descriptor(0)], 0x6100, 0x7100, 0x8100)
        .unwrap();
    broker.cancel(&mut memory).unwrap();
    assert_eq!(broker.snapshot().callbacks_cancelled, 5);
    assert_eq!(broker.snapshot().callbacks_completed, 0);
    assert!(!broker.callbacks_pending());
    assert_eq!(broker.begin_callback(), None);
    assert!(!broker.references_range(0x6000, 4));
    assert!(!broker.references_range(0x6100, 4));
    assert_eq!(
        broker.finish_callback(stale),
        Err(Error::InvalidCallbackInvocation)
    );
    broker
        .enqueue_intr(&[descriptor(0)], 0x6000, 0x7000, 0x8000)
        .unwrap();
    broker.start_next(&mut memory, false).unwrap();
    complete(&mut memory, &mut broker);
    let current = broker.begin_callback().unwrap();
    assert_eq!(
        broker.finish_callback(stale),
        Err(Error::InvalidCallbackInvocation)
    );
    assert_eq!(broker.snapshot().inflight_callbacks, 1);
    broker.finish_callback(current).unwrap();
    assert_eq!(
        broker.finish_callback(current),
        Err(Error::InvalidCallbackInvocation)
    );
}

#[test]
fn tag_irq_or_external_abort_cannot_release_a_callback_before_actual_source_acceptance() {
    let mut memory = setup(false);
    let mut broker = Broker::new();
    write(&mut memory, DICR2, (1 << 9) | (1 << 18));
    broker
        .enqueue_intr(
            &[
                Descriptor {
                    attributes: INT_I,
                    ..descriptor(16)
                },
                Descriptor {
                    source: 0x5000,
                    ..descriptor(1024)
                },
            ],
            0x6000,
            0x7000,
            0x8000,
        )
        .unwrap();
    broker.start_next(&mut memory, false).unwrap();
    for _ in 0..16 {
        advance(&mut memory);
    }
    assert_ne!(read(&mut memory, DICR2) & (1 << 26), 0);
    assert_ne!(read(&mut memory, DMA9 + 8) & (1 << 24), 0);
    assert_eq!(broker.observe(&memory).unwrap(), None);
    assert_eq!(broker.begin_callback(), None);
    assert!(!broker.callbacks_pending());
    write(&mut memory, DMA9 + 8, 0);
    assert!(matches!(
        broker.observe(&memory),
        Err(Error::IncompleteSource { .. })
    ));
    assert_eq!(broker.begin_callback(), None);
    assert_eq!(broker.snapshot().callbacks_completed, 0);
    assert!(broker.references_range(0x6000, 4));
    broker.cancel(&mut memory).unwrap();
    assert_eq!(broker.snapshot().callbacks_cancelled, 1);
}

#[test]
fn all_32_requests_in_a_bank_keep_one_ordered_callback_each() {
    let mut memory = setup(true);
    let mut broker = Broker::new();
    let mut ids = Vec::new();
    for i in 0..32 {
        ids.push(
            broker
                .enqueue_intr(
                    &[Descriptor {
                        destination: DESTINATION + i * 16,
                        attributes: if i == 31 { INT_O } else { 0 },
                        ..descriptor(4)
                    }],
                    0x6000 + i * 4,
                    0x7000 + i,
                    0x8000,
                )
                .unwrap(),
        );
    }
    broker.start_next(&mut memory, false).unwrap();
    complete(&mut memory, &mut broker);
    for (i, id) in ids.into_iter().enumerate() {
        let invocation = broker.begin_callback().unwrap();
        assert_eq!(invocation.callback.request_id, id);
        assert_eq!(invocation.callback.pc, 0x6000 + i as u32 * 4);
        assert_eq!(invocation.callback.argument, 0x7000 + i as u32);
        broker.finish_callback(invocation).unwrap();
    }
    assert_eq!(broker.begin_callback(), None);
    assert_eq!(broker.snapshot().callbacks_completed, 32);
}
