//! Public Ps2 boot path: independently assembled EE ELF and guest IRX modules.
use ps2::{
    Ps2, StepOutcome,
    iop_bios::{MODULE_RETURN, ModuleState, ModuleStatus},
};

const EE_ENTRY: u32 = 0x1000;
const LOAD: usize = 0x100;
const INFO: usize = 0x500;
const SECTIONS: usize = 0x520;
const RELOCATIONS: usize = 0x580;
const GP: u32 = 0x380;
const OUTPUT: u32 = 0x400;
const IMPORT: usize = 0x200;
const IMPORT_STUB: u32 = 0x214;
const EXPORT: usize = 0x280;
const LIBRARY: [u8; 8] = *b"rusttest";

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn ph(bytes: &mut [u8], at: usize, fields: [u32; 8]) {
    for (index, value) in fields.into_iter().enumerate() {
        put(bytes, at + index * 4, value);
    }
}
fn elf() -> Vec<u8> {
    let mut bytes = vec![0; 0x10c];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 2);
    half(&mut bytes, 18, 8);
    put(&mut bytes, 20, 1);
    put(&mut bytes, 24, EE_ENTRY);
    put(&mut bytes, 28, 52);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 1);
    ph(&mut bytes, 52, [1, 0x100, EE_ENTRY, EE_ENTRY, 12, 12, 5, 4]);
    // NOP; J EE_ENTRY; NOP. Both branch and delay slot execute normally.
    put(&mut bytes, 0x104, 0x0800_0400);
    bytes
}
fn irx(code: &[u32], relocations: &[(u32, u32)]) -> Vec<u8> {
    let mut bytes = vec![0; RELOCATIONS + relocations.len() * 8];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xff80);
    half(&mut bytes, 18, 8);
    put(&mut bytes, 20, 1);
    put(&mut bytes, 24, 0x2fc); // IOPMOD, rather than e_entry, selects the real entry.
    put(&mut bytes, 28, 52);
    put(&mut bytes, 32, SECTIONS as u32);
    put(&mut bytes, 36, 0x1000_0001);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 2);
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 2);
    ph(
        &mut bytes,
        52,
        [0x7000_0080, INFO as u32, 0, 0, 24, 24, 4, 4],
    );
    ph(&mut bytes, 84, [1, LOAD as u32, 0, 0, 0x400, 0x500, 7, 16]);
    for (index, value) in [u32::MAX, 0, GP, 0x300, 0x100, 0x100]
        .into_iter()
        .enumerate()
    {
        put(&mut bytes, INFO + index * 4, value);
    }
    for (index, &instruction) in code.iter().enumerate() {
        put(&mut bytes, LOAD + index * 4, instruction);
    }
    // A null section followed by a bounded SHT_REL, including the empty case.
    put(&mut bytes, SECTIONS + 40 + 4, 9);
    put(&mut bytes, SECTIONS + 40 + 16, RELOCATIONS as u32);
    put(&mut bytes, SECTIONS + 40 + 20, relocations.len() as u32 * 8);
    put(&mut bytes, SECTIONS + 40 + 36, 8);
    for (index, &(offset, kind)) in relocations.iter().enumerate() {
        put(&mut bytes, RELOCATIONS + index * 8, offset);
        put(&mut bytes, RELOCATIONS + index * 8 + 4, kind);
    }
    bytes
}
fn import(bytes: &mut [u8], name: [u8; 8], ordinal: u16) {
    put(bytes, LOAD + IMPORT, 0x41e0_0000);
    half(bytes, LOAD + IMPORT + 8, 0x101);
    bytes[LOAD + IMPORT + 12..LOAD + IMPORT + 20].copy_from_slice(&name);
    put(bytes, LOAD + IMPORT_STUB as usize, 0x03e0_0008);
    put(
        bytes,
        LOAD + IMPORT_STUB as usize + 4,
        0x2400_0000 | u32::from(ordinal),
    );
}
fn module(machine: &Ps2, id: u32) -> ModuleStatus {
    machine.iop_hle().unwrap().bios().module_status(id).unwrap()
}
fn ticks(machine: &mut Ps2, count: u64) {
    for _ in 0..count {
        assert_eq!(machine.step().unwrap(), StepOutcome::Executed);
    }
}
fn returned(machine: &mut Ps2, id: u32) -> i32 {
    for _ in 0..4096 {
        if let ModuleState::Returned(value) = module(machine, id).state {
            return value;
        }
        ticks(machine, 1);
    }
    panic!("module did not return: {:?}", module(machine, id));
}
fn read(machine: &Ps2, address: u32) -> u32 {
    machine
        .memory()
        .read_u32(0x1c00_0000 | (address & 0x1f_ffff))
        .unwrap()
}
fn bytes(machine: &Ps2, address: u32, length: usize) -> &[u8] {
    machine
        .memory()
        .read(0x1c00_0000 | (address & 0x1f_ffff), length)
        .unwrap()
}
fn has_library(machine: &Ps2) -> bool {
    machine
        .iop_hle()
        .unwrap()
        .bios()
        .libraries()
        .iter()
        .any(|l| l.name() == LIBRARY)
}

