//! Native reboot lifecycle reached exclusively through real EE6/IOP10 commands.
use ps2::{
    Memory,
    cdvd_hle::{self, DriveProfile},
    disc_fs::{Disc, DiscError, Sector},
    iop_hle::{
        BOOT_END, COMMAND_BUFFER, COMMAND_INITIALIZED, HleError, IOP_HEAP_SID, IopHle,
        POST_BOOT_CODE, RebootPhase, RpcOutcome, RpcService, SIF_INITIALIZED, ServiceCall,
        ServiceContext,
    },
    iop_reboot::{RebootError, RomImage},
    sif_rpc::{self as wire, CommandHeader},
};
use std::{cell::Cell, rc::Rc};
#[path = "support/hle_disc.rs"]
mod hle_disc;

const EE_COMMAND: u32 = 0x40000;
const EE_SOURCE: u32 = 0x50000;
const EE_RESULT: u32 = 0x70000;
const CLIENT: u32 = 0x71000;
const FLAGS: u32 = SIF_INITIALIZED | COMMAND_INITIALIZED | BOOT_END;
fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn frame(command: u32, size: usize, option: u32) -> Vec<u8> {
    let mut b = vec![0; size];
    CommandHeader {
        packet_size: size as u8,
        data_size: 0,
        destination: 0,
        command,
        option,
    }
    .encode_into(&mut b)
    .unwrap();
    b
}
fn rpc(command: u32) -> Vec<u8> {
    let mut b = frame(command, 64, 0);
    for (at, v) in [(16, 0x50005), (20, 0x72000), (24, 42), (28, CLIENT)] {
        put(&mut b, at, v);
    }
    b
}
fn reset(arguments: &[u8]) -> Vec<u8> {
    let mut b = vec![0xa5; 104]; // These unused wire fields are really unspecified.
    b[0] = 104;
    put(&mut b, 8, wire::CMD_RESET);
    put(&mut b, 16, arguments.len() as u32);
    put(&mut b, 20, 0);
    b[24..24 + arguments.len()].copy_from_slice(arguments);
    b
}
#[derive(Clone, Copy)]
struct Server {
    address: u32,
    buffer: u32,
}
struct Peer {
    memory: Memory,
    hle: IopHle,
}
impl Peer {
    fn new(profile: DriveProfile) -> Self {
        let mut memory = Memory::new();
        let hle = IopHle::boot_console(&mut memory, profile).unwrap();
        memory.write_u32(0x1000_e000, 1).unwrap();
        let mut p = Self { memory, hle };
        p.arm();
        p
    }
    fn arm(&mut self) {
        self.memory.write_u32(0x1000_e010, 1 << 5).unwrap();
        self.memory.write_u32(0x1000_c000, 0x184).unwrap();
    }
    fn send(&mut self, destination: u32, bytes: &[u8], command: bool) {
        let qwc = bytes.len().div_ceil(16);
        let mut b = vec![0; 16 + qwc * 16];
        put(
            &mut b,
            0,
            destination | if command { 0xc000_0000 } else { 0 },
        );
        put(&mut b, 4, qwc as u32 * 4);
        b[16..16 + bytes.len()].copy_from_slice(bytes);
        self.memory.load(EE_SOURCE, &b).unwrap();
        for (address, v) in [
            (0x1000_c410, EE_SOURCE),
            (0x1000_c420, qwc as u32 + 1),
            (0x1000_c400, 0x100),
        ] {
            self.memory.write_u32(address, v).unwrap();
        }
    }
    fn command(&mut self, b: &[u8]) {
        self.send(COMMAND_BUFFER, b, true);
    }
    fn pump(&mut self) -> Result<(), HleError> {
        self.memory.advance(1);
        assert_eq!(self.memory.device_error, None);
        self.hle.pump(&mut self.memory, 16)
    }
    fn pump_n(&mut self, n: usize) {
        for _ in 0..n {
            self.pump().unwrap();
        }
    }
    fn take(&mut self) -> Vec<u8> {
        for _ in 0..256 {
            if self.memory.read_u8(EE_COMMAND).unwrap() != 0 {
                break;
            }
            self.pump().unwrap();
        }
        let size = self.memory.read_u8(EE_COMMAND).unwrap() as usize;
        assert!(size >= 16);
        let b = self.memory.read(EE_COMMAND, size).unwrap().to_vec();
        self.memory.write_u32(EE_COMMAND, 0).unwrap();
        self.arm();
        b
    }
    fn ready(&mut self) {
        let mut b = frame(wire::CMD_INIT, 20, 0);
        put(&mut b, 16, EE_COMMAND);
        self.command(&b);
        assert_eq!(word(&self.take(), 8), wire::CMD_SET_SREG);
        self.command(&frame(wire::CMD_INIT, 16, 1));
        self.pump_n(3);
        let s = self.hle.snapshot();
        assert!(s.command_initialized && s.rpc_initialized && s.peer_rpc_initialized);
    }
    fn bind(&mut self, sid: u32) -> Server {
        let mut b = rpc(wire::CMD_RPC_BIND);
        put(&mut b, 32, sid);
        self.command(&b);
        let end = self.take();
        assert_eq!(
            (word(&end, 8), word(&end, 32)),
            (wire::CMD_RPC_END, wire::CMD_RPC_BIND)
        );
        let server = Server {
            address: word(&end, 36),
            buffer: word(&end, 40),
        };
        assert_ne!(server.address, 0);
        server
    }
    fn call(&mut self, server: Server, function: u32, args: &[u8], size: u32) {
        if !args.is_empty() {
            self.send(server.buffer, args, false);
            self.pump_n(args.len().div_ceil(64) + 2);
        }
        self.memory.load(EE_RESULT, &[0xbb; 16]).unwrap();
        let mut b = rpc(wire::CMD_RPC_CALL);
        for (at, v) in [
            (32, function),
            (36, args.len() as u32),
            (40, EE_RESULT),
            (44, size),
            (48, 1),
            (52, server.address),
        ] {
            put(&mut b, at, v);
        }
        self.command(&b);
    }
    fn request_reset(&mut self, arguments: &[u8]) {
        self.command(&reset(arguments));
        for _ in 0..32 {
            self.pump().unwrap();
            if self.hle.snapshot().reboot_phase.is_some() {
                break;
            }
        }
        assert_eq!(self.hle.snapshot().reboot_phase, Some(RebootPhase::Quiesce));
    }
    fn bios_tick(&mut self) {
        self.hle.advance_bios(&mut self.memory, 1).unwrap();
    }
    fn flags(&self) -> u32 {
        self.memory.read_u32(0x1000_f230).unwrap()
    }
    fn acknowledge(&mut self) {
        self.memory.write_u32(0x1000_f230, FLAGS).unwrap();
    }
    fn finish_reset(&mut self) {
        self.bios_tick();
        assert_eq!(
            self.hle.snapshot().reboot_phase,
            Some(RebootPhase::AwaitPeerAck)
        );
        self.acknowledge();
        for _ in 0..16 {
            self.pump().unwrap();
            self.bios_tick();
            if self.hle.snapshot().reboot_phase.is_none() {
                return;
            }
        }
        panic!("reboot did not finish");
    }
}

