mod common;

use xbox::cpu::CpuError;
use xbox::machine::{Machine, StopReason};
use xbox::memory::MemoryError;
use xbox::nv2a::{Error as GpuError, PRAMIN_BASE, USER_BASE, reg};
use xbox::pgraph::{Error as PgraphError, method};

const OUTPUT: u32 = 0x2000;
const PUSH: u32 = 0x1000;
const CACHED_PUSH: u32 = 0x8000_1000;
const HANDLE: u32 = 0xa097;
const MARKER: u32 = 0xdead_beef;

fn mov32(code: &mut Vec<u8>, address: u32, value: u32) {
    // Real guest MOV DWORD PTR [absolute address], immediate.
    code.extend_from_slice(&[0xc7, 0x05]);
    code.extend_from_slice(&address.to_le_bytes());
    code.extend_from_slice(&value.to_le_bytes());
}

fn absolute(code: &mut Vec<u8>, opcode: u8, address: u32) {
    code.push(opcode);
    code.extend_from_slice(&address.to_le_bytes());
}

fn load(code: &[u8]) -> Machine {
    // The shared fixture puts its thunk table at ENTRY+0x80.
    assert!(code.len() <= 0x80);
    let mut machine = Machine::load_xbe(&common::executable(code, &[])).unwrap();
    assert!(machine.memory.nv2a().is_some());
    machine.memory.map_zeroed(OUTPUT, 4096).unwrap();
    machine
}

fn install_dma_resources(machine: &mut Machine, words: &[u32]) {
    // The DMA/RAMHT descriptors are initial device state; submission and
    // PFIFO configuration below are executed by guest x86 instructions.
    for (address, value) in [
        (PRAMIN_BASE + 0x200, 0xb002),
        (PRAMIN_BASE + 0x204, 4095),
        (PRAMIN_BASE + 0x208, PUSH | 3),
        (PRAMIN_BASE + 0x10010, HANDLE),
        (PRAMIN_BASE + 0x10014, 0x8001_0030),
        (PRAMIN_BASE + 0x300, 0x97),
    ] {
        machine.memory.write32(address, value).unwrap();
    }
    machine.memory.map_zeroed(CACHED_PUSH, 4096).unwrap();
    for (index, &word) in words.iter().enumerate() {
        machine
            .memory
            .write32(CACHED_PUSH + index as u32 * 4, word)
            .unwrap();
    }
}

fn configure_and_submit(code: &mut Vec<u8>, put: u32) {
    for (address, value) in [
        (reg::MODE, 1),
        (reg::PUSH1, 0x100),
        (reg::PUSH0, 1),
        (reg::DMA_INSTANCE, 0x20),
        (reg::DMA_PUSH, 1),
        (reg::RAMHT, 0x100),
        (reg::PMC_ENABLE, 1 << 8),
        // PGRAPH_FIFO ACCESS: PGRAPH takes methods from PFIFO.
        (0xfd40_0720, 1),
        (USER_BASE + 0x40, put),
    ] {
        mov32(code, address, value);
    }
}

#[test]
fn guest_dword_mmio_round_trip_uses_nv2a_without_mapping_ram() {
    let mut code = vec![0xb8];
    code.extend_from_slice(&0x1234_abcd_u32.to_le_bytes()); // MOV EAX, value
    absolute(&mut code, 0xa3, PRAMIN_BASE + 0x40); // MOV [PRAMIN], EAX
    code.extend_from_slice(&[0x31, 0xc0]); // XOR EAX,EAX: the read must restore it.
    absolute(&mut code, 0xa1, PRAMIN_BASE + 0x40); // MOV EAX,[PRAMIN]
    absolute(&mut code, 0xa3, OUTPUT);
    code.push(0xf4);
    let mut machine = load(&code);
    let mapped_before = machine.memory.mapped_bytes();
    assert!(matches!(machine.run(32), StopReason::Halted));
    assert_eq!(machine.memory.read32(OUTPUT), Ok(0x1234_abcd));
    assert_eq!(machine.memory.read32(PRAMIN_BASE + 0x40), Ok(0x1234_abcd));
    assert_eq!(machine.memory.mapped_bytes(), mapped_before);
    assert!(machine.gpu_methods.is_empty());
    assert_eq!(machine.memory.nv2a().unwrap().scanout_start(), 0);
    assert_eq!(machine.memory.read32(reg::PCRTC_INTR), Ok(0));
}

