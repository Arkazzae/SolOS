//! Guest RPC imports, real R3000A handlers and both physical SIF directions.
use ps2::{
    Memory,
    iop_bios::ModuleState,
    iop_hle::{BOOT_END, COMMAND_BUFFER, COMMAND_INITIALIZED, IopHle, SIF_INITIALIZED},
    sif_rpc::{self as wire, CommandHeader},
};

const EE_COMMAND: u32 = 0x40000;
const EE_SOURCE: u32 = 0x50000;
const EE_RESULT: u32 = 0x70000;
const EE_CLIENT: u32 = 0x71000;
const EE_REQUEST: u32 = 0x72000;
const EE_SERVER: u32 = 0x81000;
const EE_SERVER_BUFFER: u32 = 0x82000;
const SID: u32 = 0x80000701;
const REMOTE_SID: u32 = 0x80000704;
const GP: u32 = 0x380;
const OUTPUT: u32 = 0x600;
const SERVER: u32 = 0x800;
const QUEUE: u32 = 0x880;
const INPUT: u32 = 0x1000;
const RESULT: u32 = 0x1400;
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
#[derive(Default)]
struct Code {
    words: Vec<u32>,
    relocations: Vec<(u32, u32)>,
}
impl Code {
    fn emit(&mut self, instruction: u32) {
        self.words.push(instruction);
    }
    fn addr(&mut self, register: u32, offset: u32) {
        self.emit(0x27800000 | (register << 16) | u32::from(offset.wrapping_sub(GP) as u16));
    }
    fn constant(&mut self, register: u32, value: u32) {
        self.emit(0x3c000000 | (register << 16) | value >> 16);
        self.emit(0x34000000 | (register << 21) | (register << 16) | (value & 65535));
    }
    fn call(&mut self, stub: u32) {
        self.relocations.push((self.words.len() as u32 * 4, 4));
        self.emit(0x0c000000 | (stub / 4));
        self.emit(0);
    }
}
fn irx(code: Code, imports: &[u16], handler: &[u32], thread_id: bool) -> Vec<u8> {
    const LOAD: usize = 0x100;
    const INFO: usize = 0x900;
    const SECTIONS: usize = 0x940;
    const RELOCATIONS: usize = 0x9a0;
    let mut bytes = vec![0; RELOCATIONS + code.relocations.len() * 8];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut bytes, 16, 0xff80);
    half(&mut bytes, 18, 8);
    put(&mut bytes, 20, 1);
    put(&mut bytes, 28, 52);
    put(&mut bytes, 32, SECTIONS as u32);
    half(&mut bytes, 40, 52);
    half(&mut bytes, 42, 32);
    half(&mut bytes, 44, 2);
    half(&mut bytes, 46, 40);
    half(&mut bytes, 48, 2);
    for (i, value) in [
        0x70000080,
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
        0x800,
        0x2000,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut bytes, 52 + i * 4, value);
    }
    for (i, value) in [u32::MAX, 0, GP, 0x600, 0x200, 0x1800]
        .into_iter()
        .enumerate()
    {
        put(&mut bytes, INFO + i * 4, value);
    }
    assert!(code.words.len() * 4 <= 0x200);
    for (i, instruction) in code.words.into_iter().enumerate() {
        put(&mut bytes, LOAD + i * 4, instruction);
    }
    for (i, &instruction) in handler.iter().enumerate() {
        put(&mut bytes, LOAD + 0x200 + i * 4, instruction);
    }
    for (table, library, ordinals) in [
        (0x400, *b"sifcmd\0\0", imports),
        (
            0x480,
            *b"thbase\0\0",
            if thread_id { &[20][..] } else { &[] },
        ),
    ] {
        if ordinals.is_empty() {
            continue;
        }
        put(&mut bytes, LOAD + table, 0x41e00000);
        half(&mut bytes, LOAD + table + 8, 0x101);
        bytes[LOAD + table + 12..LOAD + table + 20].copy_from_slice(&library);
        for (i, &ordinal) in ordinals.iter().enumerate() {
            put(&mut bytes, LOAD + table + 20 + i * 8, 0x03e00008);
            put(
                &mut bytes,
                LOAD + table + 24 + i * 8,
                0x24000000 | u32::from(ordinal),
            );
        }
    }
    put(&mut bytes, SECTIONS + 44, 9);
    put(&mut bytes, SECTIONS + 56, RELOCATIONS as u32);
    put(&mut bytes, SECTIONS + 60, code.relocations.len() as u32 * 8);
    put(&mut bytes, SECTIONS + 76, 8);
    for (i, (offset, kind)) in code.relocations.into_iter().enumerate() {
        put(&mut bytes, RELOCATIONS + i * 8, offset);
        put(&mut bytes, RELOCATIONS + i * 8 + 4, kind);
    }
    bytes
}
fn server_irx() -> Vec<u8> {
    let mut c = Code::default();
    c.emit(0x27bdffe0);
    c.emit(0x24040000);
    c.call(0x414); // InitRpc.
    c.call(0x494); // Actual GetThreadId.
    c.emit(0x00402821);
    c.addr(4, QUEUE);
    c.call(0x424); // SetRpcQueue.
    c.addr(4, SERVER);
    c.constant(5, SID);
    c.addr(6, 0x200);
    c.addr(7, INPUT);
    c.emit(0xafa00010);
    c.emit(0xafa00014);
    c.addr(8, QUEUE);
    c.emit(0xafa80018);
    c.call(0x41c); // RegisterRpc, including three actual stack arguments.
    c.addr(4, QUEUE);
    c.call(0x42c); // RpcLoop never returns while registered.
    c.emit(0x0000000d);
    let handler = [
        0x8ca80000, // Real argument data from the previous DMA10 transfer.
        0xaf840284, // function -> OUTPUT+4.
        0xaf850288, // input pointer -> OUTPUT+8.
        0xaf86028c, // input size -> OUTPUT+12.
        0x8f890280, // Invocation counter.
        0x25080007, 0x25290001, 0xaf890280, 0xaca80000,
        0x00a01021, // Return the actual input/result buffer pointer.
        0x03e00008, 0xaf9c0290, // Actual return delay slot stores GP.
    ];
    irx(c, &[14, 17, 19, 22], &handler, true)
}
fn client_irx(nowait: bool) -> Vec<u8> {
    let mut c = Code::default();
    c.emit(0x27bdffd0);
    c.emit(0xaf9f02a0);
    c.emit(0x24040000);
    c.call(0x414); // InitRpc.
    c.addr(4, SERVER); // ClientData uses a distinct module's +SERVER RAM.
    c.constant(5, REMOTE_SID);
    c.emit(0x24060000);
    c.call(0x41c); // Synchronous BindRpc.
    c.emit(0xaf820280);
    c.addr(4, SERVER);
    c.emit(0x24050017);
    c.emit(0x24060000 | u32::from(nowait));
    c.addr(7, INPUT);
    c.emit(0x24080004);
    c.emit(0xafa80010);
    c.addr(8, RESULT);
    c.emit(0xafa80014);
    c.emit(0x24080004);
    c.emit(0xafa80018);
    c.emit(0xafa0001c);
    c.emit(0xafa00020);
    c.call(0x424); // Synchronous CallRpc, with all five stack arguments.
    c.emit(0xaf820284);
    if nowait {
        let retry = c.words.len();
        c.addr(4, SERVER);
        c.call(0x42c); // CheckStat polls the actual raw-completion packet.
        c.emit(0xaf82028c);
        let offset = retry as i32 - c.words.len() as i32 - 1;
        c.emit(0x14400000 | u32::from(offset as u16));
        c.emit(0);
    }
    c.emit(0x8f9f02a0);
    c.emit(0x24020000);
    c.emit(0x03e00008);
    c.emit(0xaf820288);
    irx(c, &[14, 15, 16, 18], &[], false)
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
    let mut b = frame(command, 64, 0);
    for (at, value) in [(16, 0x50005), (20, EE_REQUEST), (24, 42), (28, EE_CLIENT)] {
        put(&mut b, at, value);
    }
    b
}
struct Peer {
    memory: Memory,
    hle: IopHle,
}
impl Peer {
    fn cold() -> Self {
        let mut memory = Memory::new();
        let hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
        memory.write_u32(0x1000e000, 1).unwrap();
        let mut p = Self { memory, hle };
        p.arm();
        p
    }
    fn new() -> Self {
        let mut p = Self::cold();
        p.ready();
        p
    }
    fn ready(&mut self) {
        let mut init = frame(wire::CMD_INIT, 20, 0);
        put(&mut init, 16, EE_COMMAND);
        self.command(&init);
        assert_eq!(word(&self.take(), 8), wire::CMD_SET_SREG);
        self.command(&frame(wire::CMD_INIT, 16, 1));
        self.ticks(3, false);
    }
    fn arm(&mut self) {
        self.memory.write_u32(0x1000e010, 1 << 5).unwrap();
        self.memory.write_u32(0x1000c000, 0x184).unwrap();
    }
    fn send(&mut self, destination: u32, bytes: &[u8], command: bool) {
        let qwc = bytes.len().div_ceil(16);
        let mut source = vec![0; 16 + qwc * 16];
        put(
            &mut source,
            0,
            destination | if command { 0xc0000000 } else { 0 },
        );
        put(&mut source, 4, qwc as u32 * 4);
        source[16..16 + bytes.len()].copy_from_slice(bytes);
        self.memory.load(EE_SOURCE, &source).unwrap();
        for (address, value) in [
            (0x1000c410, EE_SOURCE),
            (0x1000c420, qwc as u32 + 1),
            (0x1000c400, 0x100),
        ] {
            self.memory.write_u32(address, value).unwrap();
        }
    }
    fn command(&mut self, bytes: &[u8]) {
        self.send(COMMAND_BUFFER, bytes, true);
    }
    fn ticks(&mut self, n: usize, guest: bool) {
        for _ in 0..n {
            self.memory.advance(1);
            assert_eq!(self.memory.device_error, None);
            self.hle.pump(&mut self.memory, 16).unwrap();
            if guest {
                self.hle.advance_bios(&mut self.memory, 1).unwrap();
            }
        }
    }
    fn take(&mut self) -> Vec<u8> {
        for _ in 0..2048 {
            if self.memory.read_u8(EE_COMMAND).unwrap() != 0 {
                break;
            }
            self.ticks(1, true);
        }
        let size = self.memory.read_u8(EE_COMMAND).unwrap() as usize;
        assert!(size >= 16, "no real command DMA arrived");
        let bytes = self.memory.read(EE_COMMAND, size).unwrap().to_vec();
        self.memory.write_u32(EE_COMMAND, 0).unwrap();
        self.arm();
        bytes
    }
    fn start(&mut self, image: &[u8]) -> (u32, u32) {
        let id = self.hle.load_module(&mut self.memory, image).unwrap();
        let base = self.hle.bios().module_status(id).unwrap().base;
        self.hle.start_module(&mut self.memory, id, &[]).unwrap();
        (id, base)
    }
    fn iop_word(&self, address: u32) -> u32 {
        self.memory.read_u32(0x1c000000 | address).unwrap()
    }
    fn bind(&mut self, sid: u32) -> (u32, u32) {
        let mut bind = rpc(wire::CMD_RPC_BIND);
        put(&mut bind, 32, sid);
        self.command(&bind);
        let end = self.take();
        assert_eq!(
            (word(&end, 8), word(&end, 32)),
            (wire::CMD_RPC_END, wire::CMD_RPC_BIND)
        );
        (word(&end, 36), word(&end, 40))
    }
    fn guest_server(&mut self) -> (u32, u32) {
        assert_eq!(self.bind(SID), (0, 0));
        let (id, base) = self.start(&server_irx());
        self.ticks(256, true);
        assert_eq!(self.iop_word(base + SERVER), SID);
        assert_eq!(self.iop_word(base + OUTPUT), 0);
        assert_eq!(self.bind(SID), (base + SERVER, base + INPUT));
        (id, base)
    }
    fn call_server(&mut self, base: u32, bytes: &[u8], mode: u32) {
        self.send(base + INPUT, bytes, false);
        self.ticks(32, false);
        let mut call = rpc(wire::CMD_RPC_CALL);
        for (at, value) in [
            (32, 0x37),
            (36, bytes.len() as u32),
            (40, EE_RESULT),
            (44, bytes.len() as u32),
            (48, mode),
            (52, base + SERVER),
        ] {
            put(&mut call, at, value);
        }
        self.command(&call);
    }
}

