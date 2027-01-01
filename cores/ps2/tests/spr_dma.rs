//! The scratchpad DMA channels in chain and interleave mode (fromSPR 8, toSPR 9), checked against
//! the behaviour ps2tek and PCSX2's SPR.cpp describe, with original fixtures.
use ps2::Memory;

const FROM: u32 = 0x1000_d000;
const TO: u32 = 0x1000_d400;
const CONTROL: u32 = 0x1000_e000;
const STATUS: u32 = 0x1000_e010;
const SQWC: u32 = 0x1000_e020;
const SPR: u32 = 0x7000_0000;

fn quad(n: u32) -> u128 {
    (0..4).fold(0, |v, i| v | u128::from(n * 0x1111 + i) << (i * 32))
}
fn tag(count: u16, id: u8, address: u32, irq: bool) -> u128 {
    u128::from(count)
        | u128::from(id) << 28
        | u128::from(irq) << 31
        | u128::from(address) << 32
        // Words 2 and 3 are what TTE copies along; they mean nothing to the channel.
        | 0xdead_beef_u128 << 64
}
fn machine() -> Memory {
    let mut memory = Memory::new();
    memory.write_u32(CONTROL, 1).unwrap();
    memory
}
fn put(memory: &mut Memory, address: u32, quads: &[u128]) {
    for (i, &q) in quads.iter().enumerate() {
        memory.write_u128(address + i as u32 * 16, q).unwrap();
    }
}
fn spr(memory: &Memory, offset: u32) -> u128 {
    memory.read_u128(SPR + offset).unwrap()
}
fn done(memory: &Memory, channel: u32, stat_bit: u32) {
    assert_eq!(memory.read_u32(channel).unwrap() & 0x100, 0, "STR cleared");
    assert_eq!(memory.read_u32(channel + 0x20).unwrap(), 0, "QWC left");
    assert_eq!(memory.hardware.dma_stat & (1 << stat_bit), 1 << stat_bit);
    assert_eq!(memory.device_error, None);
}
/// The source chain: CNT with two quads, REF to a quad elsewhere, END with one more.
fn source_chain(memory: &mut Memory) {
    put(
        memory,
        0x1000,
        &[
            tag(2, 1, 0, false),
            quad(1),
            quad(2),
            tag(1, 3, 0x3000, false),
            tag(1, 7, 0, false),
            quad(5),
        ],
    );
    put(memory, 0x3000, &[quad(4)]);
    memory.write_u32(TO + 0x30, 0x1000).unwrap(); // TADR
    memory.write_u32(TO + 0x80, 0x3fe0).unwrap(); // SADR, so the data wraps
}

#[test]
fn to_spr_source_chain_follows_cnt_ref_and_end_and_wraps_the_scratchpad() {
    let mut memory = machine();
    source_chain(&mut memory);
    memory.write_u32(TO, 0x105).unwrap(); // STR, chain, from memory
    done(&memory, TO, 9);
    assert_eq!(spr(&memory, 0x3fe0), quad(1));
    assert_eq!(spr(&memory, 0x3ff0), quad(2));
    assert_eq!(spr(&memory, 0x0000), quad(4));
    assert_eq!(spr(&memory, 0x0010), quad(5));
    // SADR ended after the four quads, wrapped; TADR after the END tag's data.
    assert_eq!(memory.read_u32(TO + 0x80).unwrap(), 0x20);
    assert_eq!(memory.read_u32(TO + 0x30).unwrap(), 0x1060);
}

#[test]
fn to_spr_tte_puts_each_tag_in_front_of_its_data() {
    let mut memory = machine();
    source_chain(&mut memory);
    memory.write_u32(TO + 0x80, 0).unwrap();
    memory.write_u32(TO, 0x145).unwrap(); // with TTE
    done(&memory, TO, 9);
    let tags = [
        tag(2, 1, 0, false),
        tag(1, 3, 0x3000, false),
        tag(1, 7, 0, false),
    ];
    let expected = [
        tags[0],
        quad(1),
        quad(2),
        tags[1],
        quad(4),
        tags[2],
        quad(5),
    ];
    for (i, &q) in expected.iter().enumerate() {
        assert_eq!(spr(&memory, i as u32 * 16), q, "scratchpad quad {i}");
    }
    assert_eq!(memory.read_u32(TO + 0x80).unwrap(), 7 * 16);
}

#[test]
fn to_spr_chain_stops_at_a_tag_with_irq_when_tie_is_set_and_not_otherwise() {
    for tie in [0, 0x80] {
        let mut memory = machine();
        put(
            &mut memory,
            0x1000,
            &[tag(1, 1, 0, true), quad(1), tag(1, 7, 0, false), quad(2)],
        );
        memory.write_u32(TO + 0x30, 0x1000).unwrap();
        memory.write_u32(TO, 0x105 | tie).unwrap();
        done(&memory, TO, 9);
        assert_eq!(spr(&memory, 0), quad(1));
        assert_eq!(spr(&memory, 0x10), if tie != 0 { 0 } else { quad(2) });
    }
}

