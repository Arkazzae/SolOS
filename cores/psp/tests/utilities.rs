use psp::kernel::Kernel;
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const DATA: u32 = ENTRY + 0x1000;
const CONTEXT_A: u32 = ENTRY + 0x2000;
const CONTEXT_B: u32 = ENTRY + 0x3000;
const FORMAT: u32 = ENTRY + 0x4000;

#[test]
fn usec_to_sysclock_pointer_and_wide_variants_zero_extend_unsigned_input() {
    let (mut k, mut c, mut m) = setup();
    for value in [0, 0x1337, 1_000_000, i32::MAX as u32, u32::MAX] {
        m.fill(DATA, 16, 0xcc).unwrap();
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0x110d_ec9a,
                &[value, DATA]
            ),
            0
        );
        assert_eq!(m.read_u32(DATA).unwrap(), value);
        assert_eq!(m.read_u32(DATA + 4).unwrap(), 0);
        assert_eq!(m.read(DATA + 8, 8).unwrap(), [0xcc; 8]);
        c.r[3] = 0xfeed_beef;
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0xc8cd_158c,
                &[value]
            ),
            value
        );
        assert_eq!(c.r[3], 0);
    }
}

#[test]
fn clock_to_usec_variants_use_seconds_remainder_and_the_correct_wide_argument_registers() {
    let (mut k, mut c, mut m) = setup();
    for clock in [
        0,
        0x1337,
        999_999,
        1_000_000,
        0x1_0000_0000,
        0xfedc_ba98_7654_3210,
        u64::MAX,
    ] {
        for wide in [false, true] {
            m.load(DATA, &clock.to_le_bytes()).unwrap();
            m.fill(DATA + 16, 16, 0xcc).unwrap();
            let (nid, arguments) = if wide {
                (
                    0xe161_9d7c,
                    vec![clock as u32, (clock >> 32) as u32, DATA + 16, DATA + 24],
                )
            } else {
                (0xba6b_92e2, vec![DATA, DATA + 16, DATA + 24])
            };
            assert_eq!(
                call(&mut k, &mut c, &mut m, "ThreadManForUser", nid, &arguments),
                0
            );
            assert_eq!(m.read_u32(DATA + 16).unwrap(), (clock / 1_000_000) as u32);
            assert_eq!(m.read_u32(DATA + 24).unwrap(), (clock % 1_000_000) as u32);
            assert_eq!(m.read_u32(DATA + 20).unwrap(), 0xcccc_cccc);
            assert_eq!(m.read_u32(DATA + 28).unwrap(), 0xcccc_cccc);
        }
    }
    // pspautotests misc/timeconv.expected: unsigned -1 has these outputs.
    assert_eq!(m.read_u32(DATA + 16).unwrap(), 0xf7a0_b5ed);
    assert_eq!(m.read_u32(DATA + 24).unwrap(), 0x0008_6abf);
}

#[test]
fn optional_clock_outputs_alias_safely_and_invalid_ranges_never_partially_write() {
    let (mut k, mut c, mut m) = setup();
    let clock = 0x1234_5678_9abc_def0_u64;
    for wide in [false, true] {
        for (seconds, micros) in [(0, DATA + 24), (DATA + 16, 0)] {
            m.load(DATA, &clock.to_le_bytes()).unwrap();
            m.fill(DATA + 16, 16, 0xcc).unwrap();
            let (nid, arguments) = if wide {
                (
                    0xe161_9d7c,
                    vec![clock as u32, (clock >> 32) as u32, seconds, micros],
                )
            } else {
                (0xba6b_92e2, vec![DATA, seconds, micros])
            };
            assert_eq!(
                call(&mut k, &mut c, &mut m, "ThreadManForUser", nid, &arguments),
                0
            );
            if seconds == 0 {
                assert_eq!(m.read_u32(DATA + 24).unwrap(), clock as u32);
            } else {
                assert_eq!(m.read_u32(DATA + 16).unwrap(), (clock / 1_000_000) as u32);
            }
        }
        for (seconds, micros) in [
            (DATA + 16, DATA + 25),
            (DATA + 17, DATA + 24),
            (DATA + 16, 0x0a00_0000),
            (0, 0),
        ] {
            m.load(DATA, &clock.to_le_bytes()).unwrap();
            m.fill(DATA + 16, 16, 0xa5).unwrap();
            let (nid, arguments) = if wide {
                (
                    0xe161_9d7c,
                    vec![clock as u32, (clock >> 32) as u32, seconds, micros],
                )
            } else {
                (0xba6b_92e2, vec![DATA, seconds, micros])
            };
            assert_eq!(
                call(&mut k, &mut c, &mut m, "ThreadManForUser", nid, &arguments),
                0x8002_00d3
            );
            assert_eq!(m.read(DATA + 16, 16).unwrap(), [0xa5; 16]);
        }
    }
    for address in [0, DATA + 1, 0x09ff_fffc] {
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0x110d_ec9a,
                &[1, address]
            ),
            0x8002_00d3
        );
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0xba6b_92e2,
                &[address, DATA + 16, DATA + 24]
            ),
            0x8002_00d3
        );
    }
    m.load(DATA, &clock.to_le_bytes()).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xba6b_92e2,
            &[DATA, DATA, DATA + 4]
        ),
        0
    );
    assert_eq!(m.read_u32(DATA).unwrap(), (clock / 1_000_000) as u32);
    assert_eq!(m.read_u32(DATA + 4).unwrap(), (clock % 1_000_000) as u32);
}

