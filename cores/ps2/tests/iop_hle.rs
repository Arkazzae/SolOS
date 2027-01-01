use ps2::Memory;
use ps2::disc_fs::DiscFs;
use ps2::iop_hle::{
    COMMAND_BUFFER, COMMAND_INITIALIZED, HleError, IOP_HEAP_SID, IopHle, RpcService,
};
use ps2::sif_rpc::{self as wire, CommandHeader};
use std::{cell::Cell, rc::Rc};
#[path = "support/hle_disc.rs"]
mod hle_disc;

const EE_BUFFER: u32 = 0x40000;
const SOURCE: u32 = 0x50000;
const RECV: u32 = 0x70000;
const REQUEST: u32 = 0x72000;
const CLIENT: u32 = 0x71000;

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn get(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn packet(command: u32, size: usize, opt: u32) -> Vec<u8> {
    let mut bytes = vec![0xa5; size];
    CommandHeader {
        packet_size: size as u8,
        data_size: 0,
        destination: 0,
        command,
        option: opt,
    }
    .encode_into(&mut bytes)
    .unwrap();
    bytes
}
fn rpc(command: u32) -> Vec<u8> {
    let mut bytes = packet(command, 64, 0);
    put(&mut bytes, 16, 0x0005_0005);
    put(&mut bytes, 20, REQUEST);
    put(&mut bytes, 24, 42);
    put(&mut bytes, 28, CLIENT);
    bytes
}
fn setup() -> (Memory, IopHle) {
    let mut memory = Memory::new();
    let service = IopHle::boot(&mut memory).unwrap();
    memory.write_u32(0x1000_e000, 1).unwrap();
    arm_ee(&mut memory);
    (memory, service)
}
fn arm_ee(memory: &mut Memory) {
    memory.write_u32(0x1000_e010, 1 << 5).unwrap();
    memory.write_u32(0x1000_c000, 0x184).unwrap();
}
fn send(memory: &mut Memory, destination: u32, bytes: &[u8], interrupt: bool, end: bool) {
    let qwc = bytes.len().div_ceil(16);
    let mut buffer = vec![0; 16 + qwc * 16];
    put(
        &mut buffer,
        0,
        destination | (u32::from(interrupt) << 30) | (u32::from(end) << 31),
    );
    put(&mut buffer, 4, qwc as u32 * 4);
    buffer[16..16 + bytes.len()].copy_from_slice(bytes);
    memory.load(SOURCE, &buffer).unwrap();
    memory.write_u32(0x1000_c410, SOURCE).unwrap();
    memory.write_u32(0x1000_c420, qwc as u32 + 1).unwrap();
    memory.write_u32(0x1000_c400, 0x100).unwrap(); // Fixed SIF direction, DIR ignored.
}
fn command(memory: &mut Memory, bytes: &[u8]) {
    send(memory, COMMAND_BUFFER, bytes, true, true);
}
fn pump(memory: &mut Memory, service: &mut IopHle, steps: usize) -> Result<(), HleError> {
    for _ in 0..steps {
        memory.advance(1);
        assert_eq!(memory.device_error, None);
        service.pump(memory, 16)?;
    }
    Ok(())
}
fn take_command(memory: &mut Memory) -> Vec<u8> {
    let size = memory.read_u8(EE_BUFFER).unwrap() as usize;
    assert!(size >= 16);
    let bytes = memory.read(EE_BUFFER, size).unwrap().to_vec();
    memory.write_u32(EE_BUFFER, 0).unwrap();
    arm_ee(memory);
    bytes
}
fn ready(memory: &mut Memory, service: &mut IopHle) {
    let mut init = packet(wire::CMD_INIT, 20, 0);
    put(&mut init, 16, EE_BUFFER);
    command(memory, &init);
    pump(memory, service, 3).unwrap();
    let notice = take_command(memory);
    assert_eq!(get(&notice, 8), wire::CMD_SET_SREG);
    assert_eq!((get(&notice, 16), get(&notice, 20)), (0, 1));
    command(memory, &packet(wire::CMD_INIT, 16, 1));
    pump(memory, service, 2).unwrap();
    assert!(service.snapshot().peer_rpc_initialized);
}
fn bind(memory: &mut Memory, service: &mut IopHle, sid: u32) -> (u32, u32) {
    let mut request = rpc(wire::CMD_RPC_BIND);
    put(&mut request, 32, sid);
    command(memory, &request);
    pump(memory, service, 3).unwrap();
    let response = take_command(memory);
    assert_eq!(get(&response, 8), wire::CMD_RPC_END);
    assert_eq!(get(&response, 32), wire::CMD_RPC_BIND);
    assert_eq!(get(&response, 28), CLIENT);
    (get(&response, 36), get(&response, 40))
}
fn call(
    memory: &mut Memory,
    server: u32,
    buffer: u32,
    function: u32,
    arg: u32,
    receive_size: u32,
    mode: u32,
) {
    send(memory, buffer, &arg.to_le_bytes(), false, false);
    // This is a real separate extra-data DMA, before the command descriptor.
    memory.advance(1);
    let mut request = rpc(wire::CMD_RPC_CALL);
    for (offset, value) in [
        (32, function),
        (36, 4),
        (40, RECV),
        (44, receive_size),
        (48, mode),
        (52, server),
    ] {
        put(&mut request, offset, value);
    }
    command(memory, &request);
}

#[test]
fn the_idle_horizon_ends_at_a_bus_irq_or_pending_transport() {
    let (mut memory, mut service) = setup();
    assert_eq!(service.idle_ticks(&memory), u64::MAX);
    service.advance_bios(&mut memory, 1_000_000_000).unwrap();
    assert_eq!(service.bios().kernel().now(), 1_000_000_000);
    memory.iop_hardware.interrupt_status |= 8;
    assert_eq!(service.idle_ticks(&memory), 0);
    memory.iop_hardware.interrupt_status &= !8;
    assert_eq!(service.idle_ticks(&memory), u64::MAX - 1_000_000_000);
    command(&mut memory, &packet(wire::CMD_INIT, 16, 1));
    assert_eq!(service.idle_ticks(&memory), 0);
}

#[test]
fn command_ready_advertises_real_reserved_buffers_and_an_armed_receiver_only() {
    let raw = Memory::new();
    assert_eq!(raw.read_u32(0x1000_f230).unwrap(), 0);
    let (memory, service) = setup();
    assert_eq!(memory.read_u32(0x1000_f210).unwrap(), COMMAND_BUFFER);
    assert_eq!(memory.read_u32(0x1000_f230).unwrap(), 0x30000);
    assert_eq!(
        memory.read(0x1c00_0000 | COMMAND_BUFFER, 128).unwrap(),
        [0; 128]
    );
    assert_ne!(memory.iop_hardware.dma.channels[10].chcr & (1 << 24), 0);
    let state = service.snapshot();
    assert!(!state.command_initialized && !state.rpc_initialized && !state.peer_rpc_initialized);
    assert_eq!(state.ee_buffer, None);
    assert_eq!(state.servers.len(), 1);
    assert_eq!(state.servers[0].0, IOP_HEAP_SID);
}

struct GuestJob {
    begins: Rc<Cell<u32>>,
    polls: Rc<Cell<u32>>,
    completed: Rc<Cell<u32>>,
    active: Option<(u32, u32, u32)>,
}
impl RpcService for GuestJob {
    fn call(
        &mut self,
        _function: u32,
        _buffer: u32,
        _size: u32,
        _reply: u32,
        _memory: &mut Memory,
        _disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        panic!("deferred job must use its BIOS-aware begin entry")
    }
    fn begin(
        &mut self,
        call: ps2::iop_hle::ServiceCall,
        context: ps2::iop_hle::ServiceContext<'_>,
    ) -> Result<ps2::iop_hle::RpcOutcome, HleError> {
        assert!(self.active.is_none());
        self.begins.set(self.begins.get() + 1);
        let code = context.bios.sysmem().allocate(256).unwrap();
        // Actual R3000A instructions, not a host result-producing callback.
        let words = [
            0x3c08_0000 | (call.reply_buffer >> 16),
            0x3508_0000 | (call.reply_buffer & 65535),
            0x2409_1234,
            0xad09_0000,
            0x03e0_0008,
            0,
        ];
        for (i, word) in words.into_iter().enumerate() {
            context
                .memory
                .write_u32(0x1c00_0000 | (code + i as u32 * 4), word)?;
        }
        let thread = context.bios.create_thread(
            context.memory,
            ps2::iop_kernel::ThreadConfig {
                entry: code,
                gp: 0,
                stack_base: 0,
                stack_size: 512,
                priority: 32,
                attr: ps2::iop_kernel::TH_C,
                option: 0,
            },
        )?;
        context.bios.start_thread(thread, 0)?;
        self.active = Some((thread, code, call.reply_buffer));
        Ok(ps2::iop_hle::RpcOutcome::Pending)
    }
    fn poll(
        &mut self,
        context: ps2::iop_hle::ServiceContext<'_>,
    ) -> Result<ps2::iop_hle::RpcOutcome, HleError> {
        self.polls.set(self.polls.get() + 1);
        let (thread, code, reply) = self.active.unwrap();
        if context.bios.kernel().thread_status(thread).is_ok() {
            return Ok(ps2::iop_hle::RpcOutcome::Pending);
        }
        self.active = None;
        assert_eq!(context.bios.sysmem().free(code), 0);
        Ok(ps2::iop_hle::RpcOutcome::Ready(Some(reply)))
    }
    fn transfer_complete(&mut self) {
        self.completed.set(self.completed.get() + 1);
    }
}
struct InstalledJob {
    server: u32,
    buffer: u32,
    begins: Rc<Cell<u32>>,
    polls: Rc<Cell<u32>>,
    completed: Rc<Cell<u32>>,
}
fn install_job(memory: &mut Memory, service: &mut IopHle) -> InstalledJob {
    let begins = Rc::new(Cell::new(0));
    let polls = Rc::new(Cell::new(0));
    let completed = Rc::new(Cell::new(0));
    service
        .register_service(
            memory,
            0xfeed0001,
            4,
            Box::new(GuestJob {
                begins: begins.clone(),
                polls: polls.clone(),
                completed: completed.clone(),
                active: None,
            }),
        )
        .unwrap();
    let (server, buffer) = bind(memory, service, 0xfeed0001);
    InstalledJob {
        server,
        buffer,
        begins,
        polls,
        completed,
    }
}

#[test]
fn asynchronous_rpc_waits_for_real_guest_instructions_and_other_servers_keep_working() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let InstalledJob {
        server,
        buffer,
        begins,
        polls,
        completed,
    } = install_job(&mut memory, &mut service);
    memory.write_u32(RECV, 0xdeadbeef).unwrap();
    call(&mut memory, server, buffer, 0, 0, 4, 1);
    pump(&mut memory, &mut service, 32).unwrap();
    assert_eq!(begins.get(), 1);
    assert!(polls.get() > 1);
    assert_eq!(completed.get(), 0);
    assert_eq!(memory.read_u32(RECV).unwrap(), 0xdeadbeef);
    assert_eq!(memory.read_u32(EE_BUFFER).unwrap(), 0);
    assert_eq!(service.snapshot().requests_pending, 1);
    // A genuinely independent server can bind and execute while the job waits.
    let (heap, heap_buffer) = bind(&mut memory, &mut service, IOP_HEAP_SID);
    call(&mut memory, heap, heap_buffer, 1, 256, 4, 1);
    pump(&mut memory, &mut service, 4).unwrap();
    assert_eq!(
        memory.read_u32(RECV).unwrap(),
        ps2::iop_hle::HEAP_START + 256
    );
    take_command(&mut memory);
    for _ in 0..12 {
        service.advance_bios(&mut memory, 1).unwrap();
        pump(&mut memory, &mut service, 2).unwrap();
    }
    assert_eq!(memory.read_u32(RECV).unwrap(), 0x1234);
    assert_eq!(get(&take_command(&mut memory), 8), wire::CMD_RPC_END);
    assert_eq!(begins.get(), 1);
    assert_eq!(completed.get(), 1);
    assert_eq!(service.snapshot().calls_executed, 2);
    assert_eq!(service.snapshot().requests_pending, 0);
}

