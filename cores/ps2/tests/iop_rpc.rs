use ps2::{
    Memory,
    iop_rpc::{Accept, Action, Error, RPC_POOL_BASE, RPC_POOL_END, Rpc},
    sif_rpc::{self as wire, CommandHeader, RpcCall, RpcHeader},
};
const Q: u32 = 0x2000;
const S: u32 = 0x3000;
const B: u32 = 0x5000;
const CD: u32 = 0x7000;
fn args(values: &[u32]) -> [u32; 9] {
    let mut a = [0; 9];
    a[..values.len()].copy_from_slice(values);
    a
}
fn put(m: &mut Memory, a: u32, v: u32) {
    m.write_u32(0x1c000000 | a, v).unwrap();
}
fn word(m: &Memory, a: u32) -> u32 {
    m.read_u32(0x1c000000 | a).unwrap()
}
fn bytes(m: &Memory, a: u32, n: usize) -> Vec<u8> {
    m.read(0x1c000000 | a, n).unwrap().to_vec()
}
fn setup() -> (Memory, Rpc) {
    let mut m = Memory::new();
    let mut r = Rpc::new();
    r.initialize(&mut m).unwrap();
    r.set_peer(0x100000, true).unwrap();
    (m, r)
}
fn server(m: &mut Memory, r: &mut Rpc, address: u32, sid: u32) {
    r.invoke(
        17,
        args(&[address, sid, 0x1000, B, 0x1100, 0x6000, Q]),
        1,
        m,
    )
    .unwrap();
}
fn queue(m: &mut Memory, r: &mut Rpc) {
    assert_eq!(r.invoke(19, args(&[Q, 17]), 1, m).unwrap(), Action::Void);
}
fn request(server: u32, mode: u32) -> RpcCall {
    RpcCall {
        header: RpcHeader {
            command: CommandHeader {
                packet_size: 64,
                data_size: 0,
                destination: 0,
                command: wire::CMD_RPC_CALL,
                option: 0,
            },
            rec_id: 0x20004,
            pkt_addr: 0x200000,
            rpc_id: 99,
        },
        client: 0x210000,
        function: 0x123,
        send_size: 5,
        receive_buffer: 0x220000,
        receive_size: 5,
        response_mode: mode,
        server,
    }
}
fn token(action: Action) -> u64 {
    match action {
        Action::Wait { token } | Action::Invoke { token, .. } => token,
        _ => panic!("not pending: {action:?}"),
    }
}
fn complete(r: &mut Rpc) {
    let o = r.peek_outbound().unwrap();
    r.submitted(o.token, 1).unwrap();
    r.source_complete(o.token).unwrap();
}
fn bind(m: &mut Memory, r: &mut Rpc, mode: u32) -> Action {
    r.invoke(15, args(&[CD, 0x81234567, mode]), 7, m).unwrap()
}
fn bind_reply(m: &Memory, r: &Rpc) -> [u8; 64] {
    let o = r.peek_outbound().unwrap();
    let b = wire::RpcBind::decode(&bytes(m, o.descriptors[o.count - 1].source, 64)).unwrap();
    wire::bind_end(&b, 0x400000, 0x410000, 0)
}

#[test]
fn initialization_wait_uses_a_durable_token_and_only_real_peer_readiness_resolves_it() {
    let mut m = Memory::new();
    let mut r = Rpc::new();
    r.initialize(&mut m).unwrap();
    let t = token(r.invoke(14, args(&[123]), 9, &mut m).unwrap());
    assert_eq!(r.resume(t, &mut m).unwrap(), Action::Wait { token: t });
    r.set_peer(0x100000, false).unwrap();
    assert_eq!(r.resume(t, &mut m).unwrap(), Action::Wait { token: t });
    assert!(r.set_peer(0x100000, true).unwrap().contains(&9));
    assert_eq!(r.resume(t, &mut m).unwrap(), Action::Void);
    assert!(matches!(r.resume(t, &mut m), Err(Error::UnknownToken(_))));
    assert_eq!(
        bytes(&m, RPC_POOL_BASE, (RPC_POOL_END - RPC_POOL_BASE) as usize),
        vec![0; 0x1800]
    );
}

