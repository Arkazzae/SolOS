use xbox::nv2a::{
    DmaStatus, Error, MAX_DMA_WORDS, MMIO_BASE, Method, Nv2a, PRAMIN_BASE, PRAMIN_SIZE, USER_BASE,
    reg,
};

const PUSH_INSTANCE: u32 = 0x200;
const PUSH_ADDRESS: u32 = 0x1000;
const HANDLE: u32 = 0xa097;
const GRAPHICS_INSTANCE: u32 = 0x300;

fn pramin(device: &mut Nv2a, offset: u32, value: u32) {
    device.write32(PRAMIN_BASE + offset, value).unwrap();
}

fn configure(words: usize) -> Nv2a {
    let mut gpu = Nv2a::new();
    gpu.write32(reg::PMC_ENABLE, 1 << 8).unwrap();
    gpu.write32(reg::MODE, 1).unwrap();
    gpu.write32(reg::PUSH1, 0x100).unwrap();
    gpu.write32(reg::PUSH0, 1).unwrap();
    gpu.write32(reg::DMA_PUSH, 1).unwrap();
    gpu.write32(reg::DMA_INSTANCE, PUSH_INSTANCE >> 4).unwrap();
    gpu.write32(reg::DMA_PUT, words as u32 * 4).unwrap();
    // The inclusive byte limit is larger than PUT, allowing later submissions.
    pramin(&mut gpu, PUSH_INSTANCE, 0x0000_b002);
    pramin(&mut gpu, PUSH_INSTANCE + 4, 4095);
    pramin(&mut gpu, PUSH_INSTANCE + 8, PUSH_ADDRESS | 3);
    // Put a graphics object at one valid configured RAMHT entry. A handle is
    // deliberately distinct from both its instance and class.
    gpu.write32(reg::RAMHT, 0x100).unwrap();
    pramin(&mut gpu, 0x10000 + 16, HANDLE);
    pramin(
        &mut gpu,
        0x10000 + 20,
        0x8001_0000 | (GRAPHICS_INSTANCE >> 4),
    );
    pramin(&mut gpu, GRAPHICS_INSTANCE, 0x0008_0097);
    pramin(&mut gpu, GRAPHICS_INSTANCE + 4, 0x1234);
    gpu
}

fn header(method: u16, subchannel: u8, count: u16, noninc: bool) -> u32 {
    u32::from(method)
        | (u32::from(subchannel) << 13)
        | (u32::from(count) << 18)
        | if noninc { 1 << 30 } else { 0 }
}

fn process(gpu: &mut Nv2a, words: &[u32], budget: usize) -> Result<xbox::nv2a::DmaProgress, Error> {
    gpu.process_dma(budget, |address| {
        let offset = address
            .checked_sub(PUSH_ADDRESS)
            .ok_or(Error::Ram { address })?;
        words
            .get(offset as usize / 4)
            .copied()
            .ok_or(Error::Ram { address })
    })
}

fn bind(subchannel: u8) -> [u32; 2] {
    [header(0, subchannel, 1, false), HANDLE]
}

#[test]
fn incrementing_packet_preserves_parameter_bits_and_bound_object() {
    let words = [
        bind(3)[0],
        HANDLE,
        header(0x200, 3, 3, false),
        0xdead_beef,
        2,
        3,
    ];
    let mut gpu = configure(words.len());
    let result = process(&mut gpu, &words, 20).unwrap();
    assert_eq!(result.status, DmaStatus::Idle);
    assert_eq!(result.words, 6);
    assert_eq!(
        result
            .commands
            .iter()
            .map(|method| method.method)
            .collect::<Vec<_>>(),
        [0, 0x200, 0x204, 0x208]
    );
    let object = result.commands[0].object.unwrap();
    assert_eq!(
        (object.handle, object.instance, object.class),
        (HANDLE, GRAPHICS_INSTANCE, 0x97)
    );
    assert_eq!(object.context, [0x80097, 0x1234, 0, 0]);
    assert_eq!(result.commands[1].parameter, 0xdead_beef);
    assert_eq!(result.commands[1].subchannel, 3);
    assert_eq!(gpu.read32(reg::DMA_GET).unwrap(), 24);
}

#[test]
fn nonincrementing_inline_data_remains_one_method() {
    let mut words = bind(0).to_vec();
    words.extend([header(0x1818, 0, 3, true), 1, 2, 3]);
    let mut gpu = configure(words.len());
    let result = process(&mut gpu, &words, 20).unwrap();
    assert_eq!(
        result.commands[1..]
            .iter()
            .map(|method| method.method)
            .collect::<Vec<_>>(),
        [0x1818; 3]
    );
}