#[test]
fn to_spr_call_and_ret_run_a_subroutine_through_the_address_stack() {
    let mut memory = machine();
    put(
        &mut memory,
        0x1000,
        &[
            tag(1, 5, 0x2000, false),
            quad(1),
            tag(1, 7, 0, false),
            quad(3),
        ],
    );
    // The subroutine: one quad, then RET to the instruction after the CALL's data.
    put(
        &mut memory,
        0x2000,
        &[tag(1, 1, 0, false), quad(2), tag(0, 6, 0, false)],
    );
    memory.write_u32(TO + 0x30, 0x1000).unwrap();
    memory.write_u32(TO, 0x105).unwrap();
    done(&memory, TO, 9);
    // CALL transfers its own payload (quad 1), the subroutine's quad 2, then END's quad 3.
    assert_eq!(spr(&memory, 0), quad(1));
    assert_eq!(spr(&memory, 0x10), quad(2));
    assert_eq!(spr(&memory, 0x20), quad(3));
}

#[test]
fn to_spr_chain_can_read_its_tags_from_the_scratchpad_itself() {
    let mut memory = machine();
    // TADR bit 31 puts the chain in the scratchpad: tag, a quad, END tag, a quad.
    put(
        &mut memory,
        SPR + 0x100,
        &[tag(1, 1, 0, false), quad(7), tag(1, 7, 0, false), quad(8)],
    );
    memory.write_u32(TO + 0x30, 0x8000_0100).unwrap();
    memory.write_u32(TO + 0x80, 0x200).unwrap();
    memory.write_u32(TO, 0x105).unwrap();
    done(&memory, TO, 9);
    assert_eq!(spr(&memory, 0x200), quad(7));
    assert_eq!(spr(&memory, 0x210), quad(8));
}

#[test]
fn from_spr_destination_chain_reads_its_tags_out_of_the_scratchpad_ahead_of_the_data() {
    let mut memory = machine();
    // A CNT tag for two quads to 0x2000, then an END tag for one quad to 0x3000.
    put(
        &mut memory,
        SPR,
        &[
            tag(2, 1, 0x2000, false),
            quad(1),
            quad(2),
            tag(1, 7, 0x3000, false),
            quad(3),
            quad(9), // not part of the chain
        ],
    );
    memory.write_u32(FROM + 0x80, 0).unwrap(); // SADR
    memory.write_u32(FROM, 0x104).unwrap(); // STR, chain
    done(&memory, FROM, 8);
    assert_eq!(memory.read_u128(0x2000).unwrap(), quad(1));
    assert_eq!(memory.read_u128(0x2010).unwrap(), quad(2));
    assert_eq!(memory.read_u128(0x3000).unwrap(), quad(3));
    assert_eq!(memory.read_u128(0x3010).unwrap(), 0);
    assert_eq!(memory.read_u32(FROM + 0x80).unwrap(), 5 * 16);
    // CHCR.TAG keeps the last tag's upper half: its ID, here END.
    assert_eq!(memory.read_u32(FROM).unwrap() >> 28 & 7, 7);
}

#[test]
fn from_spr_chain_refuses_tag_ids_it_does_not_have() {
    let mut memory = machine();
    put(&mut memory, SPR, &[tag(1, 3, 0x2000, false), quad(1)]);
    memory.write_u32(FROM, 0x104).unwrap_err();
}

#[test]
fn interleave_runs_tqwc_quads_and_skips_sqwc_quads_of_main_memory() {
    let mut memory = machine();
    let main: Vec<u128> = (0..9).map(quad).collect();
    put(&mut memory, 0x1000, &main);
    // TQWC 2 in bits 16-23, SQWC 1 in bits 0-7.
    memory.write_u32(SQWC, 2 << 16 | 1).unwrap();
    memory.write_u32(TO + 0x10, 0x1000).unwrap(); // MADR
    memory.write_u32(TO + 0x20, 6).unwrap(); // QWC
    memory.write_u32(TO + 0x80, 0x40).unwrap();
    memory.write_u32(TO, 0x109).unwrap(); // interleave
    done(&memory, TO, 9);
    for (i, source) in [0usize, 1, 3, 4, 6, 7].into_iter().enumerate() {
        assert_eq!(spr(&memory, 0x40 + i as u32 * 16), main[source], "quad {i}");
    }
    // And back out the same way, fromSPR skipping on the memory side.
    memory.write_u32(FROM + 0x10, 0x5000).unwrap();
    memory.write_u32(FROM + 0x20, 6).unwrap();
    memory.write_u32(FROM + 0x80, 0x40).unwrap();
    memory.write_u32(FROM, 0x108).unwrap();
    done(&memory, FROM, 8);
    for (i, target) in [0u32, 1, 3, 4, 6, 7].into_iter().enumerate() {
        assert_eq!(
            memory.read_u128(0x5000 + target * 16).unwrap(),
            spr(&memory, 0x40 + i as u32 * 16)
        );
    }
    assert_eq!(
        memory.read_u128(0x5000 + 2 * 16).unwrap(),
        0,
        "skipped quad untouched"
    );
}

#[test]
fn completion_raises_the_dma_interrupt_only_when_its_mask_is_set() {
    for mask in [0, 1 << 25] {
        let mut memory = machine();
        source_chain(&mut memory);
        memory.write_u32(STATUS, mask).unwrap();
        memory.write_u32(TO, 0x105).unwrap();
        done(&memory, TO, 9);
        assert_eq!(memory.hardware.irq_lines() != 0, mask != 0);
    }
}
