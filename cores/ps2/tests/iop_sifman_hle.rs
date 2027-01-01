//! Guest SIFMAN import thunks sharing real IOP9 hardware with native RPC TX.
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::{COMMAND_BUFFER, HleError, IopHle, RpcService},
    sif_rpc::{self as wire, CommandHeader},
};
use std::{cell::Cell, rc::Rc};
const EE_COMMAND: u32 = 0x40000;
const EE_SOURCE: u32 = 0x50000;
const EE_RESULT: u32 = 0x70000;
const NATIVE_DESTINATION: u32 = 0x300000;
const SID: u32 = 0xabcdef02;
const PAYLOAD: usize = 1024;
fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn rpc_payload() -> Vec<u8> {
    (0..PAYLOAD).map(|i| ((i * 11 + 7) % 251) as u8).collect()
}
fn native_payload() -> Vec<u8> {
    (0..PAYLOAD / 4)
        .flat_map(|i| (0x7733_0000 ^ i as u32).to_le_bytes())
        .collect()
}

fn irx() -> Vec<u8> {
    const LOAD: usize = 0x100;
    const INFO: usize = 0xb00;
    const SH: usize = 0xb20;
    const REL: usize = 0xb80;
    let rels = [(0x0c, 4), (0x20, 4), (0x400, 2)];
    let mut bytes = vec![0; REL + rels.len() * 8];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xff80);
    half(&mut bytes, 18, 8);
    put(&mut bytes, 20, 1);
    put(&mut bytes, 28, 52);
    put(&mut bytes, 32, SH as u32);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 2);
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 2);
    for (i, v) in [
        0x7000_0080,
        INFO as u32,
        0,
        0,
        24,
        24,
        4,
        4,
        1,
        LOAD as u32,
        0,
        0,
        0xa00,
        0xc00,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut bytes, 52 + i * 4, v);
    }
    for (i, v) in [u32::MAX, 0, 0x380, 0x300, 0x700, 0x200]
        .into_iter()
        .enumerate()
    {
        put(&mut bytes, INFO + i * 4, v);
    }
    let code = [
        0xaf9f_0680, // Save actual module-entry RA in owned BSS.
        0x2784_0080, // a0=gp+0x80 -> descriptor at image+0x400.
        0x2405_0001, // a1=1 descriptor.
        0x0c00_0085,
        0,           // Real JAL ordinal7 stub, relocation below.
        0xaf82_0684, // Save actual DMA ID.
        0x0040_8021, // s0=v0.
        0x0200_2021, // loop: a0=s0.
        0x0c00_0087,
        0,           // Real JAL ordinal8 stub.
        0xaf82_0688, // Save returned state from real native thunk.
        0x0441_fffb,
        0, // BGEZ v0,loop; wait until actual retired(-1).
        0x2402_0000,
        0x8f9f_0680,
        0x2408_0066, // RA load delay, then the real return delay slot below.
        0x03e0_0008,
        0xaf88_068c,
    ];
    for (i, v) in code.into_iter().enumerate() {
        put(&mut bytes, LOAD + i * 4, v);
    }
    put(&mut bytes, LOAD + 0x200, 0x41e0_0000);
    half(&mut bytes, LOAD + 0x208, 0x101);
    bytes[LOAD + 0x20c..LOAD + 0x214].copy_from_slice(b"sifman\0\0");
    for (at, ordinal) in [(0x214, 7), (0x21c, 8)] {
        put(&mut bytes, LOAD + at, 0x03e0_0008);
        put(&mut bytes, LOAD + at + 4, 0x2400_0000 | ordinal);
    }
    for (i, v) in [0x600, NATIVE_DESTINATION, PAYLOAD as u32, 0]
        .into_iter()
        .enumerate()
    {
        put(&mut bytes, LOAD + 0x400 + i * 4, v);
    }
    bytes[LOAD + 0x600..LOAD + 0xa00].copy_from_slice(&native_payload());
    put(&mut bytes, SH + 44, 9);
    put(&mut bytes, SH + 56, REL as u32);
    put(&mut bytes, SH + 60, rels.len() as u32 * 8);
    put(&mut bytes, SH + 76, 8);
    for (i, (offset, kind)) in rels.into_iter().enumerate() {
        put(&mut bytes, REL + i * 8, offset);
        put(&mut bytes, REL + i * 8 + 4, kind);
    }
    bytes
}
fn return_after_first_stat(image: &mut [u8], value: u16) {
    // Keep both real import calls and their relocations, replacing only the
    // DmaStat retry loop with the actual module return.
    for (offset, instruction) in [
        (0x2c, 0x2402_0000 | u32::from(value)),
        (0x30, 0x8f9f_0680),
        (0x34, 0),
        (0x38, 0x03e0_0008),
        (0x3c, 0),
    ] {
        put(image, 0x100 + offset, instruction);
    }
}
fn source_from_entry(image: &mut [u8], setup: &[u32]) {
    // Start with real guest instructions that resolve a boot argument or SP,
    // update the descriptor, then jump to the ordinary entry without changing
    // its return address. The original data relocation remains harmless.
    put(image, 0xb04, 0x80);
    let tail = [
        0xaf88_0080, // SW t0,descriptor.source(gp).
        0x2799_fc80, // t9=gp-0x380 -> original entry.
        0x0320_0008,
        0,
    ];
    for (i, &instruction) in setup.iter().chain(tail.iter()).enumerate() {
        put(image, 0x180 + i * 4, instruction);
    }
}
struct Pattern {
    calls: Rc<Cell<usize>>,
    completions: Rc<Cell<usize>>,
}
impl RpcService for Pattern {
    fn call(
        &mut self,
        _: u32,
        buffer: u32,
        _: u32,
        _: u32,
        memory: &mut Memory,
        _: &mut Option<ps2::disc_fs::DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        self.calls.set(self.calls.get() + 1);
        memory.load(0x1c00_0000 | buffer, &rpc_payload())?;
        Ok(Some(buffer))
    }
    fn transfer_complete(&mut self) {
        self.completions.set(self.completions.get() + 1);
    }
}
fn frame(command: u32, size: usize, option: u32) -> Vec<u8> {
    let mut bytes = vec![0; size];
    CommandHeader {
        packet_size: size as u8,
        data_size: 0,
        destination: 0,
        command,
        option,
    }
    .encode_into(&mut bytes)
    .unwrap();
    bytes
}
fn rpc(command: u32) -> Vec<u8> {
    let mut bytes = frame(command, 64, 0);
    for (at, value) in [(16, 0x50005), (20, 0x72000), (24, 42), (28, 0x71000)] {
        put(&mut bytes, at, value);
    }
    bytes
}
struct Peer {
    memory: Memory,
    hle: IopHle,
    server: u32,
    calls: Rc<Cell<usize>>,
    completions: Rc<Cell<usize>>,
}
impl Peer {
    fn new() -> Self {
        let mut memory = Memory::new();
        let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
        let calls = Rc::new(Cell::new(0));
        let completions = Rc::new(Cell::new(0));
        hle.register_service(
            &mut memory,
            SID,
            PAYLOAD as u32,
            Box::new(Pattern {
                calls: calls.clone(),
                completions: completions.clone(),
            }),
        )
        .unwrap();
        memory.write_u32(0x1000_e000, 1).unwrap();
        let mut p = Self {
            memory,
            hle,
            server: 0,
            calls,
            completions,
        };
        p.arm();
        let mut init = frame(wire::CMD_INIT, 20, 0);
        put(&mut init, 16, EE_COMMAND);
        p.command(&init);
        assert_eq!(word(&p.take(), 8), wire::CMD_SET_SREG);
        p.command(&frame(wire::CMD_INIT, 16, 1));
        for _ in 0..3 {
            p.tick(false);
        }
        let mut bind = rpc(wire::CMD_RPC_BIND);
        put(&mut bind, 32, SID);
        p.command(&bind);
        let bound = p.take();
        p.server = word(&bound, 36);
        assert_ne!(p.server, 0);
        p.memory.load(EE_RESULT, &vec![0xbb; PAYLOAD]).unwrap();
        p.memory
            .load(NATIVE_DESTINATION, &vec![0xcc; PAYLOAD])
            .unwrap();
        p
    }
    fn arm(&mut self) {
        self.memory.write_u32(0x1000_e010, 1 << 5).unwrap();
        self.memory.write_u32(0x1000_c000, 0x184).unwrap();
    }
    fn command(&mut self, bytes: &[u8]) {
        let qwc = bytes.len().div_ceil(16);
        let mut source = vec![0; 16 + qwc * 16];
        put(&mut source, 0, COMMAND_BUFFER | 0xc000_0000);
        put(&mut source, 4, qwc as u32 * 4);
        source[16..16 + bytes.len()].copy_from_slice(bytes);
        self.memory.load(EE_SOURCE, &source).unwrap();
        for (address, v) in [
            (0x1000_c410, EE_SOURCE),
            (0x1000_c420, qwc as u32 + 1),
            (0x1000_c400, 0x100),
        ] {
            self.memory.write_u32(address, v).unwrap();
        }
    }
    fn tick(&mut self, guest: bool) {
        self.memory.advance(1);
        assert_eq!(self.memory.device_error, None);
        self.hle.pump(&mut self.memory, 16).unwrap();
        if guest {
            self.hle.advance_bios(&mut self.memory, 1).unwrap();
        }
    }
    fn take(&mut self) -> Vec<u8> {
        for _ in 0..256 {
            if self.memory.read_u8(EE_COMMAND).unwrap() != 0 {
                break;
            }
            self.tick(false);
        }
        let size = self.memory.read_u8(EE_COMMAND).unwrap() as usize;
        assert!(size >= 16);
        let bytes = self.memory.read(EE_COMMAND, size).unwrap().to_vec();
        self.memory.write_u32(EE_COMMAND, 0).unwrap();
        self.arm();
        bytes
    }
    fn call(&mut self) {
        let mut request = rpc(wire::CMD_RPC_CALL);
        for (at, value) in [
            (32, 1),
            (36, 0),
            (40, EE_RESULT),
            (44, PAYLOAD as u32),
            (48, 1),
            (52, self.server),
        ] {
            put(&mut request, at, value);
        }
        self.command(&request);
    }
    fn start_guest(&mut self) -> (u32, u32) {
        let id = self.hle.load_module(&mut self.memory, &irx()).unwrap();
        let base = self.hle.bios().module_status(id).unwrap().base;
        self.hle.start_module(&mut self.memory, id, &[]).unwrap();
        (id, base)
    }
    fn finish(&mut self, module: u32, base: u32, expected_native: &[u8]) {
        for _ in 0..2048 {
            self.tick(true);
            if self.memory.read_u8(EE_COMMAND).unwrap() != 0
                && self.hle.bios().module_status(module).unwrap().state == ModuleState::Returned(0)
            {
                break;
            }
        }
        let end = self.take();
        let header = CommandHeader::decode(&end).unwrap();
        assert_eq!(
            (header.command, header.data_size, header.destination),
            (wire::CMD_RPC_END, PAYLOAD as u32, EE_RESULT)
        );
        assert_eq!(self.memory.read(EE_RESULT, PAYLOAD).unwrap(), rpc_payload());
        assert_eq!(
            self.memory.read(NATIVE_DESTINATION, PAYLOAD).unwrap(),
            expected_native
        );
        assert_eq!(
            self.hle.bios().module_status(module).unwrap().state,
            ModuleState::Returned(0)
        );
        assert_eq!(
            self.memory.read_u32(0x1c00_0000 | (base + 0xa08)).unwrap(),
            u32::MAX
        );
        assert_eq!(
            self.memory.read_u32(0x1c00_0000 | (base + 0xa0c)).unwrap(),
            0x66
        );
        let dma = self.hle.bios().sif_dma().snapshot();
        assert_eq!(
            (
                dma.requests_submitted,
                dma.requests_completed,
                dma.requests_cancelled
            ),
            (1, 1, 0)
        );
        assert_eq!(
            (
                dma.active_requests,
                dma.queued_requests,
                dma.source_bytes_accepted
            ),
            (0, 0, PAYLOAD as u64)
        );
        assert_eq!((self.calls.get(), self.completions.get()), (1, 1));
    }
    fn reject_return(&mut self, expected: &'static str) {
        for _ in 0..128 {
            self.tick(false);
            if let Err(error) = self.hle.advance_bios(&mut self.memory, 1) {
                assert!(matches!(
                    error,
                    HleError::Bios(ps2::iop_bios::Error::Invalid(reason)) if reason == expected
                ));
                return;
            }
        }
        panic!("the actual module return must reach the ownership guard");
    }
}