#[test]
fn registration_writes_actual_abi_links_and_preserves_runtime_size_instead_of_inventing_capacity() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    m.load(0x1c000000 | S, &[0xa5; 68]).unwrap();
    server(&mut m, &mut r, S, 100);
    server(&mut m, &mut r, S + 0x100, 101);
    assert_eq!(word(&m, Q), 17);
    assert_eq!(word(&m, Q + 8), S);
    assert_eq!(word(&m, S), 100);
    assert_eq!(word(&m, S + 4), 0x1000);
    assert_eq!(word(&m, S + 8), B);
    assert_eq!(word(&m, S + 12), 0xa5a5a5a5);
    assert_eq!(word(&m, S + 16), 0x1100);
    assert_eq!(word(&m, S + 20), 0x6000);
    assert_eq!(word(&m, S + 24), 0xa5a5a5a5);
    assert_eq!(word(&m, S + 56), S + 0x100);
    assert_eq!(word(&m, S + 60), 0);
    assert_eq!(word(&m, S + 64), Q);
    assert_eq!(r.server(101).unwrap().address, S + 0x100);
    assert_eq!(r.server_by_address(0xa0400000 | S).unwrap().sid, 100);
}

#[test]
fn inbound_call_populates_runtime_fields_and_backpressure_is_transactional() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    server(&mut m, &mut r, S, 100);
    let req = request(S, 1);
    assert_eq!(
        r.accept_call(&mut m, &req).unwrap(),
        Accept::Accepted {
            wake_thread: Some(17)
        }
    );
    assert_eq!(word(&m, S + 12), 5);
    assert_eq!(word(&m, S + 28), req.client);
    assert_eq!(word(&m, S + 36), 0x123);
    assert_eq!(word(&m, S + 52), req.header.rec_id);
    assert!(
        r.references_range(B + 4, 1),
        "the whole active input is pinned, not only its base byte"
    );
    assert_eq!((word(&m, Q + 12), word(&m, Q + 16)), (S, S));
    let before = bytes(&m, Q, 0x2000);
    assert_eq!(r.accept_call(&mut m, &req).unwrap(), Accept::Backpressure);
    assert_eq!(bytes(&m, Q, 0x2000), before);
    assert_eq!(
        r.invoke(20, args(&[Q]), 17, &mut m).unwrap(),
        Action::Return(S)
    );
    assert_eq!(word(&m, Q + 4), 1);
    assert_eq!(word(&m, Q + 12), 0);
    assert_eq!(
        r.invoke(20, args(&[Q]), 17, &mut m).unwrap(),
        Action::Return(0)
    );
    assert_eq!(word(&m, Q + 4), 0);
}

#[test]
fn handler_result_is_the_only_reply_source_and_remains_live_until_proven_dma_acceptance() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    server(&mut m, &mut r, S, 100);
    let req = request(S, 1);
    r.accept_call(&mut m, &req).unwrap();
    r.invoke(20, args(&[Q]), 17, &mut m).unwrap();
    let action = r.invoke(21, args(&[S]), 17, &mut m).unwrap();
    let t = token(action);
    assert_eq!(
        action,
        Action::Invoke {
            token: t,
            handler: 0x1000,
            args: [0x123, B, 5]
        }
    );
    assert!(r.peek_outbound().is_none());
    m.load(0x1c008000, b"actual!!").unwrap();
    assert_eq!(r.handler_return(t, 0x8000, &mut m).unwrap(), Action::Void);
    let o = r.peek_outbound().unwrap();
    assert_eq!(o.count, 2);
    assert_eq!(
        (
            o.descriptors[0].source,
            o.descriptors[0].destination,
            o.descriptors[0].size
        ),
        (0x8000, 0x220000, 5)
    );
    assert_eq!(o.descriptors[1].destination, 0x100000);
    assert_eq!(o.descriptors[1].attributes, 4);
    let mut expected = wire::call_end(&req);
    let mut header = CommandHeader::decode(&expected).unwrap();
    header.data_size = 5;
    header.destination = req.receive_buffer;
    header.encode_into(&mut expected).unwrap();
    assert_eq!(bytes(&m, o.descriptors[1].source, 64), expected);
    put(&mut m, 0x8000, 0x11223344);
    assert_eq!(word(&m, o.descriptors[0].source), 0x11223344);
    assert!(r.references_range(0x8000, 8));
    assert!(r.server_busy(S));
    assert!(r.source_complete(o.token).is_err());
    assert!(r.server_busy(S));
    r.submitted(o.token, 0x123).unwrap();
    assert!(r.server_busy(S));
    r.source_complete(o.token).unwrap();
    assert!(!r.server_busy(S));
    assert!(!r.references_range(0x8000, 8));
}

