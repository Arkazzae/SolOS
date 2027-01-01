use ps2::{
    Memory,
    disc_fs::{Disc, DiscError, DiscFs, Sector},
    iop_bios::{Bios, ModuleState},
    iop_heap::SharedSysmem,
    iop_hle::{HleError, RpcOutcome, RpcService, ServiceCall, ServiceContext},
    loadfile_hle::{Loadfile, NativeLoadfileProfile},
};
#[path = "support/hle_disc.rs"]
mod hle_disc;

const INPUT: u32 = 0x10000;
const REPLY: u32 = 0x11000;
const SOURCE: u32 = 0x18000;
fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn half(bytes: &mut [u8], at: usize, value: u16) {
    bytes[at..at + 2].copy_from_slice(&value.to_le_bytes());
}
fn fixture(exit: bool, unresolved: bool) -> Vec<u8> {
    const LOAD: usize = 0x100;
    let rels = if exit {
        vec![(0x280, 2), (8, 4)]
    } else {
        vec![(0x280, 2)]
    };
    let mut b = vec![0; 0x480 + rels.len() * 8];
    b[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    half(&mut b, 16, 0xff80);
    half(&mut b, 18, 8);
    put(&mut b, 20, 1);
    put(&mut b, 28, 52);
    put(&mut b, 32, 0x420);
    half(&mut b, 40, 52);
    half(&mut b, 42, 32);
    half(&mut b, 44, 2);
    half(&mut b, 46, 40);
    half(&mut b, 48, 2);
    for (index, value) in [
        0x7000_0080,
        0x400,
        0,
        0,
        24,
        24,
        4,
        4,
        1,
        0x100,
        0,
        0,
        0x300,
        0x380,
        7,
        16,
    ]
    .into_iter()
    .enumerate()
    {
        put(&mut b, 52 + index * 4, value);
    }
    for (index, value) in [0x280, 0, 0x200, 0x200, 0x100, 0x80]
        .into_iter()
        .enumerate()
    {
        put(&mut b, 0x400 + index * 4, value);
    }
    let code = if exit {
        vec![
            0x2408_0007,
            0xaf88_0100,
            0x0c00_0065,
            0,
            0x2402_0002,
            0x03e0_0008,
            0,
        ]
    } else {
        vec![
            0xaf84_0100,
            0xaf85_0104,
            0xaf9c_0108,
            0x8ca8_0004,
            0,
            0x9109_0000,
            0,
            0xaf89_010c,
            0x2402_0002,
            0x03e0_0008,
            0xaf82_0110,
        ]
    };
    for (index, value) in code.into_iter().enumerate() {
        put(&mut b, LOAD + index * 4, value);
    }
    if exit || unresolved {
        put(&mut b, LOAD + 0x180, 0x41e0_0000);
        half(&mut b, LOAD + 0x188, 0x101);
        b[LOAD + 0x18c..LOAD + 0x194].copy_from_slice(if unresolved {
            b"missing\0"
        } else {
            b"thbase\0\0"
        });
        put(&mut b, LOAD + 0x194, 0x03e0_0008);
        put(&mut b, LOAD + 0x198, 0x2400_0008);
    }
    put(&mut b, LOAD + 0x280, 0x290);
    half(&mut b, LOAD + 0x284, 0x101);
    b[LOAD + 0x290..LOAD + 0x29b].copy_from_slice(b"lf_fixture\0");
    put(&mut b, 0x420 + 44, 9);
    put(&mut b, 0x420 + 56, 0x480);
    put(&mut b, 0x420 + 60, rels.len() as u32 * 8);
    put(&mut b, 0x420 + 76, 8);
    for (index, (offset, kind)) in rels.into_iter().enumerate() {
        put(&mut b, 0x480 + index * 8, offset);
        put(&mut b, 0x484 + index * 8, kind);
    }
    b
}
struct Image {
    base: hle_disc::Image,
    module: Vec<u8>,
    fail: bool,
}
impl Disc for Image {
    fn sector_count(&self) -> Option<u64> {
        Some(32)
    }
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        if self.fail && lba == 22 {
            return Err(DiscError::Backend("injected LOADFILE read failure".into()));
        }
        self.base.read_sector(lba, out)?;
        if (22..=23).contains(&lba) {
            out.fill(0);
            let start = (lba - 22) as usize * 2048;
            if let Some(bytes) = self.module.get(start..) {
                let n = bytes.len().min(2048);
                out[..n].copy_from_slice(&bytes[..n]);
            }
        }
        Ok(())
    }
}
struct Harness {
    memory: Memory,
    bios: Bios,
    disc: Option<DiscFs>,
    backend: Loadfile,
}
impl Harness {
    fn new(module: Option<Vec<u8>>, fail: bool) -> Self {
        let mut memory = Memory::new();
        let bios = Bios::new(&mut memory, SharedSysmem::default()).unwrap();
        memory.load(0x1c00_0000 | REPLY, &[0xaa; 16]).unwrap();
        let disc = module.map(|module| {
            DiscFs::new(Box::new(Image {
                base: hle_disc::Image::new(),
                module,
                fail,
            }))
            .unwrap()
        });
        Self {
            memory,
            bios,
            disc,
            backend: Loadfile::new(),
        }
    }
    fn begin(&mut self, function: u32, input: &[u8]) -> Result<RpcOutcome, HleError> {
        self.memory.load(0x1c00_0000 | INPUT, input).unwrap();
        self.backend.begin(
            ServiceCall {
                function,
                buffer: INPUT,
                size: input.len() as u32,
                reply_buffer: REPLY,
            },
            ServiceContext {
                memory: &mut self.memory,
                disc: &mut self.disc,
                bios: &mut self.bios,
            },
        )
    }
    fn poll(&mut self) -> Result<RpcOutcome, HleError> {
        self.backend.poll(ServiceContext {
            memory: &mut self.memory,
            disc: &mut self.disc,
            bios: &mut self.bios,
        })
    }
    fn word(&self, address: u32) -> u32 {
        self.memory.read_u32(0x1c00_0000 | address).unwrap()
    }
    fn execute_entry(&mut self, id: u32) {
        for _ in 0..128 {
            if !matches!(
                self.bios.module_status(id).unwrap().state,
                ModuleState::Starting(_)
            ) {
                return;
            }
            self.bios.advance_ticks(1).unwrap();
            self.bios.step(&mut self.memory).unwrap();
        }
        panic!("module did not finish");
    }
}
fn path_request(path: &str, args: &[u8]) -> Vec<u8> {
    let mut packet = vec![0; 512];
    put(&mut packet, 0, args.len() as u32);
    packet[8..8 + path.len()].copy_from_slice(path.as_bytes());
    packet[260..260 + args.len()].copy_from_slice(args);
    packet
}