#[test]
fn clock_conversions_are_irq_safe_while_lock_mutex_cb_is_rejected_before_acquisition() {
    let (mut k, mut c, mut m) = setup();
    m.load(DATA, b"IRQ mutex\0").unwrap();
    let mutex = call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xb7d0_98c6,
        &[DATA, 0, 0, 0],
    );
    let handler = ENTRY + 0x100;
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xca04_a2b9,
            &[30, 0, handler, 0]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "InterruptManager",
            0xfb8e_22ec,
            &[30, 0]
        ),
        0
    );
    let deadline = psp::devices::Devices::next_vblank(k.clock_us);
    k.advance_cycles(((deadline - k.clock_us) * 222) as u32);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(c.pc, handler);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x5bf4_dd27,
            &[mutex, 1, 0]
        ),
        0x8002_0064
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x0ddc_d2c9,
            &[mutex, 1]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x6b30_100f,
            &[mutex, 1]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x110d_ec9a,
            &[u32::MAX, DATA + 32]
        ),
        0
    );
    assert_eq!(m.read_u32(DATA + 32).unwrap(), u32::MAX);
    assert_eq!(m.read_u32(DATA + 36).unwrap(), 0);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xc8cd_158c,
            &[u32::MAX]
        ),
        u32::MAX
    );
    assert_eq!(c.r[3], 0);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xba6b_92e2,
            &[DATA + 32, DATA + 48, DATA + 52]
        ),
        0
    );
    assert_eq!(m.read_u32(DATA + 48).unwrap(), u32::MAX / 1_000_000);
    assert_eq!(m.read_u32(DATA + 52).unwrap(), u32::MAX % 1_000_000);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xe161_9d7c,
            &[2_000_001, 0, DATA + 48, DATA + 52]
        ),
        0
    );
    assert_eq!(m.read_u32(DATA + 48).unwrap(), 2);
    assert_eq!(m.read_u32(DATA + 52).unwrap(), 1);
    assert_eq!(c.pc, handler);
}
#[test]
fn newer_memory_blocks_share_the_existing_allocator_and_legacy_block_ids() {
    let (mut k, mut c, mut m) = setup();
    m.load(DATA, b"memory-block\0").unwrap();
    let free_before = call(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0xf919_f628,
        &[],
    );
    let low = call(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0xfe70_7fdf,
        &[DATA, 0, 0x101, 0],
    );
    let high = call(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0xfe70_7fdf,
        &[DATA, 1, 0x101, 0],
    );
    assert!((0x100..0x8000_0000).contains(&low));
    assert!((0x100..0x8000_0000).contains(&high));
    assert_ne!(low, high);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xdb83_a952,
            &[low, DATA + 32]
        ),
        0
    );
    let address_low = m.read_u32(DATA + 32).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xdb83_a952,
            &[high, DATA + 36]
        ),
        0
    );
    let address_high = m.read_u32(DATA + 36).unwrap();
    assert_eq!(address_low & 255, 0);
    assert_eq!(address_high & 255, 0);
    assert!(address_high > address_low + 512);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        free_before - 1024
    );
    // Old head/free APIs recognize blocks made with the newer API.
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0x9d9a_5ba1,
            &[low]
        ),
        address_low
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xb6d6_1d02,
            &[low]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0x50f6_1d8a,
            &[high]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xf919_f628,
            &[]
        ),
        free_before
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0x50f6_1d8a,
            &[high]
        ),
        0x8002_00cb
    );
}