#[test]
fn null_handler_result_and_raw_response_mode_have_real_completion_packet_without_result_dma() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    server(&mut m, &mut r, S, 100);
    let req = request(S, 0);
    r.accept_call(&mut m, &req).unwrap();
    r.invoke(20, args(&[Q]), 17, &mut m).unwrap();
    let t = token(r.invoke(21, args(&[S]), 17, &mut m).unwrap());
    r.handler_return(t, 0, &mut m).unwrap();
    let o = r.peek_outbound().unwrap();
    assert_eq!(o.count, 1);
    assert_eq!(
        (o.descriptors[0].destination, o.descriptors[0].attributes),
        (req.header.pkt_addr, 0)
    );
    assert_eq!(
        bytes(&m, o.descriptors[0].source, 64),
        wire::completion(&req)
    );
}

#[test]
fn rpc_loop_token_survives_sleep_and_executes_each_real_queue_request_once() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    server(&mut m, &mut r, S, 100);
    server(&mut m, &mut r, S + 0x100, 101);
    let t = token(r.invoke(22, args(&[Q]), 17, &mut m).unwrap());
    r.accept_call(&mut m, &request(S, 1)).unwrap();
    let mut second = request(S + 0x100, 1);
    second.header.rec_id = 0x30004;
    r.accept_call(&mut m, &second).unwrap();
    assert_eq!(word(&m, S + 60), S + 0x100);
    assert!(matches!(r.resume(t,&mut m).unwrap(),Action::Invoke{token,..}if token==t));
    assert!(matches!(r.handler_return(t,0,&mut m).unwrap(),Action::Invoke{token,..}if token==t));
    assert_eq!(
        r.handler_return(t, 0, &mut m).unwrap(),
        Action::Wait { token: t }
    );
    assert_eq!(word(&m, Q + 4), 0);
    assert_eq!(r.outbound_pending(), 2);
    assert_eq!(r.resume(t, &mut m).unwrap(), Action::Wait { token: t });
    assert_eq!(r.outbound_pending(), 2);
}

#[test]
fn removal_and_native_sid_collision_preserve_real_registration_ownership() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    r.reserve_native_sid(100).unwrap();
    let before = bytes(&m, S, 68);
    assert!(
        r.invoke(17, args(&[S, 100, 0x1000, B, 0, 0, Q]), 1, &mut m)
            .is_err()
    );
    assert_eq!(bytes(&m, S, 68), before);
    server(&mut m, &mut r, S, 101);
    server(&mut m, &mut r, S + 0x100, 102);
    assert_eq!(
        r.invoke(24, args(&[S, Q]), 1, &mut m).unwrap(),
        Action::Return(S)
    );
    assert_eq!(word(&m, Q + 8), S + 0x100);
    assert!(r.server(101).is_none());
    r.accept_call(&mut m, &request(S + 0x100, 1)).unwrap();
    assert!(matches!(
        r.invoke(25, args(&[Q]), 1, &mut m),
        Err(Error::Busy(_))
    ));
    assert!(r.server(102).is_some());
}

