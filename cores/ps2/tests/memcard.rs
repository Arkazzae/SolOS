//! Memory card behaviour: ECC against published known answers, the formatted
//! image MCMAN mounts, and the wire commands through SIO2 PIO as MCMAN drives
//! them (aim, chunk, erase, terminator, probe).
use ps2::{
    Memory,
    iop::Bus,
    iop_sio2::BASE as SIO2,
    mc::{CARD_BYTES, PAGE_ROW_BYTES, PAGES, ecc_of_block, formatted_image},
};
const CTRL: u32 = SIO2 + 0x68;
const STAT6C: u32 = SIO2 + 0x6c;
fn read(m: &mut Memory, a: u32) -> u32 {
    Bus::read32(m, a).unwrap()
}
fn xor(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |acc, &byte| acc ^ byte)
}
/// One equal-length PIO exchange on a SEND3 port field, as sio2man's SDK
/// profile issues it. Returns the reply and the 0x6C status word.
fn exchange(m: &mut Memory, port_field: u32, request: &[u8]) -> (Vec<u8>, u32) {
    Bus::write32(m, CTRL, 0x3bc).unwrap();
    let length = request.len() as u32;
    Bus::write32(m, SIO2, (length << 8) | (length << 18) | 0x40 | port_field).unwrap();
    Bus::write32(m, SIO2 + 4, 0).unwrap();
    for &byte in request {
        Bus::write8(m, SIO2 + 0x60, byte).unwrap();
    }
    let started = read(m, CTRL) | 1;
    Bus::write32(m, CTRL, started).unwrap();
    for _ in 0..400 {
        m.advance(1);
        assert_eq!(m.device_error, None);
        if read(m, SIO2 + 0x80) & 1 != 0 {
            break;
        }
    }
    let status = read(m, STAT6C);
    Bus::write32(m, SIO2 + 0x80, 1).unwrap();
    let reply = (0..request.len())
        .map(|_| (read(m, SIO2 + 0x64) & 0xff) as u8)
        .collect();
    (reply, status)
}
fn card_command(command: u8, total: usize, extra: &[u8]) -> Vec<u8> {
    let mut request = vec![0x81, command];
    request.extend(extra);
    request.resize(total, 0);
    request
}
fn plugged() -> Memory {
    let mut m = Memory::new();
    m.iop_hardware.sio2.connect_card(0);
    m
}

#[test]
fn ecc_code_matches_the_published_known_answers() {
    assert_eq!(ecc_of_block(&[0x00; 128]), [0x77, 0x7f, 0x7f]);
    assert_eq!(ecc_of_block(&[0xff; 128]), [0x77, 0x7f, 0x7f]);
    let mut magic = [0u8; 128];
    magic[..35].copy_from_slice(b"Sony PS2 Memory Card Format 1.2.0.0");
    assert_eq!(ecc_of_block(&magic), [0x22, 0x74, 0x74]);
    let mut single = [0u8; 128];
    single[0] = 0x01;
    assert_eq!(ecc_of_block(&single), [0x70, 0x00, 0x7f]);
    let formula: Vec<u8> = (0..128u8)
        .map(|i| i.wrapping_mul(167).wrapping_add(13))
        .collect();
    assert_eq!(ecc_of_block(&formula), [0x77, 0x26, 0x26]);
    // Every erased block carries the same checksum, which is what lets a card
    // answer a read of never-written pages with the erased state.
    assert_eq!(ecc_of_block(&[0xff; 128]), ecc_of_block(&[0x00; 128]));
}

#[test]
fn formatted_image_carries_the_superblock_mcman_mounts() {
    let image = formatted_image();
    assert_eq!(image.len(), CARD_BYTES);
    assert_eq!(&image[0..28], b"Sony PS2 Memory Card Format ");
    assert_eq!(&image[28..35], b"1.2.0.0");
    let word = |at: usize| u32::from_le_bytes(image[at..at + 4].try_into().unwrap());
    let half = |at: usize| u16::from_le_bytes(image[at..at + 2].try_into().unwrap());
    assert_eq!((half(0x28), half(0x2a), half(0x2c)), (512, 2, 16));
    assert_eq!(word(0x30), 8192); // clusters
    assert_eq!(word(0x34), 49); // alloc_offset: root directory right behind the FAT
    assert_eq!(word(0x40), 1023); // backup blocks
    assert_eq!(word(0x44), 1022);
    assert_eq!(word(0x50), 16); // ifc_list[0]: the indirect FAT cluster, whose entries number the FAT clusters
    assert_eq!(image[0x150], 0x02); // cardtype PS2
    assert_eq!(image[0x151], 0x2b); // cardflags: the answer the card gives to Get Specs
}