#[test]
fn reset_ack_and_actual_r3000a_postboot_instructions_causally_publish_bootend() {
    let mut p = Peer::new(Default::default());
    p.ready();
    let old = p.hle.bios().sysmem();
    let address = old.allocate(512).unwrap();
    p.memory.load(0x1c00_0000 | address, &[0xab; 512]).unwrap();
    p.memory.write_u32(0x1c03_e000, 0xdead_beef).unwrap();
    p.request_reset(&[]); // dsize/dest/option junk must not cause extra DMA.
    assert!(old.is_active());
    assert_eq!(p.hle.snapshot().generation, 0);
    p.bios_tick();
    assert_eq!(
        p.hle.snapshot().reboot_phase,
        Some(RebootPhase::AwaitPeerAck)
    );
    assert!(!old.is_active());
    assert_eq!(old.allocate(16), None);
    assert_eq!(old.free(address), -1);
    assert_eq!(
        p.memory.read(0x1c00_0000, 2 * 1024 * 1024).unwrap(),
        vec![0; 2 * 1024 * 1024]
    );
    for _ in 0..4 {
        p.bios_tick();
        assert_eq!(p.flags() & BOOT_END, 0);
    }
    assert_eq!(
        p.hle.snapshot().reboot_phase,
        Some(RebootPhase::AwaitPeerAck)
    );
    // A genuine old source larger than the FIFO cannot retire without EE DMA
    // clocks. AwaitPeerAck may discard ingress, never forge the DMA completion.
    p.send(0x3e000, &[0x5a; 1024], false);
    p.acknowledge();
    p.bios_tick();
    assert_eq!(
        p.hle.snapshot().reboot_phase,
        Some(RebootPhase::AwaitPeerAck)
    );
    assert_ne!(p.memory.hardware.dma[6].chcr & 0x100, 0);
    for _ in 0..128 {
        p.pump().unwrap();
        if p.memory.hardware.dma[6].chcr & 0x100 == 0 {
            break;
        }
        p.bios_tick();
        assert_eq!(
            p.hle.snapshot().reboot_phase,
            Some(RebootPhase::AwaitPeerAck)
        );
    }
    assert_eq!(p.memory.hardware.dma[6].chcr & 0x100, 0);
    p.bios_tick();
    assert_eq!(
        p.hle.snapshot().reboot_phase,
        Some(RebootPhase::StartFirmware)
    );
    assert_eq!(p.flags() & BOOT_END, 0);
    p.bios_tick();
    let Some(RebootPhase::PostBoot(thread)) = p.hle.snapshot().reboot_phase else {
        panic!("postboot thread missing");
    };
    assert_eq!(p.hle.snapshot().servers.len(), 10);
    assert_ne!(p.memory.iop_hardware.dma.channels[10].chcr & (1 << 24), 0);
    assert_eq!(p.flags() & FLAGS, SIF_INITIALIZED | COMMAND_INITIALIZED);
    for (i, instruction) in [0x3c08_1d00, 0x3c09_0004, 0xad09_0030]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            p.memory
                .read_u32(0x1c00_0000 | (POST_BOOT_CODE + i as u32 * 4))
                .unwrap(),
            instruction
        );
    }
    assert_eq!(p.hle.bios().sysmem().snapshot().allocations.len(), 1);
    for tick in 1..=7 {
        p.bios_tick();
        assert_eq!(p.flags() & BOOT_END != 0, tick >= 3);
        if tick < 7 {
            assert_eq!(
                p.hle.snapshot().reboot_phase,
                Some(RebootPhase::PostBoot(thread))
            );
            assert_eq!(p.hle.snapshot().reboots_completed, 0);
        }
    }
    assert_eq!(p.hle.snapshot().reboot_phase, None);
    assert_eq!(
        (
            p.hle.snapshot().generation,
            p.hle.snapshot().reboots_completed
        ),
        (1, 1)
    );
    assert!(p.hle.bios().kernel().thread_status(thread).is_err());
    assert!(p.hle.bios().sysmem().snapshot().allocations.is_empty());
}