#[test]
fn client_bind_waits_for_matching_real_end_and_keeps_its_packet_pinned_until_source_complete() {
    let (mut m, mut r) = setup();
    let t = token(bind(&mut m, &mut r, 0));
    let o = r.peek_outbound().unwrap();
    assert_eq!(word(&m, CD), RPC_POOL_BASE);
    assert_eq!(word(&m, RPC_POOL_BASE + 16), 6);
    assert_eq!(word(&m, CD + 4), 2);
    assert_eq!(
        r.invoke(18, args(&[CD]), 7, &mut m).unwrap(),
        Action::Return(1)
    );
    let mut end = bind_reply(&m, &r);
    end[32..36].fill(0);
    let before = bytes(&m, CD, 40);
    assert!(r.accept_end(&mut m, &end).is_err());
    assert_eq!(bytes(&m, CD, 40), before);
    let mut end = bind_reply(&m, &r);
    // Actual EE SDK END does not promise an echo of these request fields.
    end[20..28].fill(0);
    assert!(r.accept_end(&mut m, &end).unwrap().wake_threads.is_empty());
    assert_eq!(word(&m, CD + 36), 0x400000);
    assert_eq!(word(&m, CD + 20), 0x410000);
    assert_eq!(r.resume(t, &mut m).unwrap(), Action::Wait { token: t });
    r.submitted(o.token, 1).unwrap();
    assert!(r.source_complete(o.token).unwrap().contains(&7));
    assert_eq!(r.resume(t, &mut m).unwrap(), Action::Return(0));
    assert_eq!(
        r.invoke(18, args(&[CD]), 7, &mut m).unwrap(),
        Action::Return(0)
    );
    assert_eq!(r.pending_calls(), 0);
}

#[test]
fn client_call_uses_all_nine_arguments_and_nowait_polls_actual_raw_completion_ram() {
    let (mut m, mut r) = setup();
    bind(&mut m, &mut r, 1);
    let end = bind_reply(&m, &r);
    complete(&mut r);
    r.accept_end(&mut m, &end).unwrap();
    m.load(0x1c008000, b"payload!").unwrap();
    assert_eq!(
        r.invoke(
            16,
            args(&[CD, 0x55, 1, 0x8000, 5, 0x9000, 7, 0, 0x1234]),
            7,
            &mut m
        )
        .unwrap(),
        Action::Return(0)
    );
    let o = r.peek_outbound().unwrap();
    assert_eq!(o.count, 2);
    assert_eq!(o.descriptors[0].source, 0x8000);
    assert_eq!(o.descriptors[0].destination, 0x410000);
    let p = o.descriptors[1].source;
    let call = wire::RpcCall::decode(&bytes(&m, p, 64)).unwrap();
    assert_eq!(
        (
            call.header.command.data_size,
            call.header.command.destination
        ),
        (5, 0x410000)
    );
    assert_eq!(
        (
            call.function,
            call.send_size,
            call.receive_buffer,
            call.receive_size,
            call.response_mode,
            call.server
        ),
        (0x55, 5, 0x9000, 7, 0, 0x400000)
    );
    assert_eq!(word(&m, CD + 32), 0x1234);
    complete(&mut r);
    assert!(r.poll_clients(&mut m).unwrap().is_empty());
    assert_eq!(r.pending_calls(), 1);
    put(&mut m, p + 16, 0);
    r.poll_clients(&mut m).unwrap();
    assert_eq!(r.pending_calls(), 1, "raw retirement requires both fields");
    put(&mut m, p + 24, 0);
    r.poll_clients(&mut m).unwrap();
    assert_eq!(r.pending_calls(), 0);
    assert_eq!(
        r.invoke(18, args(&[CD]), 7, &mut m).unwrap(),
        Action::Return(0)
    );
}

#[test]
fn unsupported_callbacks_and_invalid_late_pointers_do_not_publish_or_mutate_client_memory() {
    let (mut m, mut r) = setup();
    put(&mut m, CD + 36, 0x400000);
    put(&mut m, CD + 20, 0x410000);
    let original = bytes(&m, CD, 40);
    for values in [
        [CD, 1, 0, 0x8000, 4, 0x9000, 4, 0x1000, 0],
        [CD, 1, 0, 0x8000, 4, 0x1f801078, 4, 0, 0],
        [CD, 1, 0, 0x1f801078, 4, 0x9000, 4, 0, 0],
    ] {
        assert!(r.invoke(16, values, 7, &mut m).is_err());
        assert_eq!(bytes(&m, CD, 40), original);
        assert_eq!(r.outbound_pending(), 0);
        assert_eq!(r.pending_calls(), 0);
    }
}