#[test]
fn incomplete_packet_resumes_after_put_moves() {
    let words = [bind(0)[0], HANDLE, header(0x200, 0, 2, false), 11, 22];
    let mut gpu = configure(4);
    let first = process(&mut gpu, &words, 20).unwrap();
    assert_eq!(first.status, DmaStatus::AwaitingData);
    assert_eq!(first.commands.last().unwrap().parameter, 11);
    assert_eq!((gpu.read32(reg::DMA_STATE).unwrap() >> 18) & 0x7ff, 1);
    gpu.write32(USER_BASE + 0x40, 20).unwrap();
    let second = process(&mut gpu, &words, 20).unwrap();
    assert_eq!(second.status, DmaStatus::Idle);
    assert_eq!(
        (second.commands[0].method, second.commands[0].parameter),
        (0x204, 22)
    );
}

#[test]
fn budget_bounds_control_flow_without_inventing_completion() {
    let mut gpu = configure(2);
    let result = process(&mut gpu, &[1, 0], 19).unwrap(); // jump to offset zero
    assert_eq!(
        (result.words, result.status),
        (19, DmaStatus::BudgetExhausted)
    );
    assert!(result.commands.is_empty());
    assert_eq!(gpu.read32(reg::DMA_GET).unwrap(), 0);
    assert_eq!(
        process(&mut gpu, &[], MAX_DMA_WORDS + 1),
        Err(Error::InvalidBudget {
            words: MAX_DMA_WORDS + 1
        })
    );
}

#[test]
fn jump_old_jump_call_and_return_follow_real_offsets() {
    // CALL 16, return to JMP 32, then a no-parameter NOP at the final word.
    let words = [
        18,
        33,
        0xffff_ffff,
        0xffff_ffff,
        bind(0)[0],
        HANDLE,
        0x0002_0000,
        0xffff_ffff,
        0,
    ];
    let mut gpu = configure(words.len());
    let result = process(&mut gpu, &words, 20).unwrap();
    assert_eq!((result.status, result.words), (DmaStatus::Idle, 6));
    assert_eq!(result.commands.len(), 1);
    assert_eq!(gpu.read32(reg::DMA_SUBROUTINE).unwrap() & 1, 0);
    let mut gpu = configure(3);
    let result = process(&mut gpu, &[0x2000_0008, 0xffff_ffff, 0], 20).unwrap();
    assert_eq!((result.words, result.status), (2, DmaStatus::Idle));
}

#[test]
fn bad_control_flow_latches_error_and_requires_explicit_reset() {
    let mut gpu = configure(2);
    assert_eq!(
        process(&mut gpu, &[6, 2], 20),
        Err(Error::NestedCall { get: 4 })
    );
    assert_eq!(gpu.read32(reg::DMA_STATE).unwrap() >> 29, 1);
    assert_ne!(gpu.read32(reg::DMA_PUSH).unwrap() & (1 << 12), 0);
    assert_eq!(
        process(&mut gpu, &[0], 20),
        Err(Error::DmaHalted { code: 1 })
    );
    let mut gpu = configure(1);
    assert_eq!(
        process(&mut gpu, &[0x0002_0000], 20),
        Err(Error::ReturnWithoutCall { get: 0 })
    );
}

#[test]
fn invalid_command_does_not_advance_get_and_keeps_prior_capture() {
    let words = [bind(0)[0], HANDLE, 0x8000_0000];
    let mut gpu = configure(words.len());
    assert_eq!(
        process(&mut gpu, &words, 20),
        Err(Error::InvalidCommand {
            get: 8,
            word: 0x8000_0000
        })
    );
    assert_eq!(gpu.read32(reg::DMA_GET).unwrap(), 8);
    assert_eq!(process(&mut gpu, &words, 20), Err(Error::PendingMethods));
    let captured = gpu.take_pending_methods();
    assert_eq!((captured.len(), captured[0].parameter), (1, HANDLE));
}

#[test]
fn unknown_handle_is_not_treated_as_a_graphics_class() {
    let mut gpu = configure(2);
    assert_eq!(
        process(&mut gpu, &[header(0, 0, 1, false), 0x97], 20),
        Err(Error::UnknownHandle {
            channel: 0,
            handle: 0x97
        })
    );
    assert_eq!(gpu.read32(reg::DMA_GET).unwrap(), 4);
}