#[test]
fn guest_cached_ram_update_and_user_put_submit_a_real_object_binding() {
    let mut code = Vec::new();
    // The original RAM word is deliberately an unknown handle. Only the
    // guest's cached-alias write makes the DMA lookup succeed.
    mov32(&mut code, CACHED_PUSH + 4, HANDLE);
    configure_and_submit(&mut code, 8);
    mov32(&mut code, OUTPUT, MARKER);
    code.push(0xf4);
    let mut machine = load(&code);
    install_dma_resources(&mut machine, &[0x40000, 0x97]);
    assert!(matches!(machine.run(32), StopReason::Halted));
    assert_eq!(machine.memory.read_physical32(PUSH + 4), Ok(HANDLE));
    assert_eq!(machine.memory.read32(OUTPUT), Ok(MARKER));
    assert_eq!(machine.memory.read32(reg::DMA_PUT), Ok(8));
    assert_eq!(machine.memory.read32(reg::DMA_GET), Ok(8));
    assert_eq!(machine.gpu_methods.get(&0), Some(&1));
    assert_eq!(machine.gpu_methods.len(), 1);
    assert_eq!(machine.memory.nv2a().unwrap().scanout_start(), 0);
}

#[test]
fn incomplete_guest_clear_or_unsupported_draw_blocks_following_cpu_work_and_retries() {
    let expected = |reason: StopReason, method| match (reason, method) {
        (StopReason::Pgraph(PgraphError::MissingState("surface format")), 0x1d94) => true,
        (StopReason::Pgraph(PgraphError::UnsupportedMethod { method: actual }), method) => {
            actual == method
        }
        _ => false,
    };
    for method in [0x1d94_u16, 0x17fc] {
        let mut code = Vec::new();
        mov32(&mut code, CACHED_PUSH + 8, 0x40000 | u32::from(method));
        configure_and_submit(&mut code, 16);
        let marker_pc = common::ENTRY + code.len() as u32;
        mov32(&mut code, OUTPUT, MARKER);
        code.push(0xf4);
        let mut machine = load(&code);
        // If GPU DMA reads a stale copy instead of the CPU's actual RAM, the
        // zero header will not produce this clear/draw method at all.
        install_dma_resources(&mut machine, &[0x40000, HANDLE, 0, 0xf0]);
        assert!(expected(machine.run(32), method));
        assert_eq!(machine.kernel.cpu.eip, marker_pc);
        assert_eq!(machine.memory.read32(OUTPUT), Ok(0));
        assert_eq!(
            machine.memory.read_physical32(PUSH + 8),
            Ok(0x40000 | u32::from(method))
        );
        assert_eq!(machine.memory.read32(reg::DMA_GET), Ok(16));
        assert_eq!(machine.gpu_methods.get(&0), Some(&1));
        assert!(!machine.gpu_methods.contains_key(&method));
        let stopped_steps = machine.steps;
        for _ in 0..2 {
            assert!(expected(machine.step().unwrap_err(), method));
            assert_eq!(machine.steps, stopped_steps);
            assert_eq!(machine.kernel.cpu.eip, marker_pc);
            assert_eq!(machine.memory.read32(OUTPUT), Ok(0));
        }
        // Captured commands have not fabricated a present or VBlank event.
        assert_eq!(machine.memory.nv2a().unwrap().scanout_start(), 0);
        assert_eq!(machine.memory.read32(reg::PCRTC_INTR), Ok(0));
    }
}