#[test]
fn formatted_image_fat_and_root_are_a_mounted_empty_card() {
    let image = formatted_image();
    let page = |index: usize| &image[index * PAGE_ROW_BYTES..index * PAGE_ROW_BYTES + 512];
    let word_at = |data: &[u8], at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let ifc = page(32); // cluster 16
    assert_eq!((word_at(ifc, 0), word_at(ifc, 4)), (17, 18));
    let fat = page(34); // cluster 17
    assert_eq!(word_at(fat, 0), 0xffff_ffff); // root directory is a chain end
    assert_eq!(word_at(fat, 4), 0x7fff_ffff); // free clusters from there on
    assert_eq!(word_at(fat, 16), 0x7fff_ffff); // and they stay free across the page
    // Entries stop being free right before the backup blocks' area.
    assert_eq!(word_at(page(97), 4 * 62), 0x7fff_ffff); // cluster 8126
    assert_eq!(word_at(page(97), 4 * 63), 0); // 8127 onward: unused
    let root = page(98); // cluster 49: the root directory itself
    assert_eq!(word_at(root, 0), 0x8427); // "." mode with the entry count
    assert_eq!(&root[0x40..0x42], b".\0");
    let edc = xor(&root[..127]);
    assert_eq!(root[0x7f], edc);
    let parent = page(99); // ".." lives in the cluster's second page
    assert_eq!(word_at(parent, 0), 0xa426);
    assert_eq!(&parent[0x40..0x43], b"..\0");
    assert_eq!(xor(&parent[..127]), parent[0x7f]);
    // Pages the formatter never wrote keep the card's erased state.
    assert!(page(2).iter().all(|&byte| byte == 0xff));
    let backup_page = 1022 * 16;
    let row = |index: usize| &image[index * PAGE_ROW_BYTES..(index + 1) * PAGE_ROW_BYTES];
    assert!(row(backup_page).iter().all(|&byte| byte == 0xff));
    assert_eq!(row(backup_page)[PAGE_ROW_BYTES - 1], 0xff);
}

#[test]
fn written_pages_carry_their_ecc_and_erased_pages_the_erased_marker() {
    let image = formatted_image();
    let row = |index: usize| &image[index * PAGE_ROW_BYTES..(index + 1) * PAGE_ROW_BYTES];
    assert_eq!(
        &row(0)[512..515],
        ecc_of_block(&row(0)[..128]),
        "superblock page stores the ECC of its first block"
    );
    assert_eq!(row(0)[527], 0x00, "a written page is not erased");
    assert_eq!(row(2)[527], 0xff, "an untouched page reads as erased");
}

#[test]
fn an_empty_slot_answers_dead_air_and_reports_missing() {
    let mut m = Memory::new();
    let (reply, status) = exchange(&mut m, 2, &[0x81, 0x11, 0, 0, 0, 0]);
    assert_eq!(reply, vec![0xff; 6]);
    assert_eq!(status, 0x1d100, "port seen, descriptor 0 missing");
}

#[test]
fn a_plugged_card_clears_the_device_scan_mcmans_mcman_probe_needs() {
    let mut m = plugged();
    let (reply, status) = exchange(&mut m, 2, &card_command(0x11, 12, &[]));
    assert_eq!(
        (status & 0xf000) >> 12,
        1,
        "MCMAN's (stat6c & 0xF000) == 0x1000"
    );
    assert_eq!(&reply[..10], &[0x00; 10]);
    assert_eq!(&reply[10..], &[0x2b, 0x55]);
    let snapshot = m.iop_hardware.sio2.snapshot();
    assert_eq!(snapshot.card_connected, [true, false]);
    assert_eq!(snapshot.card_commands, [1, 0]);
    assert_eq!(snapshot.card_last_command, [0x11, 0]);
}