#[test]
fn disc_load_waits_for_actual_r3000a_entry_and_prepends_the_exact_path() {
    let path = "cdrom0:\\DATA.BIN;1";
    let mut h = Harness::new(Some(fixture(false, false)), false);
    let request = path_request(path, b"alpha\0beta\0");
    assert!(matches!(h.begin(0, &request).unwrap(), RpcOutcome::Pending));
    let module = h.bios.module_statuses().next().unwrap();
    assert!(matches!(module.state, ModuleState::Starting(_)));
    let out = module.base + 0x300;
    for _ in 0..32 {
        assert!(matches!(h.poll().unwrap(), RpcOutcome::Pending));
    }
    assert_eq!(h.word(REPLY), 0xaaaa_aaaa);
    assert_eq!(h.word(out), 0);
    assert_eq!(h.bios.module_statuses().count(), 1);
    assert!(matches!(h.begin(0, &request), Err(HleError::Capacity(_))));
    h.execute_entry(module.id);
    assert_eq!(
        h.bios.module_status(module.id).unwrap().state,
        ModuleState::Returned(2)
    );
    assert_eq!(h.word(REPLY), 0xaaaa_aaaa);
    assert!(matches!(h.poll().unwrap(), RpcOutcome::Ready(Some(REPLY))));
    assert_eq!((h.word(REPLY), h.word(REPLY + 4)), (module.id, 2));
    assert_eq!(h.word(out), 3);
    assert_eq!(h.word(out + 8), module.base + 0x200);
    assert_eq!(h.word(out + 12), u32::from(b'a'));
    assert_eq!(h.word(out + 16), 2);
    let argv = h.word(out + 4);
    let argv0 = h.word(argv);
    assert_eq!(
        h.memory.read(0x1c00_0000 | argv0, path.len() + 1).unwrap(),
        [path.as_bytes(), &[0]].concat()
    );
    assert!(h.poll().is_err());
}