#[test]
fn actual_reset_stops_old_ohci_busmaster_before_the_new_generation_reuses_ram() {
    use ps2::iop::Bus;
    let mut p = Peer::new(Default::default());
    p.ready();
    let priority = Bus::read32(&mut p.memory, 0x1f801570).unwrap();
    Bus::write32(&mut p.memory, 0x1f801570, priority | 0x08000000).unwrap();
    // An old controller is genuinely traversing this live bulk TD, not merely
    // holding address-register shadows. One failed transaction has occurred.
    let hcca = 0x60000;
    let ed = hcca + 0x400;
    let td = hcca + 0x500;
    for (address, value) in [
        (ed, 7 | (8 << 16)),
        (ed + 4, td + 16),
        (ed + 8, td),
        (ed + 12, 0),
        (td, 0xf0080000),
        (td + 4, hcca + 0x1000),
        (td + 8, td + 16),
        (td + 12, hcca + 0x1007),
    ] {
        p.memory.write_u32(0x1c000000 | address, value).unwrap();
    }
    for (reg, value) in [
        (0x80, 1),
        (0x18, hcca),
        (0x28, ed),
        (8, 4),
        (0x10, 0x80000002),
        (4, 0xa0),
    ] {
        Bus::write32(&mut p.memory, ps2::ohci::BASE + reg, value).unwrap();
    }
    p.memory.advance(ps2::ohci::IOP_HZ / 1000 * 8);
    assert_eq!(p.memory.device_error, None);
    assert_eq!(p.memory.read_u32(0x1c000000 | td).unwrap() >> 28, 5);
    assert_eq!(p.memory.read_u32(0x1c000000 | td).unwrap() >> 26 & 3, 1);
    p.request_reset(&[]);
    p.finish_reset();
    assert_eq!(p.hle.snapshot().generation, 1);
    assert_eq!(p.hle.snapshot().reboots_completed, 1);
    assert_eq!(p.memory.ohci.read(4).unwrap() & 0xc0, 0xc0);
    for reg in [8, 0x0c, 0x10, 0x18, 0x28, 0x2c, 0x30, 0x3c] {
        assert_eq!(p.memory.ohci.read(reg).unwrap(), 0, "OHCI reset {reg:#x}");
    }
    // Reuse the actual old HCCA/ED/TD memory after the kernel has reset. A stale
    // bus master would edit at least the frame counter or the next TD retry.
    p.memory.load(0x1c000000 | hcca, &[0xa6; 0x1100]).unwrap();
    p.memory.advance(ps2::ohci::IOP_HZ / 100 * 8);
    assert_eq!(p.memory.device_error, None);
    assert_eq!(
        p.memory.read(0x1c000000 | hcca, 0x1100).unwrap(),
        &[0xa6; 0x1100]
    );
    assert_eq!(p.memory.ohci.read(0x30).unwrap(), 0);
    assert_eq!(p.memory.iop_hardware.interrupt_status & ps2::ohci::IRQ, 0);
}