#[test]
fn memory_block_validation_and_bad_address_outputs_do_not_leak_or_free_memory() {
    let (mut k, mut c, mut m) = setup();
    m.load(DATA, b"memory-block\0").unwrap();
    m.write_u32(DATA + 32, 8).unwrap();
    for (name, kind, size, options, error) in [
        (DATA, 2, 256, 0, 0x8002_00d8),
        (DATA, 0, 0, 0, 0x8002_00d9),
        (DATA, 0, u32::MAX, 0, 0x8002_00d9),
        (0, 0, 256, 0, 0x8002_0001),
        (DATA, 0, 256, DATA + 32, 0x8002_00d2),
        (DATA, 0, 256, DATA + 1, 0x8002_00d3),
    ] {
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "SysMemUserForUser",
                0xfe70_7fdf,
                &[name, kind, size, options]
            ),
            error
        );
    }
    m.write_u32(DATA + 32, 4).unwrap();
    let id = call(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0xfe70_7fdf,
        &[DATA, 0, 256, DATA + 32],
    );
    for output in [0, DATA + 1, 0x0a00_0000] {
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "SysMemUserForUser",
                0xdb83_a952,
                &[id, output]
            ),
            0x8002_00d3
        );
    }
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xdb83_a952,
            &[id, DATA + 40]
        ),
        0
    );
    assert_ne!(m.read_u32(DATA + 40).unwrap(), 0);
    m.write_u32(DATA + 40, 0xfeed_beef).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0xdb83_a952,
            &[0x777, DATA + 40]
        ),
        0x8002_00cb
    );
    assert_eq!(m.read_u32(DATA + 40).unwrap(), 0xfeed_beef);
}

#[test]
fn kernel_library_aliases_return_current_thread_and_perform_memory_operations() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(
        call(&mut k, &mut c, &mut m, "Kernel_Library", 0x293b_45b8, &[]),
        k.current_thread()
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0xa089_eca4,
            &[DATA, 0x155, 5]
        ),
        DATA
    );
    assert_eq!(m.read(DATA, 5).unwrap(), &[0x55; 5]);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0x1839_852a,
            &[DATA + 16, DATA, 5]
        ),
        DATA + 16
    );
    assert_eq!(m.read(DATA + 16, 5).unwrap(), &[0x55; 5]);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "Kernel_Library",
            0x1839_852a,
            &[DATA, 0x09ff_fffc, 5]
        ),
        0x8002_00d3
    );
    assert_eq!(m.read(DATA, 5).unwrap(), &[0x55; 5]);
}

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x5000,
            flags: 7,
        }],
        ENTRY,
    )
    .unwrap();
    (kernel, cpu, memory)
}

fn call(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
) -> u32 {
    cpu.r[4..12].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: library.into(),
        nid,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import), "unsupported {library}:{nid:08x}");
    kernel.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

fn utils(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    call(kernel, cpu, memory, "UtilsForUser", nid, args)
}

#[test]
fn null_sm1_debug_hooks_return_zero_without_guest_memory_or_other_register_writes() {
    // uOFW's actual no-hook branch, rather than PPSSPP stub behavior:
    // https://github.com/uofw/uofw/blob/28306bb5bd4fcdcc0c1d469bf1f3bdb885dde3e9/src/kd/sysmem/start.S#L2352
    let (mut k, mut c, mut m) = setup();
    m.fill(DATA, 128, 0xa5).unwrap();
    let generation = m.write_generation();
    let thread = k.current_thread();
    for nid in [0x37fb_5c42, 0x6ad3_45d7] {
        for index in 1..32 {
            c.r[index] = 0xfedc_0000 | index as u32;
        }
        c.r[4] = u32::MAX; // A raw GPO value, never a pointer to dereference.
        c.hi = 0x1234_5678;
        c.lo = 0x8765_4321;
        let mut expected = c.r;
        expected[2] = 0;
        let pc = (c.pc, c.next_pc);
        let import = Import {
            library: "UtilsForUser".into(),
            nid,
            stub: ENTRY,
        };
        assert!(Kernel::supports(&import));
        k.invoke(&import, &mut c, &mut m).unwrap();
        assert_eq!(c.r, expected);
        assert_eq!((c.hi, c.lo), (0x1234_5678, 0x8765_4321));
        assert_eq!((c.pc, c.next_pc), pc);
        assert_eq!(k.current_thread(), thread);
        assert_eq!(m.write_generation(), generation);
        assert_eq!(m.read(DATA, 128).unwrap(), [0xa5; 128]);
    }
}

#[test]
fn set_gpo_without_a_debug_backend_has_no_gpi_loopback() {
    let (mut k, mut c, mut m) = setup();
    assert_eq!(utils(&mut k, &mut c, &mut m, 0x37fb_5c42, &[]), 0);
    let generation = m.write_generation();
    for value in [0, 1, 0xff, 0x100, 0xaaaa_5555, 0x5555_aaaa, u32::MAX] {
        assert_eq!(utils(&mut k, &mut c, &mut m, 0x6ad3_45d7, &[value]), 0);
        assert_eq!(utils(&mut k, &mut c, &mut m, 0x37fb_5c42, &[]), 0);
        assert_eq!(m.write_generation(), generation);
    }
}