/// cdvdstm.irx is what the CDVD service's stream (N command 9) does natively: loading it runs
/// nothing and answers at once with an ID, and the module is found by its name afterwards.
#[test]
fn a_driver_our_services_replace_is_not_run_and_is_found_by_name() {
    let mut image = fixture(false, false);
    image[0x100 + 0x290..0x100 + 0x290 + 15].copy_from_slice(b"cdvd_st_driver\0");
    let mut h = Harness::new(Some(image), false);
    let request = path_request("cdrom0:\\DATA.BIN;1", &[]);
    assert!(matches!(
        h.begin(0, &request).unwrap(),
        RpcOutcome::Ready(Some(REPLY))
    ));
    let id = h.word(REPLY);
    assert_eq!((id, h.word(REPLY + 4)), (1, 2));
    let module = h.bios.module_status(id).unwrap();
    assert_eq!(module.name.as_deref(), Some("cdvd_st_driver"));
    assert_eq!(module.state, ModuleState::Returned(2));
    assert_eq!(h.bios.module_statuses().count(), 1);
    // No thread was made for it, and another load may follow at once.
    assert!(h.poll().is_err());
    let mut name = path_request("cdvd_st_driver", &[]);
    assert!(matches!(h.begin(9, &name).unwrap(), RpcOutcome::Ready(_)));
    assert_eq!(h.word(REPLY), id);
    name[8..260].fill(0);
    name[8..16].copy_from_slice(b"missing\0");
    h.begin(9, &name).unwrap();
    assert_eq!(h.word(REPLY) as i32, -202);
}

#[test]
fn ram_buffer_load_uses_real_file_extent_and_lbbyee_name_without_disc() {
    let mut h = Harness::new(None, false);
    let image = fixture(false, false);
    h.memory.load(0x1c00_0000 | SOURCE, &image).unwrap();
    let mut request = path_request("", b"zeta\0");
    put(&mut request, 0, SOURCE | 0xa000_0000);
    put(&mut request, 4, 5);
    assert!(matches!(h.begin(6, &request).unwrap(), RpcOutcome::Pending));
    let module = h.bios.module_statuses().next().unwrap();
    h.execute_entry(module.id);
    assert!(matches!(h.poll().unwrap(), RpcOutcome::Ready(_)));
    assert_eq!((h.word(REPLY), h.word(REPLY + 4)), (module.id, 2));
    let out = module.base + 0x300;
    assert_eq!(h.word(out), 2);
    assert_eq!(h.word(out + 12), u32::from(b'z'));
    let name = h.word(h.word(out + 4));
    assert_eq!(h.memory.read(0x1c00_0000 | name, 7).unwrap(), b"LBbyEE\0");
    assert_eq!(
        h.memory.read(0x1c00_0000 | SOURCE, image.len()).unwrap(),
        image
    );
}

#[test]
fn search_sees_host_loaded_modules_uses_highest_name_id_and_excludes_padding() {
    let mut h = Harness::new(None, false);
    let first = h
        .bios
        .load_module(&mut h.memory, &fixture(false, false))
        .unwrap();
    let second = h
        .bios
        .load_module(&mut h.memory, &fixture(false, false))
        .unwrap();
    let module = h.bios.module_status(second).unwrap();
    assert!(second > first);
    assert!(module.size > module.image_size);
    let mut name = path_request("lf_fixture", &[]);
    assert!(matches!(h.begin(9, &name).unwrap(), RpcOutcome::Ready(_)));
    assert_eq!(h.word(REPLY), second);
    name[8..260].fill(0);
    name[8..16].copy_from_slice(b"missing\0");
    h.begin(9, &name).unwrap();
    assert_eq!(h.word(REPLY) as i32, -202);
    for (address, expected) in [
        (module.base | 0x8000_0000, second as i32),
        (module.base + module.image_size - 1, second as i32),
        (module.base + module.image_size, -202),
        (0x1f80_1070, -202),
    ] {
        assert!(matches!(
            h.begin(10, &address.to_le_bytes()).unwrap(),
            RpcOutcome::Ready(_)
        ));
        assert_eq!(h.word(REPLY) as i32, expected);
    }
}

