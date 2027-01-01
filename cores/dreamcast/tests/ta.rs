//! The tile accelerator's front end: packets cut from the word stream, the lists they go to, the interrupts at the
//! end of a list, and the two ways in (the FIFO window and Holly's channel 2 DMA).

use dreamcast::cpu::Bus;
use dreamcast::ta::{LIST_DONE, Param, Ta, polygon_sizes};
use dreamcast::Machine;

const POLY: u32 = 4 << 29;
const SPRITE: u32 = 5 << 29;
const VERTEX: u32 = 7 << 29;
const END_OF_STRIP: u32 = 1 << 28;

fn send(ta: &mut Ta, words: &[u32]) -> u32 {
    words.iter().fold(0, |raised, &w| raised | ta.write(w))
}

fn packet(pcw: u32, words: usize) -> Vec<u32> {
    let mut p = vec![0x1111_1111; words];
    p[0] = pcw;
    p
}

#[test]
fn polygon_header_and_vertex_sizes_follow_the_control_word() {
    // (volume, colour type, texture, offset) -> (header words, vertex words)
    let pcw = |volume: u32, col: u32, tex: u32, offset: u32| volume << 6 | col << 4 | tex << 3 | offset << 2;
    assert_eq!(polygon_sizes(pcw(0, 0, 0, 0)), Some((8, 8)));
    assert_eq!(polygon_sizes(pcw(0, 0, 1, 0)), Some((8, 8)), "packed colour, textured");
    assert_eq!(polygon_sizes(pcw(0, 1, 1, 0)), Some((8, 16)), "floating colour, textured: 64-byte vertices");
    assert_eq!(polygon_sizes(pcw(0, 2, 1, 1)), Some((16, 8)), "intensity with an offset colour: 64-byte header");
    assert_eq!(polygon_sizes(pcw(0, 2, 1, 0)), Some((8, 8)));
    assert_eq!(polygon_sizes(pcw(1, 0, 0, 0)), Some((8, 8)), "two volumes, untextured");
    assert_eq!(polygon_sizes(pcw(1, 0, 1, 0)), Some((8, 16)));
    assert_eq!(polygon_sizes(pcw(1, 2, 1, 0)), Some((16, 16)));
    assert_eq!(polygon_sizes(pcw(1, 1, 1, 0)), None, "floating colour has no two-volume form");
    assert_eq!(Param::of(POLY), Param::PolygonHeader);
    assert_eq!(Param::of(0), Param::EndOfList);
    assert_eq!(Param::of(VERTEX), Param::Vertex);
}

#[test]
fn a_strip_fills_its_list_and_the_end_of_list_packet_raises_the_interrupt() {
    let mut ta = Ta::default();
    ta.reset();
    // A translucent (list 2) untextured polygon with packed colour: a 32-byte header and three vertices.
    let header = POLY | 2 << 24 | 2;
    let mut stream = packet(header, 8);
    stream.extend(packet(VERTEX, 8));
    stream.extend(packet(VERTEX, 8));
    stream.extend(packet(VERTEX | END_OF_STRIP, 8));
    assert_eq!(send(&mut ta, &stream), 0, "nothing ends until the end-of-list packet");
    assert_eq!(ta.lists[2].len(), 32);
    assert_eq!(ta.lists[0].len(), 0);
    assert_eq!(send(&mut ta, &packet(0, 8)), LIST_DONE[2]);
    assert_eq!((ta.packets, ta.bad), (5, 0));
}