#[test]
fn init_rpc_import_waits_for_both_actual_peer_handshakes() {
    let mut p = Peer::cold();
    let (module, base) = p.start(&client_irx(false));
    p.ticks(64, true);
    assert_eq!(p.memory.read_u8(EE_COMMAND).unwrap(), 0);
    assert_eq!(p.memory.sif.fifo[0].len(), 0);
    assert!(!p.hle.snapshot().command_initialized);
    assert!(!p.hle.snapshot().peer_rpc_initialized);
    assert_eq!(p.iop_word(base + SERVER + 36), 0);
    assert!(matches!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Starting(_)
    ));
    let mut init = frame(wire::CMD_INIT, 20, 0);
    put(&mut init, 16, EE_COMMAND);
    p.command(&init);
    assert_eq!(word(&p.take(), 8), wire::CMD_SET_SREG);
    p.ticks(64, true);
    assert_eq!(p.memory.read_u8(EE_COMMAND).unwrap(), 0);
    assert!(!p.hle.snapshot().peer_rpc_initialized);
    p.command(&frame(wire::CMD_INIT, 16, 1));
    let bind = p.take();
    assert_eq!(
        (word(&bind, 8), word(&bind, 32)),
        (wire::CMD_RPC_BIND, REMOTE_SID)
    );
    assert!(p.hle.snapshot().peer_rpc_initialized);
}