#[test]
fn real_entry_exit_thread_never_publishes_a_successful_load_reply() {
    let mut h = Harness::new(Some(fixture(true, false)), false);
    assert!(matches!(
        h.begin(0, &path_request("DATA.BIN;1", &[])).unwrap(),
        RpcOutcome::Pending
    ));
    let module = h.bios.module_statuses().next().unwrap();
    h.execute_entry(module.id);
    assert_eq!(h.word(module.base + 0x300), 7);
    assert_eq!(
        h.bios.module_status(module.id).unwrap().state,
        ModuleState::ExitedWithoutReturn
    );
    assert!(matches!(
        h.poll(),
        Err(HleError::Invalid {
            reason: "LOADFILE module exited without returning from _start",
            ..
        })
    ));
    assert_eq!(h.word(REPLY), 0xaaaa_aaaa);
}

#[test]
fn nonresident_entry_returns_actual_receipt_but_search_and_sysmem_do_not_retain_it() {
    for (function, entry) in [(0, 1), (6, 5)] {
        let mut image = fixture(false, false);
        put(&mut image, 0x120, 0x2402_0000 | entry); // Actual ADDIU v0 return.
        let mut h = Harness::new(
            if function == 0 {
                Some(image.clone())
            } else {
                None
            },
            false,
        );
        let before = h.bios.sysmem().snapshot();
        let mut request = path_request("DATA.BIN;1", b"discard\0");
        if function == 6 {
            h.memory.load(0x1c00_0000 | SOURCE, &image).unwrap();
            put(&mut request, 0, SOURCE);
            put(&mut request, 4, 8);
        }
        assert!(matches!(
            h.begin(function, &request).unwrap(),
            RpcOutcome::Pending
        ));
        let module = h.bios.module_statuses().next().unwrap();
        for _ in 0..64 {
            h.bios.advance_ticks(1).unwrap();
            h.bios.step(&mut h.memory).unwrap();
        }
        assert!(h.bios.module_status(module.id).is_none());
        assert_eq!(h.bios.module_statuses().count(), 0);
        assert_eq!(h.bios.sysmem().snapshot(), before);
        assert_eq!(h.word(REPLY), 0xaaaa_aaaa);
        assert!(matches!(h.poll().unwrap(), RpcOutcome::Ready(_)));
        assert_eq!((h.word(REPLY), h.word(REPLY + 4)), (module.id, entry));
        h.begin(9, &path_request("lf_fixture", &[])).unwrap();
        assert_eq!(h.word(REPLY) as i32, -202);
        h.begin(10, &module.base.to_le_bytes()).unwrap();
        assert_eq!(h.word(REPLY) as i32, -202);
    }
}

#[test]
fn file_object_link_and_read_failures_return_distinct_negative_results_without_start() {
    for (module, fail, path, expected) in [
        (None, false, "DATA.BIN;1", -203),
        (Some(fixture(false, false)), false, "MISSING", -203),
        (Some(vec![0; 64]), false, "DATA.BIN;1", -201),
        (Some(fixture(false, true)), false, "DATA.BIN;1", -200),
        (Some(fixture(false, false)), true, "DATA.BIN;1", -204),
    ] {
        let mut h = Harness::new(module, fail);
        assert!(matches!(
            h.begin(0, &path_request(path, &[])).unwrap(),
            RpcOutcome::Ready(_)
        ));
        assert_eq!(h.word(REPLY) as i32, expected);
        assert_eq!(h.bios.module_statuses().count(), 0);
        assert!(!h.bios.work_pending());
    }
}

