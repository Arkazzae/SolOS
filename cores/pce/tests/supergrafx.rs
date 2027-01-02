//! Synthetic HuCards run by the real HuC6280, without external test data.
use pce::{Error, PLAYERS, Pce, Region};

struct Card(Vec<u8>);

impl Card {
    fn new() -> Self {
        Self(vec![0x78, 0xd4, 0xa9, 0xff, 0x53, 1]) // SEI, CSH, map I/O at $0000
    }

    fn finish(mut self) -> Vec<u8> {
        self.0.extend([0x80, 0xfe]); // BRA to itself
        self.0.resize(0x2000, 0xea);
        self.0[0x1ffe..].copy_from_slice(&0xe000u16.to_le_bytes());
        self.0
    }

    fn store(&mut self, addr: u16, value: u8) {
        self.0.extend([0xa9, value, 0x8d, addr as u8, (addr >> 8) as u8]);
    }

    fn st(&mut self, register: u8, value: u16) {
        self.0.extend([3, register, 0x13, value as u8, 0x23, (value >> 8) as u8]);
    }

    fn colour(&mut self, index: u16, value: u16) {
        self.store(0x402, index as u8);
        self.store(0x403, (index >> 8) as u8);
        self.store(0x404, value as u8);
        self.store(0x405, (value >> 8) as u8);
    }
}

fn split_picture() -> Vec<u8> {
    let mut c = Card::new();
    c.0.extend([0xa9, 0xfb, 0x53, 2]); // last work RAM page
    c.store(0x3fff, 0x42);
    c.store(0x801, 0xff); // enable channel 0 direct output
    c.store(0x805, 0xff);
    c.store(0x804, 0xdf);
    c.store(0x806, 0x1f);
    c.colour(0, 7); // blue backdrop
    c.colour(1, 7 << 3); // red
    c.colour(2, 7 << 6); // green
    for (select, row) in [(0, 0x00fe), (1, 0xff00)] {
        c.store(0x0e, select);
        c.st(0, 0);
        c.st(2, 0x40); // first tile at VRAM word $400
        c.st(0, 0x400);
        for _ in 0..8 {
            c.st(2, row);
        }
        c.st(5, 0x80); // background on
    }
    // Both windows select A. The second alone selects B. Outside both,
    // prefer A with B visible through its transparent last column.
    c.store(8, 0x21);
    c.store(9, 0x30);
    c.store(10, 66);
    c.store(12, 70);
    c.finish()
}

#[test]
fn four_work_ram_pages_are_independent_only_on_supergrafx() {
    let mut c = Card::new();
    for i in 1..=4 {
        c.0.extend([0xa9, 0xf7 + i, 0x53, 1 << i]); // TAM
        c.store(u16::from(i) * 0x2000, i);
    }
    let rom = c.finish();
    let mut sgx = Pce::new_sgx(&rom).unwrap();
    assert_eq!(sgx.region(), Region::Japan);
    sgx.run_frame([0; PLAYERS]);
    assert_eq!(sgx.ram().len(), 32768);
    assert_eq!(sgx.ram().iter().step_by(0x2000).copied().collect::<Vec<_>>(), [1, 2, 3, 4]);
    let mut pce = Pce::new(&rom).unwrap();
    pce.run_frame([0; PLAYERS]);
    assert_eq!(pce.ram().len(), 8192);
    assert_eq!(pce.ram()[0], 4);
    assert!(pce.vram_b().is_none());
}

#[test]
fn store_immediates_select_vdc_b_but_regular_writes_still_address_both() {
    let mut c = Card::new();
    c.store(0x2e, 0xff); // mirror of ST target select
    c.st(0, 0x0101);
    c.st(2, 0xabcd);
    for (port, data) in [(0, 0x34), (0x10, 0x56)] {
        c.store(port, 0);
        c.store(port + 2, 0x02);
        c.store(port + 3, 0x01);
        c.store(port, 2);
        c.store(port + 2, data);
        c.store(port + 3, 0x12);
    }
    c.st(2, 0xfedc); // still B, after independent writes through mapped ports
    let mut sgx = Pce::new_sgx(&c.finish()).unwrap();
    sgx.run_frame([0; PLAYERS]);
    assert_eq!(&sgx.vram()[0x101..0x104], &[0, 0x1234, 0]);
    assert_eq!(&sgx.vram_b().unwrap()[0x101..0x104], &[0xabcd, 0x1256, 0xfedc]);
}

#[test]
fn the_vpc_combines_two_coloured_tile_maps_before_palette_lookup() {
    let mut sgx = Pce::new_sgx(&split_picture()).unwrap();
    for _ in 0..2 {
        sgx.run_frame([0; PLAYERS]);
    }
    let (a, b, backdrop) = (0xf800, 0x07e0, 0x001f);
    for line in sgx.frame().chunks(sgx.dimensions().0).take(8) {
        assert_eq!(&line[..9], &[a, a, b, b, b, b, a, b, backdrop]);
    }
    assert_eq!(sgx.frame()[8 * sgx.dimensions().0], backdrop);
}