#[test]
fn actual_guest_handler_runs_once_then_live_result_waits_for_physical_dma() {
    let mut p = Peer::new();
    let (_module, base) = p.guest_server();
    let mut expected: Vec<u8> = (0..PAYLOAD / 4)
        .flat_map(|i| (0x12340000u32 + i as u32).to_le_bytes())
        .collect();
    p.memory.load(EE_RESULT, &vec![0xcc; PAYLOAD]).unwrap();
    p.memory.write_u32(0x1000c000, 0).unwrap();
    p.call_server(base, &expected, 1);
    p.ticks(3, false);
    assert_eq!(
        p.iop_word(base + OUTPUT),
        0,
        "receiving a CALL is not executing its handler"
    );
    p.ticks(160, true);
    assert_eq!(p.iop_word(base + OUTPUT), 1);
    assert_eq!(p.iop_word(base + OUTPUT + 4), 0x37);
    assert_eq!(p.iop_word(base + OUTPUT + 8), base + INPUT);
    assert_eq!(p.iop_word(base + OUTPUT + 12), PAYLOAD as u32);
    assert_eq!(p.iop_word(base + OUTPUT + 16), base + GP);
    assert_eq!(p.memory.sif.fifo[0].free(), 0);
    assert_eq!(
        p.memory.read(EE_RESULT, PAYLOAD).unwrap(),
        vec![0xcc; PAYLOAD]
    );
    let unread = p.memory.iop_hardware.dma.channels[9].madr;
    let offset = (unread - base - INPUT) as usize;
    assert!(offset > 128 && offset < PAYLOAD);
    let first = word(&expected, 0) + 7;
    put(&mut expected, 0, first);
    put(&mut expected, offset, 0xabcdef12);
    p.memory.write_u32(0x1c000000 | unread, 0xabcdef12).unwrap();
    p.ticks(64, true);
    assert_eq!(
        p.iop_word(base + OUTPUT),
        1,
        "backpressure must not rerun the handler"
    );
    p.arm();
    let end = p.take();
    let header = CommandHeader::decode(&end).unwrap();
    assert_eq!(
        (header.command, header.data_size, header.destination),
        (wire::CMD_RPC_END, PAYLOAD as u32, EE_RESULT)
    );
    assert_eq!(p.memory.read(EE_RESULT, PAYLOAD).unwrap(), expected);
    assert_eq!(p.iop_word(base + OUTPUT), 1);
}

