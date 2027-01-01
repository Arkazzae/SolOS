use ps2::{
    Memory,
    iop::Iop,
    iop_library_lifecycle::{
        Error, KE_ILLEGAL_LIBRARY, KE_LIBRARY_NOTFOUND, Phase, Registration, Registry,
    },
};
fn reg(memory: &mut Memory, table: u32, mode: u16, marker: u32) -> Registration {
    let base = table & !0xfff;
    let init = base + 0x100;
    let exit = base + 0x180;
    let mut bytes = [0; 32];
    bytes[..4].copy_from_slice(&0x41c00000u32.to_le_bytes());
    bytes[8..10].copy_from_slice(&0x101u16.to_le_bytes());
    bytes[10..12].copy_from_slice(&mode.to_le_bytes());
    bytes[12..20].copy_from_slice(b"ownexit\0");
    bytes[24..28].copy_from_slice(&init.to_le_bytes());
    bytes[28..32].copy_from_slice(&exit.to_le_bytes());
    memory.load(0x1c000000 | table, &bytes).unwrap();
    // Real guest exit increments its own counter and records the argument.
    for (i, w) in [
        0x3c090009,
        0x35290000 | marker,
        0x8d2a0000,
        0,
        0x254a0001,
        0xad2a0000,
        0x03e00008,
        0xad240004,
    ]
    .into_iter()
    .enumerate()
    {
        memory
            .write_u32(0x1c000000 | (exit + i as u32 * 4), w)
            .unwrap();
    }
    Registration {
        table,
        module_base: base,
        module_size: 0x1000,
        gp: base + 0x780,
        init,
        exit,
    }
}
fn mode(memory: &Memory, table: u32) -> u16 {
    u16::from_le_bytes(
        memory
            .read(0x1c000000 | (table + 10), 2)
            .unwrap()
            .try_into()
            .unwrap(),
    )
}
#[test]
fn mode_changes_only_mask6_and_unknown_raw_identity_cannot_mutate_ram() {
    let mut m = Memory::new();
    let r = reg(&mut m, 0x50020, 0xa5a1, 0);
    let mut registry = Registry::new();
    registry.register(&m, r).unwrap();
    assert_eq!(
        registry.set_mode(&mut m, 0, u32::MAX).unwrap(),
        KE_ILLEGAL_LIBRARY
    );
    assert_eq!(
        registry.set_mode(&mut m, r.table | 0x80000000, 2).unwrap(),
        KE_LIBRARY_NOTFOUND
    );
    assert_eq!(mode(&m, r.table), 0xa5a1);
    assert_eq!(registry.set_mode(&mut m, r.table, u32::MAX).unwrap(), 0);
    assert_eq!(mode(&m, r.table), 0xa5a7);
    registry.set_mode(&mut m, r.table, 0x10000).unwrap();
    assert_eq!(mode(&m, r.table), 0xa5a1);
}
#[test]
fn ei_and_di_select_real_exits_in_reverse_registration_order() {
    let mut m = Memory::new();
    let mut registry = Registry::new();
    for (i, flags) in [0, 2, 4, 6].into_iter().enumerate() {
        let r = reg(&mut m, 0x50020 + i as u32 * 0x1000, flags, i as u32 * 16);
        registry.register(&m, r).unwrap();
    }
    for (phase, expected) in [
        (Phase::Ei, vec![0x53180, 0x52180, 0x51180]),
        (Phase::Di, vec![0x53180, 0x52180, 0x50180]),
    ] {
        registry.begin_exit_plan(phase).unwrap();
        let mut seen = Vec::new();
        while let Some(inv) = registry.next_exit(&m).unwrap() {
            seen.push(inv.pc);
            let before = m
                .read_u32(0x1c090000 | ((inv.pc - 0x50180) / 0x1000 * 16))
                .unwrap();
            let mut cpu = Iop::new(inv.pc);
            cpu.r[4] = inv.argument;
            cpu.r[28] = inv.gp;
            cpu.r[31] = 0x1000;
            for _ in 0..16 {
                if cpu.pc == 0x1000 {
                    break;
                }
                let o = cpu.step(&mut m);
                assert_eq!((o.exception, o.unsupported), (None, None));
            }
            assert_eq!(cpu.pc, 0x1000);
            let at = 0x90000 + (inv.pc - 0x50180) / 0x1000 * 16;
            assert_eq!(m.read_u32(0x1c000000 | at).unwrap(), before + 1);
            assert_eq!(m.read_u32(0x1c000000 | (at + 4)).unwrap(), 0);
            registry.finish_exit(inv).unwrap();
        }
        assert_eq!(seen, expected);
    }
}
#[test]
fn release_inside_exit_keeps_token_and_image_reference_until_real_return() {
    let mut m = Memory::new();
    let r = reg(&mut m, 0x50020, 2, 0);
    let mut registry = Registry::new();
    registry.register(&m, r).unwrap();
    assert!(!registry.active_exit_references_range(r.module_base, r.module_size));
    registry.begin_exit_plan(Phase::Ei).unwrap();
    let inv = registry.next_exit(&m).unwrap().unwrap();
    assert!(matches!(registry.next_exit(&m), Err(Error::PlanBusy)));
    assert!(registry.release(r.table));
    assert!(registry.references_range(r.module_base, r.module_size));
    assert!(registry.active_exit_references_range(r.module_base, r.module_size));
    let mut wrong = inv;
    wrong.token += 1;
    assert!(matches!(
        registry.finish_exit(wrong),
        Err(Error::InvalidInvocation)
    ));
    registry.finish_exit(inv).unwrap();
    assert_eq!(registry.next_exit(&m).unwrap(), None);
    assert!(!registry.references_range(r.module_base, r.module_size));
    assert!(!registry.active_exit_references_range(r.module_base, r.module_size));
}
#[test]
fn real_ram_mode_is_observed_and_null_exit_or_init_is_skipped() {
    let mut m = Memory::new();
    let mut registry = Registry::new();
    let r = reg(&mut m, 0x50020, 0, 0);
    registry.register(&m, r).unwrap();
    m.load(0x1c05002a, &2u16.to_le_bytes()).unwrap();
    registry.begin_exit_plan(Phase::Ei).unwrap();
    let inv = registry.next_exit(&m).unwrap().unwrap();
    registry.finish_exit(inv).unwrap();
    assert_eq!(registry.next_exit(&m).unwrap(), None);
    registry.release(r.table);
    for (init, exit) in [(0, r.exit), (r.init, 0)] {
        let rr = Registration { init, exit, ..r };
        m.write_u32(0x1c050038, init).unwrap();
        m.write_u32(0x1c05003c, exit).unwrap();
        registry.register(&m, rr).unwrap();
        registry.begin_exit_plan(Phase::Ei).unwrap();
        assert_eq!(registry.next_exit(&m).unwrap(), None);
        registry.release(r.table);
    }
}
#[test]
fn altered_export_target_fails_before_mode_write_or_exit_selection() {
    let mut m = Memory::new();
    let r = reg(&mut m, 0x50020, 2, 0);
    let mut registry = Registry::new();
    registry.register(&m, r).unwrap();
    m.write_u32(0x1c05003c, r.exit + 4).unwrap();
    assert!(registry.set_mode(&mut m, r.table, 4).is_err());
    assert_eq!(mode(&m, r.table), 2);
    registry.begin_exit_plan(Phase::Ei).unwrap();
    assert!(registry.next_exit(&m).is_err());
}