#[test]
fn card_traffic_on_port_field_two_never_touches_the_pad_descriptor_path() {
    let mut m = plugged();
    m.iop_hardware.sio2.connect_pad(0);
    let (reply, status) = exchange(&mut m, 2, &card_command(0x11, 5, &[]));
    assert_eq!(&reply[3..], &[0x2b, 0x55]);
    assert_eq!((status & 0xf000) >> 12, 1);
    // A pad query on port field 0 still answers as a pad; the card is only
    // behind fields 2/3.
    Bus::write32(&mut m, CTRL, 0x3bc).unwrap();
    Bus::write32(&mut m, SIO2, (3 << 8) | (3 << 18) | 0x40).unwrap();
    Bus::write32(&mut m, SIO2 + 4, 0).unwrap();
    for byte in [0x01u8, 0x42, 0x00] {
        Bus::write8(&mut m, SIO2 + 0x60, byte).unwrap();
    }
    let started = read(&mut m, CTRL) | 1;
    Bus::write32(&mut m, CTRL, started).unwrap();
    for _ in 0..16 {
        m.advance(1);
        assert_eq!(m.device_error, None);
        if read(&mut m, SIO2 + 0x80) & 1 != 0 {
            break;
        }
    }
    let reply: Vec<u8> = (0..3)
        .map(|_| (read(&mut m, SIO2 + 0x64) & 0xff) as u8)
        .collect();
    assert_eq!(reply, vec![0xff, 0x73, 0x5a], "analog pad identification");
}

#[test]
fn get_specs_answers_the_8_mib_geometry_with_a_live_checksum() {
    let mut m = plugged();
    let (reply, _) = exchange(&mut m, 2, &card_command(0x26, 13, &[]));
    assert_eq!(reply[2], 0x2b, "the framing byte doubles as the flags byte");
    assert_eq!(
        &reply[3..11],
        &[0x00, 0x02, 0x10, 0x00, 0x00, 0x40, 0x00, 0x00]
    );
    assert_eq!(
        reply[11],
        xor(&reply[3..11]),
        "byte-XOR checksum of the sizes"
    );
    assert_eq!(reply[12], 0x55);
}

#[test]
fn the_probe_sets_a_terminator_every_later_answer_ends_with() {
    let mut m = plugged();
    let (reply, _) = exchange(&mut m, 2, &card_command(0x27, 5, &[0x5a]));
    assert_eq!(&reply[3..], &[0x2b, 0x5a]);
    let (reply, _) = exchange(&mut m, 2, &card_command(0x11, 12, &[]));
    assert_eq!(
        &reply[10..],
        &[0x2b, 0x5a],
        "the stored terminator ends the probe too"
    );
}

#[test]
fn reading_the_aimed_page_streams_data_then_edc_then_terminator() {
    let mut m = plugged();
    let (reply, _) = exchange(
        &mut m,
        2,
        &card_command(0x21, 10, &[0x00, 0x00, 0x00, 0x00]),
    );
    assert_eq!(&reply[8..], &[0x2b, 0x55], "the aim acknowledges");
    // The descriptor MCMAN sends is 134 bytes: the commands, the length, 128 of data, the EDC and
    // the terminator. The card's 0x2B comes after the length byte's answer, fourth, and the data
    // where MCMAN's `p[0x94 + ...]` reads it, at the fifth byte.
    let mut request = vec![0x81, 0x43, 128];
    request.resize(134, 0);
    let (reply, _) = exchange(&mut m, 2, &request);
    assert_eq!(reply.len(), 134);
    assert_eq!(&reply[..4], &[0x00, 0x00, 0x00, 0x2b]);
    assert_eq!(&reply[4..32], b"Sony PS2 Memory Card Format ");
    assert_eq!(reply[132], xor(&reply[4..132]), "the chunk's EDC");
    assert_eq!(reply[133], 0x55, "and the terminator, last");
}