#[test]
fn guest_result_without_end_command_publishes_raw_completion_after_data() {
    let mut p = Peer::new();
    let (_module, base) = p.guest_server();
    p.memory.load(EE_REQUEST, &[0xa5; 64]).unwrap();
    p.memory.write_u32(EE_RESULT, 0xcccccccc).unwrap();
    p.call_server(base, &0x1234u32.to_le_bytes(), 0);
    for _ in 0..512 {
        p.ticks(1, true);
        if p.memory.read_u32(EE_REQUEST + 16).unwrap() == 0 {
            break;
        }
    }
    assert_eq!(p.memory.read_u32(EE_RESULT).unwrap(), 0x123b);
    assert_eq!(p.memory.read_u32(EE_REQUEST + 16).unwrap(), 0);
    assert_eq!(p.memory.read_u32(EE_REQUEST + 24).unwrap(), 0);
    assert_eq!(p.memory.read_u8(EE_COMMAND).unwrap(), 0);
    assert_eq!(p.iop_word(base + OUTPUT), 1);
}

#[test]
fn iop_client_bind_and_call_wait_for_real_ee_end_packets() {
    let mut p = Peer::new();
    let (module, base) = p.start(&client_irx(false));
    p.memory
        .write_u32(0x1c000000 | (base + INPUT), 0x11223344)
        .unwrap();
    p.memory
        .load(0x1c000000 | (base + OUTPUT), &[0xcc; 12])
        .unwrap();
    let bind = p.take();
    assert_eq!(
        (word(&bind, 8), word(&bind, 32)),
        (wire::CMD_RPC_BIND, REMOTE_SID)
    );
    p.ticks(64, true);
    assert_eq!(p.iop_word(base + SERVER + 36), 0);
    assert_eq!(p.iop_word(base + OUTPUT), 0xcccccccc);
    assert!(matches!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Starting(_)
    ));
    let mut end = frame(wire::CMD_RPC_END, 64, 0);
    end[16..32].copy_from_slice(&bind[16..32]);
    put(&mut end, 32, wire::CMD_RPC_BIND);
    put(&mut end, 36, EE_SERVER);
    put(&mut end, 40, EE_SERVER_BUFFER);
    p.command(&end);
    let call = p.take();
    assert_eq!(
        (word(&call, 8), word(&call, 32), word(&call, 52)),
        (wire::CMD_RPC_CALL, 0x17, EE_SERVER)
    );
    let header = CommandHeader::decode(&call).unwrap();
    assert_eq!(
        (header.data_size, header.destination),
        (4, EE_SERVER_BUFFER)
    );
    assert_eq!(p.memory.read_u32(EE_SERVER_BUFFER).unwrap(), 0x11223344);
    p.ticks(64, true);
    assert_eq!(p.iop_word(base + OUTPUT), 0);
    assert_eq!(p.iop_word(base + OUTPUT + 4), 0xcccccccc);
    assert_eq!(p.iop_word(base + OUTPUT + 8), 0xcccccccc);
    assert!(matches!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Starting(_)
    ));
    let result = 0x55667788u32.to_le_bytes();
    p.send(word(&call, 40), &result, false);
    p.ticks(2, false);
    assert_eq!(p.iop_word(base + RESULT), 0x55667788);
    p.ticks(32, true);
    assert!(matches!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Starting(_)
    ));
    let mut end = frame(wire::CMD_RPC_END, 64, 0);
    end[16..32].copy_from_slice(&call[16..32]);
    put(&mut end, 32, wire::CMD_RPC_CALL);
    p.command(&end);
    p.ticks(128, true);
    assert_eq!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!(p.iop_word(base + RESULT), 0x55667788);
}

