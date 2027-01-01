//! Whole-machine tests build small, original cartridges in memory. No SDK,
//! BIOS, firmware dump or commercial ROM is needed to run these checks.

use std::{collections::BTreeMap, sync::Arc};

use nds::{Core, Error, FRAME_CYCLES, HEIGHT, Nds, Rom, WIDTH};

const ARM9: u32 = 0x0200_0000;
const ARM7: u32 = 0x0380_0000;
const MAILBOX: u32 = 0x0201_0000;

#[derive(Default)]
struct Arm {
    base: u32,
    words: Vec<u32>,
    labels: BTreeMap<&'static str, usize>,
    branches: Vec<(usize, u32, &'static str)>,
    literals: Vec<(usize, usize, Literal)>,
}
enum Literal {
    Value(u32),
    Label(&'static str),
}
impl Arm {
    fn new(base: u32) -> Self {
        Self {
            base,
            ..Self::default()
        }
    }
    fn emit(&mut self, opcode: u32) {
        self.words.push(opcode);
    }
    fn label(&mut self, name: &'static str) {
        assert!(self.labels.insert(name, self.words.len()).is_none());
    }
    fn constant(&mut self, register: usize, value: u32) {
        self.literal(register, Literal::Value(value));
    }
    fn address(&mut self, register: usize, label: &'static str) {
        self.literal(register, Literal::Label(label));
    }
    fn literal(&mut self, register: usize, value: Literal) {
        self.literals.push((self.words.len(), register, value));
        self.emit(0);
    }
    fn mov(&mut self, register: usize, value: u8) {
        self.emit(0xe3a0_0000 | (register as u32) << 12 | u32::from(value));
    }
    fn load(&mut self, register: usize, base: usize, offset: u32) {
        assert!(offset < 4096);
        self.emit(0xe590_0000 | (base as u32) << 16 | (register as u32) << 12 | offset);
    }
    fn store(&mut self, register: usize, base: usize, offset: u32) {
        assert!(offset < 4096);
        self.emit(0xe580_0000 | (base as u32) << 16 | (register as u32) << 12 | offset);
    }
    fn write32(&mut self, address: u32, value: u32) {
        self.constant(0, address);
        self.constant(1, value);
        self.store(1, 0, 0);
    }
    fn write8(&mut self, address: u32, value: u8) {
        self.constant(0, address);
        self.mov(1, value);
        self.emit(0xe5c0_1000); // strb r1,[r0]
    }
    fn branch(&mut self, condition: u32, label: &'static str) {
        self.branches.push((self.words.len(), condition, label));
        self.emit(0);
    }
    fn halt(&mut self) {
        self.emit(0xef06_0000);
        self.emit(0xeaff_fffe);
    }
    fn finish(mut self) -> Vec<u8> {
        for (at, condition, label) in self.branches {
            let displacement = self.labels[label] as i32 - at as i32 - 2;
            self.words[at] = condition << 28 | 0x0a00_0000 | displacement as u32 & 0x00ff_ffff;
        }
        for (at, register, value) in self.literals {
            let value = match value {
                Literal::Value(value) => value,
                Literal::Label(label) => self.base + self.labels[label] as u32 * 4,
            };
            let displacement = self.words.len() as i32 * 4 - (at as i32 * 4 + 8);
            assert!(displacement.unsigned_abs() < 4096);
            self.words[at] = 0xe51f_0000
                | u32::from(displacement >= 0) << 23
                | (register as u32) << 12
                | displacement.unsigned_abs();
            self.words.push(value);
        }
        self.words.into_iter().flat_map(u32::to_le_bytes).collect()
    }
}

fn cartridge(arm9: Arm, arm7: Arm) -> Vec<u8> {
    let arm9 = arm9.finish();
    let arm7 = arm7.finish();
    let offset9 = 0x200;
    let offset7 = (offset9 + arm9.len() + 0x1ff) & !0x1ff;
    let mut rom = vec![0; offset7 + arm7.len()];
    rom[..12].copy_from_slice(b"SOL NDS TEST");
    rom[12..16].copy_from_slice(b"TSTE");
    rom[16..18].copy_from_slice(b"00");
    for (at, offset, address, binary) in
        [(0x20, offset9, ARM9, &arm9), (0x30, offset7, ARM7, &arm7)]
    {
        for (field, value) in [
            (0, offset as u32),
            (4, address),
            (8, address),
            (12, binary.len() as u32),
        ] {
            rom[at + field..at + field + 4].copy_from_slice(&value.to_le_bytes());
        }
        rom[offset..offset + binary.len()].copy_from_slice(binary);
    }
    rom
}
fn passive(base: u32) -> Arm {
    let mut p = Arm::new(base);
    p.halt();
    p
}
fn peek32(nds: &Nds, core: Core, address: u32) -> u32 {
    u32::from_le_bytes(std::array::from_fn(|i| nds.peek(core, address + i as u32)))
}
fn healthy(nds: &Nds) {
    assert_eq!(
        nds.fault(),
        None,
        "ARM9={:08x?}, ARM7={:08x?}",
        nds.registers(Core::Arm9),
        nds.registers(Core::Arm7)
    );
}

/// Fill bank A with red and bank C with blue using two immediate DMA
/// transfers; display A as raw LCDC and B as an affine direct bitmap.
fn video_program(p: &mut Arm) {
    p.write8(0x0400_0240, 0x80); // A -> LCDC.
    p.write8(0x0400_0242, 0x80); // C -> LCDC while initializing it.
    p.write32(0x0202_0000, 0x801f_801f);
    p.write32(0x0400_00b0, 0x0202_0000);
    p.write32(0x0400_00b4, 0x0680_0000);
    p.write32(0x0400_00b8, 0x8500_6000); // fixed source, words, 24576 words.
    p.write32(0x0202_0000, 0xfc00_fc00);
    p.write32(0x0400_00b0, 0x0202_0000);
    p.write32(0x0400_00b4, 0x0684_0000);
    p.write32(0x0400_00b8, 0x8500_6000);
    p.write8(0x0400_0242, 0x84); // C -> engine B BG.
    p.write32(0x0400_0000, 2 << 16);
    p.write32(0x0400_1000, 1 << 16 | 1 << 11 | 5);
    p.write32(0x0400_100c, 0x4084_0000); // BG3CNT direct-color 256x256 bitmap.
    p.write32(0x0400_1030, 0x100); // BG3 PA=1, PB=0.
    p.write32(0x0400_1034, 0x0100_0000); // PC=0, PD=1.
}

/// The standard game IRQ handler acknowledges IF, records BIOS check bits,
/// and returns through the original trampoline. IntrWait itself must not
/// skip the handler or execute the following instruction prematurely.
fn intrwait_program(p: &mut Arm, core: Core, user: bool) {
    let dtcm = 0x0300_0000;
    let flags = if core == Core::Arm9 {
        dtcm + 0x3ff8
    } else {
        0x0380_fff8
    };
    let handler = flags + 4;
    p.write32(flags, 0);
    p.constant(0, handler);
    p.address(1, "irq");
    p.store(1, 0, 0);
    p.write8(0x0400_0004, 8); // VBlank IRQ enable in DISPSTAT.
    p.write32(0x0400_0210, 1);
    p.write32(0x0400_0208, 1);
    if user {
        p.emit(0xe321_f010);
    } // msr cpsr_c,#0x10: enter USER mode.
    p.label("wait");
    p.mov(0, 1);
    p.mov(1, 1);
    p.emit(0xef04_0000);
    p.constant(0, MAILBOX);
    p.load(1, 0, 0);
    p.emit(0xe281_1001); // add r1,r1,#1
    p.store(1, 0, 0);
    p.branch(14, "wait");
    p.label("irq");
    p.constant(0, flags);
    p.load(1, 0, 0);
    p.emit(0xe381_1001); // orr r1,r1,#1
    p.store(1, 0, 0);
    p.write32(0x0400_0214, 1);
    p.constant(0, MAILBOX + 4);
    p.load(1, 0, 0);
    p.emit(0xe281_1001);
    p.store(1, 0, 0);
    p.emit(0xe12f_ff1e); // bx lr, returning to the BIOS trampoline.
}

fn sound_program(p: &mut Arm) {
    p.write32(0x0400_0500, 0x807f);
    p.write32(0x0400_0488, 0xfe00); // PSG channel 8, source rate about 32768.
    p.write32(0x0400_0480, 0xe340_007f); // 50% duty, centre pan, full volume.
}

#[test]
fn both_processors_boot_and_exchange_main_ram() {
    let mut arm9 = Arm::new(ARM9);
    arm9.constant(0, MAILBOX);
    arm9.mov(1, 0x91);
    arm9.store(1, 0, 0);
    arm9.label("poll");
    arm9.load(1, 0, 4);
    arm9.emit(0xe351_0071); // cmp r1,#0x71
    arm9.branch(1, "poll");
    arm9.emit(0xe281_1001);
    arm9.store(1, 0, 8);
    arm9.halt();
    let mut arm7 = Arm::new(ARM7);
    arm7.constant(0, MAILBOX);
    arm7.label("poll");
    arm7.load(1, 0, 0);
    arm7.emit(0xe351_0091);
    arm7.branch(1, "poll");
    arm7.mov(1, 0x71);
    arm7.store(1, 0, 4);
    arm7.halt();
    let mut nds = Nds::new(&cartridge(arm9, arm7)).unwrap();
    nds.run_frame(0);
    healthy(&nds);
    for core in [Core::Arm9, Core::Arm7] {
        assert_eq!(peek32(&nds, core, MAILBOX), 0x91);
        assert_eq!(peek32(&nds, core, MAILBOX + 4), 0x71);
        assert_eq!(peek32(&nds, core, MAILBOX + 8), 0x72);
    }
    assert_eq!(nds.cycles(), FRAME_CYCLES);
}

#[test]
fn dma_and_two_engines_produce_both_full_screens() {
    let mut arm9 = Arm::new(ARM9);
    video_program(&mut arm9);
    arm9.halt();
    let mut nds = Nds::new(&cartridge(arm9, passive(ARM7))).unwrap();
    // Initial DMA spans several visible scanlines; the next frame sees all
    // display registers and all framebuffer pixels already initialized.
    nds.run_frame(0);
    nds.run_frame(0);
    healthy(&nds);
    assert_eq!(nds.frame().len(), WIDTH * HEIGHT * 2);
    assert!(nds.top_frame().iter().all(|&p| p == 0x001f));
    assert!(nds.bottom_frame().iter().all(|&p| p == 0x7c00));
    assert_eq!(peek32(&nds, Core::Arm9, 0x0680_0000), 0x801f_801f);
    assert_eq!(peek32(&nds, Core::Arm9, 0x0620_0000), 0xfc00_fc00);
}

#[test]
fn intrwait_runs_each_cores_irq_handler_before_returning() {
    for core in [Core::Arm9, Core::Arm7] {
        let mut active = Arm::new(if core == Core::Arm9 { ARM9 } else { ARM7 });
        intrwait_program(&mut active, core, false);
        let rom = if core == Core::Arm9 {
            cartridge(active, passive(ARM7))
        } else {
            cartridge(passive(ARM9), active)
        };
        let mut nds = Nds::new(&rom).unwrap();
        for frame in 1..=3 {
            nds.run_frame(0);
            healthy(&nds);
            assert_eq!(
                peek32(&nds, core, MAILBOX),
                frame,
                "IntrWait did not return once on frame {frame} for {core:?}"
            );
            assert_eq!(
                peek32(&nds, core, MAILBOX + 4),
                frame,
                "the game IRQ handler did not run exactly once"
            );
        }
    }
}

#[test]
fn state_restores_running_cpus_video_audio_memory_and_timing() {
    let mut arm9 = Arm::new(ARM9);
    video_program(&mut arm9);
    intrwait_program(&mut arm9, Core::Arm9, false);
    let mut arm7 = Arm::new(ARM7);
    sound_program(&mut arm7);
    arm7.halt();
    let rom = cartridge(arm9, arm7);
    let mut nds = Nds::new(&rom).unwrap();
    nds.run_frame(nds::A);
    healthy(&nds);
    let state = nds.save_state();
    for _ in 0..3 {
        nds.run_frame(nds::B);
    }
    healthy(&nds);
    let expected_state = nds.save_state();
    let expected_picture = nds.frame().to_vec();
    let expected_sound = nds.audio().to_vec();
    let expected_ram = peek32(&nds, Core::Arm9, MAILBOX);
    assert_eq!(expected_ram, 4);
    assert!(!expected_sound.is_empty());
    assert!(expected_sound.iter().any(|&s| s != 0));
    nds.load_state(&state).unwrap();
    assert!(nds.audio().is_empty());
    for _ in 0..3 {
        nds.run_frame(nds::B);
    }
    healthy(&nds);
    assert_eq!(nds.frame(), expected_picture);
    assert_eq!(nds.audio(), expected_sound);
    assert_eq!(peek32(&nds, Core::Arm9, MAILBOX), expected_ram);
    assert_eq!(nds.save_state(), expected_state);
}

#[test]
fn failed_state_loads_leave_the_whole_machine_untouched() {
    let mut arm7 = Arm::new(ARM7);
    sound_program(&mut arm7);
    arm7.halt();
    let rom = cartridge(passive(ARM9), arm7);
    let mut nds = Nds::new(&rom).unwrap();
    nds.run_frame(nds::X);
    healthy(&nds);
    let original = nds.save_state();
    let picture = nds.frame().to_vec();
    let audio = nds.audio().to_vec();
    let mut bad_version = original.clone();
    bad_version[6] ^= 1;
    let mut bad_body = original.clone();
    let middle = bad_body.len() / 2;
    bad_body[middle] ^= 0x40;
    let mut trailing = original.clone();
    trailing.push(0);
    for invalid in [
        &[][..],
        &original[..original.len() / 2],
        &bad_version,
        &bad_body,
        &trailing,
    ] {
        assert_eq!(nds.load_state(invalid), Err(Error::BadState));
        assert_eq!(nds.save_state(), original);
        assert_eq!(nds.frame(), picture);
        assert_eq!(nds.audio(), audio);
    }
    let mut different = rom.clone();
    different[12] = b'X';
    let other = Nds::new(&different).unwrap().save_state();
    assert_eq!(nds.load_state(&other), Err(Error::OtherGame));
    assert_eq!(nds.save_state(), original);
    assert_eq!(nds.frame(), picture);
    assert_eq!(nds.audio(), audio);
}

#[test]
fn cpu_fast_set_copies_exact_word_count_without_overwriting_neighbors() {
    let mut arm9 = Arm::new(ARM9);
    arm9.write32(0x0203_0000, 0x1111_2222);
    arm9.write32(0x0203_0004, 0x3333_4444);
    arm9.write32(0x0203_1000, 0xaabb_ccdd);
    arm9.write32(0x0203_1004, 0xdead_beef);
    arm9.constant(0, 0x0203_0000);
    arm9.constant(1, 0x0203_1000);
    arm9.mov(2, 1);
    arm9.emit(0xef0c_0000);
    arm9.halt();
    let mut nds = Nds::new(&cartridge(arm9, passive(ARM7))).unwrap();
    nds.run_frame(0);
    healthy(&nds);
    assert_eq!(peek32(&nds, Core::Arm9, 0x0203_1000), 0x1111_2222);
    assert_eq!(peek32(&nds, Core::Arm9, 0x0203_1004), 0xdead_beef);
}

#[test]
fn vblank_dma_runs_and_its_irq_wakes_a_halted_processor_with_ime_off() {
    let mut arm9 = Arm::new(ARM9);
    arm9.write32(0x0202_0000, 0xfeed_face);
    arm9.write32(0x0400_0210, 1 << 8); // DMA0 enabled; IME remains disabled.
    arm9.write32(0x0400_00b0, 0x0202_0000);
    arm9.write32(0x0400_00b4, MAILBOX);
    arm9.write32(0x0400_00b8, 0xcc00_0001); // VBlank, word, IRQ, one word.
    arm9.emit(0xef06_0000);
    arm9.constant(0, MAILBOX);
    arm9.load(1, 0, 0);
    arm9.store(1, 0, 4);
    arm9.halt();
    let mut nds = Nds::new(&cartridge(arm9, passive(ARM7))).unwrap();
    nds.run_frame(0);
    healthy(&nds);
    assert_eq!(peek32(&nds, Core::Arm9, MAILBOX), 0xfeed_face);
    assert_eq!(peek32(&nds, Core::Arm9, MAILBOX + 4), 0xfeed_face);
    assert_eq!(nds.registers(Core::Arm9).cpsr & 0x1f, 0x1f);
}

#[test]
fn user_mode_intrwait_suspends_until_handler_records_its_interrupt() {
    for core in [Core::Arm9, Core::Arm7] {
        let mut active = Arm::new(if core == Core::Arm9 { ARM9 } else { ARM7 });
        intrwait_program(&mut active, core, true);
        let rom = if core == Core::Arm9 {
            cartridge(active, passive(ARM7))
        } else {
            cartridge(passive(ARM9), active)
        };
        let mut nds = Nds::new(&rom).unwrap();
        for frame in 1..=3 {
            nds.run_frame(0);
            healthy(&nds);
            assert_eq!(peek32(&nds, core, MAILBOX), frame);
            assert_eq!(peek32(&nds, core, MAILBOX + 4), frame);
            assert_eq!(nds.registers(core).cpsr & 0x1f, 0x10);
        }
    }
}

#[test]
fn direct_boot_header_copy_keeps_sdk_locks_and_ipc_flags_clear() {
    // DSi-enhanced cartridges use this area for extra header fields. It
    // does not form part of the DS firmware's 0x170-byte RAM header copy.
    let mut arm9 = Arm::new(ARM9);
    arm9.halt();
    let mut arm7 = Arm::new(ARM7);
    arm7.halt();
    let mut rom = cartridge(arm9, arm7);
    rom[0x12] = 2;
    rom[0x170..0x200].fill(0xa5);
    let nds = Nds::new(&rom).unwrap();
    for core in [Core::Arm9, Core::Arm7] {
        for (offset, &byte) in rom.iter().take(0x170).enumerate() {
            assert_eq!(nds.peek(core, 0x027f_fe00 + offset as u32), byte);
        }
        for address in 0x027f_ff70..0x0280_0000 {
            assert_eq!(
                nds.peek(core, address),
                0,
                "{core:?} SDK work RAM {address:08x}"
            );
        }
    }
}

#[test]
fn debug_traces_record_executed_instructions_and_unmodelled_accesses() {
    let mut arm7 = Arm::new(ARM7);
    arm7.write32(0x0480_8000, 1); // Wi-Fi register space: nothing models it.
    arm7.write32(MAILBOX, 5); // main RAM: modelled, must not be listed.
    arm7.halt();
    let mut nds = Nds::new(&cartridge(passive(ARM9), arm7)).unwrap();
    nds.trace_unmodelled(true);
    nds.trace_execution(6);
    nds.run_frame(0);
    healthy(&nds);
    // The bus is byte-wide, so a word store is four byte accesses.
    let wifi: Vec<_> = (0..4).map(|i| (Core::Arm7, 0x0480_8000 + i, true, 1)).collect();
    assert_eq!(nds.unmodelled_accesses(), wifi);
    let trace = nds.execution_trace();
    assert_eq!(trace.len(), 6, "the ring keeps only its depth");
    assert!(trace.iter().all(|&(core, _, thumb)| !thumb && (core == Core::Arm9 || core == Core::Arm7)));
    nds.trace_unmodelled(false);
    nds.trace_execution(0);
    nds.run_frame(0);
    assert!(nds.unmodelled_accesses().is_empty() && nds.execution_trace().is_empty());
}

struct MockRom(Vec<u8>);

impl Rom for MockRom {
    fn bytes(&self) -> &[u8] {
        &self.0
    }
}

#[test]
fn mock_rom_boots_through_with_rom_identically_to_new() {
    let mut arm9 = Arm::new(ARM9);
    arm9.constant(0, MAILBOX);
    arm9.mov(1, 0x42);
    arm9.store(1, 0, 0);
    arm9.halt();
    let mut arm7 = Arm::new(ARM7);
    arm7.constant(0, MAILBOX + 4);
    arm7.mov(1, 0x73);
    arm7.store(1, 0, 0);
    arm7.halt();

    let rom_bytes = cartridge(arm9, arm7);
    let mock = Arc::new(MockRom(rom_bytes.clone()));
    let expected_ptr = mock.0.as_ptr();

    let mut nds_mock = Nds::with_rom(mock.clone()).unwrap();
    let mut nds_new = Nds::new(&rom_bytes).unwrap();

    assert_eq!(nds_mock.rom().bytes().as_ptr(), expected_ptr);
    assert!(std::ptr::eq(nds_mock.rom().bytes(), &mock.0[..]));

    nds_mock.run_frame(0);
    nds_new.run_frame(0);
    healthy(&nds_mock);
    healthy(&nds_new);

    assert_eq!(nds_mock.registers(Core::Arm9), nds_new.registers(Core::Arm9));
    assert_eq!(nds_mock.registers(Core::Arm7), nds_new.registers(Core::Arm7));
    assert_eq!(peek32(&nds_mock, Core::Arm9, MAILBOX), 0x42);
    assert_eq!(peek32(&nds_mock, Core::Arm7, MAILBOX + 4), 0x73);
    assert_eq!(nds_mock.cycles(), nds_new.cycles());
    assert_eq!(nds_mock.save_state(), nds_new.save_state());
}

#[test]
fn secure_area_overlay_replaces_marker_in_machine_boot() {
    let mut arm9 = Arm::new(ARM9);
    arm9.halt();
    let arm9_bin = arm9.finish();
    let mut arm7 = Arm::new(ARM7);
    arm7.halt();
    let arm7_bin = arm7.finish();

    let offset9 = 0x4000;
    let offset7 = 0x8000;
    let mut rom = vec![0u8; offset7 + arm7_bin.len()];
    rom[..12].copy_from_slice(b"SOL NDS TEST");
    rom[12..16].copy_from_slice(b"TSTE");
    rom[16..18].copy_from_slice(b"00");
    rom[0x15c..0x15e].copy_from_slice(&[0x56, 0xcf]);

    for (field, value) in [
        (0, offset9 as u32),
        (4, ARM9),
        (8, ARM9),
        (12, arm9_bin.len() as u32),
    ] {
        rom[0x20 + field..0x20 + field + 4].copy_from_slice(&value.to_le_bytes());
    }
    rom[offset9..offset9 + arm9_bin.len()].copy_from_slice(&arm9_bin);

    for (field, value) in [
        (0, offset7 as u32),
        (4, ARM7),
        (8, ARM7),
        (12, arm7_bin.len() as u32),
    ] {
        rom[0x30 + field..0x30 + field + 4].copy_from_slice(&value.to_le_bytes());
    }
    rom[offset7..offset7 + arm7_bin.len()].copy_from_slice(&arm7_bin);

    rom[0x4000..0x4008].copy_from_slice(b"encryObj");

    let mock = Arc::new(MockRom(rom));
    let nds = Nds::with_rom(mock.clone()).unwrap();

    assert_eq!(&mock.0[0x4000..0x4008], b"encryObj");
    assert_eq!(&nds.rom().bytes()[0x4000..0x4008], b"encryObj");

    let replacement = [0xff, 0xde, 0xff, 0xe7, 0xff, 0xde, 0xff, 0xe7];
    for (i, &expected) in replacement.iter().enumerate() {
        assert_eq!(nds.read_rom(0x4000 + i), expected);
    }
    for (i, &expected) in replacement.iter().enumerate() {
        assert_eq!(nds.peek(Core::Arm9, ARM9 + i as u32), expected);
    }
}

#[test]
fn sampled_and_unsampled_blocks_affect_save_state_hash() {
    let arm9 = passive(ARM9);
    let arm7 = passive(ARM7);
    let base_cart = cartridge(arm9, arm7);

    let mut img_base = vec![0u8; 1024 * 1024];
    img_base[..base_cart.len()].copy_from_slice(&base_cart);

    let nds_base = Nds::new(&img_base).unwrap();
    let state_base = nds_base.save_state();

    // In a 1 MiB image, step = 16384. Block 0 spans 0..4096, block 1 spans 16384..20480.
    // Offset 6000 is in the unsampled gap between 4096 and 16384.
    let mut img_unsampled = img_base.clone();
    img_unsampled[6000] ^= 0x5a;
    let mut nds_unsampled = Nds::new(&img_unsampled).unwrap();
    assert_eq!(nds_unsampled.load_state(&state_base), Ok(()));

    // Offset 16384 is in sampled block 1.
    let mut img_sampled = img_base.clone();
    img_sampled[16384] ^= 0x5a;
    let mut nds_sampled = Nds::new(&img_sampled).unwrap();
    assert_eq!(nds_sampled.load_state(&state_base), Err(Error::OtherGame));
}

#[test]
fn save_state_uses_version_5_and_rejects_version_4() {
    let rom = cartridge(passive(ARM9), passive(ARM7));
    let mut nds = Nds::new(&rom).unwrap();
    let state = nds.save_state();
    assert_eq!(&state[..7], b"SOLNDS\x06");

    let mut v4_state = state.clone();
    v4_state[6] = 4;
    assert_eq!(nds.load_state(&v4_state), Err(Error::BadState));
}

/// Engine A shows only its backdrop (palette entry 0): red, turned blue when VCOUNT reaches
/// `line`, red again at vblank.
fn backdrop_program(line: u8) -> Vec<u8> {
    let mut p = Arm::new(ARM9);
    p.write32(0x0400_0000, 1 << 16); // engine A: graphics, no layer.
    p.write32(0x0500_0000, 0x001f);
    p.label("frame");
    for (until, color) in [(line, 0x7c00), (192, 0x001f)] {
        p.constant(0, 0x0400_0006);
        let wait = if color == 0x7c00 { "wait-line" } else { "wait-vblank" };
        p.label(wait);
        p.emit(0xe1d0_20b0); // ldrh r2,[r0]
        p.emit(0xe352_0000 | u32::from(until)); // cmp r2,#until
        p.branch(0x1, wait); // bne
        p.write32(0x0500_0000, color);
    }
    p.branch(0xe, "frame");
    cartridge(p, passive(ARM7))
}

#[test]
fn palette_writes_while_lines_are_drawn_show_from_their_line_with_or_without_render_threads() {
    for line in [7u8, 95, 96, 100] {
        let rom = backdrop_program(line);
        let mut threaded = Nds::new(&rom).unwrap();
        let mut in_place = Nds::new(&rom).unwrap();
        in_place.set_render_threads(false);
        for _ in 0..3 {
            threaded.run_frame(0);
            in_place.run_frame(0);
        }
        healthy(&threaded);
        let top = threaded.top_frame();
        assert_eq!(top[0], 0x001f, "line 0 is red (write at line {line})");
        assert_eq!(top[(HEIGHT - 1) * WIDTH], 0x7c00, "line 191 is blue (write at line {line})");
        // The change shows from about the line it was written in.
        let first_blue = (0..HEIGHT).find(|&y| top[y * WIDTH] == 0x7c00).unwrap();
        assert!((usize::from(line)..=usize::from(line) + 1).contains(&first_blue), "{first_blue} for {line}");
        assert!(threaded.frame() == in_place.frame(), "pictures differ for a write at line {line}");
        assert!(threaded.save_state() == in_place.save_state(), "states differ for a write at line {line}");
    }
}

/// Engine A shows its backdrop, a colour that changes every vblank, and every frame captures
/// it into VRAM bank B (LCDC). At `write_line`, when there is one, the CPU writes a word into
/// the line 150 the capture is about to write too. In vblank it reads a captured word into the
/// mailbox first, then changes the backdrop and re-arms the capture.
fn capture_program(write_line: Option<u8>) -> Vec<u8> {
    let mut p = Arm::new(ARM9);
    p.write8(0x0400_0241, 0x80); // bank B -> LCDC.
    p.write32(0x0400_0000, 1 << 16); // engine A: graphics, no layer.
    p.mov(4, 1); // r4: the backdrop colour.
    p.label("frame");
    if let Some(line) = write_line {
        p.constant(0, 0x0400_0006);
        p.label("wait-write");
        p.emit(0xe1d0_20b0); // ldrh r2,[r0]
        p.emit(0xe352_0000 | u32::from(line)); // cmp r2,#line
        p.branch(0x1, "wait-write");
        p.write32(0x0682_0000 + 150 * 512, 0x1234_5678);
    }
    p.constant(0, 0x0400_0006);
    p.label("wait-vblank");
    p.emit(0xe1d0_20b0);
    p.emit(0xe352_0000 | 192);
    p.branch(0x1, "wait-vblank");
    p.constant(0, 0x0682_0400);
    p.load(3, 0, 0); // line 1's first two pixels, as captured this frame.
    p.constant(1, MAILBOX);
    p.store(3, 1, 0);
    p.emit(0xe284_4001); // add r4,r4,#1
    p.constant(1, 0x0500_0000);
    p.store(4, 1, 0); // the next frame's backdrop.
    p.write32(0x0400_0064, 0x8031_0000); // capture the picture into bank B, 256 x 192.
    p.constant(0, 0x0400_0006);
    p.label("past-vblank-line");
    p.emit(0xe1d0_20b0);
    p.emit(0xe352_0000 | 192);
    p.branch(0x0, "past-vblank-line"); // beq
    p.branch(0xe, "frame");
    cartridge(p, passive(ARM7))
}

#[test]
fn display_capture_on_the_line_thread_leaves_what_drawing_in_place_leaves() {
    for write_line in [None, Some(100u8), Some(192)] {
        let rom = capture_program(write_line);
        let mut threaded = Nds::new(&rom).unwrap();
        let mut in_place = Nds::new(&rom).unwrap();
        in_place.set_render_threads(false);
        for frame in 0..6 {
            threaded.run_frame(0);
            in_place.run_frame(0);
            healthy(&threaded);
            assert!(threaded.frame() == in_place.frame(), "pictures differ in frame {frame} (write at {write_line:?})");
            assert!(threaded.save_state() == in_place.save_state(), "states differ in frame {frame} (write at {write_line:?})");
        }
        // The capture ran, and the vblank read saw the whole frame's capture: the colour of the
        // frame before the last backdrop change, with the alpha bit, in both pixels.
        let line1 = peek32(&threaded, Core::Arm9, 0x0682_0400);
        assert_eq!(peek32(&threaded, Core::Arm9, MAILBOX), line1, "write at {write_line:?}");
        assert_eq!(line1 >> 16, line1 & 0xffff);
        assert!(line1 & 0x8000 != 0 && line1 & 0x7fff > 2, "{line1:08x}");
        // The word the CPU wrote into line 150 is the capture's when the capture came after it
        // (the write at line 100) and the CPU's when it came after the capture (vblank).
        let expected = match write_line {
            Some(192) => 0x1234_5678,
            _ => line1,
        };
        assert_eq!(peek32(&threaded, Core::Arm9, 0x0682_0000 + 150 * 512), expected, "write at {write_line:?}");
    }
}

/// The ARM9 spins on a word of main RAM until the ARM7, after a delay of its own, sets it; then
/// it counts one up in a second word, for ever. With `halted` the ARM7 never sets it.
fn spin_cartridge(halted: bool) -> Vec<u8> {
    const FLAG: u32 = MAILBOX + 0x40;
    const COUNT: u32 = MAILBOX + 0x44;
    let mut arm9 = Arm::new(ARM9);
    arm9.constant(0, FLAG);
    arm9.label("spin");
    arm9.load(1, 0, 0);
    arm9.emit(0xe351_0000); // cmp r1,#0
    arm9.branch(0x0, "spin"); // beq
    arm9.constant(0, COUNT);
    arm9.label("count");
    arm9.load(1, 0, 0);
    arm9.emit(0xe281_1001); // add r1,r1,#1
    arm9.store(1, 0, 0);
    arm9.branch(0xe, "count");
    let mut arm7 = Arm::new(ARM7);
    if halted {
        arm7.halt();
    } else {
        arm7.constant(2, 120_000);
        arm7.label("delay");
        arm7.emit(0xe242_2001); // sub r2,r2,#1
        arm7.emit(0xe352_0000); // cmp r2,#0
        arm7.branch(0x1, "delay"); // bne
        arm7.constant(0, FLAG);
        arm7.mov(1, 1);
        arm7.store(1, 0, 0);
        arm7.halt();
    }
    cartridge(arm9, arm7)
}

#[test]
fn jumping_over_idle_loops_leaves_exactly_the_machine_that_running_them_leaves() {
    for halted in [false, true] {
        let rom = spin_cartridge(halted);
        let mut skipping = Nds::new(&rom).unwrap();
        let mut running = Nds::new(&rom).unwrap();
        running.set_idle_skip(false);
        for frame in 0..6 {
            skipping.run_frame(0);
            running.run_frame(0);
            healthy(&skipping);
            assert!(skipping.save_state() == running.save_state(), "states differ in frame {frame} (ARM7 halted: {halted})");
        }
        // With the ARM7 busy the two CPUs take turns every few cycles, so there is nothing to jump
        // over; with it halted the spin runs from event to event.
        if halted {
            assert!(skipping.idle_skipped() > 1_000_000, "the spin was not recognised");
        }
        let counting = peek32(&skipping, Core::Arm9, MAILBOX + 0x44) > 0;
        assert_eq!(counting, !halted, "the ARM9 gets out of the spin exactly when the ARM7 lets it");
    }
}
