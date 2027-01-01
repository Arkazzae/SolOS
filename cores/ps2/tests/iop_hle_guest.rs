//! End-to-end SIF initialization driven by an ELF's EE instructions. The packet
//! layout and command numbers below are independent of the production codec:
//! https://github.com/ps2dev/ps2sdk/blob/master/common/include/sifcmd-common.h
//! https://github.com/ps2dev/ps2sdk/blob/master/ee/kernel/src/sifcmd.c
//! https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifcmd/src/sifcmd.c
use ps2::{Ps2, StopReason};

const BASE: u32 = 0x0010_0000;
const HANDLER: u32 = BASE + 0x400;
const RECEIVE: u32 = BASE + 0x1000;
const SREGS: u32 = BASE + 0x1100;
const STATE: u32 = BASE + 0x1180;
const INIT: u32 = BASE + 0x1200;
const DESCRIPTORS: u32 = BASE + 0x1240;
const SEMAPHORE: u32 = BASE + 0x1280;
const ARGUMENTS: u32 = BASE + 0x1300;
const BULK: u32 = BASE + 0x2000;

const V0: u32 = 2;
const V1: u32 = 3;
const A0: u32 = 4;
const A1: u32 = 5;
const A2: u32 = 6;
const A3: u32 = 7;
const T0: u32 = 8;
const T1: u32 = 9;
const T2: u32 = 10;
const T3: u32 = 11;
const T4: u32 = 12;
const S0: u32 = 16;
const S1: u32 = 17;

struct Program {
    start: u32,
    words: Vec<u32>,
}
impl Program {
    fn new(start: u32) -> Self {
        Self {
            start,
            words: Vec::new(),
        }
    }
    fn pc(&self) -> u32 {
        self.start + self.words.len() as u32 * 4
    }
    fn emit(&mut self, word: u32) {
        self.words.push(word);
    }
    fn immediate(&mut self, reg: u32, value: u32) {
        if value <= 0x7fff {
            self.emit(0x2400_0000 | reg << 16 | value); // ADDIU rt,zero,imm
        } else {
            self.emit(0x3c00_0000 | reg << 16 | value >> 16); // LUI
            self.emit(0x3400_0000 | reg << 21 | reg << 16 | value & 0xffff); // ORI
        }
    }
    fn copy(&mut self, destination: u32, source: u32) {
        self.emit(source << 21 | destination << 11 | 0x21); // ADDU rd,rs,zero
    }
    fn load(&mut self, rt: u32, base: u32, offset: u16) {
        self.emit(0x8c00_0000 | base << 21 | rt << 16 | u32::from(offset));
    }
    fn store(&mut self, rt: u32, base: u32, offset: u16) {
        self.emit(0xac00_0000 | base << 21 | rt << 16 | u32::from(offset));
    }
    fn syscall(&mut self, number: i32) {
        self.immediate(V1, number as u32);
        self.emit(0x0000_000c);
    }
    fn branch_zero(&mut self, reg: u32, target: u32) {
        let offset = ((target as i32 - self.pc() as i32 - 4) / 4) as i16;
        self.emit(0x1000_0000 | reg << 21 | u32::from(offset as u16));
        self.emit(0); // actual delay slot
    }
    fn publish_descriptor(
        &mut self,
        offset: u16,
        source: u32,
        destination: Option<u32>,
        size: u32,
        attr: u32,
    ) {
        self.immediate(T1, source);
        self.store(T1, T0, offset);
        if let Some(destination) = destination {
            self.immediate(T1, destination);
        } else {
            self.copy(T1, V0); // SMCOM returned by SifGetReg(2)
        }
        self.store(T1, T0, offset + 4);
        self.immediate(T1, size);
        self.store(T1, T0, offset + 8);
        self.immediate(T1, attr);
        self.store(T1, T0, offset + 12);
    }
}

