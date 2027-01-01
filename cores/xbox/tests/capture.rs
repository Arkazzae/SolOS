use xbox::capture::{RAM_BYTES, decode_methods, dump_ram, encode_methods, restore};
use xbox::nv2a::{Method, ObjectBinding, PRAMIN_BASE, PRAMIN_SIZE};

fn method(method: u16, parameter: u32, bound: bool, resolved: Option<u32>) -> Method {
    Method {
        channel: 3,
        subchannel: 5,
        method,
        parameter,
        object: bound.then_some(ObjectBinding {
            handle: 0xa097,
            instance: 0x300,
            class: 0x97,
            context: [0x97, 1, 2, 3],
        }),
        resolved_parameter: resolved,
    }
}

#[test]
fn methods_survive_a_round_trip_with_and_without_their_optional_parts() {
    let methods = vec![
        method(0x0000, 0xa097, true, Some(0x300)),
        method(0x17fc, 5, true, None),
        method(0x0100, 0xdead_beef, false, None),
    ];
    let bytes = encode_methods(&methods);
    assert_eq!(bytes.len(), 3 * 40);
    assert_eq!(decode_methods(&bytes).unwrap(), methods);
    assert!(decode_methods(&bytes[..bytes.len() - 1]).is_err());
}

#[test]
fn restoring_a_capture_gives_back_its_ram_and_instance_memory() {
    let mut ram = vec![0u8; RAM_BYTES];
    ram[0x1234] = 0x56;
    ram[RAM_BYTES - 1] = 0x7f;
    let mut pramin = vec![0u8; PRAMIN_SIZE];
    pramin[0x300..0x304].copy_from_slice(&0xb03du32.to_le_bytes());
    let memory = restore(&ram, &pramin).unwrap();
    assert_eq!(memory.read_physical32(0x1234), Ok(0x56));
    assert_eq!(memory.read_physical32(RAM_BYTES as u32 - 4), Ok(0x7f00_0000));
    assert_eq!(memory.nv2a().unwrap().read32(PRAMIN_BASE + 0x300), Ok(0xb03d));
    // Dumping what was restored reproduces the image.
    assert!(dump_ram(&memory) == ram);
}