#[test]
fn asynchronous_guest_job_is_not_reexecuted_while_its_reply_waits_for_fifo_space() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let InstalledJob {
        server,
        buffer,
        begins,
        polls: _,
        completed,
    } = install_job(&mut memory, &mut service);
    memory.write_u32(0x1000_c000, 0).unwrap();
    memory.sif.fifo[0].write(&[0xa5a5a5a5; 128]).unwrap();
    call(&mut memory, server, buffer, 0, 0, 4, 1);
    pump(&mut memory, &mut service, 2).unwrap();
    for _ in 0..20 {
        service.advance_bios(&mut memory, 1).unwrap();
        pump(&mut memory, &mut service, 2).unwrap();
    }
    assert_eq!(begins.get(), 1);
    assert_eq!(completed.get(), 0);
    assert!(service.bios().sysmem().snapshot().allocations.is_empty());
    assert_ne!(memory.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
    memory.sif.fifo[0].read(&mut [0; 128]).unwrap();
    arm_ee(&mut memory);
    pump(&mut memory, &mut service, 6).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), 0x1234);
    assert_eq!(begins.get(), 1);
    assert_eq!(completed.get(), 1);
    assert_eq!(get(&take_command(&mut memory), 8), wire::CMD_RPC_END);
}

#[test]
fn actual_init_learns_address_and_transmits_rpc_notification_without_direct_ee_sreg_edits() {
    let (mut memory, mut service) = setup();
    memory.write_u32(0x90000, 0xdead_beef).unwrap(); // A stand-in EE software-register area.
    memory.write_u32(0x1000_f220, COMMAND_INITIALIZED).unwrap();
    let mut init = packet(wire::CMD_INIT, 20, 0);
    put(&mut init, 16, EE_BUFFER);
    command(&mut memory, &init);
    pump(&mut memory, &mut service, 1).unwrap();
    assert_eq!(memory.read_u32(EE_BUFFER).unwrap(), 0);
    assert_eq!(
        memory.read_u32(0x1000_f220).unwrap() & COMMAND_INITIALIZED,
        0
    );
    assert!(service.snapshot().rpc_initialized);
    assert!(!service.snapshot().peer_rpc_initialized);
    assert_eq!(memory.read_u32(0x90000).unwrap(), 0xdead_beef);
    pump(&mut memory, &mut service, 1).unwrap();
    let notice = take_command(&mut memory);
    assert_eq!(notice.len(), 24);
    assert_eq!(get(&notice, 8), wire::CMD_SET_SREG);
    assert_eq!((get(&notice, 16), get(&notice, 20)), (0, 1));
    assert_eq!(memory.read_u32(0x90000).unwrap(), 0xdead_beef);
    assert_eq!(service.snapshot().transfers_completed, 1);
}