#[test]
fn a_written_chunk_round_trips_and_the_aimed_erase_clears_only_its_block() {
    let mut m = plugged();
    let pattern: Vec<u8> = (0..16u8).map(|i| i.wrapping_mul(0x9c) ^ 0x3d).collect();
    let mut aim = vec![0x81, 0x22, 5, 0x00, 0x00, 0x00];
    aim.resize(10, 0);
    exchange(&mut m, 2, &aim);
    let mut write = vec![0x81, 0x42, 16];
    write.extend(&pattern);
    write.resize(22, 0);
    let (reply, _) = exchange(&mut m, 2, &write);
    assert_eq!(&reply[..4], &[0x00, 0x00, 0x00, 0x2b]);
    assert_eq!(reply[20], xor(&pattern));
    assert_eq!(reply[21], 0x55);
    let mut aim = vec![0x81, 0x21, 5, 0x00, 0x00, 0x00];
    aim.resize(10, 0);
    exchange(&mut m, 2, &aim);
    let mut request = vec![0x81, 0x43, 16];
    request.resize(22, 0);
    let (reply, _) = exchange(&mut m, 2, &request);
    assert_eq!(&reply[4..20], &pattern[..]);
    let card = &m.iop_hardware.sio2.cards()[0];
    assert_eq!(card.bytes_written(), 16);
    assert_eq!(card.page(5).unwrap()[..16], pattern[..]);
    assert_eq!(card.page(0).unwrap()[..4], *b"Sony");
    // Erase the block around page 20, not block 0: the superblock stays.
    let mut aim = vec![0x81, 0x23, 20, 0x00, 0x00, 0x00];
    aim.resize(10, 0);
    exchange(&mut m, 2, &aim);
    let (reply, _) = exchange(&mut m, 2, &card_command(0x82, 8, &[]));
    assert_eq!(&reply[6..], &[0x2b, 0x55]);
    let card = &m.iop_hardware.sio2.cards()[0];
    assert_eq!(card.blocks_erased(), 1);
    assert!(card.page(20).unwrap().iter().all(|&byte| byte == 0xff));
    assert_eq!(
        card.page(5).unwrap()[..16],
        pattern[..],
        "block 0 was not touched"
    );
    assert_eq!(
        card.page(0).unwrap()[..4],
        *b"Sony",
        "and neither was the superblock"
    );
    assert_eq!(card.page(34).unwrap()[7], 0x7f, "the FAT block still lives");
}

#[test]
fn ps1_and_unknown_commands_stay_dead_air_on_a_present_card() {
    let mut m = plugged();
    for command in [0x52u8, 0x53, 0x57, 0x58, 0x7d, 0xff] {
        let (reply, _) = exchange(&mut m, 2, &card_command(command, 5, &[]));
        assert_eq!(
            reply,
            vec![0xff; 5],
            "command {command:#04x} must not answer"
        );
    }
    let snapshot = m.iop_hardware.sio2.snapshot();
    assert_eq!(snapshot.card_last_command, [0xff, 0]);
    assert_eq!(snapshot.card_unknown_commands, [6, 0]);
}

#[test]
fn a_saved_image_plugs_back_in_and_the_card_serves_what_the_game_wrote() {
    let mut m = plugged();
    let pattern: Vec<u8> = (0..16u8).map(|i| i ^ 0xa5).collect();
    let mut aim = vec![0x81, 0x22, 20, 0x00, 0x00, 0x00];
    aim.resize(10, 0);
    exchange(&mut m, 2, &aim);
    let mut write = vec![0x81, 0x42, 16];
    write.extend(&pattern);
    write.resize(22, 0);
    exchange(&mut m, 2, &write);
    let saved = m
        .iop_hardware
        .sio2
        .card(0)
        .unwrap()
        .image()
        .unwrap()
        .to_vec();
    assert_eq!(saved.len(), CARD_BYTES);
    assert_eq!(
        &saved[20 * PAGE_ROW_BYTES..20 * PAGE_ROW_BYTES + 16],
        &pattern[..],
        "the file bytes are the rows the card just took"
    );
    // A second console plugs the file back in and answers from those bytes.
    let mut m = Memory::new();
    assert!(m.iop_hardware.sio2.connect_card_image(0, saved));
    let mut aim = vec![0x81, 0x21, 20, 0x00, 0x00, 0x00];
    aim.resize(10, 0);
    exchange(&mut m, 2, &aim);
    let mut request = vec![0x81, 0x43, 16];
    request.resize(22, 0);
    let (reply, _) = exchange(&mut m, 2, &request);
    assert_eq!(&reply[4..20], &pattern[..]);
    assert_eq!(
        m.iop_hardware.sio2.card(0).unwrap().page(0).unwrap()[..4],
        *b"Sony",
        "the image's superblock came along"
    );
}