#[test]
fn actual_reset_cancels_both_spu_dma_jobs_and_preserves_already_accepted_sound_ram() {
    use ps2::iop::Bus;
    let mut p = Peer::new(Default::default());
    p.ready();
    for core in 0..2 {
        let register = 0x1f900000 + core * 0x400;
        let sound = 0x7000 + core * 16;
        let source = 0x62000 + core * 32;
        for (i, word) in [0x12345678, 0x89abcdef, 0x01234567, 0xfeedbeef]
            .into_iter()
            .enumerate()
        {
            p.memory
                .write_u32(0x1c000000 | (source + i as u32 * 4), word)
                .unwrap();
        }
        Bus::write16(&mut p.memory, register + 0x1a8, 0).unwrap();
        Bus::write16(&mut p.memory, register + 0x1aa, sound as u16).unwrap();
        Bus::write16(&mut p.memory, register + 0x19a, 0x20).unwrap();
        let ch = if core == 0 { 0x1f8010c0 } else { 0x1f801500 };
        for (address, value) in [(ch, source), (ch + 4, 0x10004), (ch + 8, 0x01000201)] {
            Bus::write32(&mut p.memory, address, value).unwrap();
        }
    }
    let dpcr = Bus::read32(&mut p.memory, 0x1f8010f0).unwrap();
    let dpcr2 = Bus::read32(&mut p.memory, 0x1f801570).unwrap();
    Bus::write32(&mut p.memory, 0x1f8010f0, dpcr | (8 << 16)).unwrap();
    Bus::write32(&mut p.memory, 0x1f801570, dpcr2 | 8).unwrap();
    p.memory.advance(0);
    p.memory.advance(ps2::spu2::EE_CLOCKS_PER_DMA_WORD);
    assert_eq!(p.memory.device_error, None);
    for core in 0..2 {
        assert_eq!(p.memory.spu2.snapshot(core).unwrap().dma_accepted, 1);
        let at = 0x7000 + core * 16;
        assert_eq!(
            &p.memory.spu2.ram()[at..at + 8],
            &[0x5678, 0x1234, 0, 0, 0, 0, 0, 0]
        );
    }
    p.request_reset(&[]);
    p.finish_reset();
    assert_eq!(p.hle.snapshot().generation, 1);
    assert_eq!(p.hle.snapshot().reboots_completed, 1);
    p.memory.load(0x1c062000, &[0x5b; 64]).unwrap();
    p.memory.advance(2949120); // 10ms; no cancelled job may accept new IOP RAM.
    assert_eq!(p.memory.device_error, None);
    for core in 0..2 {
        let snapshot = p.memory.spu2.snapshot(core).unwrap();
        assert_eq!(snapshot.dma_remaining, 0);
        assert!(!snapshot.dma_complete);
        assert_eq!(snapshot.tsa, 0x7002 + core as u32 * 16);
        let at = 0x7000 + core * 16;
        assert_eq!(
            &p.memory.spu2.ram()[at..at + 8],
            &[0x5678, 0x1234, 0, 0, 0, 0, 0, 0]
        );
    }
    assert_eq!(p.memory.iop_hardware.dma.channels[4].chcr & (1 << 24), 0);
    assert_eq!(p.memory.iop_hardware.dma.channels[7].chcr & (1 << 24), 0);
    assert_eq!(
        Bus::read32(&mut p.memory, 0x1f8010f4).unwrap() & (1 << 28),
        0
    );
    assert_eq!(
        Bus::read32(&mut p.memory, 0x1f801574).unwrap() & (1 << 24),
        0
    );
    assert_eq!(p.memory.iop_hardware.interrupt_status & (1 << 9), 0);
}