#[test]
fn partial_command_psize_is_not_completion_and_peer_init_may_arrive_first() {
    let (mut memory, mut service) = setup();
    command(&mut memory, &packet(wire::CMD_INIT, 16, 1));
    pump(&mut memory, &mut service, 1).unwrap();
    assert!(service.snapshot().peer_rpc_initialized);
    assert!(!service.snapshot().rpc_initialized);
    let mut init = packet(wire::CMD_INIT, 20, 0);
    put(&mut init, 16, EE_BUFFER);
    let mut prefix = vec![0; 32];
    put(&mut prefix, 0, COMMAND_BUFFER | 0xc000_0000);
    put(&mut prefix, 4, 8);
    prefix[16..].copy_from_slice(&init[..16]);
    memory.load(SOURCE, &prefix).unwrap();
    memory.write_u32(0x1000_c410, SOURCE).unwrap();
    memory.write_u32(0x1000_c420, 2).unwrap();
    memory.write_u32(0x1000_c400, 0x100).unwrap();
    pump(&mut memory, &mut service, 1).unwrap();
    assert_eq!(memory.read_u8(0x1c00_0000 | COMMAND_BUFFER).unwrap(), 20);
    assert_eq!(memory.iop_hardware.dma.remaining(10), 4);
    assert!(!service.snapshot().command_initialized);
    assert_eq!(service.snapshot().commands_received, 1);
    memory.sif.fifo[1].push_quad(u128::from(EE_BUFFER)).unwrap();
    pump(&mut memory, &mut service, 2).unwrap();
    assert!(service.snapshot().command_initialized);
    assert!(service.snapshot().peer_rpc_initialized);
    assert_eq!(get(&take_command(&mut memory), 8), wire::CMD_SET_SREG);
}