#[test]
fn canceling_waiter_does_not_fake_end_release_packet_or_wake_a_restarted_thread() {
    let (mut m, mut r) = setup();
    let t = token(bind(&mut m, &mut r, 0));
    let end = bind_reply(&m, &r);
    r.cancel_thread(7).unwrap();
    assert!(matches!(r.resume(t, &mut m), Err(Error::UnknownToken(_))));
    assert_eq!(r.pending_calls(), 1);
    assert!(r.references_range(CD, 40));
    complete(&mut r);
    assert!(r.accept_end(&mut m, &end).unwrap().wake_threads.is_empty());
    assert_eq!(r.pending_calls(), 0);
}

#[test]
fn bounded_client_pool_never_reuses_live_packets_or_overwrites_outbound_sources() {
    let (mut m, mut r) = setup();
    for i in 0..32 {
        assert_eq!(
            r.invoke(15, args(&[CD + i * 64, 100 + i, 1]), i + 1, &mut m)
                .unwrap(),
            Action::Return(0)
        );
    }
    let cd = CD + 32 * 64;
    let before = bytes(&m, cd, 40);
    assert_eq!(
        r.invoke(15, args(&[cd, 200, 1]), 99, &mut m).unwrap(),
        Action::Return(u32::MAX)
    );
    assert_eq!(bytes(&m, cd, 40), before);
    assert_eq!(r.outbound_pending(), 32);
    assert_eq!(r.pending_calls(), 32);
}

#[test]
fn transport_and_peer_events_do_not_inject_wake_counts_into_running_handlers_or_loop_waiters() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    server(&mut m, &mut r, S, 100);
    r.accept_call(&mut m, &request(S, 1)).unwrap();
    r.invoke(20, args(&[Q]), 17, &mut m).unwrap();
    let t = token(r.invoke(21, args(&[S]), 17, &mut m).unwrap());
    assert!(
        r.invoke(21, args(&[S]), 18, &mut m).is_err(),
        "one selected request cannot invoke twice"
    );
    assert!(r.set_peer(0x100000, true).unwrap().is_empty());
    bind(&mut m, &mut r, 1);
    let o = r.peek_outbound().unwrap();
    r.submitted(o.token, 1).unwrap();
    assert!(
        r.source_complete(o.token).unwrap().is_empty(),
        "running server handler is not a waiter"
    );
    assert!(matches!(
        r.handler_return(t, 0, &mut m).unwrap(),
        Action::Void
    ));
    let looping = token(r.invoke(22, args(&[Q]), 17, &mut m).unwrap());
    let o = r.peek_outbound().unwrap();
    r.submitted(o.token, 2).unwrap();
    assert!(
        r.source_complete(o.token).unwrap().is_empty(),
        "empty Loop is woken only by real queued calls"
    );
    assert_eq!(
        r.resume(looping, &mut m).unwrap(),
        Action::Wait { token: looping }
    );
}

#[test]
fn peer_readiness_notifies_each_init_wait_token_once_until_resume() {
    let mut m = Memory::new();
    let mut r = Rpc::new();
    r.initialize(&mut m).unwrap();
    let t = token(r.invoke(14, args(&[0]), 9, &mut m).unwrap());
    assert_eq!(r.set_peer(0x100000, true).unwrap(), [9]);
    assert!(r.set_peer(0x100000, true).unwrap().is_empty());
    assert_eq!(r.resume(t, &mut m).unwrap(), Action::Void);
}

#[test]
fn overlapping_queue_or_client_structures_are_rejected_before_clobbering_live_abi() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    let q = bytes(&m, Q, 24);
    assert!(r.invoke(19, args(&[Q + 4, 18]), 1, &mut m).is_err());
    assert_eq!(bytes(&m, Q, 24), q);
    bind(&mut m, &mut r, 1);
    let cd = bytes(&m, CD, 40);
    assert!(r.invoke(15, args(&[CD + 4, 101, 1]), 2, &mut m).is_err());
    assert_eq!(bytes(&m, CD, 40), cd);
}

#[test]
fn direct_guest_edits_of_registered_handler_identity_are_explicit_not_stale_execution() {
    let (mut m, mut r) = setup();
    queue(&mut m, &mut r);
    server(&mut m, &mut r, S, 100);
    put(&mut m, S + 4, 0x1200);
    assert!(matches!(
        r.accept_call(&mut m, &request(S, 1)),
        Err(Error::Unsupported(_))
    ));
    assert_eq!(r.pending_calls(), 0);
    assert_eq!(word(&m, Q + 12), 0);
}
