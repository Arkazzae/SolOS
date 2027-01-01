use xbox::cpu::{Cpu, EAX, ESP};
use xbox::exports::{
    BootProfile, ExportError, Exports, HardwareProfile, KE_TICK_COUNT, KernelVersion,
    LAUNCH_DATA_PAGE, MAX_BOOT_PATH_BYTES, XBOX_HARDWARE_INFO, XBOX_KRNL_VERSION,
    XE_IMAGE_FILE_NAME, data_name, is_data,
};
use xbox::kernel::{Kernel, KernelError};
use xbox::memory::Memory;
use xbox::xbe::{Executable, Kind};

const CODE: u32 = 0x10000;
const THUNK: u32 = CODE + 0x1000;
const OUTPUT: u32 = CODE + 0x200;
const STACK_TOP: u32 = 0x0400_0000;
const STACK_LIMIT: u32 = STACK_TOP - 0x10000;

fn setup(imports: &[u32]) -> (Executable, Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(CODE, 0x2000).unwrap();
    memory
        .map_zeroed(STACK_LIMIT, STACK_TOP - STACK_LIMIT)
        .unwrap();
    for (index, ordinal) in imports.iter().enumerate() {
        memory
            .write32(THUNK + index as u32 * 4, 0x8000_0000 | ordinal)
            .unwrap();
    }
    memory.write32(THUNK + imports.len() as u32 * 4, 0).unwrap();
    let cpu = Cpu::new(CODE, STACK_TOP - 16);
    let kernel = Kernel::new(&mut memory, cpu, STACK_TOP, STACK_LIMIT).unwrap();
    let executable = Executable {
        base: CODE,
        header_size: 0x1000,
        image_size: 0x2000,
        entry: CODE,
        stack_size: 0x10000,
        kernel_thunk: THUNK,
        kernel_imports: imports.to_vec(),
        sections: Vec::new(),
        tls: None,
        certificate: None,
        kind: Kind::Retail,
    };
    (executable, kernel, memory)
}

fn profile() -> HardwareProfile {
    HardwareProfile {
        hardware_flags: 0x1234_5678,
        gpu_revision: 0x89,
        mcp_revision: 0xab,
        reserved: [0xcd, 0xef],
        kernel_version: KernelVersion {
            major: 1,
            minor: 2,
            build: 0x3456,
            qfe: 0x789a,
        },
        initial_tick_count: 0x7654_3210,
        av_pack: xbox::exports::AV_PACK_HDTV,
    }
}

#[test]
fn typed_data_patch_shared_duplicate_slots_and_guest_dereference_real_storage() {
    let imports = [255, 322, 156, 322, 324, 321, 321, 187, 120, 338];
    let (executable, mut kernel, mut memory) = setup(&imports);
    let mapped = memory.mapped_bytes();
    let bindings = Exports::bind(&executable, &mut memory, &mut kernel, profile()).unwrap();
    assert_eq!(memory.mapped_bytes(), mapped + 4096);
    assert_eq!(bindings.profile, profile());
    assert_eq!(bindings.bound_data.len(), 3);
    assert_eq!(bindings.unresolved_data, [321, 120]);
    assert_eq!(bindings.function_imports, [255, 187, 338]);
    let hardware = bindings.address(XBOX_HARDWARE_INFO).unwrap();
    assert_eq!(memory.read32(THUNK + 4).unwrap(), hardware);
    assert_eq!(memory.read32(THUNK + 12).unwrap(), hardware);
    let mut bytes = [0; 8];
    memory.read_bytes(hardware, &mut bytes).unwrap();
    assert_eq!(bytes, [0x78, 0x56, 0x34, 0x12, 0x89, 0xab, 0xcd, 0xef]);
    memory
        .read_bytes(bindings.address(XBOX_KRNL_VERSION).unwrap(), &mut bytes)
        .unwrap();
    assert_eq!(bytes, [1, 0, 2, 0, 0x56, 0x34, 0x9a, 0x78]);
    assert_eq!(
        memory
            .read32(bindings.address(KE_TICK_COUNT).unwrap())
            .unwrap(),
        0x7654_3210
    );
    assert_eq!(
        bindings
            .bound_data
            .iter()
            .map(|binding| binding.size)
            .collect::<Vec<_>>(),
        [8, 4, 8]
    );

    // mov eax,[import slot]; mov eax,[eax]. The guest dereferences the patched
    // address itself; this cannot pass by intercepting an ordinal as a call.
    let mut code = vec![0xa1];
    code.extend((THUNK + 4).to_le_bytes());
    code.extend([0x8b, 0x00]);
    memory.write_bytes(CODE, &code).unwrap();
    kernel.cpu.step(&mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], hardware);
    kernel.cpu.step(&mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], profile().hardware_flags);
    assert_eq!(
        memory
            .read_physical32(Memory::physical_alias(hardware))
            .unwrap(),
        profile().hardware_flags
    );
}