#[test]
fn valid_sregs_have_state_and_invalid_index_retains_packet_and_handler_state() {
    let (mut memory, mut service) = setup();
    let mut request = packet(wire::CMD_SET_SREG, 24, 0);
    put(&mut request, 16, 31);
    put(&mut request, 20, 0x12345678);
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 1).unwrap();
    assert_eq!(service.sreg(31), Some(0x12345678));
    assert_eq!(memory.read_u32(0x1c01_017c).unwrap(), 0x12345678);
    let before = service.snapshot();
    put(&mut request, 16, 32);
    command(&mut memory, &request);
    assert!(pump(&mut memory, &mut service, 1).is_err());
    assert_eq!(service.snapshot(), before);
    assert_eq!(memory.read_u8(0x1c00_0000 | COMMAND_BUFFER).unwrap(), 24);
    assert_ne!(
        memory.iop_hardware.dma.read(0x1f80_1574).unwrap() & (1 << 27),
        0
    );
}

#[test]
fn disabled_iop_irq_defers_dispatch_until_reenabled_and_unknown_sid_binds_to_null() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let mut request = rpc(wire::CMD_RPC_BIND);
    put(&mut request, 32, 0xdead_beef);
    ps2::iop::Bus::write32(&mut memory, 0x1f80_1074, 0).unwrap();
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 3).unwrap();
    assert_eq!(service.snapshot().last_bind, None);
    assert_eq!(memory.read_u32(EE_BUFFER).unwrap(), 0);
    ps2::iop::Bus::write32(&mut memory, 0x1f80_1074, 1 << 3).unwrap();
    pump(&mut memory, &mut service, 3).unwrap();
    let response = take_command(&mut memory);
    assert_eq!(get(&response, 8), wire::CMD_RPC_END);
    assert_eq!(
        (get(&response, 36), get(&response, 40), get(&response, 44)),
        (0, 0, 0)
    );
    assert_eq!(service.snapshot().last_bind, Some(0xdead_beef));
}