#[test]
fn guest_submits_clear_and_reads_modified_shared_ram_without_a_fake_present() {
    const SURFACE: u32 = 0x3000;
    const SURFACE_HANDLE: u32 = 0xb003;
    const ORIGINAL: u32 = 0x1234_5678;
    const COLOR: u32 = 0x89ab_cdef;
    const PITCH: u32 = 24; // Four pixels and eight bytes of untouched padding.
    let mut words = vec![0x40000, HANDLE];
    for (method, parameter) in [
        (method::DMA_COLOR, SURFACE_HANDLE),
        (method::CLIP_HORIZONTAL, 4 << 16),
        (method::CLIP_VERTICAL, 3 << 16),
        (method::SURFACE_FORMAT, 0x108), // Pitched A8R8G8B8, no AA.
        (method::SURFACE_PITCH, PITCH),
        (method::CLEAR_RECT_HORIZONTAL, (2 << 16) | 1),
        (method::CLEAR_RECT_VERTICAL, (2 << 16) | 1),
    ] {
        words.extend_from_slice(&[0x40000 | u32::from(method), parameter]);
    }
    words.push(0x40000 | u32::from(method::COLOR_CLEAR_VALUE));
    let color_parameter = CACHED_PUSH + words.len() as u32 * 4;
    words.push(0); // Guest x86 replaces this value before submitting PFIFO.
    words.extend_from_slice(&[0x40000 | u32::from(method::CLEAR_SURFACE), 0xf0]);
    let mut code = Vec::new();
    mov32(&mut code, color_parameter, COLOR);
    configure_and_submit(&mut code, words.len() as u32 * 4);
    absolute(&mut code, 0xa1, 0x80000000 + SURFACE + PITCH + 4);
    absolute(&mut code, 0xa3, OUTPUT);
    mov32(&mut code, OUTPUT + 4, MARKER);
    code.push(0xf4);
    let mut machine = load(&code);
    install_dma_resources(&mut machine, &words);
    for (address, value) in [
        (PRAMIN_BASE + 0x10018, SURFACE_HANDLE),
        (PRAMIN_BASE + 0x1001c, 0x8000_0040),
        (PRAMIN_BASE + 0x400, 0xb003),
        (PRAMIN_BASE + 0x404, 4095),
        (PRAMIN_BASE + 0x408, SURFACE | 3),
    ] {
        machine.memory.write32(address, value).unwrap();
    }
    machine.memory.map_zeroed(SURFACE, 4096).unwrap();
    for at in (SURFACE..SURFACE + 3 * PITCH).step_by(4) {
        machine.memory.write32(at, ORIGINAL).unwrap();
    }
    assert!(matches!(machine.run(64), StopReason::Halted));
    for y in 0..3 {
        for x in 0..6 {
            let expected = if y >= 1 && (1..=2).contains(&x) {
                COLOR
            } else {
                ORIGINAL
            };
            assert_eq!(
                machine.memory.read_physical32(SURFACE + y * PITCH + x * 4),
                Ok(expected)
            );
        }
    }
    assert_eq!(machine.memory.read32(OUTPUT), Ok(COLOR));
    assert_eq!(machine.memory.read32(OUTPUT + 4), Ok(MARKER));
    assert_eq!(machine.gpu_clears, 1);
    assert_eq!(machine.gpu_color_clear_pixels, 4);
    assert_eq!(machine.gpu_zeta_clear_pixels, 0);
    assert_eq!(machine.gpu_methods.get(&method::CLEAR_SURFACE), Some(&1));
    assert_eq!(machine.memory.nv2a().unwrap().scanout_start(), 0);
    assert_eq!(machine.memory.read32(reg::PCRTC_INTR), Ok(0));
}

#[test]
fn pfifo_fault_preserves_prior_commands_and_blocks_cpu_on_repeated_run() {
    let mut code = Vec::new();
    configure_and_submit(&mut code, 16);
    let marker_pc = common::ENTRY + code.len() as u32;
    mov32(&mut code, OUTPUT, MARKER);
    code.push(0xf4);
    let mut machine = load(&code);
    // First bind is valid; the second handle is absent from RAMHT.
    install_dma_resources(&mut machine, &[0x40000, HANDLE, 0x40000, 0xdead]);
    for attempt in 0..3 {
        assert!(matches!(
            machine.run(32),
            StopReason::Gpu(GpuError::UnknownHandle {
                channel: 0,
                handle: 0xdead
            })
        ));
        assert_eq!(machine.kernel.cpu.eip, marker_pc);
        assert_eq!(machine.memory.read32(OUTPUT), Ok(0));
        assert_eq!(machine.gpu_methods.get(&0), Some(&1));
        assert_eq!(machine.memory.read32(reg::DMA_GET), Ok(12));
        assert_eq!(machine.steps, 9, "retry {attempt} executed CPU work");
    }
}