#[test]
fn cache_maintenance_keeps_aliases_and_modified_instructions_coherent() {
    let (mut k, mut c, mut m) = setup();
    m.write_u32(ENTRY, 0x2402_0001).unwrap(); // addiu v0, zero, 1
    c.step(&mut m).unwrap();
    assert_eq!(c.r[2], 1);
    m.write_u32(ENTRY | 0x4000_0000, 0x2402_0002).unwrap();
    for (nid, args) in [
        (0x79d1_c3fa, vec![]),
        (0xb435_dec5, vec![]),
        (0x3ee3_0821, vec![ENTRY, 4]),
        (0x34b9_fa9e, vec![ENTRY, 4]),
        (0xbfa9_8062, vec![ENTRY, 64]),
        (0x920f_104a, vec![]),
        (0xc2df_770e, vec![ENTRY, 4]),
    ] {
        assert_eq!(utils(&mut k, &mut c, &mut m, nid, &args), 0);
    }
    c.jump(ENTRY);
    c.step(&mut m).unwrap();
    assert_eq!(c.r[2], 2);
    assert_eq!(m.read_u32(ENTRY).unwrap(), 0x2402_0002);
}

#[test]
fn data_cache_ranges_validate_size_and_invalidation_alignment() {
    let (mut k, mut c, mut m) = setup();
    for nid in [0x3ee3_0821, 0x34b9_fa9e] {
        assert_eq!(
            utils(&mut k, &mut c, &mut m, nid, &[DATA, u32::MAX]),
            0x8000_0104
        );
    }
    for (address, size, result) in [
        (DATA + 1, 64, 0x8002_044c),
        (DATA, 63, 0x8002_044c),
        (DATA, 0, 0),
        (DATA, 64, 0),
        (0x7fff_ffc0, 64, 0x8002_00d3),
    ] {
        assert_eq!(
            utils(&mut k, &mut c, &mut m, 0xbfa9_8062, &[address, size]),
            result
        );
    }
}

#[test]
fn libc_clock_time_and_timeval_share_virtual_clock_and_configured_epoch() {
    let (mut k, mut c, mut m) = setup();
    k.rtc_epoch_seconds = 1_234_567_890;
    k.clock_us = 12_345_678;
    assert_eq!(utils(&mut k, &mut c, &mut m, 0x91e4_f6a7, &[]), 12_345_678);
    assert_eq!(
        utils(&mut k, &mut c, &mut m, 0x27cc_57f0, &[DATA]),
        1_234_567_902
    );
    assert_eq!(m.read_u32(DATA).unwrap(), 1_234_567_902);
    m.fill(DATA + 16, 16, 0xcc).unwrap();
    assert_eq!(
        utils(&mut k, &mut c, &mut m, 0x71ec_4271, &[DATA + 16, DATA + 24]),
        0
    );
    assert_eq!(m.read_u32(DATA + 16).unwrap(), 1_234_567_902);
    assert_eq!(m.read_u32(DATA + 20).unwrap(), 345_678);
    assert_eq!(m.read_u32(DATA + 24).unwrap(), 0);
    assert_eq!(m.read_u32(DATA + 28).unwrap(), 0);
    k.clock_us = u32::MAX as u64 + 7;
    assert_eq!(utils(&mut k, &mut c, &mut m, 0x91e4_f6a7, &[]), 6);
    assert_eq!(utils(&mut k, &mut c, &mut m, 0x71ec_4271, &[0, 0]), 0);
}

#[test]
fn invalid_timeval_outputs_leave_valid_outputs_untouched() {
    let (mut k, mut c, mut m) = setup();
    m.fill(DATA, 8, 0xcc).unwrap();
    for bad in [DATA + 1, 0x09ff_fffc, 0x0a00_0000] {
        assert_eq!(
            utils(&mut k, &mut c, &mut m, 0x71ec_4271, &[DATA, bad]),
            0x8002_00d3
        );
        assert_eq!(m.read(DATA, 8).unwrap(), &[0xcc; 8]);
    }
    assert_eq!(utils(&mut k, &mut c, &mut m, 0x27cc_57f0, &[DATA + 1]), 0);
}