#[test]
fn heap_rpc_alloc_free_and_oom_use_real_backend_state_and_deliver_data_before_end_irq() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let (server, buffer) = bind(&mut memory, &mut service, IOP_HEAP_SID);
    assert_ne!(server, 0);
    assert_ne!(buffer, 0);
    call(&mut memory, server, buffer, 1, 257, 4, 1);
    pump(&mut memory, &mut service, 1).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), 0);
    pump(&mut memory, &mut service, 1).unwrap();
    let allocation = memory.read_u32(RECV).unwrap();
    assert_eq!(allocation, ps2::iop_hle::HEAP_START);
    assert_eq!(memory.hardware.dma_stat & (1 << 5), 0); // Data accepted, END is still in transit.
    pump(&mut memory, &mut service, 1).unwrap();
    assert_ne!(memory.hardware.dma_stat & (1 << 5), 0);
    let end = take_command(&mut memory);
    assert_eq!(get(&end, 32), wire::CMD_RPC_CALL);
    assert_eq!((get(&end, 0) >> 8, get(&end, 4)), (4, RECV));
    call(&mut memory, server, buffer, 2, allocation, 4, 1);
    pump(&mut memory, &mut service, 4).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), 0);
    take_command(&mut memory);
    call(&mut memory, server, buffer, 2, allocation, 4, 1);
    pump(&mut memory, &mut service, 4).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), u32::MAX);
    take_command(&mut memory);
    call(&mut memory, server, buffer, 1, 0x7fff_ffff, 4, 1);
    pump(&mut memory, &mut service, 4).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), 0);
    take_command(&mut memory);
    call(&mut memory, server, buffer, 1, 16, 4, 1);
    pump(&mut memory, &mut service, 4).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), allocation);
    assert_eq!(service.snapshot().calls_executed, 5);
}

/// The heap server's other calls, which Katamari Damacy makes: 4 is AllocSysMemory with its size
/// first (size, mode, address) and 5 to 7 ask SYSMEM for the size of IOP RAM, the largest free block and the free total.
#[test]
fn heap_rpc_sysmem_calls_allocate_and_report_the_memory_sizes() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let (server, buffer) = bind(&mut memory, &mut service, IOP_HEAP_SID);
    let ask = |memory: &mut Memory, service: &mut IopHle, function: u32, words: &[u32]| {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        send(memory, buffer, &bytes, false, false);
        memory.advance(1);
        let mut request = rpc(wire::CMD_RPC_CALL);
        for (offset, value) in [
            (32, function),
            (36, bytes.len() as u32),
            (40, RECV),
            (44, 4),
            (48, 1),
            (52, server),
        ] {
            put(&mut request, offset, value);
        }
        command(memory, &request);
        pump(memory, service, 6).unwrap();
        let result = memory.read_u32(RECV).unwrap();
        take_command(memory);
        result
    };
    assert_eq!(ask(&mut memory, &mut service, 5, &[0]), 2 * 1024 * 1024);
    let total = ask(&mut memory, &mut service, 7, &[0]);
    let largest = ask(&mut memory, &mut service, 6, &[0]);
    assert!(0 < largest && largest <= total && total < 2 * 1024 * 1024);
    // AllocSysMemory(first fit, 0x1000 bytes): a block at the start of the heap's free space.
    let block = ask(&mut memory, &mut service, 4, &[0x1000, 0, 0]);
    assert_eq!(block, ps2::iop_hle::HEAP_START);
    assert_eq!(ask(&mut memory, &mut service, 7, &[0]), total - 0x1000);
    // The same space freed through the heap's own free call comes back.
    assert_eq!(ask(&mut memory, &mut service, 2, &[block]), 0);
    assert_eq!(ask(&mut memory, &mut service, 7, &[0]), total);
}

#[test]
fn nowait_without_callback_dma_clears_original_request_slot_without_command_irq() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let (server, buffer) = bind(&mut memory, &mut service, IOP_HEAP_SID);
    memory.load(REQUEST, &rpc(wire::CMD_RPC_CALL)).unwrap();
    call(&mut memory, server, buffer, 1, 1024, 4, 0);
    pump(&mut memory, &mut service, 5).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), ps2::iop_hle::HEAP_START);
    assert_eq!(memory.read_u32(REQUEST + 16).unwrap(), 0);
    assert_eq!(memory.read_u32(REQUEST + 24).unwrap(), 0);
    assert_eq!(memory.read_u32(EE_BUFFER).unwrap(), 0);
    assert_eq!(memory.hardware.dma_stat & (1 << 5), 0);
    assert_ne!(memory.hardware.dma[5].chcr & 0x100, 0);
}