struct PendingJob {
    begun: Rc<Cell<usize>>,
    polled: Rc<Cell<usize>>,
    completed: Rc<Cell<usize>>,
}
impl RpcService for PendingJob {
    fn call(
        &mut self,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: &mut Memory,
        _: &mut Option<ps2::disc_fs::DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        unreachable!("async begin is required");
    }
    fn begin(
        &mut self,
        _: ServiceCall,
        context: ServiceContext<'_>,
    ) -> Result<RpcOutcome, HleError> {
        self.begun.set(self.begun.get() + 1);
        context.memory.write_u32(0x1c03_e000, 42)?;
        Ok(RpcOutcome::Pending)
    }
    fn poll(&mut self, _: ServiceContext<'_>) -> Result<RpcOutcome, HleError> {
        self.polled.set(self.polled.get() + 1);
        Ok(RpcOutcome::Pending)
    }
    fn transfer_complete(&mut self) {
        self.completed.set(self.completed.get() + 1);
    }
}
#[test]
fn quiesce_cancels_pending_service_without_calling_its_completion_or_polling_it_again() {
    let mut p = Peer::new(Default::default());
    let begun = Rc::new(Cell::new(0));
    let polled = Rc::new(Cell::new(0));
    let completed = Rc::new(Cell::new(0));
    p.hle
        .register_service(
            &mut p.memory,
            0xabcdef01,
            16,
            Box::new(PendingJob {
                begun: begun.clone(),
                polled: polled.clone(),
                completed: completed.clone(),
            }),
        )
        .unwrap();
    p.ready();
    let server = p.bind(0xabcdef01);
    p.call(server, 7, &[], 4);
    p.pump_n(16);
    assert_eq!(begun.get(), 1);
    assert!(polled.get() > 0);
    assert_eq!(completed.get(), 0);
    assert_eq!(p.hle.snapshot().requests_pending, 1);
    p.request_reset(&[]);
    let last_poll = polled.get();
    p.bios_tick();
    assert_eq!(p.hle.snapshot().calls_cancelled, 1);
    assert_eq!(p.hle.snapshot().requests_pending, 0);
    assert_eq!(p.memory.read_u32(0x1c03_e000).unwrap(), 0);
    p.acknowledge();
    for _ in 0..12 {
        p.pump().unwrap();
        p.bios_tick();
    }
    assert_eq!(p.hle.snapshot().reboots_completed, 1);
    assert_eq!(
        (begun.get(), polled.get(), completed.get()),
        (1, last_poll, 0)
    );
    assert_eq!(p.memory.read_u32(EE_COMMAND).unwrap(), 0);
    assert_eq!(p.memory.read_u32(EE_RESULT).unwrap(), 0xbbbb_bbbb);
}

