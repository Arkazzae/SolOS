use ps2::sif_rpc::{self as wire, *};

fn packet(command: u32) -> [u8; 64] {
    let mut bytes = [0xa5; 64];
    let words = [
        64,
        0,
        command,
        0x8070_6050,
        0x0007_0005,
        0x2010_1000,
        0xf123_4567,
        0x3020_2000,
        0x8000_0001,
        0x1122_3344,
        0x4030_3000,
        0x5566_7788,
        0x99aa_bbcc,
        0x0001_2000,
    ];
    for (i, word) in words.into_iter().enumerate() {
        bytes[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        .collect()
}

#[test]
fn header_uses_low_byte_packet_size_and_upper_24_bit_data_size() {
    let bytes = [
        0x14, 0x56, 0x34, 0x12, 0x44, 0x33, 0x22, 0x11, 2, 0, 0, 0x80, 0xfe, 0xdc, 0xba, 0x98,
        0x78, 0x56, 0x34, 0x12, 0xff, 0xff, 0xff, 0xff,
    ];
    let header = CommandHeader::decode(&bytes).unwrap();
    assert_eq!(
        header,
        CommandHeader {
            packet_size: 20,
            data_size: 0x12_3456,
            destination: 0x1122_3344,
            command: CMD_INIT,
            option: 0x98ba_dcfe,
        }
    );
    // INIT opt=0 has a 20-byte command, with transport padding outside psize.
    assert_eq!(CommandHeader::decode(&bytes[..20]).unwrap(), header);
}

#[test]
fn command_sizes_accept_boundaries_without_imposing_dma_alignment() {
    for size in [16, 17, 20, 24, 64, 104, 112] {
        let mut bytes = [0; 128];
        bytes[0] = size;
        assert_eq!(CommandHeader::decode(&bytes).unwrap().packet_size, size);
    }
    for size in (0u8..16).chain(113..=255) {
        let mut bytes = [0; 256];
        bytes[0] = size;
        assert_eq!(
            CommandHeader::decode(&bytes),
            Err(WireError::InvalidPacketSize { size })
        );
    }
    let mut bytes = [0; 112];
    bytes[0] = 112;
    for length in 0..112 {
        assert!(matches!(
            CommandHeader::decode(&bytes[..length]),
            Err(WireError::Truncated { .. })
        ));
    }
}

#[test]
fn encoding_preserves_body_and_padding_and_is_atomic_on_errors() {
    let header = CommandHeader {
        packet_size: 20,
        data_size: 0xff_ffff,
        destination: 0x89ab_cdef,
        command: CMD_CHANGE_SADDR,
        option: 0x1122_3344,
    };
    let mut bytes = [0x5a; 32];
    header.encode_into(&mut bytes).unwrap();
    assert_eq!(
        &bytes[..16],
        &[
            20, 255, 255, 255, 0xef, 0xcd, 0xab, 0x89, 0, 0, 0, 0x80, 0x44, 0x33, 0x22, 0x11
        ]
    );
    assert_eq!(&bytes[16..], &[0x5a; 16]);
    for bad in [
        CommandHeader {
            packet_size: 15,
            ..header
        },
        CommandHeader {
            packet_size: 113,
            ..header
        },
        CommandHeader {
            data_size: 0x0100_0000,
            ..header
        },
    ] {
        let before = bytes;
        assert!(bad.encode_into(&mut bytes).is_err());
        assert_eq!(bytes, before);
    }
    for size in 0..20 {
        let before = bytes;
        assert!(header.encode_into(&mut bytes[..size]).is_err());
        assert_eq!(bytes, before);
    }
}

#[test]
fn bind_and_call_decode_32_bit_guest_addresses_and_opaque_pool_fields() {
    let bind = RpcBind::decode(&packet(CMD_RPC_BIND)).unwrap();
    assert_eq!(bind.header.rec_id, 0x0007_0005);
    assert_eq!(bind.header.pkt_addr, 0x2010_1000);
    assert_eq!(bind.header.rpc_id, 0xf123_4567);
    assert_eq!(bind.header.command.option, 0x8070_6050);
    assert_eq!(bind.client, 0x3020_2000);
    assert_eq!(bind.server_id, 0x8000_0001);
    let call = RpcCall::decode(&packet(CMD_RPC_CALL)).unwrap();
    assert_eq!(call.client, bind.client);
    assert_eq!(call.function, 0x8000_0001);
    assert_eq!(call.send_size, 0x1122_3344);
    assert_eq!(call.receive_buffer, 0x4030_3000);
    assert_eq!(call.receive_size, 0x5566_7788);
    assert_eq!(call.response_mode, 0x99aa_bbcc);
    assert_eq!(call.server, 0x0001_2000);
    // An IOP caller uses alloc bit2, while EE uses alloc bit1. Both are opaque.
    let mut bytes = packet(CMD_RPC_BIND);
    bytes[16] = 6;
    assert_eq!(RpcBind::decode(&bytes).unwrap().header.rec_id, 0x0007_0006);
}

#[test]
fn rdata_decodes_byte_ranges_but_does_not_authorize_memory_access() {
    let mut bytes = packet(CMD_RPC_RDATA);
    for (at, value) in [(32, u32::MAX), (36, 0), (40, 0)] {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    let other = RpcOther::decode(&bytes).unwrap();
    assert_eq!(other.receive_data, 0x3020_2000);
    assert_eq!(other.source, u32::MAX);
    assert_eq!(other.destination, 0);
    assert_eq!(other.size, 0);
    // Parsing is wire-only. Range checking and mapping belong to transport;
    // even a wrapping/nonmapped request cannot cause a host dereference here.
    bytes[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(RpcOther::decode(&bytes).unwrap().size, u32::MAX);
}

#[test]
fn each_rpc_decoder_rejects_other_command_types_and_non_64_byte_packets() {
    for command in [CMD_RPC_END, CMD_INIT, 9, u32::MAX] {
        let bytes = packet(command);
        assert!(matches!(
            RpcBind::decode(&bytes),
            Err(WireError::WrongCommand { .. })
        ));
        assert!(matches!(
            RpcCall::decode(&bytes),
            Err(WireError::WrongCommand { .. })
        ));
        assert!(matches!(
            RpcOther::decode(&bytes),
            Err(WireError::WrongCommand { .. })
        ));
    }
    for (command, decode) in [(CMD_RPC_BIND, RpcBind::decode as fn(&[u8]) -> Result<_, _>)] {
        for size in [16u8, 20, 63, 65, 112] {
            let mut bytes = [0; 112];
            bytes[..64].copy_from_slice(&packet(command));
            bytes[0] = size;
            assert_eq!(
                decode(&bytes),
                Err(WireError::InvalidRpcPacketSize { size })
            );
        }
    }
}

#[test]
fn every_truncated_rpc_packet_is_rejected_without_reading_out_of_bounds() {
    for command in [CMD_RPC_BIND, CMD_RPC_CALL, CMD_RPC_RDATA] {
        let bytes = packet(command);
        for length in 0..64 {
            let b = &bytes[..length];
            assert!(match command {
                CMD_RPC_BIND => matches!(RpcBind::decode(b), Err(WireError::Truncated { .. })),
                CMD_RPC_CALL => matches!(RpcCall::decode(b), Err(WireError::Truncated { .. })),
                _ => matches!(RpcOther::decode(b), Err(WireError::Truncated { .. })),
            });
        }
    }
    // Nonzero, unrelated DMA tail padding does not alter command fields.
    let mut padded = [0xff; 128];
    padded[..64].copy_from_slice(&packet(CMD_RPC_CALL));
    assert_eq!(RpcCall::decode(&padded), RpcCall::decode(&padded[..64]));
}

#[test]
fn bind_end_has_exact_sdk_field_order_and_an_actual_server_description() {
    let request = RpcBind::decode(&packet(CMD_RPC_BIND)).unwrap();
    let bytes = wire::bind_end(&request, 0x1230, 0x2000, 0x3000);
    assert_eq!(
        words(&bytes),
        vec![
            64,
            0,
            CMD_RPC_END,
            0,
            0x0007_0005,
            0x2010_1000,
            0xf123_4567,
            0x3020_2000,
            CMD_RPC_BIND,
            0x1230,
            0x2000,
            0x3000,
            0,
            0,
            0,
            0
        ]
    );
    assert_eq!(CommandHeader::decode(&bytes).unwrap().data_size, 0);
}

#[test]
fn missing_bind_server_always_advertises_null_buffers() {
    let request = RpcBind::decode(&packet(CMD_RPC_BIND)).unwrap();
    let bytes = wire::bind_end(&request, 0, u32::MAX, 0x1234);
    assert_eq!(&bytes[36..], &[0; 28]);
    assert_eq!(words(&bytes)[8], CMD_RPC_BIND);
    assert_eq!(words(&bytes)[7], request.client);
}

#[test]
fn call_and_rdata_end_keep_request_identity_and_distinct_subtype() {
    let call = RpcCall::decode(&packet(CMD_RPC_CALL)).unwrap();
    assert_eq!(
        words(&wire::call_end(&call)),
        vec![
            64,
            0,
            CMD_RPC_END,
            0,
            0x0007_0005,
            0x2010_1000,
            0xf123_4567,
            0x3020_2000,
            CMD_RPC_CALL,
            0,
            0,
            0,
            0,
            0,
            0,
            0
        ]
    );
    let other = RpcOther::decode(&packet(CMD_RPC_RDATA)).unwrap();
    let bytes = wire::other_end(&other);
    assert_eq!(words(&bytes)[7], other.receive_data);
    assert_eq!(words(&bytes)[8], CMD_RPC_RDATA);
    assert_eq!(&bytes[36..], &[0; 28]);
}

#[test]
fn no_callback_completion_clears_both_rpc_poll_fields_without_mutating_request() {
    let request = RpcCall::decode(&packet(CMD_RPC_CALL)).unwrap();
    let before = request;
    let complete = wire::completion(&request);
    assert_eq!(request, before);
    assert_eq!(words(&complete)[4], 0);
    assert_eq!(words(&complete)[6], 0);
    assert_eq!(words(&complete)[5], request.header.pkt_addr);
    assert_eq!(words(&complete)[7], request.client);
    assert_eq!(words(&complete)[8], CMD_RPC_CALL);
    assert_eq!(&complete[36..], &[0; 28]);
}