struct Pattern {
    calls: Rc<Cell<u32>>,
}
impl RpcService for Pattern {
    fn call(
        &mut self,
        function: u32,
        buffer: u32,
        _size: u32,
        _reply: u32,
        memory: &mut Memory,
        _disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        assert_eq!(function, 7);
        self.calls.set(self.calls.get() + 1);
        let argument = memory.read_u32(0x1c00_0000 | buffer)?;
        for index in 0..256 {
            memory.write_u32((0x1c00_0000 | buffer) + index * 4, argument ^ index)?;
        }
        Ok(Some(buffer))
    }
}

#[test]
fn full_sif_fifo_retains_staging_and_never_reexecutes_a_completed_service() {
    let (mut memory, mut service) = setup();
    let calls = Rc::new(Cell::new(0));
    service
        .register_service(
            &mut memory,
            0x12345678,
            4096,
            Box::new(Pattern {
                calls: calls.clone(),
            }),
        )
        .unwrap();
    ready(&mut memory, &mut service);
    let (server, buffer) = bind(&mut memory, &mut service, 0x12345678);
    memory.write_u32(0x1000_c000, 0).unwrap(); // EE cannot consume the reply yet.
    call(&mut memory, server, buffer, 7, 0x11223344, 1024, 1);
    pump(&mut memory, &mut service, 40).unwrap();
    assert_eq!(calls.get(), 1);
    assert_eq!(memory.sif.fifo[0].len(), 128);
    assert_ne!(memory.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
    assert_eq!(memory.read_u32(RECV).unwrap(), 0);
    let completed = service.snapshot().transfers_completed;
    pump(&mut memory, &mut service, 20).unwrap();
    assert_eq!(service.snapshot().transfers_completed, completed);
    assert_eq!(calls.get(), 1);
    arm_ee(&mut memory);
    pump(&mut memory, &mut service, 20).unwrap();
    for index in 0..256 {
        assert_eq!(
            memory.read_u32(RECV + index * 4).unwrap(),
            0x11223344 ^ index
        );
    }
    assert_eq!(get(&take_command(&mut memory), 32), wire::CMD_RPC_CALL);
    assert_eq!(calls.get(), 1);
}

#[test]
fn remote_data_rpc_copies_real_iop_bytes_before_end_and_checks_ranges() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let data: Vec<u8> = (0..37).collect();
    memory.load(0x1c00_0800, &data).unwrap();
    let mut request = rpc(wire::CMD_RPC_RDATA);
    for (offset, value) in [(32, 0x800), (36, RECV), (40, 37)] {
        put(&mut request, offset, value);
    }
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 5).unwrap();
    assert_eq!(memory.read(RECV, 37).unwrap(), data);
    let end = take_command(&mut memory);
    assert_eq!(get(&end, 32), wire::CMD_RPC_RDATA);
    assert_eq!((get(&end, 0) >> 8, get(&end, 4)), (37, RECV));
    put(&mut request, 32, 0xffff_fff0);
    command(&mut memory, &request);
    assert!(pump(&mut memory, &mut service, 1).is_err());
    assert_eq!(memory.read(RECV, 37).unwrap(), data);
    assert_eq!(memory.read_u32(EE_BUFFER).unwrap(), 0);
}

#[test]
fn malformed_packet_and_unsupported_reboot_cannot_publish_boot_completion() {
    let (mut memory, mut service) = setup();
    let mut bad = packet(wire::CMD_INIT, 20, 0);
    bad[0] = 113;
    command(&mut memory, &bad);
    assert!(pump(&mut memory, &mut service, 1).is_err());
    assert_eq!(service.snapshot().commands_received, 0);
    assert_eq!(memory.read_u8(0x1c00_0000 | COMMAND_BUFFER).unwrap(), 113);
    let (mut memory, mut service) = setup();
    let mut reset = packet(wire::CMD_RESET, 104, 0);
    put(&mut reset, 16, 9);
    put(&mut reset, 20, 0);
    reset[24..33].copy_from_slice(b"rom0:UDNL");
    command(&mut memory, &reset);
    assert!(matches!(
        pump(&mut memory, &mut service, 1),
        Err(HleError::UnsupportedReset { mode: 0, .. })
    ));
    assert_eq!(memory.read_u32(0x1000_f230).unwrap() & 0x40000, 0);
    assert_eq!(service.snapshot().commands_received, 0);
}