#[test]
fn two_reboots_preserve_disc_and_explicit_drive_profile_and_require_fresh_handshakes() {
    let mut p = Peer::new(DriveProfile {
        cdvdfsv_version: 0x106,
        cdvdman_version: 0x212,
        disc_type: Some(0x14),
        rtc: None,
    });
    p.hle.attach_disc(Box::new(hle_disc::Image::new())).unwrap();
    p.ready();
    for generation in 1..=2 {
        p.request_reset(&[]);
        p.finish_reset();
        let s = p.hle.snapshot();
        assert_eq!(
            (s.generation, s.reboots_completed),
            (generation, generation)
        );
        assert!(!s.command_initialized && !s.rpc_initialized && !s.peer_rpc_initialized);
        p.ready();
        let init = p.bind(cdvd_hle::INIT);
        p.call(init, 0, &0u32.to_le_bytes(), 16);
        p.take();
        assert_eq!(p.memory.read_u32(EE_RESULT).unwrap(), 1);
        assert_eq!(p.memory.read_u32(EE_RESULT + 4).unwrap(), 0x106);
        assert_eq!(p.memory.read_u32(EE_RESULT + 8).unwrap(), 0x212);
        let search = p.bind(cdvd_hle::SEARCH);
        let mut request = vec![0; 0x124];
        request[32..43].copy_from_slice(b"DATA.BIN;1\0");
        put(&mut request, 288, 0x300000);
        p.call(search, 0, &request, 4);
        p.take();
        assert_eq!(p.memory.read_u32(EE_RESULT).unwrap(), 1);
        assert_eq!(p.memory.read_u32(0x300000).unwrap(), 22);
        assert_eq!(p.memory.read_u32(0x300004).unwrap(), 3000);
    }
}