#[test]
fn big_packets_wait_for_all_their_words() {
    let mut ta = Ta::default();
    ta.reset();
    // Opaque, textured floating colour: a 32-byte header, then 64-byte vertices.
    let header = POLY | 1 << 4 | 1 << 3;
    send(&mut ta, &packet(header, 8));
    let vertex = packet(VERTEX | END_OF_STRIP, 16);
    send(&mut ta, &vertex[..8]);
    assert_eq!(ta.packets, 1, "half a vertex is not a packet");
    send(&mut ta, &vertex[8..]);
    assert_eq!(ta.packets, 2);
    assert_eq!(ta.lists[0].len(), 8 + 16);
    // A 64-byte header (intensity, textured, offset colour) takes two units too.
    let header = POLY | 2 << 4 | 1 << 3 | 1 << 2;
    send(&mut ta, &packet(header, 16));
    assert_eq!(ta.packets, 3);
    // And a sprite header is 32 bytes with 64-byte vertices.
    send(&mut ta, &packet(SPRITE | 4 << 24, 8));
    send(&mut ta, &packet(VERTEX, 16));
    assert_eq!(ta.lists[4].len(), 8 + 16);
    assert_eq!(send(&mut ta, &packet(0, 8)), LIST_DONE[4]);
}

#[test]
fn modifier_volumes_have_short_headers_and_long_vertices() {
    let mut ta = Ta::default();
    ta.reset();
    send(&mut ta, &packet(POLY | 1 << 24, 8));
    send(&mut ta, &packet(VERTEX, 16));
    send(&mut ta, &packet(VERTEX, 16));
    assert_eq!(ta.lists[1].len(), 8 + 32);
    assert_eq!(send(&mut ta, &packet(0, 8)), LIST_DONE[1]);
}

#[test]
fn a_modifier_volume_keeps_its_instruction_its_last_bit_and_its_triangles() {
    let mut ta = Ta::default();
    ta.reset();
    // A header with the "last" bit (bit 6 of the control word) and "inside last polygon" in the ISP word.
    let mut header = packet(POLY | 1 << 24 | 1 << 6, 8);
    header[1] = 1 << 29;
    send(&mut ta, &header);
    let mut triangle = packet(VERTEX, 16);
    for (i, v) in [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0].iter().enumerate() {
        triangle[1 + i] = v.to_bits();
    }
    send(&mut ta, &triangle);
    send(&mut ta, &triangle);
    assert_eq!(ta.volumes[0].len(), 1);
    let v = &ta.volumes[0][0];
    assert_eq!((v.isp >> 29, v.last, v.triangles.len()), (1, true, 2));
    assert_eq!(v.triangles[0], [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]);
    assert!(ta.strips[1].is_empty(), "a volume's triangles are not polygons");
    // The translucent modifier list has its own, and a reset forgets both.
    send(&mut ta, &packet(POLY | 3 << 24, 8));
    assert_eq!(ta.volumes[1].len(), 1);
    ta.reset();
    assert!(ta.volumes[0].is_empty() && ta.volumes[1].is_empty());
}

#[test]
fn a_vertex_with_no_list_is_counted_as_bad_and_a_reset_forgets_everything() {
    let mut ta = Ta::default();
    ta.reset();
    send(&mut ta, &packet(VERTEX, 8));
    assert_eq!(ta.bad, 1);
    send(&mut ta, &packet(POLY, 8));
    assert!(!ta.lists[0].is_empty());
    ta.reset();
    assert!(ta.lists.iter().all(|l| l.is_empty()));
}