#[test]
fn dma_received_length_bounds_rpc_decode_even_when_stale_tail_is_mapped() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let before = service.snapshot();
    let full = rpc(wire::CMD_RPC_BIND);
    command(&mut memory, &full[..16]); // Advertises64, but only16 arrived.
    assert!(matches!(
        pump(&mut memory, &mut service, 1),
        Err(HleError::Wire(wire::WireError::Truncated {
            needed: 64,
            available: 16
        }))
    ));
    assert_eq!(service.snapshot(), before);
    assert_eq!(memory.read_u8(0x1c00_0000 | COMMAND_BUFFER).unwrap(), 64);
}

#[test]
fn ee_aliases_are_normalized_for_notification_result_and_raw_completion_dma() {
    for prefix in [0x2000_0000, 0x8000_0000, 0xa000_0000] {
        let (mut memory, mut service) = setup();
        memory.write_u128(0x7000_0000, 0x8877_6655).unwrap();
        let mut init = packet(wire::CMD_INIT, 20, 0);
        put(&mut init, 16, prefix | EE_BUFFER);
        command(&mut memory, &init);
        pump(&mut memory, &mut service, 3).unwrap();
        assert_eq!(get(&take_command(&mut memory), 8), wire::CMD_SET_SREG);
        command(&mut memory, &packet(wire::CMD_INIT, 16, 1));
        pump(&mut memory, &mut service, 2).unwrap();
        let (server, buffer) = bind(&mut memory, &mut service, IOP_HEAP_SID);
        send(&mut memory, buffer, &32u32.to_le_bytes(), false, false);
        memory.advance(1);
        memory.load(REQUEST, &rpc(wire::CMD_RPC_CALL)).unwrap();
        let mut request = rpc(wire::CMD_RPC_CALL);
        for (offset, value) in [
            (20, prefix | REQUEST),
            (32, 1),
            (36, 4),
            (40, prefix | RECV),
            (44, 4),
            (48, 0),
            (52, server),
        ] {
            put(&mut request, offset, value);
        }
        command(&mut memory, &request);
        pump(&mut memory, &mut service, 5).unwrap();
        assert_eq!(memory.read_u32(RECV).unwrap(), ps2::iop_hle::HEAP_START);
        assert_eq!(memory.read_u32(REQUEST + 16).unwrap(), 0);
        assert_eq!(memory.read_u32(REQUEST + 24).unwrap(), 0);
        assert_eq!(memory.read_u128(0x7000_0000).unwrap(), 0x8877_6655);
    }
}

#[test]
fn non_ram_result_targets_fail_before_executing_the_backend() {
    for target in [
        0x1200_0000,
        0x1c00_0000,
        0x1fc0_0000,
        0x7000_0000,
        0x01ff_fff0,
    ] {
        let (mut memory, mut service) = setup();
        let calls = Rc::new(Cell::new(0));
        service
            .register_service(
                &mut memory,
                0x12345678,
                4096,
                Box::new(Pattern {
                    calls: calls.clone(),
                }),
            )
            .unwrap();
        ready(&mut memory, &mut service);
        let (server, buffer) = bind(&mut memory, &mut service, 0x12345678);
        send(&mut memory, buffer, &7u32.to_le_bytes(), false, false);
        memory.advance(1);
        let mut request = rpc(wire::CMD_RPC_CALL);
        for (offset, value) in [
            (32, 7),
            (36, 4),
            (40, target),
            (44, 32),
            (48, 1),
            (52, server),
        ] {
            put(&mut request, offset, value);
        }
        command(&mut memory, &request);
        assert!(pump(&mut memory, &mut service, 1).is_err());
        assert_eq!(calls.get(), 0);
        assert_eq!(service.snapshot().calls_executed, 0);
    }
}