#[test]
fn guest_native_request_waits_for_blocked_rpc_owner_and_preserves_live_source() {
    let mut p = Peer::new();
    p.memory.write_u32(0x1000_c000, 0).unwrap();
    p.call();
    for _ in 0..16 {
        p.tick(false);
    }
    assert_eq!(p.calls.get(), 1);
    assert_eq!(p.completions.get(), 0);
    assert_eq!(p.memory.sif.fifo[0].free(), 0);
    let (module, base) = p.start_guest();
    for _ in 0..96 {
        p.tick(true);
    }
    let dma = p.hle.bios().sif_dma().snapshot();
    assert_eq!(
        (
            dma.requests_submitted,
            dma.active_requests,
            dma.queued_requests
        ),
        (1, 0, 1)
    );
    assert_eq!(p.memory.read_u32(0x1c00_0000 | (base + 0xa08)).unwrap(), 1);
    assert_eq!(
        p.memory.read(NATIVE_DESTINATION, PAYLOAD).unwrap(),
        vec![0xcc; PAYLOAD]
    );
    let mut expected = native_payload();
    expected[..4].copy_from_slice(&0x9876_1234u32.to_le_bytes());
    p.memory
        .write_u32(0x1c00_0000 | (base + 0x600), 0x9876_1234)
        .unwrap();
    p.arm();
    p.finish(module, base, &expected);
}