#[test]
fn channel_2_dma_feeds_the_ta_and_says_when_it_is_done() {
    let mut m = Machine::new();
    // A list in RAM: one polygon of three vertices, then the end of the list.
    let mut words = packet(POLY | 2, 8);
    words.extend(packet(VERTEX, 8));
    words.extend(packet(VERTEX, 8));
    words.extend(packet(VERTEX | END_OF_STRIP, 8));
    words.extend(packet(0, 8));
    for (i, w) in words.iter().enumerate() {
        m.write32(0x8C10_0000 + 4 * i as u32, *w).unwrap();
    }
    m.write32(0xA05F_8144, 0x8000_0000).unwrap(); // TA_LIST_INIT
    m.write32(0xFF00_0000 + 0xA0_0020, 0x0C10_0000).unwrap(); // SAR2
    m.write32(0xA05F_6800, 0x1000_0000).unwrap(); // destination: the TA
    m.write32(0xA05F_6804, 4 * words.len() as u32).unwrap();
    m.write32(0xA05F_6808, 1).unwrap(); // go
    assert_eq!(m.ch2_dmas, 1);
    assert_eq!(m.ta.lists[0].len(), 32);
    assert_eq!(m.read32(0xA05F_6808).unwrap(), 0, "idle again");
    assert_ne!(m.read32(0xFF00_0000 + 0xA0_002C).unwrap() & 2, 0, "the DMAC's transfer-end flag");
    // The interrupts come a little later.
    assert_eq!(m.holly.istnrm & (1 << 19 | LIST_DONE[0]), 0);
    m.cycles += 100_000;
    m.tick();
    assert_ne!(m.holly.istnrm & (1 << 19), 0, "channel 2 DMA end");
    assert_ne!(m.holly.istnrm & LIST_DONE[0], 0, "the opaque list is done");
}

#[test]
fn a_store_queue_flush_to_the_ta_and_a_render_start_work_too() {
    let mut m = Machine::new();
    m.write32(0xFF00_0038, 4 << 2).unwrap(); // QACR0: area 4
    for (i, w) in packet(0, 8).iter().enumerate() {
        m.write32(0xE000_0000 + 4 * i as u32, *w).unwrap();
    }
    m.pref(0xE000_0000);
    assert_eq!(m.ta.packets, 1);
    m.write32(0xA05F_8014, 0).unwrap(); // STARTRENDER
    assert_eq!(m.renders, 1);
    m.cycles += 50_000;
    m.tick();
    assert_eq!(m.holly.istnrm & 7, 7, "the ISP, TSP and video ends of the render");
}

#[test]
fn texture_memory_has_a_direct_window_into_video_ram() {
    let mut m = Machine::new();
    m.write32(0xB100_0100, 0xCAFE_F00D).unwrap();
    assert_eq!(m.read32(0xA400_0100).unwrap(), 0xCAFE_F00D);
    m.write32(0xB300_0000, 0x1234_5678).unwrap(); // the 32-bit window
    assert_eq!(m.read32(0xA500_0000).unwrap(), 0x1234_5678);
}

#[test]
fn intensity_vertices_scale_the_face_colour_a_long_header_holds() {
    let mut ta = Ta::default();
    ta.reset();
    // Opaque, textured, intensity colour, offset colour, Gouraud: the 64-byte Polygon Type 2. The face colour
    // is in words 8-11 and the offset colour in 12-15; words 4-7 are not colours.
    let pcw = POLY | 2 << 4 | 1 << 3 | 1 << 2 | 1 << 1;
    let mut header = packet(pcw, 16);
    for (i, f) in [1.0f32, 0.8, 0.6, 0.4, 0.5, 0.25, 0.125, 0.0625].iter().enumerate() {
        header[8 + i] = f.to_bits();
    }
    send(&mut ta, &header);
    // A vertex: x, y, z, u, v, base intensity, offset intensity.
    let mut vertex = packet(VERTEX | END_OF_STRIP, 8);
    for (i, f) in [10.0f32, 20.0, 0.5, 0.25, 0.75, 0.5, 1.0].iter().enumerate() {
        vertex[1 + i] = f.to_bits();
    }
    send(&mut ta, &vertex);
    let strip = &ta.strips[0][0];
    let v = strip.vertices[0];
    assert_eq!((v.x, v.y, v.z, v.u, v.v), (10.0, 20.0, 0.5, 0.25, 0.75));
    assert_eq!(v.base, [1.0, 0.4, 0.3, 0.2], "the face colour times the intensity, alpha unscaled");
    assert_eq!(v.offset, [0.5, 0.25, 0.125, 0.0625]);
}