#[test]
fn malformed_arguments_strings_and_reply_range_are_rejected_before_allocation() {
    let mut h = Harness::new(Some(fixture(false, false)), false);
    let mut negative = path_request("DATA.BIN;1", &[]);
    put(&mut negative, 0, u32::MAX);
    let mut oversized = path_request("DATA.BIN;1", &[]);
    put(&mut oversized, 0, 253);
    for request in [
        path_request("DATA.BIN;1", b"unterminated"),
        negative,
        oversized,
    ] {
        assert!(matches!(
            h.begin(0, &request),
            Err(HleError::Invalid { .. })
        ));
        assert_eq!(h.bios.module_statuses().count(), 0);
        assert_eq!(h.word(REPLY), 0xaaaa_aaaa);
    }
    assert!(matches!(
        h.begin(0, &path_request("DATA.BIN;1", &[0; 16])),
        Err(HleError::Capacity(_))
    ));
    assert_eq!(h.bios.module_statuses().count(), 0);
    let mut request = path_request("DATA.BIN;1", &[]);
    request[8..260].fill(b'x');
    assert!(matches!(
        h.begin(0, &request),
        Err(HleError::Invalid { .. })
    ));
    assert_eq!(h.bios.module_statuses().count(), 0);
    let request = path_request("DATA.BIN;1", &[]);
    h.memory.load(0x1c00_0000 | INPUT, &request).unwrap();
    let result = h.backend.begin(
        ServiceCall {
            function: 0,
            buffer: INPUT,
            size: 512,
            reply_buffer: 0x001f_fff8,
        },
        ServiceContext {
            memory: &mut h.memory,
            disc: &mut h.disc,
            bios: &mut h.bios,
        },
    );
    assert!(matches!(result, Err(HleError::Invalid { .. })));
    assert_eq!(h.bios.module_statuses().count(), 0);
}

#[test]
fn malformed_ram_file_extents_are_bounded_before_any_module_allocation() {
    let mut h = Harness::new(None, false);
    let mut image = fixture(false, false);
    put(&mut image, 88, u32::MAX); // PT_LOAD file offset, not a host address.
    h.memory.load(0x1c00_0000 | SOURCE, &image).unwrap();
    let mut request = path_request("", &[]);
    put(&mut request, 0, SOURCE);
    put(&mut request, 4, 0);
    assert!(matches!(
        h.begin(6, &request).unwrap(),
        RpcOutcome::Ready(_)
    ));
    assert_eq!(h.word(REPLY) as i32, -201);
    assert_eq!(h.bios.module_statuses().count(), 0);
}

#[test]
fn unknown_rom0_and_unimplemented_functions_are_explicit_without_invented_ids_or_version() {
    let mut h = Harness::new(None, false);
    let path = "rom0:SIO2MAN";
    assert!(
        matches!(h.begin(0, &path_request(path, &[])), Err(HleError::UnavailableModule { path: actual }) if actual == path)
    );
    for function in [1, 2, 3, 4, 5, 7, 8] {
        assert!(
            matches!(h.begin(function, &[]), Err(HleError::UnsupportedCall { server: 0x8000_0006, function: actual }) if actual == function)
        );
    }
    assert_eq!(h.bios.module_statuses().count(), 0);
    assert_eq!(h.word(REPLY), 0xaaaa_aaaa);
}