#[test]
fn public_boot_runs_started_irx_at_one_instruction_per_eight_ee_ticks_with_real_arguments() {
    let mut machine = Ps2::boot_elf(&elf(), b"host.elf\0").unwrap();
    ticks(&mut machine, 24);
    let code = [
        0xaf84_0080, // SW a0, output+0(gp): argc.
        0xaf85_0084, // SW a1, output+4(gp): argv.
        0xaf9c_0088, // SW gp, output+8(gp).
        0xaf9f_008c, // SW ra, output+12(gp).
        0x8ca8_0000, // LW t0, 0(a1).
        0x8ca9_0004, // LW t1, 4(a1), observing t0's load delay.
        0x8caa_0008, // LW t2, 8(a1): argv terminator.
        0x910b_0000, // LBU t3, 0(t0).
        0xaf88_0090,
        0xaf89_0094,
        0xaf8a_0098,
        0xaf8b_009c,
        0x912c_0000, // LBU t4, 0(t1).
        0x2402_1234, // A real module return value, not a host preset.
        0xaf8c_00a0,
        0x03e0_0008, // JR ra.
        0xaf82_00a4, // The return delay slot must execute before module exit.
    ];
    let id = machine.load_iop_module(&irx(&code, &[])).unwrap();
    let base = module(&machine, id).base;
    let out = base + OUTPUT;
    assert_eq!(module(&machine, id).state, ModuleState::Loaded);
    ticks(&mut machine, 16);
    assert_eq!(bytes(&machine, out, 40), &[0; 40]);
    assert_eq!(module(&machine, id).state, ModuleState::Loaded);
    let thread = machine
        .start_iop_module(id, &[b"module-name", b"world"])
        .unwrap();
    assert_eq!(module(&machine, id).state, ModuleState::Starting(thread));
    ticks(&mut machine, 7);
    assert_eq!(read(&machine, out), 0);
    ticks(&mut machine, 1);
    assert_eq!(read(&machine, out), 2);
    assert_eq!(read(&machine, out + 4), 0);
    ticks(&mut machine, 7);
    assert_eq!(read(&machine, out + 4), 0);
    ticks(&mut machine, 1);
    let argv = read(&machine, out + 4);
    assert_ne!(argv, 0);
    assert_eq!(read(&machine, out + 8), 0);
    ticks(&mut machine, 8);
    assert_eq!(read(&machine, out + 8), base + GP);
    assert_eq!(read(&machine, out + 12), 0);
    ticks(&mut machine, 8);
    assert_eq!(read(&machine, out + 12), MODULE_RETURN);
    assert_eq!(returned(&mut machine, id), 0x1234);
    let first = read(&machine, out + 16);
    let second = read(&machine, out + 20);
    assert_eq!(read(&machine, argv), first);
    assert_eq!(read(&machine, argv + 4), second);
    assert_eq!(bytes(&machine, first, 12), b"module-name\0");
    assert_eq!(bytes(&machine, second, 6), b"world\0");
    assert_eq!(read(&machine, out + 24), 0);
    assert_eq!(read(&machine, out + 28), u32::from(b'm'));
    assert_eq!(read(&machine, out + 32), u32::from(b'w'));
    assert_eq!(read(&machine, out + 36), 0x1234);
    let saved = bytes(&machine, out, 40).to_vec();
    ticks(&mut machine, 128);
    assert_eq!(bytes(&machine, out, 40), saved);
    assert_eq!(
        machine.iop_hle().unwrap().bios().kernel().current_thread(),
        None
    );
}