#[test]
fn iopheap_load_rpc_reads_real_disc_sectors_into_allocated_iop_ram() {
    let (mut memory, mut service) = setup();
    let image = hle_disc::Image::new();
    let reads = image.reads.clone();
    service.attach_disc(Box::new(image)).unwrap();
    ready(&mut memory, &mut service);
    let (server, buffer) = bind(&mut memory, &mut service, IOP_HEAP_SID);
    call(&mut memory, server, buffer, 1, 3000, 4, 1);
    pump(&mut memory, &mut service, 4).unwrap();
    let allocation = memory.read_u32(RECV).unwrap();
    take_command(&mut memory);
    let mut input = vec![0; 256];
    put(&mut input, 0, allocation);
    let path = b"cdrom0:\\DATA.BIN;1\0";
    input[4..4 + path.len()].copy_from_slice(path);
    send(&mut memory, buffer, &input, false, false);
    memory.advance(1);
    let mut request = rpc(wire::CMD_RPC_CALL);
    for (offset, value) in [
        (32, 3),
        (36, 256),
        (40, RECV),
        (44, 4),
        (48, 1),
        (52, server),
    ] {
        put(&mut request, offset, value);
    }
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 5).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), 0);
    assert_eq!(
        memory.read(0x1c00_0000 | allocation, 3000).unwrap(),
        hle_disc::payload()
    );
    assert!(reads.borrow().contains(&22) && reads.borrow().contains(&23));
    assert_eq!(get(&take_command(&mut memory), 32), wire::CMD_RPC_CALL);

    input[4..].fill(0);
    let path = b"cdrom0:\\MISSING.BIN;1\0";
    input[4..4 + path.len()].copy_from_slice(path);
    send(&mut memory, buffer, &input, false, false);
    memory.advance(1);
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 5).unwrap();
    assert_eq!(memory.read_u32(RECV).unwrap(), u32::MAX);
    assert_eq!(
        memory.read(0x1c00_0000 | allocation, 3000).unwrap(),
        hle_disc::payload()
    );
}

struct NullResult;
impl RpcService for NullResult {
    fn call(
        &mut self,
        _function: u32,
        _buffer: u32,
        _size: u32,
        _reply: u32,
        _memory: &mut Memory,
        _disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        Ok(None)
    }
}

#[test]
fn null_backend_result_completes_without_fabricating_reply_data() {
    let (mut memory, mut service) = setup();
    service
        .register_service(&mut memory, 0x12345678, 16, Box::new(NullResult))
        .unwrap();
    ready(&mut memory, &mut service);
    let (server, buffer) = bind(&mut memory, &mut service, 0x12345678);
    memory.load(RECV, &[0x5a; 16]).unwrap();
    call(&mut memory, server, buffer, 7, 1, 16, 1);
    pump(&mut memory, &mut service, 4).unwrap();
    assert_eq!(memory.read(RECV, 16).unwrap(), [0x5a; 16]);
    let end = take_command(&mut memory);
    assert_eq!(get(&end, 32), wire::CMD_RPC_CALL);
    assert_eq!((get(&end, 0) >> 8, get(&end, 4)), (0, 0));
    assert_eq!(service.snapshot().calls_executed, 1);
}

#[test]
fn rpc_requests_wait_for_the_peer_handshake_instead_of_fabricating_initialization() {
    let (mut memory, mut service) = setup();
    let mut init = packet(wire::CMD_INIT, 20, 0);
    put(&mut init, 16, EE_BUFFER);
    command(&mut memory, &init);
    pump(&mut memory, &mut service, 3).unwrap();
    take_command(&mut memory);
    let mut request = rpc(wire::CMD_RPC_BIND);
    put(&mut request, 32, IOP_HEAP_SID);
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 4).unwrap();
    assert_eq!(service.snapshot().requests_pending, 1);
    assert_eq!(service.snapshot().last_bind, None);
    assert_eq!(memory.read_u32(EE_BUFFER).unwrap(), 0);
    command(&mut memory, &packet(wire::CMD_INIT, 16, 1));
    pump(&mut memory, &mut service, 4).unwrap();
    let end = take_command(&mut memory);
    assert_ne!(get(&end, 36), 0);
    assert_eq!(service.snapshot().requests_pending, 0);
}

#[test]
fn changing_peer_address_affects_future_replies_and_preserves_the_inflight_target() {
    let (mut memory, mut service) = setup();
    ready(&mut memory, &mut service);
    let mut request = rpc(wire::CMD_RPC_BIND);
    put(&mut request, 32, IOP_HEAP_SID);
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 1).unwrap();
    assert_ne!(memory.iop_hardware.dma.channels[9].chcr & (1 << 24), 0);
    let mut change = packet(wire::CMD_CHANGE_SADDR, 20, 0x1234);
    put(&mut change, 16, 0xa008_0000);
    command(&mut memory, &change);
    pump(&mut memory, &mut service, 3).unwrap();
    assert_eq!(get(&take_command(&mut memory), 8), wire::CMD_RPC_END);
    assert_eq!(memory.read_u32(0x80000).unwrap(), 0);
    assert_eq!(service.snapshot().ee_buffer, Some(0xa008_0000));
    command(&mut memory, &request);
    pump(&mut memory, &mut service, 3).unwrap();
    assert_eq!(memory.read_u32(EE_BUFFER).unwrap(), 0);
    assert_eq!(memory.read_u32(0x80008).unwrap(), wire::CMD_RPC_END);
    assert_eq!(memory.read_u32(0x80020).unwrap(), wire::CMD_RPC_BIND);
}