#[test]
fn unknown_graphics_class_and_software_engine_are_explicit_errors() {
    let mut gpu = configure(2);
    pramin(&mut gpu, GRAPHICS_INSTANCE, 0xee);
    assert_eq!(
        process(&mut gpu, &bind(0), 20),
        Err(Error::UnsupportedClass { class: 0xee })
    );
    let mut gpu = configure(2);
    pramin(
        &mut gpu,
        0x10000 + 20,
        0x8000_0000 | (GRAPHICS_INSTANCE >> 4),
    );
    assert_eq!(
        process(&mut gpu, &bind(0), 20),
        Err(Error::UnsupportedEngine { engine: 0 })
    );
}

#[test]
fn unbound_subchannel_fails_instead_of_accepting_a_draw() {
    let mut gpu = configure(2);
    assert_eq!(
        process(&mut gpu, &[header(0x17fc, 2, 1, false), 5], 20),
        Err(Error::UnboundSubchannel {
            channel: 0,
            subchannel: 2
        })
    );
}

#[test]
fn context_dma_parameters_resolve_handles_without_replacing_raw_data() {
    let context_handle = 0x21;
    let instance = 0x400;
    let words = [
        bind(0)[0],
        HANDLE,
        header(0x194, 0, 1, false),
        context_handle,
    ];
    let mut gpu = configure(words.len());
    pramin(&mut gpu, 0x10000 + 32, context_handle);
    pramin(&mut gpu, 0x10000 + 36, 0x8000_0000 | (instance >> 4));
    pramin(&mut gpu, instance, 0x3d);
    let result = process(&mut gpu, &words, 20).unwrap();
    assert_eq!(result.commands[1].parameter, context_handle);
    assert_eq!(result.commands[1].resolved_parameter, Some(instance));
    assert_eq!(result.commands[1].object.unwrap().class, 0x97);
}

#[test]
fn object_context_is_captured_before_later_pramin_changes() {
    let mut gpu = configure(2);
    let result = process(&mut gpu, &bind(0), 20).unwrap();
    pramin(&mut gpu, GRAPHICS_INSTANCE, 0x62);
    assert_eq!(result.commands[0].object.unwrap().class, 0x97);
}

#[test]
fn ramht_channel_and_valid_bits_are_checked_and_duplicates_rejected() {
    for context in [
        GRAPHICS_INSTANCE >> 4,
        0x8101_0000 | (GRAPHICS_INSTANCE >> 4),
    ] {
        let mut gpu = configure(2);
        pramin(&mut gpu, 0x10000 + 20, context);
        assert!(matches!(
            process(&mut gpu, &bind(0), 20),
            Err(Error::UnknownHandle { .. })
        ));
    }
    let mut gpu = configure(2);
    pramin(&mut gpu, 0x10000 + 24, HANDLE);
    pramin(
        &mut gpu,
        0x10000 + 28,
        0x8001_0000 | (GRAPHICS_INSTANCE >> 4),
    );
    assert_eq!(
        process(&mut gpu, &bind(0), 20),
        Err(Error::AmbiguousHandle {
            channel: 0,
            handle: HANDLE
        })
    );
}

#[test]
fn user_and_cache_registers_alias_only_the_active_dma_channel() {
    let mut gpu = configure(0);
    gpu.write32(USER_BASE + 0x40, 12).unwrap();
    assert_eq!(gpu.read32(reg::DMA_PUT), Ok(12));
    gpu.write32(reg::DMA_GET, 8).unwrap();
    assert_eq!(gpu.read32(USER_BASE + 0x44), Ok(8));
    gpu.write32(USER_BASE + 0x48, 123).unwrap();
    assert_eq!(gpu.read32(reg::REFERENCE), Ok(123));
    assert_eq!(
        gpu.read32(USER_BASE + 0x10040),
        Err(Error::UnsupportedPio { channel: 1 })
    );
    gpu.write32(reg::MODE, 3).unwrap();
    assert_eq!(
        gpu.read32(USER_BASE + 0x10040),
        Err(Error::InactiveChannel {
            channel: 1,
            active: 0
        })
    );
}

