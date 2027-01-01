// The display side of the NV2A: the 3D flip counters and FLIP_STALL, methods
// PGRAPH traps to the CPU, the clear values it mirrors in registers, VBlank
// in virtual time reaching the title's service routine, and the display mode
// the kernel sets.
mod common;

use xbox::cpu::{Cpu, EAX, ESP};
use xbox::kernel::{DisplayMode, Kernel};
use xbox::machine::{Machine, StopReason};
use xbox::memory::Memory;
use xbox::nv2a::{self, Method, ObjectBinding, reg};
use xbox::pgraph::{Effect, Error, Pgraph};

const KELVIN: u32 = 0x300;
const SURFACES: u32 = 0x320;

fn command(class: u16, instance: u32, method: u16, parameter: u32) -> Method {
    Method {
        channel: 0,
        subchannel: 0,
        method,
        parameter,
        object: Some(ObjectBinding {
            handle: 0x1000 + instance,
            instance,
            class,
            context: [u32::from(class), 0, 0, 0],
        }),
        resolved_parameter: None,
    }
}

fn bound(class: u16, instance: u32) -> (Pgraph, Memory) {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    let mut graph = Pgraph::new();
    let mut set = command(class, instance, 0, 0x1000 + instance);
    set.resolved_parameter = Some(instance);
    assert_eq!(graph.execute(&set, &mut memory), Ok(Effect::ObjectBound));
    (graph, memory)
}

#[test]
fn flip_stall_holds_the_engine_until_the_display_takes_a_frame() {
    let (mut graph, mut memory) = bound(0x97, KELVIN);
    let mut send = |memory: &mut Memory, method, parameter| {
        graph.execute(&command(0x97, KELVIN, method, parameter), memory)
    };
    // SET_FLIP_READ 0, SET_FLIP_WRITE 1, SET_FLIP_MODULO 2: double buffering.
    for (method, parameter) in [(0x0120, 0), (0x0124, 1), (0x0128, 2)] {
        assert_eq!(
            send(&mut memory, method, parameter),
            Ok(Effect::StateChanged)
        );
    }
    assert_eq!(memory.read32(reg::PGRAPH_SURFACE), Ok(0x2010_0000));
    assert_eq!(send(&mut memory, 0x0130, 0), Ok(Effect::NoOperation));
    // The frame is drawn: write moves to buffer 0, which is still shown.
    assert_eq!(
        send(&mut memory, 0x012c, 0),
        Ok(Effect::Flipped { write: 0 })
    );
    assert_eq!(send(&mut memory, 0x0130, 0), Ok(Effect::Stalled));
    // The VBlank handler shows the frame: PGRAPH_INCREMENT READ_3D.
    memory.write32(reg::PGRAPH_INCREMENT, 2).unwrap();
    assert_eq!(memory.read32(reg::PGRAPH_INCREMENT), Ok(0));
    assert_eq!(memory.nv2a().unwrap().flip_counters(), (1, 0, 2));
    assert_eq!(send(&mut memory, 0x0130, 0), Ok(Effect::NoOperation));
    // The blit engine's flip has no user yet; no modulo is no flip.
    assert!(memory.write32(reg::PGRAPH_INCREMENT, 1).is_err());
    send(&mut memory, 0x0128, 0).unwrap();
    assert_eq!(
        send(&mut memory, 0x012c, 0),
        Err(Error::Device(nv2a::Error::FlipModulo))
    );
}

#[test]
fn a_nonzero_no_operation_is_trapped_to_the_cpu_until_acknowledged() {
    let (mut graph, mut memory) = bound(0x97, KELVIN);
    assert_eq!(
        graph.execute(&command(0x97, KELVIN, 0x0100, 0), &mut memory),
        Ok(Effect::NoOperation)
    );
    assert_eq!(
        graph.execute(&command(0x97, KELVIN, 0x0100, 9), &mut memory),
        Ok(Effect::Trapped { parameter: 9 })
    );
    let (mut blit, mut blit_memory) = bound(0x62, SURFACES);
    assert_eq!(
        blit.execute(&command(0x62, SURFACES, 0x0100, 1), &mut blit_memory),
        Ok(Effect::Trapped { parameter: 1 })
    );
    // The machine reports the trap: ERROR with the method and its data.
    let gpu = memory.nv2a_mut().unwrap();
    gpu.trap_method(0, 3, 0x0100, 9);
    assert!(gpu.pgraph_trapped());
    assert_eq!(memory.read32(0xfd40_0704), Ok(0x0003_0100));
    assert_eq!(memory.read32(0xfd40_0708), Ok(9));
    assert_eq!(memory.read32(0xfd40_0108), Ok(1));
    assert_eq!(memory.read32(0xfd40_0100), Ok(nv2a::PGRAPH_INTR_ERROR));
    // PMC_INTR shows PGRAPH (bit 12) once its interrupt is enabled.
    assert_eq!(memory.read32(reg::PMC_INTR), Ok(0));
    memory
        .write32(0xfd40_0140, nv2a::PGRAPH_INTR_ERROR)
        .unwrap();
    assert_eq!(memory.read32(reg::PMC_INTR), Ok(1 << 12));
    memory
        .write32(0xfd40_0100, nv2a::PGRAPH_INTR_ERROR)
        .unwrap();
    assert!(!memory.nv2a().unwrap().pgraph_trapped());
    assert_eq!(memory.read32(reg::PMC_INTR), Ok(0));
}