#[test]
fn wire_compatibility_tags_are_profile_selected_exactly_four_bytes_and_ignore_dummy_input() {
    use ps2::iop_reboot::NativeFirmwareProfile;
    let mut h = Harness::new(None, false);
    for (backend, revision) in [
        (Loadfile::new(), *b"3000"),
        (
            Loadfile::with_profile(NativeLoadfileProfile::for_firmware(
                NativeFirmwareProfile::Ioprp280,
            )),
            *b"2800",
        ),
        (
            Loadfile::with_profile(NativeLoadfileProfile::for_firmware(
                NativeFirmwareProfile::Ioprp300,
            )),
            *b"3000",
        ),
        (
            Loadfile::with_profile(NativeLoadfileProfile { version: *b"0042" }),
            *b"0042",
        ),
    ] {
        h.backend = backend;
        h.memory.load(0x1c00_0000 | REPLY, &[0xaa; 16]).unwrap();
        let call = ServiceCall {
            function: 0xff,
            buffer: u32::MAX,
            size: u32::MAX,
            reply_buffer: REPLY,
        };
        assert!(matches!(
            h.backend
                .begin(
                    call,
                    ServiceContext {
                        memory: &mut h.memory,
                        disc: &mut h.disc,
                        bios: &mut h.bios
                    }
                )
                .unwrap(),
            RpcOutcome::Ready(Some(REPLY))
        ));
        assert_eq!(h.memory.read(0x1c00_0000 | REPLY, 4).unwrap(), revision);
        assert_eq!(
            h.memory.read(0x1c00_0000 | (REPLY + 4), 12).unwrap(),
            &[0xaa; 12]
        );
    }
    let call = ServiceCall {
        function: 0xff,
        buffer: u32::MAX,
        size: 0,
        reply_buffer: 0x1f_fffc,
    };
    assert!(matches!(
        h.backend
            .begin(
                call,
                ServiceContext {
                    memory: &mut h.memory,
                    disc: &mut h.disc,
                    bios: &mut h.bios
                }
            )
            .unwrap(),
        RpcOutcome::Ready(Some(0x1f_fffc))
    ));
    assert_eq!(h.word(0x1f_fffc).to_le_bytes(), *b"0042");
}