#[test]
fn mt19937_matches_published_psp_hardware_sequences_with_two_contexts() {
    // pspautotests/tests/hash/mt19937ctx.expected, recorded on real hardware.
    let expected_a = [
        0xc697_9343,
        0x0962_d2fa,
        0xa73a_24a4,
        0xe118_a180,
        0xb547_5abb,
        0x6461_3c7c,
        0x6f32_f4db,
        0xf27b_f199,
    ];
    let expected_b = [
        0x3903_7a7d,
        0xe505_2ed8,
        0xc5dc_5c6e,
        0x6ddc_cbe1,
        0xa13a_ed6c,
        0x2383_9b39,
        0x37f0_a862,
        0x63e9_2751,
    ];
    let (mut k, mut c, mut m) = setup();
    assert_eq!(
        utils(
            &mut k,
            &mut c,
            &mut m,
            0xe860_e75e,
            &[CONTEXT_A, 0x1234_5678]
        ),
        0
    );
    assert_eq!(
        utils(
            &mut k,
            &mut c,
            &mut m,
            0xe860_e75e,
            &[CONTEXT_B, 0xdead_beef]
        ),
        0
    );
    for (a, b) in expected_a.into_iter().zip(expected_b) {
        assert_eq!(utils(&mut k, &mut c, &mut m, 0x06fb_8a63, &[CONTEXT_A]), a);
        assert_eq!(utils(&mut k, &mut c, &mut m, 0x06fb_8a63, &[CONTEXT_B]), b);
    }
}

#[test]
fn mt_context_is_exactly_2500_bytes_and_changes_one_state_word_per_draw() {
    let (mut k, mut c, mut m) = setup();
    m.fill(CONTEXT_A - 4, 2508, 0xcc).unwrap();
    utils(
        &mut k,
        &mut c,
        &mut m,
        0xe860_e75e,
        &[CONTEXT_A, 0x1234_5678],
    );
    assert_eq!(m.read_u32(CONTEXT_A - 4).unwrap(), 0xcccc_cccc);
    assert_eq!(m.read_u32(CONTEXT_A + 2500).unwrap(), 0xcccc_cccc);
    assert_eq!(m.read_u32(CONTEXT_A).unwrap(), 0);
    let before = m.read(CONTEXT_A + 4, 2496).unwrap().to_vec();
    utils(&mut k, &mut c, &mut m, 0x06fb_8a63, &[CONTEXT_A]);
    assert_eq!(m.read_u32(CONTEXT_A).unwrap(), 1);
    assert_ne!(m.read(CONTEXT_A + 4, 4).unwrap(), &before[..4]);
    assert_eq!(m.read(CONTEXT_A + 8, 2492).unwrap(), &before[4..]);
    let snapshot = m.read(CONTEXT_A, 2500).unwrap().to_vec();
    m.load(CONTEXT_B, &snapshot).unwrap();
    for _ in 0..1300 {
        let a = utils(&mut k, &mut c, &mut m, 0x06fb_8a63, &[CONTEXT_A]);
        let b = utils(&mut k, &mut c, &mut m, 0x06fb_8a63, &[CONTEXT_B]);
        assert_eq!(a, b);
    }
    assert_eq!(m.read_u32(CONTEXT_A).unwrap(), 1301 % 624);
}

#[test]
fn mt_invalid_contexts_fail_before_any_partial_write() {
    let (mut k, mut c, mut m) = setup();
    m.fill(0x09ff_fff0, 16, 0xcc).unwrap();
    for address in [0, CONTEXT_A + 1, 0x09ff_fff0] {
        assert_eq!(
            utils(&mut k, &mut c, &mut m, 0xe860_e75e, &[address, 1]),
            u32::MAX
        );
        assert_eq!(
            utils(&mut k, &mut c, &mut m, 0x06fb_8a63, &[address]),
            u32::MAX
        );
    }
    assert_eq!(m.read(0x09ff_fff0, 16).unwrap(), &[0xcc; 16]);
}

#[test]
fn libc_memory_helpers_copy_overlap_fill_compare_and_find_bytes() {
    let (mut k, mut c, mut m) = setup();
    m.load(DATA, b"abcdef").unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0xa48d_2592,
            &[DATA + 1, DATA, 5]
        ),
        DATA + 1
    );
    assert_eq!(m.read(DATA, 6).unwrap(), b"aabcde");
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0xab75_92ff,
            &[DATA + 16, DATA, 6]
        ),
        DATA + 16
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0x81d0_d1f7,
            &[DATA, DATA + 16, 6]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0x68a7_8817,
            &[DATA, b'b' as u32, 6]
        ),
        DATA + 2
    );
    call(
        &mut k,
        &mut c,
        &mut m,
        "SysclibForKernel",
        0x10f3_bb61,
        &[DATA + 16, 0x1ff, 3],
    );
    assert_eq!(m.read(DATA + 16, 4).unwrap(), &[255, 255, 255, b'c']);
    assert!(
        (call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0x81d0_d1f7,
            &[DATA, DATA + 16, 1]
        ) as i32)
            < 0
    );
    call(
        &mut k,
        &mut c,
        &mut m,
        "SysclibForKernel",
        0x86fe_fce9,
        &[DATA + 16, 3],
    );
    assert_eq!(m.read(DATA + 16, 3).unwrap(), &[0; 3]);
}