#[test]
fn old_rpc_handle_is_rejected_in_new_generation_even_when_server_address_is_reused() {
    let mut p = Peer::new(Default::default());
    p.ready();
    let old = p.bind(IOP_HEAP_SID);
    p.request_reset(&[]);
    p.finish_reset();
    p.ready();
    assert_eq!(p.hle.snapshot().servers[0].1, old.address);
    p.call(old, 1, &16u32.to_le_bytes(), 4);
    let mut failure = None;
    for _ in 0..32 {
        match p.pump() {
            Ok(()) => {}
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    assert!(matches!(
        failure,
        Some(HleError::Invalid {
            reason: "RPC client has no matching bind in this IOP generation",
            ..
        })
    ));
    assert_eq!(p.memory.read_u32(EE_RESULT).unwrap(), 0xbbbb_bbbb);
    assert_eq!(p.memory.read_u32(EE_COMMAND).unwrap(), 0);
    assert!(p.hle.bios().sysmem().snapshot().allocations.is_empty());
}

struct UnknownFirmware(hle_disc::Image);
impl Disc for UnknownFirmware {
    fn sector_count(&self) -> Option<u64> {
        Some(32)
    }
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        self.0.read_sector(lba, out)?;
        if (22..=23).contains(&lba) {
            out.fill(0);
            if lba == 22 {
                out[..5].copy_from_slice(b"RESET");
                out[16..22].copy_from_slice(b"ROMDIR");
                put(out, 28, 64);
                out[32..39].copy_from_slice(b"EXTINFO");
            }
        }
        Ok(())
    }
}
#[test]
fn unknown_ioprp_content_is_rejected_before_old_allocator_invalidation_or_ram_wipe() {
    let mut rom = vec![0; 3000];
    rom[..5].copy_from_slice(b"RESET");
    rom[16..22].copy_from_slice(b"ROMDIR");
    put(&mut rom, 28, 64);
    rom[32..39].copy_from_slice(b"EXTINFO");
    assert!(matches!(
        RomImage::parse(&rom).unwrap().recognize_native_profile(),
        Err(RebootError::Unsupported(
            "unknown IOPRP firmware content profile"
        ))
    ));
    let mut p = Peer::new(Default::default());
    p.hle
        .attach_disc(Box::new(UnknownFirmware(hle_disc::Image::new())))
        .unwrap();
    p.ready();
    let old = p.hle.bios().sysmem();
    let address = old.allocate(256).unwrap();
    p.memory
        .write_u32(0x1c00_0000 | address, 0x12345678)
        .unwrap();
    p.command(&reset(b"rom0:UDNL cdrom0:\\DATA.BIN;1"));
    let mut failure = None;
    for _ in 0..32 {
        match p.pump() {
            Ok(()) => {}
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    assert!(matches!(
        failure,
        Some(HleError::Reboot(RebootError::Unsupported(
            "unknown IOPRP firmware content profile"
        )))
    ));
    assert!(old.is_active());
    assert_eq!(p.hle.snapshot().generation, 0);
    assert_eq!(p.hle.snapshot().reboot_phase, None);
    assert_eq!(
        p.memory.read_u32(0x1c00_0000 | address).unwrap(),
        0x12345678
    );
    assert_eq!(p.flags() & BOOT_END, 0);
    assert_eq!(old.free(address), 0);
}

#[test]
fn reset_inside_large_ee_batch_discards_old_ingress_until_real_source_dma_finishes() {
    let mut p = Peer::new(Default::default());
    // One normal EE6 source batch contains RESET followed by a second IOP tag
    // and more cancelled payload than the complete SIF FIFO can accommodate.
    let mut source = vec![0; 16 + 112 + 16 + 1024];
    put(&mut source, 0, COMMAND_BUFFER | 0xc000_0000);
    put(&mut source, 4, 28);
    source[16..120].copy_from_slice(&reset(&[]));
    put(&mut source, 128, 0x3e000 | 0xc000_0000);
    put(&mut source, 132, 256);
    source[144..].fill(0x5a);
    p.memory.load(EE_SOURCE, &source).unwrap();
    p.memory.write_u32(0x1000_c410, EE_SOURCE).unwrap();
    p.memory
        .write_u32(0x1000_c420, (source.len() / 16) as u32)
        .unwrap();
    p.memory.write_u32(0x1000_c400, 0x100).unwrap();
    let mut saw_busy_wait = false;
    for _ in 0..128 {
        p.pump().unwrap();
        p.bios_tick();
        if p.hle.snapshot().reboot_phase == Some(RebootPhase::AwaitPeerAck) {
            saw_busy_wait |= p.memory.hardware.dma[6].chcr & 0x100 != 0;
            p.acknowledge();
        }
        if p.hle.snapshot().reboots_completed == 1 {
            break;
        }
    }
    assert!(saw_busy_wait);
    assert_eq!(p.hle.snapshot().reboots_completed, 1);
    assert_eq!(p.memory.hardware.dma[6].chcr & 0x100, 0);
    assert!(p.hle.snapshot().ingress_words_discarded > 0);
    assert_eq!(p.memory.read(0x1c03_e000, 1024).unwrap(), &[0; 1024]);
}

#[test]
fn ee_ack_for_next_reset_after_real_bootend_does_not_invalidate_the_running_epilogue() {
    let mut p = Peer::new(Default::default());
    p.command(&reset(&[]));
    p.acknowledge();
    let mut queued_next = false;
    for _ in 0..128 {
        p.pump().unwrap();
        p.bios_tick();
        if !queued_next && p.flags() & BOOT_END != 0 {
            assert!(matches!(
                p.hle.snapshot().reboot_phase,
                Some(RebootPhase::PostBoot(_))
            ));
            assert_eq!(p.hle.snapshot().reboots_completed, 0);
            p.command(&reset(&[]));
            p.acknowledge(); // Legal immediately after observing actual guest SW.
            queued_next = true;
        }
        if p.hle.snapshot().reboots_completed == 2 {
            break;
        }
    }
    assert!(queued_next);
    assert_eq!(
        (
            p.hle.snapshot().generation,
            p.hle.snapshot().reboots_completed
        ),
        (2, 2)
    );
    assert_eq!(p.hle.snapshot().reboot_phase, None);
    assert!(p.hle.bios().sysmem().snapshot().allocations.is_empty());
}

#[test]
fn reboot_preserves_connected_pads_and_buttons() {
    let mut p = Peer::new(DriveProfile::default());
    p.memory.iop_hardware.sio2.connect_pad(0);
    p.memory.iop_hardware.sio2.press_button(0, ps2::iop_sio2::buttons::START);
    p.request_reset(&[]);
    p.finish_reset();
    assert_eq!(p.hle.snapshot().reboots_completed, 1);
    let snap = p.memory.iop_hardware.sio2.snapshot();
    assert!(snap.pad_connected[0], "pad 0 must remain connected across IOP reboot");
    assert_eq!(snap.pad_buttons[0], !ps2::iop_sio2::buttons::START, "pad 0 button states must be preserved across IOP reboot");
}