#[test]
fn an_image_of_the_wrong_size_is_refused_and_the_slot_stays_as_it_was() {
    let mut m = Memory::new();
    assert!(
        !m.iop_hardware
            .sio2
            .connect_card_image(0, vec![0u8; CARD_BYTES - 1])
    );
    assert!(
        !m.iop_hardware
            .sio2
            .connect_card_image(2, vec![0u8; CARD_BYTES]),
        "there is no third port to plug into"
    );
    let snapshot = m.iop_hardware.sio2.snapshot();
    assert_eq!(snapshot.card_connected, [false, false]);
    assert!(m.iop_hardware.sio2.card(0).unwrap().image().is_none());
    let (reply, _) = exchange(&mut m, 2, &card_command(0x11, 5, &[]));
    assert_eq!(reply, vec![0xff; 5], "an empty slot stays dead air");
}

#[test]
fn the_authentication_step_answers_in_the_ready_frame_and_counts_itself() {
    let mut m = plugged();
    let (reply, status) = exchange(&mut m, 2, &card_command(0xf3, 5, &[]));
    assert_eq!(reply, [0x00, 0x00, 0x00, 0x2b, 0x55]);
    assert_eq!((status & 0xf000) >> 12, 1);
    // MCMAN keeps its own terminator between commands; the F3 step puts the
    // card back into the frame the next command expects.
    exchange(&mut m, 2, &card_command(0x27, 5, &[0x69]));
    let (reply, _) = exchange(&mut m, 2, &card_command(0xf3, 5, &[]));
    assert_eq!(reply[4], 0x55, "F3 resets the frame to ready");
    let snapshot = m.iop_hardware.sio2.snapshot();
    assert_eq!(snapshot.card_auth_commands, [2, 0]);
    assert_eq!(snapshot.card_unknown_commands, [0, 0]);
}

#[test]
fn port_field_three_drives_the_card_of_the_second_port_only() {
    let mut m = Memory::new();
    m.iop_hardware.sio2.connect_card(1);
    let (reply, status) = exchange(&mut m, 2, &card_command(0x11, 5, &[]));
    assert_eq!(reply, vec![0xff; 5], "port 0 has no card");
    assert_eq!((status >> 16) & 1, 1);
    let (reply, status) = exchange(&mut m, 3, &card_command(0x11, 5, &[]));
    assert_eq!(&reply[3..], &[0x2b, 0x55]);
    assert_eq!((status & 0xf000) >> 12, 1);
    assert_eq!(m.iop_hardware.sio2.snapshot().card_connected, [false, true]);
}

#[test]
fn an_unplugged_card_leaves_no_image_and_answers_dead_air_again() {
    let mut m = plugged();
    let (reply, _) = exchange(&mut m, 2, &card_command(0x11, 5, &[]));
    assert_eq!(&reply[3..], &[0x2b, 0x55]);
    m.iop_hardware.sio2.disconnect_card(0);
    let (reply, _) = exchange(&mut m, 2, &card_command(0x11, 5, &[]));
    assert_eq!(reply, vec![0xff; 5]);
    let card = &m.iop_hardware.sio2.cards()[0];
    assert!(!card.is_present());
    assert_eq!(card.page(0), None);
}

#[test]
fn the_card_image_bounds_a_page_number_so_a_buggy_guest_cannot_escape_it() {
    let mut m = plugged();
    let mut aim = vec![0x81, 0x21, 0xff, 0xff, 0xff, 0xff];
    aim.resize(10, 0);
    exchange(&mut m, 2, &aim);
    let mut request = vec![0x81, 0x43, 16];
    request.resize(22, 0);
    let (reply, _) = exchange(&mut m, 2, &request);
    // The aimed page wraps into the image; the card answers, never panics.
    assert_eq!(reply[3], 0x2b);
    assert_eq!(reply[21], 0x55);
    const _: () = assert!(PAGES * PAGE_ROW_BYTES == CARD_BYTES);
}