#[test]
fn libc_memory_invalid_ranges_have_no_partial_side_effects() {
    let (mut k, mut c, mut m) = setup();
    m.fill(DATA, 16, 0xcc).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0xab75_92ff,
            &[DATA, 0x09ff_fff8, 16]
        ),
        0x8002_00d3
    );
    assert_eq!(m.read(DATA, 16).unwrap(), &[0xcc; 16]);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0x10f3_bb61,
            &[0x09ff_fff8, 0, 16]
        ),
        0x8002_00d3
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0xab75_92ff,
            &[0, 0, 0]
        ),
        0
    );
}

#[test]
fn printf_captures_integer_flags_precision_bytes_and_pointer() {
    let (mut k, mut c, mut m) = setup();
    m.load(FORMAT, b"%d|%u|%#08x|%.3s|%c|%p|%%\0").unwrap();
    m.load(DATA, b"hello\0").unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0x13a5_abef,
            &[
                FORMAT,
                i32::MIN as u32,
                u32::MAX,
                42,
                DATA,
                b'!' as u32,
                DATA
            ]
        ),
        0
    );
    assert_eq!(
        k.io.tty(),
        b"-2147483648|4294967295|0x00002a|hel|!|0x08805000|%"
    );
}

#[test]
fn printf_reads_aligned_64bit_arguments_and_eabi_stack_arguments() {
    let (mut k, mut c, mut m) = setup();
    m.load(FORMAT, b"%lld|%llu|%x|%x|%x\0").unwrap();
    m.write_u32(c.r[29], 0x1234_abcd).unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0x13a5_abef,
        &[
            FORMAT,
            0xdead_beef,
            0,
            0x8000_0000,
            u32::MAX,
            u32::MAX,
            0x11,
            0x22,
        ],
    );
    assert_eq!(
        k.io.tty(),
        b"-9223372036854775808|18446744073709551615|11|22|1234abcd"
    );
}

#[test]
fn printf_precision_bounds_string_reads_and_unknown_formats_emit_nothing() {
    let (mut k, mut c, mut m) = setup();
    m.load(0x09ff_fffd, b"xyz").unwrap();
    m.load(FORMAT, b"%.3s\0").unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        "SysMemUserForUser",
        0x13a5_abef,
        &[FORMAT, 0x09ff_fffd],
    );
    assert_eq!(k.io.tty(), b"xyz");
    for format in [
        b"prefix %f\0".as_slice(),
        b"prefix %n\0",
        b"prefix %ls\0",
        b"prefix %\0",
    ] {
        m.load(FORMAT, format).unwrap();
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "SysMemUserForUser",
                0x13a5_abef,
                &[FORMAT, DATA]
            ),
            0x8002_0002
        );
        assert_eq!(k.io.tty(), b"xyz");
    }
    m.load(FORMAT, b"%999999999d\0").unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysMemUserForUser",
            0x13a5_abef,
            &[FORMAT, 1]
        ),
        0x8001_001b
    );
    assert_eq!(k.io.tty(), b"xyz");
}

fn thread_status(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, id: u32, size: u32) -> u32 {
    m.write_u32(CONTEXT_A, size).unwrap();
    call(k, c, m, "ThreadManForUser", 0x17c1_684e, &[id, CONTEXT_A])
}

fn create_status_thread(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, priority: u32) -> u32 {
    m.load(DATA, b"status-thread\0").unwrap();
    call(
        k,
        c,
        m,
        "ThreadManForUser",
        0x446d_8de6,
        &[DATA, ENTRY + 16, priority, 0x1000, 0x4000, 0],
    )
}