#[test]
fn rpc_response_waits_for_blocked_native_owner_without_false_or_stale_completion() {
    let mut p = Peer::new();
    p.memory.write_u32(0x1000_c000, 0).unwrap();
    let (module, base) = p.start_guest();
    for _ in 0..96 {
        p.tick(true);
    }
    assert_eq!(p.hle.bios().sif_dma().snapshot().active_requests, 1);
    assert_eq!(p.memory.sif.fifo[0].free(), 0);
    let source = p.memory.iop_hardware.dma.channels[9].madr;
    let transfers_started = p.hle.snapshot().transfers_started;
    p.call();
    for _ in 0..32 {
        p.tick(true);
    }
    assert_eq!(p.calls.get(), 1);
    assert_eq!(p.completions.get(), 0);
    assert_eq!(p.hle.snapshot().transfers_started, transfers_started);
    assert_eq!(p.hle.bios().sif_dma().snapshot().active_requests, 1);
    assert_eq!(p.memory.iop_hardware.dma.channels[9].madr, source);
    assert_eq!(
        p.memory.read(EE_RESULT, PAYLOAD).unwrap(),
        vec![0xbb; PAYLOAD]
    );
    let offset = (source - base - 0x600) as usize;
    assert!(offset > 128 && offset < PAYLOAD);
    let mut expected = native_payload();
    expected[offset..offset + 4].copy_from_slice(&0xabcd_3344u32.to_le_bytes());
    p.memory
        .write_u32(0x1c00_0000 | source, 0xabcd_3344)
        .unwrap();
    p.arm();
    p.finish(module, base, &expected);
    assert_eq!(p.hle.snapshot().transfers_started, transfers_started + 2); // Result then END, exactly once.
}