#[test]
fn nowait_iop_client_polls_only_the_raw_packet_really_written_by_ee_dma() {
    let mut p = Peer::new();
    let (module, base) = p.start(&client_irx(true));
    p.memory
        .write_u32(0x1c000000 | (base + INPUT), 0x11223344)
        .unwrap();
    p.memory
        .write_u32(0x1c000000 | (base + OUTPUT + 8), 0xcccccccc)
        .unwrap();
    let bind = p.take();
    let mut end = frame(wire::CMD_RPC_END, 64, 0);
    end[16..32].copy_from_slice(&bind[16..32]);
    put(&mut end, 32, wire::CMD_RPC_BIND);
    put(&mut end, 36, EE_SERVER);
    put(&mut end, 40, EE_SERVER_BUFFER);
    p.command(&end);
    let call = p.take();
    assert_eq!((word(&call, 8), word(&call, 48)), (wire::CMD_RPC_CALL, 0));
    let header = CommandHeader::decode(&call).unwrap();
    assert_eq!(
        (header.data_size, header.destination),
        (4, EE_SERVER_BUFFER)
    );
    p.ticks(128, true);
    assert_eq!(p.iop_word(base + OUTPUT + 4), 0); // Actual NOWAIT return.
    assert_eq!(p.iop_word(base + OUTPUT + 8), 0xcccccccc);
    assert_eq!(p.iop_word(base + OUTPUT + 12), 1); // Actual CheckStat sees a busy packet.
    assert!(matches!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Starting(_)
    ));
    p.send(word(&call, 40), &0x8899aabbu32.to_le_bytes(), false);
    p.ticks(4, true);
    assert_eq!(p.iop_word(base + RESULT), 0x8899aabb);
    assert_eq!(p.iop_word(base + OUTPUT + 8), 0xcccccccc);
    let decoded = wire::RpcCall::decode(&call).unwrap();
    p.send(word(&call, 20), &wire::completion(&decoded), false);
    p.ticks(128, true);
    assert_eq!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!(p.iop_word(base + OUTPUT + 12), 0);
    assert_eq!(p.iop_word(base + OUTPUT + 8), 0);
    assert_eq!(p.memory.read_u8(EE_COMMAND).unwrap(), 0); // No fabricated END packet.
}