#[test]
fn thread_status_exact_layout_preserves_initial_priority_gp_and_lifecycle() {
    let (mut k, mut c, mut m) = setup();
    k.compiled_sdk = 0x0206_0011;
    let id = create_status_thread(&mut k, &mut c, &mut m, 0x40);
    let thread = k.threads().find(|t| t.id == id).unwrap().clone();
    assert_eq!(thread_status(&mut k, &mut c, &mut m, id, 108), 0);
    assert_eq!(m.read_u32(CONTEXT_A).unwrap(), 108);
    assert_eq!(m.read(CONTEXT_A + 4, 14).unwrap(), b"status-thread\0");
    for (offset, value) in [
        (36, 0x8000_40ff),
        (40, 16),
        (44, ENTRY + 16),
        (48, thread.stack.address),
        (52, 0x1000),
        (56, thread.initial_gp),
        (60, 0x40),
        (64, 0x40),
        (68, 0),
        (72, 0),
        (76, 0),
        (80, 0x8002_01a2),
        (84, 0),
        (88, 0),
        (92, 0),
        (96, 0),
        (100, 0),
        (104, 0),
    ] {
        assert_eq!(
            m.read_u32(CONTEXT_A + offset).unwrap(),
            value,
            "offset {offset}"
        );
    }
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x71bc_9871,
            &[id, 0x30]
        ),
        0x8002_01a2
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0xf475_845d,
            &[id, 0, 0]
        ),
        0
    );
    assert_eq!(thread_status(&mut k, &mut c, &mut m, id, 108), 0);
    assert_eq!(m.read_u32(CONTEXT_A + 40).unwrap(), 2);
    assert_eq!(m.read_u32(CONTEXT_A + 60).unwrap(), 0x40);
    assert_eq!(m.read_u32(CONTEXT_A + 64).unwrap(), 0x40);
    assert_eq!(m.read_u32(CONTEXT_A + 80).unwrap(), 0x8002_01a4);
    // A running thread's live GP must not rewrite its module/initial GP field.
    c.r[28] = 0x1234_5678;
    assert_eq!(thread_status(&mut k, &mut c, &mut m, 0, 108), 0);
    assert_eq!(m.read_u32(CONTEXT_A + 56).unwrap(), ENTRY);
}

#[test]
fn thread_status_hardware_sdk_sizes_copy_exact_prefixes_and_preserve_canaries() {
    let (mut k, mut c, mut m) = setup();
    for (sdk, native_size) in [(0x0206_0010, 104u32), (0x0206_0011, 108u32)] {
        k.compiled_sdk = sdk;
        m.fill(CONTEXT_A, 160, 0xcc).unwrap();
        assert_eq!(thread_status(&mut k, &mut c, &mut m, 0, native_size), 0);
        let expected = m.read(CONTEXT_A, native_size as usize).unwrap().to_vec();
        for size in [
            u32::MAX,
            0,
            1,
            2,
            3,
            4,
            5,
            8,
            16,
            32,
            64,
            80,
            82,
            104,
            108,
            128,
            1024,
        ] {
            m.fill(CONTEXT_A, 160, 0xcc).unwrap();
            m.write_u32(CONTEXT_A, size).unwrap();
            let before = m.read(CONTEXT_A, 160).unwrap().to_vec();
            let error = sdk > 0x0206_0010 && size > 108;
            assert_eq!(
                thread_status(&mut k, &mut c, &mut m, 0, size),
                if error { 0x8002_01bc } else { 0 }
            );
            let written = if error {
                0
            } else {
                size.min(native_size) as usize
            };
            assert_eq!(
                m.read(CONTEXT_A, written).unwrap(),
                &expected[..written],
                "sdk {sdk:x}, size {size}"
            );
            assert_eq!(
                m.read(CONTEXT_A + written as u32, 160 - written).unwrap(),
                &before[written..],
                "sdk {sdk:x}, size {size}"
            );
        }
    }
}

#[test]
fn thread_status_bad_ids_precede_pointer_access_and_bounds_fail_atomically() {
    let (mut k, mut c, mut m) = setup();
    let id = create_status_thread(&mut k, &mut c, &mut m, 0x40);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x9fa0_3cd3,
            &[id]
        ),
        0
    );
    for id in [id, 0xdead_beef] {
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0x17c1_684e,
                &[id, 0]
            ),
            0x8002_0198
        );
    }
    for pointer in [0, CONTEXT_A + 1, 0x0a00_0000, 0x09ff_fffc] {
        m.fill(0x09ff_fffc, 4, 0).unwrap();
        m.write_u32(0x09ff_fffc, 104).unwrap();
        c.r[4] = 0;
        c.r[5] = pointer;
        assert!(
            k.invoke(
                &Import {
                    library: "ThreadManForUser".into(),
                    nid: 0x17c1_684e,
                    stub: ENTRY
                },
                &mut c,
                &mut m
            )
            .is_err()
        );
        assert_eq!(m.read_u32(0x09ff_fffc).unwrap(), 104);
    }
    // A short prefix at the RAM boundary is legal, no full-structure probe.
    m.write_u32(0x09ff_fffc, 1).unwrap();
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "ThreadManForUser",
            0x17c1_684e,
            &[0, 0x09ff_fffc]
        ),
        0
    );
    assert_eq!(m.read_u32(0x09ff_fffc).unwrap(), 104);
}