#[test]
fn dma_reads_are_bounded_by_inclusive_object_limit_and_retail_ram() {
    let mut gpu = configure(2);
    pramin(&mut gpu, PUSH_INSTANCE + 4, 3);
    assert_eq!(
        process(&mut gpu, &[0, 0], 20),
        Err(Error::DmaProtection {
            offset: 8,
            limit: 3
        })
    );
    let mut gpu = configure(1);
    pramin(&mut gpu, PUSH_INSTANCE + 8, 0x0400_0000);
    assert!(matches!(
        process(&mut gpu, &[0], 20),
        Err(Error::DmaProtection { .. })
    ));
    let mut gpu = configure(1);
    pramin(&mut gpu, PUSH_INSTANCE + 4, 3);
    assert_eq!(process(&mut gpu, &[0], 20).unwrap().status, DmaStatus::Idle);
}

#[test]
fn host_ram_errors_preserve_the_faulting_get() {
    let mut gpu = configure(1);
    assert_eq!(
        process(&mut gpu, &[], 20),
        Err(Error::Ram {
            address: PUSH_ADDRESS
        })
    );
    assert_eq!(gpu.read32(reg::DMA_GET), Ok(0));
}

#[test]
fn disabled_dma_performs_no_guest_ram_read() {
    let mut gpu = Nv2a::new();
    let result = gpu
        .process_dma(20, |_| panic!("disabled DMA read RAM"))
        .unwrap();
    assert_eq!((result.words, result.status), (0, DmaStatus::Disabled));
}

#[test]
fn unsupported_dma_targets_fail_instead_of_reading_an_arbitrary_alias() {
    let mut gpu = configure(1);
    pramin(&mut gpu, PUSH_INSTANCE, 0x0003_b002);
    assert!(matches!(
        process(&mut gpu, &[0], 20),
        Err(Error::DmaObject { .. })
    ));
}

#[test]
fn pcrtc_scanout_and_interrupt_state_change_only_on_real_events() {
    let mut gpu = Nv2a::new();
    gpu.write32(reg::PCRTC_START, 0xff12_3456).unwrap();
    assert_eq!(gpu.scanout_start(), 0x0712_3456);
    gpu.set_raster_line(321);
    assert_eq!(gpu.read32(reg::PCRTC_RASTER), Ok(321));
    assert_eq!(gpu.read32(reg::PCRTC_RASTER), Ok(321));
    gpu.write32(reg::PMC_INTR_ENABLE, 1).unwrap();
    gpu.write32(reg::PCRTC_INTR_ENABLE, 1).unwrap();
    assert!(!gpu.irq_pending());
    gpu.vblank();
    assert!(gpu.irq_pending());
    assert_eq!(gpu.read32(reg::PMC_INTR), Ok(1 << 24));
    assert_eq!(gpu.read32(reg::PCRTC_RASTER), Ok(0));
    gpu.write32(reg::PCRTC_INTR, 1).unwrap();
    assert!(!gpu.irq_pending());
}

#[test]
fn pramin_end_and_unknown_mmio_are_checked() {
    let mut gpu = Nv2a::new();
    let last = PRAMIN_BASE + PRAMIN_SIZE as u32 - 4;
    gpu.write32(last, 0x1234_5678).unwrap();
    assert_eq!(gpu.read32(last), Ok(0x1234_5678));
    assert!(matches!(gpu.read32(last + 1), Err(Error::Unaligned { .. })));
    assert!(matches!(
        gpu.read32(MMIO_BASE - 4),
        Err(Error::InvalidAddress { .. })
    ));
    assert!(matches!(
        gpu.read32(0xfd40_0000),
        Err(Error::UnsupportedRegister { .. })
    ));
    assert!(matches!(
        gpu.write32(0xfd40_0000, 0),
        Err(Error::UnsupportedRegister { .. })
    ));
    assert!(matches!(
        gpu.write32(reg::DMA_GET, 3),
        Err(Error::Unaligned { .. })
    ));
}

#[test]
fn emitted_methods_have_no_synthetic_frame_or_completion_fields() {
    let mut gpu = configure(4);
    let result = process(
        &mut gpu,
        &[bind(0)[0], HANDLE, header(0x1d94, 0, 1, false), 0xf0],
        20,
    )
    .unwrap();
    let Method {
        method, parameter, ..
    } = result.commands[1];
    assert_eq!((method, parameter), (0x1d94, 0xf0));
    // Capturing a CLEAR_SURFACE changes no scanout pointer or interrupt state.
    assert_eq!(gpu.scanout_start(), 0);
    assert_eq!(gpu.read32(reg::PMC_INTR), Ok(0));
}