#[test]
fn nonresident_module_cannot_release_an_image_still_read_by_native_dma() {
    let mut p = Peer::new();
    p.memory.write_u32(0x1000_c000, 0).unwrap();
    let mut image = irx();
    return_after_first_stat(&mut image, 1); // MODULE_NO_RESIDENT_END.
    let module = p.hle.load_module(&mut p.memory, &image).unwrap();
    let before = p.hle.bios().module_status(module).unwrap();
    p.hle.start_module(&mut p.memory, module, &[]).unwrap();
    let allocations = p.hle.bios().sysmem().snapshot().allocations;
    p.reject_return("NO_RESIDENT image still has live DMA sources");
    let retained = p.hle.bios().module_status(module).unwrap();
    assert_eq!((retained.base, retained.size), (before.base, before.size));
    assert!(matches!(retained.state, ModuleState::Starting(_)));
    assert_eq!(p.hle.bios().module_return(module), None);
    assert_eq!(p.hle.bios().sysmem().snapshot().allocations, allocations);
    assert!(
        p.hle
            .bios()
            .sif_dma()
            .references_range(before.base, before.size)
    );
    let dma = p.hle.bios().sif_dma().snapshot();
    assert_eq!((dma.active_requests, dma.requests_completed), (1, 0));
    assert_eq!(p.memory.sif.fifo[0].free(), 0);
    let source = p.memory.iop_hardware.dma.channels[9].madr;
    assert!(source < before.base + 0x600 + PAYLOAD as u32);
    assert_eq!(
        p.memory
            .read(0x1c00_0000 | (before.base + 0x600), PAYLOAD)
            .unwrap(),
        native_payload()
    );
    assert_eq!(
        p.memory.read(NATIVE_DESTINATION, PAYLOAD).unwrap(),
        vec![0xcc; PAYLOAD]
    );
}