#[test]
fn thread_wakeup_credits_are_visible_and_consumed_before_sleep_blocks() {
    let (mut k, mut c, mut m) = setup();
    let id = create_status_thread(&mut k, &mut c, &mut m, 0x40);
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xf475_845d,
        &[id, 0, 0],
    );
    for _ in 0..2 {
        assert_eq!(
            call(
                &mut k,
                &mut c,
                &mut m,
                "ThreadManForUser",
                0xd59e_ad2f,
                &[id]
            ),
            0
        );
    }
    thread_status(&mut k, &mut c, &mut m, id, 104);
    assert_eq!(m.read_u32(CONTEXT_A + 76).unwrap(), 2);
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xcead_eb47,
        &[1000],
    );
    assert_eq!(k.current_thread(), id);
    for credits in [1, 0] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, "ThreadManForUser", 0x9ace_131e, &[]),
            0
        );
        assert_eq!(k.current_thread(), id);
        assert_eq!(
            k.threads().find(|t| t.id == id).unwrap().wakeup_count,
            credits
        );
    }
    call(&mut k, &mut c, &mut m, "ThreadManForUser", 0x9ace_131e, &[]);
    assert_eq!(k.current_thread(), 1);
    thread_status(&mut k, &mut c, &mut m, id, 104);
    assert_eq!(m.read_u32(CONTEXT_A + 40).unwrap(), 4);
    assert_eq!(m.read_u32(CONTEXT_A + 68).unwrap(), 1);
    assert_eq!(m.read_u32(CONTEXT_A + 72).unwrap(), 0);
    assert_eq!(m.read_u32(CONTEXT_A + 100).unwrap(), 1);
}

#[test]
fn thread_runtime_and_preemption_counters_record_real_handoffs_without_idle_time() {
    let (mut k, mut c, mut m) = setup();
    let id = create_status_thread(&mut k, &mut c, &mut m, 0x40);
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xf475_845d,
        &[id, 0, 0],
    );
    k.advance_cycles(222 * 500);
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0x71bc_9871,
        &[id, 0x10],
    );
    assert_eq!(k.current_thread(), id);
    assert_eq!(
        k.threads()
            .find(|t| t.id == 1)
            .unwrap()
            .thread_preempt_count,
        1
    );
    k.advance_cycles(222 * 100);
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xcead_eb47,
        &[1000],
    );
    assert_eq!(k.current_thread(), 1);
    k.advance_cycles(222 * 1000);
    k.poll_scheduler(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), id);
    assert_eq!(
        k.threads().find(|t| t.id == 1).unwrap().intr_preempt_count,
        1
    );
    let worker = k.threads().find(|t| t.id == id).unwrap();
    assert_eq!(worker.run_time_us, 100);
    assert_eq!(worker.release_count, 1);
    k.handle_return(&mut c, &mut m).unwrap();
    assert_eq!(k.current_thread(), 1);
    let before = k.threads().find(|t| t.id == 1).unwrap().run_time_us;
    call(
        &mut k,
        &mut c,
        &mut m,
        "ThreadManForUser",
        0xcead_eb47,
        &[20_000],
    );
    assert_eq!(k.threads().find(|t| t.id == 1).unwrap().run_time_us, before);
    assert_eq!(thread_status(&mut k, &mut c, &mut m, id, 104), 0);
    assert_eq!(m.read_u32(CONTEXT_A + 40).unwrap(), 16);
}

#[test]
fn libc_buffers_follow_guest_vram_ranges_across_translation_boundaries() {
    let (mut k, mut c, mut m) = setup();
    let guest = 0x0420_0030;
    let bytes: Vec<u8> = (0..96).map(|index| index as u8 + 1).collect();
    m.load(guest, &bytes).unwrap();
    assert!(m.read(guest, bytes.len()).is_err());
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0xab75_92ff,
            &[DATA, guest, 96]
        ),
        DATA
    );
    assert_eq!(m.read_copy(DATA, 96).unwrap(), bytes);
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0x81d0_d1f7,
            &[guest, DATA, 96]
        ),
        0
    );
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0x68a7_8817,
            &[guest, 73, 96]
        ),
        guest + 72
    );
    // memmove also copies through the guest mapping, including overlapping input.
    assert_eq!(
        call(
            &mut k,
            &mut c,
            &mut m,
            "SysclibForKernel",
            0xa48d_2592,
            &[guest + 8, guest, 80]
        ),
        guest + 8
    );
    assert_eq!(m.read_copy(guest + 8, 80).unwrap(), bytes[..80]);
}