fn put_word(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn elf(blocking: bool) -> (Vec<u8>, u32) {
    let mut main = Program::new(BASE);
    main.immediate(S0, STATE);
    // Run crt0's real SetupThread convention, then use its returned stack.
    for (reg, value) in [
        (A0, 0),
        (A1, u32::MAX),
        (A2, 0x10000),
        (A3, ARGUMENTS),
        (T0, 0),
    ] {
        main.immediate(reg, value);
    }
    main.syscall(0x3c);
    main.copy(29, V0);
    main.store(29, S0, 44);
    if blocking {
        main.immediate(A0, SEMAPHORE);
        main.syscall(0x40); // CreateSema(max1,init0)
        main.copy(S1, V0);
        main.store(S1, S0, 4);
    }
    for (reg, value) in [(A0, 5), (A1, HANDLER), (A2, u32::MAX), (A3, STATE)] {
        main.immediate(reg, value);
    }
    main.syscall(0x12); // AddDmacHandler(5,handler,-1,state)
    main.store(V0, S0, 8);
    main.immediate(A0, 5);
    main.syscall(0x16); // EnableDmac(5)
    main.syscall(0x78); // SetDChain: actual waiting DMA5 receive
    main.immediate(A0, 2);
    main.syscall(0x7a); // SifGetReg(SUBADDR): read advertised IOP receiver
    main.store(V0, S0, 48);
    main.immediate(T0, DESCRIPTORS);
    let init_offset = if blocking { 16 } else { 0 };
    // The guest constructs every descriptor. The bulk prefix delays INIT long
    // enough that WaitSema genuinely blocks before the IOP sends its reply.
    if blocking {
        main.publish_descriptor(0, BULK, Some(0x40000), 0x4000, 0);
    }
    main.publish_descriptor(init_offset, INIT, None, 20, 0x44);
    main.immediate(A0, DESCRIPTORS);
    main.immediate(A1, if blocking { 2 } else { 1 });
    main.syscall(0x77); // SifSetDma
    main.store(V0, S0, 12);
    if blocking {
        main.copy(A0, S1);
        main.syscall(0x44); // WaitSema, resumed by guest handler's iSignalSema
        main.store(V0, S0, 20);
    } else {
        main.immediate(T1, SREGS);
        let wait = main.pc();
        main.load(T0, T1, 0);
        main.branch_zero(T0, wait);
    }
    // EE's RPCINIT software cache is a separate library action after SREG0,
    // not something the IOP backend may preinitialize on behalf of the guest.
    main.immediate(A0, 0x8000_0002);
    main.immediate(A1, 1);
    main.syscall(0x79); // SifSetReg(SYSREG_RPCINIT,1)
    // INIT opt1 acknowledges EE RPC initialization back to the IOP. The same
    // command buffer is snapshotted by SifSetDma before it can be reused.
    main.immediate(T0, INIT);
    main.immediate(T1, 1);
    main.store(T1, T0, 12);
    main.immediate(A0, DESCRIPTORS + u32::from(init_offset));
    main.immediate(A1, 1);
    main.syscall(0x77);
    main.copy(A0, V0);
    main.store(V0, S0, 16);
    let wait_tx = main.pc();
    main.syscall(0x76); // SifDmaStat >=0 means still queued/active
    // BGEZ v0,wait_tx, including the genuine branch delay slot.
    let offset = ((wait_tx as i32 - main.pc() as i32 - 4) / 4) as i16;
    main.emit(0x0401_0000 | V0 << 21 | u32::from(offset as u16));
    main.emit(0);
    main.immediate(T0, 0x600d_cafe);
    main.store(T0, S0, 0);
    main.immediate(A0, 0);
    main.syscall(4); // Exit(0), never reached until guest SREG0 handler ran
    assert!(main.pc() < HANDLER);

    let mut handler = Program::new(HANDLER);
    handler.store(A0, A1, 24); // DMA cause from actual kernel IRQ dispatch
    handler.store(29, A1, 40);
    handler.load(T0, A1, 28);
    handler.emit(0x2508_0001); // ADDIU t0,t0,1
    handler.store(T0, A1, 28);
    handler.immediate(T0, RECEIVE);
    handler.load(T1, T0, 8);
    handler.store(T1, A1, 32);
    handler.load(T1, T0, 0);
    handler.store(T1, A1, 36);
    handler.load(T2, T0, 16); // SET_SREG register index
    handler.load(T3, T0, 20); // SET_SREG value
    handler.emit(T2 << 16 | T2 << 11 | 2 << 6); // SLL t2,t2,2
    handler.immediate(T4, SREGS);
    handler.emit(T4 << 21 | T2 << 16 | T4 << 11 | 0x21); // ADDU
    let apply_sreg_pc = handler.pc();
    handler.store(T3, T4, 0); // Only this guest instruction writes SREG0.
    handler.syscall(0x78); // Receive next command after the packet was consumed.
    if blocking {
        handler.load(A0, A1, 4);
        handler.syscall(-0x43); // iSignalSema, not a host semaphore update
    }
    handler.copy(V0, 0);
    handler.emit(0x03e0_0008); // JR ra, normal kernel interrupt return trampoline
    handler.emit(0);

    let mut image = vec![0; 0x6000];
    for program in [main, handler] {
        for (index, word) in program.words.into_iter().enumerate() {
            put_word(
                &mut image,
                (program.start - BASE) as usize + index * 4,
                word,
            );
        }
    }
    // Handwritten wire packet: psize20,dsize0,dest0,CMD_INIT,opt0,EEbuffer.
    for (index, word) in [20, 0, 0x8000_0002, 0, RECEIVE].into_iter().enumerate() {
        put_word(&mut image, (INIT - BASE) as usize + index * 4, word);
    }
    put_word(&mut image, (SEMAPHORE - BASE) as usize + 4, 1); // max_count
    for (index, byte) in image[(BULK - BASE) as usize..].iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(13).wrapping_add(7);
    }
    let mut bytes = vec![0; 0x100 + image.len()];
    bytes[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    bytes[16..18].copy_from_slice(&2u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&8u16.to_le_bytes());
    put_word(&mut bytes, 20, 1);
    put_word(&mut bytes, 24, BASE);
    put_word(&mut bytes, 28, 52);
    bytes[40..42].copy_from_slice(&52u16.to_le_bytes());
    bytes[42..44].copy_from_slice(&32u16.to_le_bytes());
    bytes[44..46].copy_from_slice(&1u16.to_le_bytes());
    for (index, word) in [
        1,
        0x100,
        BASE,
        BASE,
        image.len() as u32,
        image.len() as u32,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put_word(&mut bytes, 52 + index * 4, word);
    }
    bytes[0x100..].copy_from_slice(&image);
    (bytes, apply_sreg_pc)
}

fn handshake(blocking: bool) {
    let (elf, apply_sreg_pc) = elf(blocking);
    let mut machine = Ps2::boot_elf(&elf, b"guest-sif-test\0").unwrap();
    let irq_stack = machine.cpu().r[29] as u32;
    assert_eq!(machine.memory().read_u32(SREGS).unwrap(), 0);
    assert_eq!(
        machine.kernel().unwrap().sif_system_register(0x8000_0002),
        Some(0)
    );
    let mut saw_wire_before_sreg = false;
    let mut saw_iop_reply_dma = false;
    let mut saw_ee_receiver_wait = false;
    let mut guest_applied_sreg = false;
    let mut saw_blocked = false;
    let mut saw_blocked_progress = false;
    let mut exited = false;
    for _ in 0..5000 {
        let pc = machine.cpu().pc;
        let before = machine.memory().read_u32(SREGS).unwrap();
        let blocked = !machine.kernel().unwrap().has_runnable_thread();
        let count = machine.cpu().cop0.r[9];
        saw_iop_reply_dma |= machine.memory().iop_hardware.dma.channels[9].chcr & (1 << 24) != 0;
        saw_ee_receiver_wait |= before == 0 && machine.memory().hardware.dma[5].chcr & 0x100 != 0;
        if before == 0 && machine.memory().read_u32(RECEIVE + 8).unwrap() == 0x8000_0001 {
            saw_wire_before_sreg = true;
        }
        saw_blocked |= blocked;
        let result = machine
            .run(1)
            .unwrap_or_else(|error| panic!("at {pc:08x}: {error}"));
        saw_blocked_progress |=
            blocked && result.instructions == 0 && machine.cpu().cop0.r[9] != count;
        if before == 0 && machine.memory().read_u32(SREGS).unwrap() == 1 {
            assert_eq!(pc, apply_sreg_pc, "only the guest SW may apply SET_SREG");
            guest_applied_sreg = true;
        }
        if result.reason == (StopReason::Exited { status: 0 }) {
            exited = true;
            break;
        }
        assert_ne!(
            result.reason,
            StopReason::Waiting,
            "SIF work must continue while EE waits"
        );
    }
    assert!(exited, "guest did not exit; pc={:08x}", machine.cpu().pc);
    assert!(saw_wire_before_sreg && guest_applied_sreg);
    assert!(saw_iop_reply_dma && saw_ee_receiver_wait);
    let memory = machine.memory();
    assert_eq!(memory.read_u32(STATE).unwrap(), 0x600d_cafe);
    assert_eq!(memory.read_u32(SREGS).unwrap(), 1);
    assert_eq!(memory.read_u32(STATE + 24).unwrap(), 5);
    assert_eq!(memory.read_u32(STATE + 28).unwrap(), 1); // exactly one DMA5 callback
    assert_eq!(memory.read_u32(STATE + 32).unwrap(), 0x8000_0001);
    assert_eq!(memory.read_u32(STATE + 36).unwrap(), 24);
    assert_eq!(memory.read_u32(STATE + 40).unwrap(), irq_stack);
    assert_ne!(memory.read_u32(STATE + 44).unwrap(), irq_stack);
    assert_eq!(memory.read_u32(STATE + 48).unwrap(), 0x10000); // actual SMCOM
    assert_ne!(memory.read_u32(STATE + 8).unwrap(), 0); // real handler ID
    assert_ne!(memory.read_u32(STATE + 12).unwrap(), 0); // real DMA transaction ID
    assert_ne!(memory.read_u32(STATE + 16).unwrap(), 0);
    assert_eq!(memory.hardware.dma[5].chcr & 0x184, 0x184); // guest rearmed receiver
    assert_eq!(memory.hardware.dma_stat & (1 << 5), 0); // selected IRQ acknowledged
    assert!(memory.sif.fifo.iter().all(|fifo| fifo.is_empty()));
    let snapshot = machine.iop_hle().unwrap().snapshot();
    assert_eq!(snapshot.ee_buffer, Some(RECEIVE));
    assert!(
        snapshot.command_initialized && snapshot.rpc_initialized && snapshot.peer_rpc_initialized
    );
    assert_eq!(snapshot.system_events & 0x900, 0x900);
    assert_eq!(snapshot.commands_received, 2);
    assert_eq!(snapshot.transfers_started, 1);
    assert_eq!(snapshot.transfers_completed, 1);
    assert_eq!(snapshot.calls_executed, 0);
    assert_eq!(snapshot.last_command, Some(0x8000_0002));
    assert_eq!(
        machine.kernel().unwrap().sif_system_register(0x8000_0002),
        Some(1)
    );
    if blocking {
        assert!(
            saw_blocked && saw_blocked_progress,
            "WaitSema must really block while DMA advances"
        );
        assert_eq!(memory.read_u32(STATE + 20).unwrap(), 0);
        assert_eq!(
            memory.read(0x1c04_0000, 0x4000).unwrap(),
            &elf[0x2100..0x6100]
        );
    } else {
        assert!(!saw_blocked);
    }
}

#[test]
fn guest_elf_initializes_sif_and_applies_set_sreg_only_in_its_dma5_handler() {
    handshake(false);
}

#[test]
fn guest_wait_semaphore_is_woken_by_its_real_dma5_handler_after_bulk_sif_dma() {
    handshake(true);
}