#[test]
fn dma_rpc_buffer_load_cannot_reply_until_uploaded_guest_entry_really_returns() {
    use ps2::iop_hle::{COMMAND_BUFFER, IopHle};
    use ps2::sif_rpc::{self as wire, CommandHeader};
    const EE_COMMAND: u32 = 0x40000;
    const EE_SOURCE: u32 = 0x50000;
    const EE_RESULT: u32 = 0x70000;
    const IOP_IMAGE: u32 = 0x3c000;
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
    fn send(memory: &mut Memory, destination: u32, bytes: &[u8], command: bool) {
        let qwc = bytes.len().div_ceil(16);
        let mut source = vec![0; 16 + qwc * 16];
        put(
            &mut source,
            0,
            destination | if command { 0xc000_0000 } else { 0 },
        );
        put(&mut source, 4, qwc as u32 * 4);
        source[16..16 + bytes.len()].copy_from_slice(bytes);
        memory.load(EE_SOURCE, &source).unwrap();
        for (address, value) in [
            (0x1000_c410, EE_SOURCE),
            (0x1000_c420, qwc as u32 + 1),
            (0x1000_c400, 0x100),
        ] {
            memory.write_u32(address, value).unwrap();
        }
    }
    fn arm(memory: &mut Memory) {
        memory.write_u32(0x1000_e010, 1 << 5).unwrap();
        memory.write_u32(0x1000_c000, 0x184).unwrap();
    }
    fn pump(memory: &mut Memory, hle: &mut IopHle, count: usize) {
        for _ in 0..count {
            memory.advance(1);
            assert_eq!(memory.device_error, None);
            hle.pump(memory, 16).unwrap();
        }
    }
    fn take(memory: &mut Memory, hle: &mut IopHle) -> Vec<u8> {
        for _ in 0..128 {
            if memory.read_u8(EE_COMMAND).unwrap() != 0 {
                break;
            }
            pump(memory, hle, 1);
        }
        let size = memory.read_u8(EE_COMMAND).unwrap() as usize;
        assert!(size >= 16);
        let bytes = memory.read(EE_COMMAND, size).unwrap().to_vec();
        memory.write_u32(EE_COMMAND, 0).unwrap();
        arm(memory);
        bytes
    }
    let mut memory = Memory::new();
    let mut hle = IopHle::boot_console(&mut memory, Default::default()).unwrap();
    memory.write_u32(0x1000_e000, 1).unwrap();
    arm(&mut memory);
    let mut init = frame(wire::CMD_INIT, 20, 0);
    put(&mut init, 16, EE_COMMAND);
    send(&mut memory, COMMAND_BUFFER, &init, true);
    let notice = take(&mut memory, &mut hle);
    assert_eq!(
        u32::from_le_bytes(notice[8..12].try_into().unwrap()),
        wire::CMD_SET_SREG
    );
    send(
        &mut memory,
        COMMAND_BUFFER,
        &frame(wire::CMD_INIT, 16, 1),
        true,
    );
    pump(&mut memory, &mut hle, 3);
    let mut bind = rpc(wire::CMD_RPC_BIND);
    put(&mut bind, 32, ps2::loadfile_hle::SID);
    send(&mut memory, COMMAND_BUFFER, &bind, true);
    let bound = take(&mut memory, &mut hle);
    let server = u32::from_le_bytes(bound[36..40].try_into().unwrap());
    let buffer = u32::from_le_bytes(bound[40..44].try_into().unwrap());
    assert_ne!(server, 0);
    let image = fixture(false, false);
    send(&mut memory, IOP_IMAGE, &image, false);
    pump(&mut memory, &mut hle, 64);
    assert_eq!(
        memory.read(0x1c00_0000 | IOP_IMAGE, image.len()).unwrap(),
        image
    );
    let mut request = path_request("", b"dma-argument\0");
    put(&mut request, 0, IOP_IMAGE);
    put(&mut request, 4, 13);
    send(&mut memory, buffer, &request, false);
    pump(&mut memory, &mut hle, 16);
    memory.load(EE_RESULT, &[0xbb; 16]).unwrap();
    let mut call = rpc(wire::CMD_RPC_CALL);
    for (at, value) in [
        (32, 6),
        (36, 512),
        (40, EE_RESULT),
        (44, 8),
        (48, 1),
        (52, server),
    ] {
        put(&mut call, at, value);
    }
    let calls = hle.snapshot().calls_executed;
    send(&mut memory, COMMAND_BUFFER, &call, true);
    pump(&mut memory, &mut hle, 64);
    assert_eq!(hle.snapshot().calls_executed, calls + 1);
    assert_eq!(hle.bios().module_statuses().count(), 1);
    let module = hle.bios().module_statuses().next().unwrap();
    assert!(matches!(module.state, ModuleState::Starting(_)));
    assert_eq!(memory.read(EE_RESULT, 16).unwrap(), &[0xbb; 16]);
    assert_eq!(memory.read_u32(EE_COMMAND).unwrap(), 0);
    assert_eq!(
        memory
            .read_u32(0x1c00_0000 | (module.base + 0x300))
            .unwrap(),
        0
    );
    let mut saw_result_before_end = false;
    for _ in 0..128 {
        hle.advance_bios(&mut memory, 1).unwrap();
        pump(&mut memory, &mut hle, 1);
        if memory.read_u32(EE_RESULT).unwrap() != 0xbbbb_bbbb {
            assert_eq!(
                hle.bios().module_status(module.id).unwrap().state,
                ModuleState::Returned(2)
            );
            assert_eq!(memory.read_u32(EE_RESULT).unwrap(), module.id);
            assert_eq!(memory.read_u32(EE_RESULT + 4).unwrap(), 2);
            if memory.read_u32(EE_COMMAND).unwrap() == 0 {
                saw_result_before_end = true;
            }
        }
        if memory.read_u32(EE_COMMAND).unwrap() != 0 {
            break;
        }
    }
    assert!(saw_result_before_end);
    let end = take(&mut memory, &mut hle);
    let header = CommandHeader::decode(&end).unwrap();
    assert_eq!(
        (header.command, header.data_size, header.destination),
        (wire::CMD_RPC_END, 8, EE_RESULT)
    );
    assert_eq!(hle.snapshot().calls_executed, calls + 1);
    assert_eq!(hle.bios().module_statuses().count(), 1);
    assert_eq!(
        memory
            .read_u32(0x1c00_0000 | (module.base + 0x30c))
            .unwrap(),
        u32::from(b'd')
    );
}