/// The ECC of a 128-byte block against MCMAN's own `McDataChecksum` (its `mcman_xortable`), on the
/// free FAT entries, a chain end, a ramp and some pseudo-random blocks: vectors computed with the
/// SDK's table.
#[test]
fn the_ecc_of_a_block_is_what_mcmans_data_checksum_computes() {
    const VECTORS: &[(&str, [u8; 3])] = &[
        (
            "7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff7fffffff",
            [119, 127, 127],
        ),
        (
            "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f606162636465666768696a6b6c6d6e6f707172737475767778797a7b7c7d7e7f",
            [119, 127, 127],
        ),
        (
            "a54dca182530bb1d6d132cded6237b2ed91e3f721fcb1971174494d6493c9d5c3460be31201e69fedaa0eee8b9997f5c7c2999fdafe593253cd654af4dfad71427a0aeb3fee9232f8af2211f9ee491c5b10becb5563bfc1e6f93427ecbc8fe2955e5cd8e46dc8ed4b7c2764d2a5a4d767706f85d8690024ad6bda3401be9c8cb",
            [82, 86, 41],
        ),
        (
            "ccc935f6cd1f61226ae15338ae1a34004d33ba0d246ac04c81b1baf23e3bf9eef5f79f2b4934af87f5520b69b94b0d982e85bb55b672a872637acd7466fcb60e0e8ff18463b0e4b2ba29703474f064ac68f700f5b02b3dc666f45bdeaa2ccaedcd2b5157410e4dee4af2b34f430a073447de636c0e806c957ba684d6431fb5ea",
            [82, 44, 83],
        ),
        (
            "e45b8ab1098012070961f37de436ddfdc99d6e75af6547cfb11b42072482dc531c2bc3907c9617eb5e5089e40186baa8a57d119e6fb65d00abc32af38e667f022e872d49cc15c90b999b772b4fc7a6fd4c914a16db4708752b0f1544b835c0e719097dfa8701e9232f21f2812687786976ebfcc327f5931765274ba9829b4406",
            [37, 93, 34],
        ),
    ];
    for (hex, expected) in VECTORS {
        let data: Vec<u8> = (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap())
            .collect();
        assert_eq!(data.len(), 128);
        assert_eq!(ps2::mc::ecc_of_block(&data), *expected, "{hex}");
    }
}

/// MCMAN finds the FAT through the superblock's indirect FAT list: `ifc_list[0]` names the cluster
/// whose entries are the numbers of the FAT's clusters. (It named the first FAT cluster itself, so
/// MCMAN read that cluster's first entry, a chain end, as a FAT cluster number, tried to read
/// cluster -1 and counted no free space on a card that is empty.)
#[test]
fn the_superblocks_indirect_fat_cluster_lists_the_fat_clusters() {
    use ps2::mc::{PAGE_DATA_BYTES, PAGE_ROW_BYTES, formatted_image};
    let image = formatted_image();
    let word = |cluster: usize, index: usize| {
        // A cluster is two pages; the page rows carry their spare bytes after the data.
        let page = cluster * 2 + index * 4 / PAGE_DATA_BYTES;
        let at = page * PAGE_ROW_BYTES + index * 4 % PAGE_DATA_BYTES;
        u32::from_le_bytes(image[at..at + 4].try_into().unwrap())
    };
    let ifc = word(0, 0x50 / 4) as usize;
    assert_eq!(ifc, 16);
    // The FAT's 32 clusters follow the indirect cluster, one after the other.
    for index in 0..32 {
        assert_eq!(word(ifc, index), 17 + index as u32);
    }
    assert_eq!(word(ifc, 32), 0, "and no more");
    // Their first entry is the root directory's chain end, the next ones free.
    assert_eq!(word(17, 0), 0xffff_ffff);
    assert_eq!(word(17, 1), 0x7fff_ffff);
}