#[test]
fn short_mode_only_table_does_not_read_neighboring_data_as_missing_exports() {
    let mut m = Memory::new();
    let table = 0x50020;
    let mut header = [0; 20];
    header[..4].copy_from_slice(&0x41c00000u32.to_le_bytes());
    header[8..10].copy_from_slice(&0x101u16.to_le_bytes());
    header[12..20].copy_from_slice(b"shortlib");
    m.load(0x1c000000 | table, &header).unwrap();
    m.write_u32(0x1c050034, 0x50000).unwrap(); // Only ordinal0.
    m.write_u32(0x1c050038, 0).unwrap(); // Terminator, not export1.
    m.write_u32(0x1c05003c, 0xfeedbad1).unwrap(); // Next allocation/section.
    let mut registry = Registry::new();
    registry
        .register(
            &m,
            Registration {
                table,
                module_base: 0x50000,
                module_size: 0x3c,
                gp: 0,
                init: 0,
                exit: 0,
            },
        )
        .unwrap();
    assert_eq!(registry.set_mode(&mut m, table, 2).unwrap(), 0);
    assert_eq!(mode(&m, table), 2);
    assert_eq!(m.read_u32(0x1c05003c).unwrap(), 0xfeedbad1);
    for phase in [Phase::Ei, Phase::Di] {
        registry.begin_exit_plan(phase).unwrap();
        assert_eq!(registry.next_exit(&m).unwrap(), None);
    }
}