#[test]
fn reset_cancels_guest_server_sources_and_client_jobs_before_a_fresh_guest_bind() {
    let mut p = Peer::new();
    let (_server, base) = p.guest_server();
    p.memory.load(EE_RESULT, &vec![0xcc; PAYLOAD]).unwrap();
    p.memory.write_u32(0x1000c000, 0).unwrap();
    p.call_server(base, &vec![0x11; PAYLOAD], 1);
    p.ticks(160, true);
    let (_client, _) = p.start(&client_irx(false));
    p.ticks(96, true);
    assert_eq!(p.memory.sif.fifo[0].free(), 0);
    assert_eq!(p.hle.bios().rpc().pending_calls(), 2);
    assert!(
        p.hle
            .bios()
            .sif_dma()
            .references_range(base + INPUT, PAYLOAD as u32)
    );
    let old_heap = p.hle.bios().sysmem();
    let mut reset = frame(wire::CMD_RESET, 104, 0);
    put(&mut reset, 16, 0);
    put(&mut reset, 20, 0);
    p.command(&reset);
    for _ in 0..32 {
        p.ticks(1, false);
        if p.hle.snapshot().reboot_phase.is_some() {
            break;
        }
    }
    assert!(p.hle.snapshot().reboot_phase.is_some());
    p.ticks(1, true); // Quiesce performs actual broker cancellation and RAM wipe.
    assert!(!old_heap.is_active());
    assert_eq!(p.memory.sif.fifo[0].len(), 0);
    assert_eq!(p.memory.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
    assert_eq!(
        p.memory.read(EE_RESULT, PAYLOAD).unwrap(),
        vec![0xcc; PAYLOAD]
    );
    assert_eq!(p.memory.read_u8(EE_COMMAND).unwrap(), 0);
    assert_eq!(p.hle.snapshot().calls_cancelled, 2);
    p.memory
        .write_u32(0x1000f230, SIF_INITIALIZED | COMMAND_INITIALIZED | BOOT_END)
        .unwrap();
    p.ticks(32, true);
    assert_eq!(p.hle.snapshot().reboots_completed, 1);
    assert_eq!(p.hle.snapshot().generation, 1);
    assert_eq!(p.hle.snapshot().reboot_phase, None);
    assert_eq!(p.hle.bios().rpc().pending_calls(), 0);
    assert!(!p.hle.snapshot().servers.iter().any(|s| s.0 == SID));
    p.arm();
    p.ready();
    let (_module, fresh) = p.guest_server();
    assert_eq!(fresh, base); // Same numeric RAM handle, with a new actual bind.
    p.call_server(fresh, &0x7777u32.to_le_bytes(), 1);
    let end = p.take();
    assert_eq!(word(&end, 8), wire::CMD_RPC_END);
    assert_eq!(p.memory.read_u32(EE_RESULT).unwrap(), 0x777e);
    assert_eq!(p.iop_word(fresh + OUTPUT), 1);
}

const EE_DATA: u32 = 0x60000;
const OTHER_DATA_BYTES: u32 = 24;

/// sceSifGetOtherData(SERVER as rd, EE_DATA, RESULT, 24, mode): its result
/// goes to OUTPUT + 4.
fn other_data_irx(nowait: bool) -> Vec<u8> {
    let mut c = Code::default();
    c.emit(0x27bdffd0);
    c.emit(0xaf9f02a0);
    c.emit(0x24040000);
    c.call(0x414); // InitRpc.
    c.addr(4, SERVER);
    c.constant(5, EE_DATA);
    c.addr(6, RESULT);
    c.emit(0x24070000 | OTHER_DATA_BYTES);
    c.emit(0x24080000 | u32::from(nowait));
    c.emit(0xafa80010); // The fifth argument, mode, on the stack.
    c.call(0x41c); // GetOtherData.
    c.emit(0xaf820284);
    c.emit(0x8f9f02a0);
    c.emit(0x24020000);
    c.emit(0x03e00008);
    c.emit(0x27bd0030);
    irx(c, &[14, 23], &[], false)
}

/// The EE's _request_rdata: the data by DMA, then RPC_END naming rd as cd
/// and RDATA as cid, from the EE's own packet pool.
fn ee_sends_other_data(p: &mut Peer, request: &[u8]) -> Vec<u8> {
    let data: Vec<u8> = (0..OTHER_DATA_BYTES as u8).map(|i| i * 3 + 1).collect();
    p.send(word(request, 36), &data, false);
    p.ticks(2, false);
    let mut end = frame(wire::CMD_RPC_END, 64, 0);
    put(&mut end, 16, 0x50007);
    put(&mut end, 20, word(request, 20));
    put(&mut end, 24, 77);
    put(&mut end, 28, word(request, 28));
    put(&mut end, 32, wire::CMD_RPC_RDATA);
    p.command(&end);
    data
}

#[test]
fn iop_get_other_data_waits_for_the_ee_data_and_end() {
    let mut p = Peer::new();
    let (module, base) = p.start(&other_data_irx(false));
    p.memory
        .load(0x1c000000 | (base + OUTPUT), &[0xcc; 8])
        .unwrap();
    let request = p.take();
    assert_eq!(word(&request, 8), wire::CMD_RPC_RDATA);
    assert_eq!(
        (
            word(&request, 28),
            word(&request, 32),
            word(&request, 36),
            word(&request, 40)
        ),
        (base + SERVER, EE_DATA, base + RESULT, OTHER_DATA_BYTES)
    );
    // rd's header names its packet and id, as sceSifGetOtherData sets them.
    assert_eq!(p.iop_word(base + SERVER), word(&request, 20));
    assert_eq!(p.iop_word(base + SERVER + 4), word(&request, 24));
    p.ticks(64, true);
    assert!(matches!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Starting(_)
    ));
    assert_eq!(p.iop_word(base + OUTPUT + 4), 0xcccccccc);
    let data = ee_sends_other_data(&mut p, &request);
    p.ticks(128, true);
    assert_eq!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!(p.iop_word(base + OUTPUT + 4), 0);
    let received = p
        .memory
        .read(0x1c000000 | (base + RESULT), data.len())
        .unwrap()
        .to_vec();
    assert_eq!(received, data);
    assert_eq!(p.iop_word(base + SERVER), 0, "_request_end clears pkt_addr");
}

#[test]
fn nowait_iop_get_other_data_returns_at_once() {
    let mut p = Peer::new();
    let (module, base) = p.start(&other_data_irx(true));
    let request = p.take();
    assert_eq!(word(&request, 8), wire::CMD_RPC_RDATA);
    p.ticks(64, true);
    assert_eq!(
        p.hle.bios().module_status(module).unwrap().state,
        ModuleState::Returned(0)
    );
    assert_eq!(p.iop_word(base + OUTPUT + 4), 0);
    assert_eq!(p.iop_word(base + SERVER + 8), u32::MAX, "no semaphore");
    let data = ee_sends_other_data(&mut p, &request);
    p.ticks(16, false);
    let received = p
        .memory
        .read(0x1c000000 | (base + RESULT), data.len())
        .unwrap()
        .to_vec();
    assert_eq!(received, data);
    assert_eq!(p.iop_word(base + SERVER), 0);
}
