//! Differential tests for transparent strips. Back-face culling forces the
//! regular fragment path. Both triangles face forward and remain visible.

use super::*;
use crate::nv2a::PRAMIN_BASE;
use crate::memory::MemoryError;

const DMA: u32 = 0x400;
const COLOR: u32 = 0x2000;
const DEPTH: u32 = 0x4000;
const TEXTURE: u32 = 0x6000;
const PALETTE: u32 = 0xc000;
type Strip = [[Vec4; 16]; 4];

fn scene(kind: u32) -> (State, Memory, Strip) {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    memory.map_zeroed(0x8000_0000 + COLOR, 0xb000).unwrap();
    let data: Vec<u8> = (0..0xb000).map(|i| (i * 43 + i / 256) as u8).collect();
    memory.write_bytes(0x8000_0000 + COLOR, &data).unwrap();
    for (offset, value) in [(0, 0xb03d), (4, 0xffff), (8, 3)] {
        memory.write32(PRAMIN_BASE + DMA + offset, value).unwrap();
    }
    let mut state = State {
        clip_horizontal: Some((0, 16)), clip_vertical: Some((0, 16)),
        format: Some(0x128), pitch: Some(0x0040_0040), color_offset: COLOR, zeta_offset: DEPTH,
        latch: BTreeMap::from([
            (0x1e94, 6), (0x0358, 0x0101_0101), (0x1e70, 1),
            (0x1b00, TEXTURE), (0x1b04, 0x0771_0022 | kind << 8), (0x1b20, PALETTE | 1),
            (0x1b08, 0x10303), (0x1b0c, 1 << 30), (0x1b14, 0x0202_2000),
            (0x0304, 1), (0x0344, 0x302), (0x0348, 0x303), (0x0350, 0x8006),
            (0x1e60, 1), (0x0ac0, 0x0804_0000), (0x0260, 0x1814_0000),
            (0x1e40, 0xc00), (0x0aa0, 0xc00), (0x0288, 0xc), (0x028c, 0x1c80),
        ]),
        ..State::default()
    };
    for slot in [2, 4, 5] {
        state.dma[slot] = Some(DMA);
    }
    for (i, attr) in [0, 3, 9].into_iter().enumerate() {
        state.program[i] = [0, 1 << 21 | attr << 9 | 0x1b, 2 << 26, 0xf800 | attr << 3 | u32::from(i == 2)];
    }
    let vertices = [(-3., 4.), (11., -2.), (4., 18.), (18., 12.)];
    let strip = std::array::from_fn(|i| {
        let mut a = [[0.0; 4]; 16];
        a[0] = [vertices[i].0, vertices[i].1, 0.0, 1.0];
        a[3] = [0.25, 0.5, (i & 1) as f32, 0.0];
        a[9] = [(i & 1) as f32, (i >> 1) as f32, 0.0, 1.0];
        a
    });
    (state, memory, strip)
}

fn eligible(s: &State, m: &Memory, v: &Strip) -> bool {
    Pipeline::new(s, m).unwrap().transparent_strip(m, 6, &transform(s, v).unwrap())
}

fn reference_path(s: &mut State) {
    s.latch.extend([(0x0308, 1), (0x039c, 0x405), (0x03a0, 0x900)]);
}

fn surface(m: &Memory, base: u32) -> Vec<u32> {
    (0..256).map(|i| m.read_physical32(base + i * 4).unwrap()).collect()
}

#[test]
fn clipped_rotated_strips_preserve_all_four_channels_and_the_reference_count() {
    for kind in [0x19, 0x0b] {
        for factor in [1, 0x303] {
            let (mut s, mut m, v) = scene(kind);
            s.latch.insert(0x0348, factor);
            assert!(eligible(&s, &m, &v));
            let original = surface(&m, COLOR);
            let pixels = draw(&s, &mut m, 6, &v, &mut blit::Device::default()).unwrap();
            assert!(pixels > 0 && pixels < 256);
            assert_eq!(surface(&m, COLOR), original);
            reference_path(&mut s);
            assert!(!eligible(&s, &m, &v));
            let expected = draw(&s, &mut m, 6, &v, &mut blit::Device::default()).unwrap();
            assert_eq!(pixels, expected);
            assert_eq!(surface(&m, COLOR), original);
        }
    }
}

#[test]
fn changed_blend_format_or_tests_require_fragment_processing() {
    let (mut s, mut m, mut v) = scene(0x19);
    for (register, value) in [(0x0348, 0), (0x0344, 1), (0x0350, 0x800a), (0x0358, 1), (0x0260, 0x2014)] {
        let original = s.latch.insert(register, value).unwrap();
        assert!(!eligible(&s, &m, &v));
        s.latch.insert(register, original);
    }
    s.format = Some(0x123); // RGB565
    assert!(!eligible(&s, &m, &v));
    s.format = Some(0x128);
    v[1][3][3] = 1.0 / 255.0;
    assert!(!eligible(&s, &m, &v));
    v[1][3][3] = 0.0;
    s.latch.extend([(0x0300, 1), (0x033c, 0x204), (0x0340, 0)]);
    assert!(!eligible(&s, &m, &v));
    assert_eq!(draw(&s, &mut m, 6, &v, &mut blit::Device::default()).unwrap(), 0);
    s.latch.extend([(0x0300, 0), (0x030c, 1), (0x0354, 0x207), (0x035c, 1)]);
    assert!(!eligible(&s, &m, &v));
    let before = surface(&m, DEPTH);
    draw(&s, &mut m, 6, &v, &mut blit::Device::default()).unwrap();
    assert_ne!(surface(&m, DEPTH), before);
}

#[test]
fn no_texture_palette_or_target_fault_is_hidden() {
    for (base, count) in [(TEXTURE, 4), (PALETTE, 1), (COLOR, 1)] {
        let (mut s, mut m, v) = scene(0x0b);
        m.release_physical_pages(base / 4096, count).unwrap();
        assert!(!eligible(&s, &m, &v));
        let result = draw(&s, &mut m, 6, &v, &mut blit::Device::default());
        assert!(matches!(result, Err(Error::Memory(MemoryError::Unmapped { .. }))));
        reference_path(&mut s);
        assert_eq!(draw(&s, &mut m, 6, &v, &mut blit::Device::default()), result);
    }
}