#[test]
fn clear_values_are_mirrored_in_pgraph_registers() {
    let (mut graph, mut memory) = bound(0x97, KELVIN);
    graph
        .execute(&command(0x97, KELVIN, 0x1d90, 0x0040_0000), &mut memory)
        .unwrap();
    graph
        .execute(&command(0x97, KELVIN, 0x1d8c, 0x0060_0800), &mut memory)
        .unwrap();
    assert_eq!(memory.read32(0xfd40_186c), Ok(0x0040_0000));
    assert_eq!(memory.read32(0xfd40_1a88), Ok(0x0060_0800));
}

#[test]
fn refreshes_follow_virtual_time_at_60_hz() {
    assert_eq!(nv2a::refreshes(166_666), 0);
    assert_eq!(nv2a::refreshes(166_667), 1);
    assert_eq!(nv2a::refresh_time(1), 166_667);
    assert_eq!(nv2a::refresh_time(3), 500_000);
    assert_eq!(nv2a::refreshes(10_000_000), 60);
}

const COUNT: u32 = 0x2000;
const INTERRUPT: u32 = 0x2100;
const INTERVAL: u32 = 0x2200;
const ISR: u32 = common::ENTRY + 0x90;

fn push(code: &mut Vec<u8>, value: u32) {
    if value < 0x80 {
        code.extend_from_slice(&[0x6a, value as u8]);
    } else {
        code.push(0x68);
        code.extend_from_slice(&value.to_le_bytes());
    }
}

fn call_import(code: &mut Vec<u8>, index: u32) {
    code.extend_from_slice(&[0xff, 0x15]);
    code.extend_from_slice(&(common::ENTRY + 0x80 + index * 4).to_le_bytes());
}

fn mov32(code: &mut Vec<u8>, address: u32, value: u32) {
    code.extend_from_slice(&[0xc7, 0x05]);
    code.extend_from_slice(&address.to_le_bytes());
    code.extend_from_slice(&value.to_le_bytes());
}

#[test]
fn vblank_runs_the_connected_service_routine_while_the_thread_sleeps() {
    let mut code = Vec::new();
    // KeInitializeInterrupt(Interrupt, ISR, Context, Vector 0x33, Irql 24,
    // LevelSensitive, not shared); KeConnectInterrupt(Interrupt).
    for value in [0, 0, 24, 0x33, 0x55, ISR, INTERRUPT] {
        push(&mut code, value);
    }
    call_import(&mut code, 0);
    push(&mut code, INTERRUPT);
    call_import(&mut code, 1);
    // PCRTC's VBlank interrupt and the NV2A's hardware interrupt enable.
    mov32(&mut code, reg::PCRTC_INTR_ENABLE, 1);
    mov32(&mut code, reg::PMC_INTR_ENABLE, 1);
    // KeDelayExecutionThread(KernelMode, FALSE, 20 ms); mov eax,[COUNT]; hlt.
    for value in [INTERVAL, 0, 0] {
        push(&mut code, value);
    }
    call_import(&mut code, 2);
    code.push(0xa1);
    code.extend_from_slice(&COUNT.to_le_bytes());
    code.push(0xf4);
    assert!(code.len() <= 0x80);
    // Zeros end the thunk table (three imports at 0x80).
    code.resize(0x90, 0);
    // ISR: inc dword [COUNT]; acknowledge PCRTC; mov al,1; ret 8.
    code.extend_from_slice(&[0xff, 0x05]);
    code.extend_from_slice(&COUNT.to_le_bytes());
    mov32(&mut code, reg::PCRTC_INTR, 1);
    code.extend_from_slice(&[0xb0, 0x01, 0xc2, 0x08, 0x00]);
    let mut machine = Machine::load_xbe(&common::executable(&code, &[109, 98, 99])).unwrap();
    machine.memory.map_zeroed(COUNT, 0x1000).unwrap();
    let interval = -200_000i64;
    machine.memory.write32(INTERVAL, interval as u32).unwrap();
    machine
        .memory
        .write32(INTERVAL + 4, (interval >> 32) as u32)
        .unwrap();
    assert!(matches!(machine.run(200), StopReason::Halted));
    // One refresh began in the 20 ms, and its routine ran once, with the
    // thread's context intact afterwards.
    assert_eq!(machine.refreshes, 1);
    assert_eq!(machine.interrupts.get(&3), Some(&1));
    assert_eq!(machine.kernel.cpu.regs[EAX], 1);
    assert_eq!(machine.memory.read32(INTERRUPT + 0x14), Ok(1));
    assert_eq!(machine.memory.read32(reg::PCRTC_INTR), Ok(0));
}