#[test]
fn narrow_guest_mmio_writes_stop_as_device_errors_without_partial_effects() {
    let mut byte_write = vec![0xc6, 0x05];
    byte_write.extend_from_slice(&PRAMIN_BASE.to_le_bytes());
    byte_write.push(0);
    let mut word_write = vec![0x66, 0xc7, 0x05];
    word_write.extend_from_slice(&PRAMIN_BASE.to_le_bytes());
    word_write.extend_from_slice(&0_u16.to_le_bytes());
    for mut code in [byte_write, word_write] {
        mov32(&mut code, OUTPUT, MARKER);
        code.push(0xf4);
        let mut machine = load(&code);
        machine.memory.write32(PRAMIN_BASE, 0x12345678).unwrap();
        assert!(matches!(
            machine.run(32),
            StopReason::Cpu(CpuError::Memory {
                source: MemoryError::Device {
                    address: PRAMIN_BASE,
                    ..
                },
                ..
            })
        ));
        assert_eq!(machine.kernel.cpu.eip, common::ENTRY);
        assert_eq!(machine.steps, 0);
        assert_eq!(machine.memory.read32(PRAMIN_BASE), Ok(0x12345678));
        assert_eq!(machine.memory.read32(OUTPUT), Ok(0));
    }
}

#[test]
fn unknown_guest_gpu_register_does_not_become_a_successful_ram_write() {
    let unknown = 0xfd40_0000;
    let mut code = Vec::new();
    mov32(&mut code, unknown, 0);
    mov32(&mut code, OUTPUT, MARKER);
    code.push(0xf4);
    let mut machine = load(&code);
    let mapped_before = machine.memory.mapped_bytes();
    assert!(matches!(
        machine.run(32),
        StopReason::Cpu(CpuError::Memory { source: MemoryError::Device { address, .. }, .. }) if address == unknown
    ));
    assert_eq!(machine.kernel.cpu.eip, common::ENTRY);
    assert_eq!(machine.memory.read32(OUTPUT), Ok(0));
    assert_eq!(machine.memory.mapped_bytes(), mapped_before);
}

#[test]
fn stalled_fifo_resumes_on_the_guest_flip_write_and_executes_once() {
    // Bind Kelvin, configure double buffering, flip to the displayed
    // buffer, wait for the display to advance, then set the clear color.
    let words = [
        0x40000, HANDLE, 0x40124, 1, 0x40128, 2, 0x4012c, 0, 0x40130, 0, 0x41d90, MARKER,
    ];
    let mut code = Vec::new();
    configure_and_submit(&mut code, words.len() as u32 * 4);
    code.extend_from_slice(&[0x90; 8]);
    mov32(&mut code, reg::PGRAPH_INCREMENT, 2);
    code.push(0xf4);
    let mut machine = load(&code);
    install_dma_resources(&mut machine, &words);
    machine.start_gpu_capture(10);
    assert!(matches!(machine.run(17), StopReason::BudgetExhausted));
    assert_eq!(machine.gpu_flips, 1);
    assert_eq!(machine.gpu_capture().unwrap().0.len(), 4);
    assert!(!machine.gpu_methods.contains_key(&0x130));
    assert_ne!(machine.memory.read32(0xfd40_186c), Ok(MARKER));

    // Quick Resume in a fresh machine must carry the queued clear and the
    // pending flip stall across the save, without replaying the first flip.
    let mut resumed = load(&code);
    resumed.load_state(&machine.save_state()).unwrap();
    assert_ne!(resumed.memory.read32(0xfd40_186c), Ok(MARKER));
    resumed.step().unwrap();
    machine.step().unwrap();
    assert_eq!(machine.gpu_capture().unwrap().0.len(), 6);
    assert_eq!(resumed.gpu_flips, 1);
    assert_eq!(resumed.memory.read32(0xfd40_186c), Ok(MARKER));
    let expected = machine.save_state();
    assert!(!expected.is_empty() && resumed.save_state() == expected);
    assert_eq!(machine.gpu_methods.get(&0x130), Some(&1));
    assert_eq!(machine.memory.read32(0xfd40_186c), Ok(MARKER));
    assert!(matches!(machine.run(1), StopReason::Halted));
}