#[test]
fn actual_guest_loadcore_registration_enables_a_second_irx_to_call_the_guest_export() {
    let mut provider = irx(
        &[
            0xaf9f_0080, // Save entry return address in our BSS.
            0x2784_ff00, // ADDIU a0,gp,-0x100 -> owned export table.
            0x0c00_0085, // JAL import stub at0x214, relocated below.
            0,
            0xaf82_0084, // Store actual RegisterLibraryEntries result.
            0x8f9f_0080,
            0,
            0x2402_0000,
            0x03e0_0008,
            0,
        ],
        &[
            (8, 4),
            (0x294, 2),
            (0x298, 2),
            (0x29c, 2),
            (0x2a0, 2),
            (0x2a4, 2),
        ],
    );
    import(&mut provider, *b"loadcore", 6);
    put(&mut provider, LOAD + EXPORT, 0x41c0_0000);
    half(&mut provider, LOAD + EXPORT + 8, 0x101);
    half(&mut provider, LOAD + EXPORT + 10, 1); // Real RegisterLibraryEntries clears mode1.
    provider[LOAD + EXPORT + 12..LOAD + EXPORT + 20].copy_from_slice(&LIBRARY);
    for index in 0..5 {
        put(&mut provider, LOAD + EXPORT + 20 + index * 4, 0x100);
    }
    for (index, instruction) in [
        0x0085_1021, // ADDU v0,a0,a1.
        0x2442_0007, // ADDIU v0,v0,7.
        0x03e0_0008, // JR ra.
        0x0046_1026, // XOR v0,v0,a2 in the real return delay slot.
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut provider, LOAD + 0x100 + index * 4, instruction);
    }
    let mut client = irx(
        &[
            0xaf9f_0080,
            0x2404_000d,
            0x2405_0015,
            0x2406_005a,
            0x0c00_0085,
            0, // JAL real guest export via its linked import stub.
            0xaf82_0084,
            0x8f9f_0080,
            0,
            0x03e0_0008,
            0x2402_0000,
        ],
        &[(16, 4)],
    );
    import(&mut client, LIBRARY, 4);
    let mut machine = Ps2::boot_elf(&elf(), &[]).unwrap();
    let provider_id = machine.load_iop_module(&provider).unwrap();
    let provider_base = module(&machine, provider_id).base;
    assert!(!has_library(&machine));
    assert!(
        machine.load_iop_module(&client).is_err(),
        "loading must not auto-register guest exports"
    );
    ticks(&mut machine, 16);
    assert!(!has_library(&machine));
    machine.start_iop_module(provider_id, &[]).unwrap();
    // Eight real IOP instructions reach and complete the native thunk's delay
    // slot: entry4 + linked stub2 + native JR/delay2. No early registration.
    ticks(&mut machine, 63);
    assert!(!has_library(&machine));
    ticks(&mut machine, 1);
    assert!(has_library(&machine));
    assert_eq!(read(&machine, provider_base + 0x288) >> 16 & 1, 0);
    assert_eq!(returned(&mut machine, provider_id), 0);
    assert_eq!(read(&machine, provider_base + OUTPUT + 4), 0);
    let client_id = machine.load_iop_module(&client).unwrap();
    let client_base = module(&machine, client_id).base;
    let target = provider_base + 0x100;
    assert_eq!(
        read(&machine, client_base + IMPORT_STUB),
        0x0800_0000 | (target >> 2)
    );
    ticks(&mut machine, 16);
    assert_eq!(read(&machine, client_base + OUTPUT + 4), 0);
    machine.start_iop_module(client_id, &[]).unwrap();
    assert_eq!(returned(&mut machine, client_id), 0);
    assert_eq!(
        read(&machine, client_base + OUTPUT + 4),
        (13 + 21 + 7) ^ 0x5a
    );
}

#[path = "support/hle_disc.rs"]
mod hle_disc;

#[test]
fn resume_replays_the_delay_slot_and_reconnects_the_disc_and_iop() {
    fn boot() -> Ps2 {
        let mut machine = Ps2::boot_elf(&elf(), b"host.elf\0").unwrap();
        machine.attach_disc(Box::new(hle_disc::Image::new())).unwrap();
        machine.connect_memcard(0);
        machine
    }

    let mut machine = boot();
    machine.step().unwrap();
    machine.step().unwrap();
    let mut state = machine.save_state();
    assert!(state.len() > ps2::memory::RAM_SIZE);
    machine.run(1234).unwrap();
    let expected = machine.save_state();
    drop(machine);

    let mut restored = boot();
    let pc = restored.cpu().pc;
    state[1024] ^= 1;
    assert!(restored.load_state(&state).is_err());
    assert_eq!(restored.cpu().pc, pc);
    state[1024] ^= 1;
    restored.load_state(&state).unwrap();
    assert_eq!(restored.cpu().pc, EE_ENTRY + 8);
    restored.run(1234).unwrap();
    assert!(expected == restored.save_state());
    assert!(restored.cdvd_drive().is_some());
    drop(restored);

    let mut no_disc = Ps2::boot_elf(&elf(), b"host.elf\0").unwrap();
    assert!(no_disc.load_state(&state).is_err());
    let mut changed = elf();
    changed[0x100] = 1;
    let mut other = Ps2::boot_elf(&changed, b"host.elf\0").unwrap();
    other.attach_disc(Box::new(hle_disc::Image::new())).unwrap();
    assert!(other.load_state(&state).is_err());
}