fn kernel() -> (Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x10000, 0x8000).unwrap();
    memory.map_zeroed(0x0300_0000, 0x10000).unwrap();
    memory.enable_nv2a();
    let cpu = Cpu::new(0x10000, 0x0300_fff0);
    let kernel = Kernel::new(&mut memory, cpu, 0x0301_0000, 0x0300_0000).unwrap();
    (kernel, memory)
}

fn call(
    kernel: &mut Kernel,
    memory: &mut Memory,
    ordinal: u32,
    arguments: &[u32],
) -> Result<u32, String> {
    let sp = kernel.cpu.regs[ESP] - (arguments.len() as u32 + 1) * 4;
    memory.write32(sp, 0x10400).unwrap();
    for (index, &value) in arguments.iter().enumerate() {
        memory.write32(sp + (index as u32 + 1) * 4, value).unwrap();
    }
    let before = kernel.cpu.regs[ESP];
    kernel.cpu.regs[ESP] = sp;
    match kernel.dispatch(ordinal, memory) {
        Ok(_) => Ok(kernel.cpu.regs[EAX]),
        Err(error) => {
            kernel.cpu.regs[ESP] = before;
            Err(error.to_string())
        }
    }
}

#[test]
fn av_set_display_mode_sets_the_scanout_in_one_step() {
    let (mut kernel, mut memory) = kernel();
    // AV_MODE_720x480_TO_PAL_60_YPrPb, LIN_A8R8G8B8, pitch 3072.
    let mode = 0x0802_021a;
    assert_eq!(
        call(
            &mut kernel,
            &mut memory,
            3,
            &[nv2a::MMIO_BASE, 0, mode, 0x12, 0xc00, 0x0159_8000]
        ),
        Ok(0)
    );
    assert_eq!(
        kernel.display,
        Some(DisplayMode {
            mode,
            width: 720,
            height: 480,
            format: 0x12,
            bytes_per_pixel: 4,
            pitch: 0xc00,
            frame_buffer: 0x0159_8000,
        })
    );
    assert_eq!(memory.read32(reg::PCRTC_START), Ok(0x0159_8000));
    // Timing sets, formats and pitches it does not know stop the run.
    for (mode, format, pitch) in [
        (0x8807_0701, 0x12, 0xc00),
        (mode, 0x99, 0xc00),
        (mode, 0x12, 0x800),
    ] {
        assert!(
            call(
                &mut kernel,
                &mut memory,
                3,
                &[nv2a::MMIO_BASE, 0, mode, format, pitch, 0]
            )
            .is_err()
        );
    }
    // AvGetSavedDataAddress: no boot animation left a frame buffer.
    assert_eq!(call(&mut kernel, &mut memory, 1, &[]), Ok(0));
}

#[test]
fn the_guessed_field_is_the_inverted_encoder_field_pin() {
    let (mut kernel, mut memory) = kernel();
    let result = 0x12000;
    for (time, field) in [(0, 1), (166_667, 0), (333_334, 1)] {
        memory.ports_mut().set_time(time);
        // AvSendTVEncoderOption(Base, AV_OPTION_GUESS_FIELD, 0, Result).
        call(
            &mut kernel,
            &mut memory,
            2,
            &[nv2a::MMIO_BASE, 15, 0, result],
        )
        .unwrap();
        assert_eq!(memory.read32(result), Ok(field));
    }
}