#[test]
fn each_window_can_override_the_priority_of_one_controllers_sprites() {
    let mut c = Card::new();
    c.colour(1, 7 << 3); // A background red
    c.colour(2, 7 << 6); // B background green
    c.colour(0x101, 7); // A sprite blue
    c.colour(0x111, 0x1ff); // B sprite white
    for (select, tile, sprite) in [(0, 0x00ff, 0x0f00), (1, 0xff00, 0xf000)] {
        c.store(0x0e, select);
        c.st(0, 0);
        c.st(2, 0x40);
        c.st(0, 0x400);
        c.st(2, tile);
        c.st(2, tile);
        c.st(0, 0x800);
        c.st(2, sprite);
        c.st(0, 0x1000);
        for word in [64, 32, 0x40, 0x80 | u16::from(select)] {
            c.st(2, word);
        }
        c.st(0x13, 0x1000); // copy sprite table on blank
        c.st(5, 0xc0);
    }
    c.store(12, 68); // first four dots in window 2
    c.store(8, 0x70); // B sprite wins over A tile
    c.store(9, 0xb0); // B tile wins over A sprite
    let mut sgx = Pce::new_sgx(&c.finish()).unwrap();
    for _ in 0..2 {
        sgx.run_frame([0; PLAYERS]);
    }
    assert_eq!(&sgx.frame()[..4], &[0xffff; 4]);
    assert_eq!(&sgx.frame()[4..8], &[0x07e0; 4]);
    let width = sgx.dimensions().0;
    assert_eq!(&sgx.frame()[width..width + 8], &[0xf800; 8]); // no sprites
}

#[test]
fn a_hucard_handles_vertical_blank_from_vdc_b_via_irq1() {
    let mut c = Card::new();
    c.0.extend([0xa9, 0xf8, 0x53, 2]); // stack and work RAM
    c.store(0x0e, 1);
    c.st(5, 8); // enable vblank IRQ on B
    c.store(0x1402, 0);
    c.0.push(0x58); // CLI
    let mut rom = c.finish();
    // At $E100, read and acknowledge B, store its status, count interrupts, RTI.
    rom[0x100..0x10a].copy_from_slice(&[0xad, 16, 0, 0x8d, 0, 0x20, 0xee, 1, 0x20, 0x40]);
    rom[0x1ff8..0x1ffa].copy_from_slice(&0xe100u16.to_le_bytes());
    let mut sgx = Pce::new_sgx(&rom).unwrap();
    for count in 1..=3 {
        sgx.run_frame([0; PLAYERS]);
        assert_eq!(&sgx.ram()[..2], &[0x20, count]);
    }
}

#[test]
fn resume_preserves_both_controllers_and_refuses_states_from_the_other_model() {
    let rom = split_picture();
    let mut sgx = Pce::new_sgx(&rom).unwrap();
    sgx.run_frame([0; PLAYERS]);
    let state = sgx.save_state();
    assert_eq!(&state[..6], b"SOLSG\x01");
    let mut ordinary = Pce::new(&rom).unwrap();
    let pc = ordinary.save_state();
    assert_eq!(&pc[..6], b"SOLPC\x01");
    assert_eq!(ordinary.load_state(&state), Err(Error::BadState));
    assert!(ordinary.save_state() == pc, "rejected state changed PC Engine");
    assert_eq!(sgx.load_state(&pc), Err(Error::BadState));
    assert_eq!(sgx.load_state(&state[..state.len() - 1]), Err(Error::BadState));
    assert!(sgx.save_state() == state, "rejected state changed SuperGrafx");
    let mut other = rom.clone();
    other[0x1800] ^= 1;
    assert_eq!(Pce::new_sgx(&other).unwrap().load_state(&state), Err(Error::OtherGame));
    let mut resumed = Pce::new_sgx(&rom).unwrap();
    resumed.load_state(&state).unwrap();
    assert!(resumed.save_state() == state, "state changed on load");
    assert_eq!(resumed.ram()[0x7fff], 0x42);
    for buttons in [pce::RUN, 0, pce::LEFT] {
        sgx.run_frame([buttons; PLAYERS]);
        resumed.run_frame([buttons; PLAYERS]);
        assert!(resumed.frame() == sgx.frame(), "video diverged after resume");
        assert!(resumed.audio().iter().any(|&sample| sample != 0));
        assert!(resumed.audio() == sgx.audio(), "audio diverged after resume");
        assert!(resumed.save_state() == sgx.save_state(), "machine state diverged after resume");
    }
    resumed.reset();
    assert_eq!(resumed.ram().len(), 32768);
    assert_eq!(resumed.ram()[0x7fff], 0);
    assert!(resumed.vram_b().unwrap().iter().all(|&word| word == 0));
    resumed.run_frame([0; PLAYERS]);
    assert_eq!(resumed.vram_b().unwrap()[0x400], 0xff00);
}