#[test]
fn unknown_data_keys_remain_unresolved_and_functions_keep_their_ordinals() {
    let imports = [321, 323, 325, 353, 354, 355, 162, 64, 338, 255];
    let (executable, mut kernel, mut memory) = setup(&imports);
    let mapped = memory.mapped_bytes();
    let bindings = Exports::bind(&executable, &mut memory, &mut kernel, profile()).unwrap();
    assert_eq!(bindings.data_page, None);
    assert!(bindings.bound_data.is_empty());
    assert_eq!(bindings.unresolved_data, imports[..8]);
    assert_eq!(bindings.function_imports, [338, 255]);
    assert_eq!(memory.mapped_bytes(), mapped);
    for (index, ordinal) in imports.into_iter().enumerate() {
        assert_eq!(
            memory.read32(THUNK + index as u32 * 4).unwrap(),
            0x8000_0000 | ordinal
        );
        assert!(memory.read8(0x8000_0000 | ordinal).is_err());
    }
    assert_eq!(data_name(259), Some("PsThreadObjectType"));
    assert_eq!(data_name(156), Some("KeTickCount"));
    assert!(!is_data(338)); // XcRC4Key is a function, not secret DATA.
    assert!(!is_data(255));
    assert!(!is_data(511));
}

#[test]
fn late_corrupt_thunk_is_rejected_before_allocation_or_earlier_slot_patch() {
    let (executable, mut kernel, mut memory) = setup(&[322, 324, 156]);
    memory.write32(THUNK + 8, 0xdead_beef).unwrap();
    let before_cpu = kernel.cpu;
    let mapped = memory.mapped_bytes();
    assert_eq!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::ThunkMismatch {
            address: THUNK + 8,
            expected: 0x8000_0000 | 156,
            actual: 0xdead_beef
        })
    );
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(memory.read32(THUNK).unwrap(), 0x8000_0000 | 322);
    assert_eq!(kernel.cpu, before_cpu);
    memory.write32(THUNK + 8, 0x8000_0000 | 156).unwrap();
    let bindings = Exports::bind(&executable, &mut memory, &mut kernel, profile()).unwrap();
    assert_eq!(bindings.data_page, Some(0x8100_1000)); // Failed bind did not consume arena.
    let mapped = memory.mapped_bytes();
    assert!(matches!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::ThunkMismatch { .. })
    ));
    assert_eq!(memory.mapped_bytes(), mapped);
}

#[test]
fn null_unaligned_overflowing_and_unterminated_tables_are_rejected() {
    let (mut executable, mut kernel, mut memory) = setup(&[322]);
    let mapped = memory.mapped_bytes();
    executable.kernel_thunk = 0;
    assert!(matches!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::Invalid(_))
    ));
    executable.kernel_thunk = THUNK + 1;
    assert!(matches!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::Invalid(_))
    ));
    executable.kernel_thunk = 0xffff_fffc;
    assert!(matches!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::Invalid(_))
    ));
    executable.kernel_thunk = CODE + 0x1ffc;
    memory
        .write32(executable.kernel_thunk, 0x8000_0000 | 322)
        .unwrap();
    assert!(matches!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::Memory(_))
    ));
    executable.kernel_thunk = THUNK;
    memory.write32(THUNK + 4, 0x8000_0000 | 187).unwrap();
    assert!(matches!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::ThunkMismatch { expected: 0, .. })
    ));
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(memory.read32(THUNK).unwrap(), 0x8000_0000 | 322);
}

#[test]
fn invalid_public_executable_ordinals_do_not_partially_bind() {
    let (mut executable, mut kernel, mut memory) = setup(&[322, 187]);
    let mapped = memory.mapped_bytes();
    for ordinal in [0, 512, 0x8000_0142] {
        executable.kernel_imports[1] = ordinal;
        assert!(matches!(
            Exports::bind(&executable, &mut memory, &mut kernel, profile()),
            Err(ExportError::Invalid(_))
        ));
    }
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(memory.read32(THUNK).unwrap(), 0x8000_0000 | 322);
}