#[test]
fn module_arguments_are_retained_while_native_dma_reads_the_actual_argv_string() {
    let mut p = Peer::new();
    p.memory.write_u32(0x1000_c000, 0).unwrap();
    let mut image = irx();
    source_from_entry(&mut image, &[0x8ca8_0000, 0]); // LW t0,0(argv), load delay.
    return_after_first_stat(&mut image, 0);
    let module = p.hle.load_module(&mut p.memory, &image).unwrap();
    let base = p.hle.bios().module_status(module).unwrap().base;
    let argument = vec![0x5a; PAYLOAD];
    p.hle
        .start_module(&mut p.memory, module, &[&argument])
        .unwrap();
    let allocations = p.hle.bios().sysmem().snapshot().allocations;
    p.reject_return("module arguments still have live DMA sources");
    let source = p.memory.read_u32(0x1c00_0000 | (base + 0x400)).unwrap();
    assert!(
        allocations
            .iter()
            .any(|b| source >= b.address && source + PAYLOAD as u32 <= b.address + b.size)
    );
    assert_eq!(
        p.memory.read(0x1c00_0000 | source, PAYLOAD).unwrap(),
        argument
    );
    assert_eq!(p.hle.bios().sysmem().snapshot().allocations, allocations);
    assert_eq!(p.hle.bios().module_return(module), None);
    assert!(matches!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Starting(_)
    ));
    assert!(
        p.hle
            .bios()
            .sif_dma()
            .references_range(source, PAYLOAD as u32)
    );
    assert_eq!(p.hle.bios().sif_dma().snapshot().requests_completed, 0);
    assert_eq!(p.memory.sif.fifo[0].free(), 0);
}

#[test]
fn deleted_entry_stack_is_retained_while_native_dma_reads_its_live_storage() {
    let mut p = Peer::new();
    p.memory.write_u32(0x1000_c000, 0).unwrap();
    let mut image = irx();
    source_from_entry(&mut image, &[0x27a8_fb00]); // t0=SP-0x500, inside the 2KiB stack.
    return_after_first_stat(&mut image, 0);
    let module = p.hle.load_module(&mut p.memory, &image).unwrap();
    let base = p.hle.bios().module_status(module).unwrap().base;
    let thread = p.hle.start_module(&mut p.memory, module, &[]).unwrap();
    let config = p.hle.bios().kernel().thread_status(thread).unwrap().config;
    let allocations = p.hle.bios().sysmem().snapshot().allocations;
    let stack = p
        .memory
        .read(0x1c00_0000 | config.stack_base, config.stack_size as usize)
        .unwrap()
        .to_vec();
    p.reject_return("deleted thread stack still has live DMA sources");
    let source = p.memory.read_u32(0x1c00_0000 | (base + 0x400)).unwrap();
    assert!(
        source >= config.stack_base
            && source + PAYLOAD as u32 <= config.stack_base + config.stack_size
    );
    assert_eq!(p.hle.bios().module_return(module), Some(0)); // Actual return happened; cleanup was rejected.
    assert_eq!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!(p.hle.bios().sysmem().snapshot().allocations, allocations);
    assert_eq!(
        p.memory
            .read(0x1c00_0000 | config.stack_base, config.stack_size as usize)
            .unwrap(),
        stack
    );
    assert!(
        p.hle
            .bios()
            .sif_dma()
            .references_range(config.stack_base, config.stack_size)
    );
    assert_eq!(p.hle.bios().sif_dma().snapshot().requests_completed, 0);
    assert_eq!(p.memory.sif.fifo[0].free(), 0);
}