#[test]
fn data_page_uses_shared_thread_arena_and_cannot_overwrite_cached_alias_ram() {
    let (executable, mut kernel, mut memory) = setup(&[322]);
    memory.map_zeroed(0x0100_1000, 4096).unwrap();
    memory.write32(0x0100_1000, 0xdead_beef).unwrap();
    let mapped = memory.mapped_bytes();
    assert_eq!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile()),
        Err(ExportError::Kernel(KernelError::AddressConflict(
            0x8100_1000
        )))
    );
    assert_eq!(memory.read32(0x0100_1000).unwrap(), 0xdead_beef);
    assert_eq!(memory.read32(THUNK).unwrap(), 0x8000_0000 | 322);
    assert_eq!(memory.mapped_bytes(), mapped);

    let (executable, mut kernel, mut memory) = setup(&[322]);
    let data = Exports::bind(&executable, &mut memory, &mut kernel, profile()).unwrap();
    let sp = kernel.cpu.regs[ESP] - 44;
    let args = [OUTPUT, 0, 0x10000, 180, OUTPUT + 4, CODE, 0, 0, 0, 0];
    memory.write32(sp, CODE).unwrap();
    for (index, value) in args.into_iter().enumerate() {
        memory.write32(sp + 4 + index as u32 * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = sp;
    kernel.dispatch(255, &mut memory).unwrap();
    assert_eq!(kernel.cpu.regs[EAX], 0);
    let child = kernel
        .thread_info(memory.read32(OUTPUT + 4).unwrap())
        .unwrap();
    assert_eq!(child.object, data.data_page.unwrap() + 4096);
    assert_eq!(
        memory.read32(data.address(322).unwrap()).unwrap(),
        profile().hardware_flags
    );
}

#[test]
fn tick_is_a_dword_updated_by_explicit_virtual_milliseconds_only() {
    let (executable, mut kernel, mut memory) = setup(&[156, 324]);
    let bindings = Exports::bind(&executable, &mut memory, &mut kernel, profile()).unwrap();
    let tick = bindings.address(156).unwrap();
    memory.write32(tick + 4, 0xdead_beef).unwrap();
    memory.write_bytes(CODE, &[0x90; 16]).unwrap();
    for _ in 0..16 {
        kernel.cpu.step(&mut memory).unwrap();
    }
    assert_eq!(memory.read32(tick).unwrap(), profile().initial_tick_count);
    for value in [u32::MAX, 0, 37] {
        bindings.update_tick_ms(&mut memory, value).unwrap();
        assert_eq!(memory.read32(tick).unwrap(), value);
        assert_eq!(memory.read32(tick + 4).unwrap(), 0xdead_beef);
        assert_eq!(
            memory.read16(bindings.address(324).unwrap() + 4).unwrap(),
            profile().kernel_version.build
        );
    }
}

#[test]
fn no_import_table_requires_no_page_and_retail_profile_is_explicit() {
    let (mut executable, mut kernel, mut memory) = setup(&[]);
    executable.kernel_thunk = 0;
    let mapped = memory.mapped_bytes();
    let retail = HardwareProfile::emulated_retail();
    let bindings = Exports::bind(&executable, &mut memory, &mut kernel, retail).unwrap();
    assert!(bindings.bound_data.is_empty());
    assert!(bindings.unresolved_data.is_empty());
    assert_eq!(bindings.data_page, None);
    bindings.update_tick_ms(&mut memory, 100).unwrap();
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(retail.hardware_flags, 0);
    assert_eq!(
        (retail.gpu_revision, retail.mcp_revision, retail.reserved),
        (0xd3, 0xd4, [0, 0])
    );
    assert_eq!(
        retail.kernel_version,
        KernelVersion {
            major: 1,
            minor: 0,
            build: 5838,
            qfe: 1
        }
    );
    assert_eq!(retail.initial_tick_count, 0);
}

#[test]
fn readonly_iat_rejects_binding_before_data_allocation_or_earlier_slot_patch() {
    let (executable, mut kernel, mut memory) = setup(&[322, 324]);
    memory
        .protect_user_pages(THUNK, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    let mapped = memory.mapped_bytes();
    assert!(Exports::bind(&executable, &mut memory, &mut kernel, profile()).is_err());
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(memory.read32(THUNK).unwrap(), 0x8000_0000 | 322);
    assert_eq!(memory.read32(THUNK + 4).unwrap(), 0x8000_0000 | 324);
    memory
        .protect_user_pages(THUNK, 4096, xbox::memory::UserProtection::ReadWrite)
        .unwrap();
    assert_eq!(
        Exports::bind(&executable, &mut memory, &mut kernel, profile())
            .unwrap()
            .data_page,
        Some(0x8100_1000)
    );
}

#[test]
fn fresh_launch_exports_pointer_storage_and_real_counted_native_image_name() {
    let (executable, mut kernel, mut memory) = setup(&[164, 326, 165, 326, 321, 162]);
    let boot = BootProfile::optical("/levels/mission.xbe").unwrap();
    let bindings = Exports::bind_with_boot(
        &executable,
        &mut memory,
        &mut kernel,
        profile(),
        boot.clone(),
    )
    .unwrap();
    assert_eq!(bindings.boot_profile, boot);
    assert_eq!(bindings.function_imports, [165]);
    assert_eq!(bindings.unresolved_data, [321, 162]);
    let launch = bindings.address(LAUNCH_DATA_PAGE).unwrap();
    let image = bindings.address(XE_IMAGE_FILE_NAME).unwrap();
    assert_ne!(launch, image);
    assert_eq!(memory.read32(THUNK).unwrap(), launch);
    assert_eq!(memory.read32(launch).unwrap(), 0);
    assert_eq!(memory.read32(THUNK + 4).unwrap(), image);
    assert_eq!(memory.read32(THUNK + 12).unwrap(), image);
    assert_eq!(
        bindings
            .bound_data
            .iter()
            .map(|b| b.size)
            .collect::<Vec<_>>(),
        [4, 8]
    );
    let path = b"\\Device\\CdRom0\\levels\\mission.xbe";
    assert_eq!(memory.read16(image).unwrap(), path.len() as u16);
    assert_eq!(memory.read16(image + 2).unwrap(), path.len() as u16 + 1);
    let buffer = memory.read32(image + 4).unwrap();
    let mut actual = vec![0; path.len() + 1];
    memory.read_bytes(buffer, &mut actual).unwrap();
    assert_eq!(&actual[..path.len()], path);
    assert_eq!(actual[path.len()], 0);
    // The title owns a writable pointer variable; it can publish an allocated
    // launch page without modifying the IAT or the exported image string.
    memory.write32(launch, 0x8100_a000).unwrap();
    assert_eq!(memory.read32(launch).unwrap(), 0x8100_a000);
    assert_eq!(memory.read32(THUNK).unwrap(), launch);
    assert_eq!(memory.read16(image).unwrap(), path.len() as u16);
    assert_eq!(memory.read32(THUNK + 8).unwrap(), 0x8000_0000 | 165);
    assert_eq!(memory.read32(THUNK + 16).unwrap(), 0x8000_0000 | 321);
}

#[test]
fn default_and_custom_boot_paths_do_not_change_copy_hardware_profile() {
    let (executable, mut kernel, mut memory) = setup(&[326]);
    let hardware = profile();
    let copied = hardware;
    let binding = Exports::bind(&executable, &mut memory, &mut kernel, hardware).unwrap();
    assert_eq!(hardware, copied);
    assert_eq!(
        binding.boot_profile.image_path,
        b"\\Device\\CdRom0\\default.xbe"
    );
    let image = binding.address(326).unwrap();
    assert_eq!(memory.read16(image).unwrap(), 26);
    assert_eq!(memory.read16(image + 2).unwrap(), 27);
    let hdd = BootProfile::native(b"\\Device\\Harddisk0\\Partition1\\games\\default.xbe").unwrap();
    let (executable, mut kernel, mut memory) = setup(&[326]);
    let binding =
        Exports::bind_with_boot(&executable, &mut memory, &mut kernel, hardware, hdd.clone())
            .unwrap();
    assert_eq!(binding.boot_profile, hdd);
}

#[test]
fn invalid_public_boot_profiles_preflight_before_iat_or_allocator_mutation() {
    let (executable, mut kernel, mut memory) = setup(&[322, 164, 326, 165]);
    let mapped = memory.mapped_bytes();
    let before_cpu = kernel.cpu;
    let paths = [
        Vec::new(),
        b"/Volumes/media/default.xbe".to_vec(),
        b"C:\\game\\default.xbe".to_vec(),
        b"\\??\\D:\\default.xbe".to_vec(),
        b"\\Device\\CdRom0\\bad\0name.xbe".to_vec(),
        b"\\Device\\CdRom0\\..\\default.xbe".to_vec(),
        b"\\Device\\CdRom0\\.\\default.xbe".to_vec(),
        b"\\Device\\CdRom0\\".to_vec(),
        b"\\Device\\CdRom0\\a/b.xbe".to_vec(),
        b"\\Device\\CdRom0\\a:b.xbe".to_vec(),
        b"\\Device\\CdRom0\\a\\\\b.xbe".to_vec(),
        vec![b'x'; MAX_BOOT_PATH_BYTES + 1],
    ];
    for image_path in paths {
        assert!(matches!(
            Exports::bind_with_boot(
                &executable,
                &mut memory,
                &mut kernel,
                profile(),
                BootProfile { image_path }
            ),
            Err(ExportError::Invalid(_))
        ));
        assert_eq!(memory.mapped_bytes(), mapped);
        assert_eq!(kernel.cpu, before_cpu);
        for (index, ordinal) in executable.kernel_imports.iter().enumerate() {
            assert_eq!(
                memory.read32(THUNK + index as u32 * 4).unwrap(),
                0x8000_0000 | ordinal
            );
        }
    }
    let binding = Exports::bind(&executable, &mut memory, &mut kernel, profile()).unwrap();
    assert_eq!(binding.data_page, Some(0x8100_1000));
}

#[test]
fn optical_paths_are_volume_relative_and_counted_single_bytes_are_preserved() {
    for path in [
        "default.xbe",
        "/default.xbe",
        "\\default.xbe",
        "//\\default.xbe",
    ] {
        assert_eq!(
            BootProfile::optical(path).unwrap(),
            BootProfile::emulated_optical()
        );
    }
    for path in [
        "",
        "/",
        "\\",
        "a/../default.xbe",
        "a/./default.xbe",
        "a//default.xbe",
        "D:/default.xbe",
        "bad\0.xbe",
    ] {
        assert!(BootProfile::optical(path).is_err());
    }
    let boot = BootProfile::optical(b"dir/\xe9.xbe").unwrap();
    assert_eq!(boot.image_path, b"\\Device\\CdRom0\\dir\\\xe9.xbe");
    let mut maximum = b"\\Device\\CdRom0\\".to_vec();
    maximum.resize(MAX_BOOT_PATH_BYTES, b'x');
    assert!(BootProfile::native(&maximum).is_ok());
    maximum.push(b'x');
    assert!(BootProfile::native(&maximum).is_err());
}

#[test]
fn readonly_launch_or_image_thunks_fail_before_any_data_is_allocated() {
    let (executable, mut kernel, mut memory) = setup(&[164, 326]);
    memory
        .protect_user_pages(THUNK, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    let mapped = memory.mapped_bytes();
    assert!(Exports::bind(&executable, &mut memory, &mut kernel, profile()).is_err());
    assert_eq!(memory.mapped_bytes(), mapped);
    assert_eq!(memory.read32(THUNK).unwrap(), 0x8000_0000 | 164);
    assert_eq!(memory.read32(THUNK + 4).unwrap(), 0x8000_0000 | 326);
}

#[test]
fn event_and_thread_object_types_are_bound_to_distinct_structures() {
    let imports = [16, 259, 156];
    let (executable, mut kernel, mut memory) = setup(&imports);
    let bindings = Exports::bind(&executable, &mut memory, &mut kernel, profile()).unwrap();
    assert!(bindings.unresolved_data.is_empty());
    let event = bindings.address(16).unwrap();
    let thread = bindings.address(259).unwrap();
    assert_ne!(event, thread);
    // Each import slot holds its structure's address, in the DATA page, zeroed.
    assert_eq!(memory.read32(THUNK).unwrap(), event);
    assert_eq!(memory.read32(THUNK + 4).unwrap(), thread);
    let page = bindings.data_page.unwrap();
    for address in [event, thread] {
        assert!(address >= page && address + 28 <= page + 4096);
        for offset in (0..28).step_by(4) {
            assert_eq!(memory.read32(address + offset).unwrap(), 0);
        }
    }
    assert!(event.abs_diff(thread) >= 28);
}
