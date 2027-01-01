// I/O ports (IN/OUT and the MCPX GPIO block), the NV2A's PCI configuration
// through HalReadWritePCISpace, the AV capabilities Direct3D asks the encoder
// for, and the write-back cache flush it waits on.
use xbox::cpu::{Cpu, CpuError, EAX, ESP, StepOutcome};
use xbox::kernel::Kernel;
use xbox::memory::Memory;
use xbox::ports::{self, Ports};

#[test]
fn the_gpio_field_pin_follows_virtual_time_and_0x16_selects_widescreen() {
    let mut ports = Ports::new();
    ports.set_time(0);
    assert_eq!(ports.read(0x80c0, 1), Ok(0));
    ports.set_time(166_667);
    assert_eq!(ports.read(0x80c0, 1), Ok(0x20));
    ports.set_time(2 * 166_667);
    assert_eq!(ports.read(0x80c0, 1), Ok(0));
    ports.write(0x80d6, 1, 5).unwrap();
    assert!(ports.widescreen());
    assert_eq!(ports.read(0x80c1, 1), Ok(0));
    assert_eq!(
        ports.read(0x80da, 1),
        Err(ports::Error::Port {
            port: 0x80da,
            size: 1,
            write: false
        })
    );
    assert!(ports.write(0x80c0, 4, 0).is_err());
}

fn machine(code: &[u8]) -> (Cpu, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 0x4000).unwrap();
    memory.write_bytes(0x1000, code).unwrap();
    (Cpu::new(0x1000, 0x5000), memory)
}

#[test]
fn in_and_out_reach_the_port_space_and_unknown_ports_stop() {
    // mov dx, 0x80d6; mov al, 5; out dx, al; mov dx, 0x80c0; in al, dx; hlt
    let code = [
        0x66, 0xba, 0xd6, 0x80, 0xb0, 5, 0xee, 0x66, 0xba, 0xc0, 0x80, 0xec, 0xf4,
    ];
    let (mut cpu, mut memory) = machine(&code);
    cpu.regs[EAX] = 0xffff_ff00;
    while cpu.step(&mut memory).unwrap() != StepOutcome::Halted {}
    assert!(memory.ports().widescreen());
    assert_eq!(cpu.regs[EAX], 0xffff_ff00);
    // out 0x60, al (the PC keyboard port has no device here)
    let (mut cpu, mut memory) = machine(&[0xe6, 0x60]);
    let before = cpu;
    assert!(matches!(cpu.step(&mut memory), Err(CpuError::Port { .. })));
    assert_eq!(cpu, before);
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

fn call(kernel: &mut Kernel, memory: &mut Memory, ordinal: u32, arguments: &[u32]) -> u32 {
    let sp = kernel.cpu.regs[ESP] - (arguments.len() as u32 + 1) * 4;
    memory.write32(sp, 0x10400).unwrap();
    for (index, &value) in arguments.iter().enumerate() {
        memory.write32(sp + (index as u32 + 1) * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = sp;
    kernel.dispatch(ordinal, memory).unwrap();
    kernel.cpu.regs[EAX]
}

#[test]
fn the_nv2as_pci_configuration_is_its_pbus_mirror() {
    let (mut kernel, mut memory) = kernel();
    let buffer = 0x12000;
    call(&mut kernel, &mut memory, 46, &[1, 0, 0, buffer, 4, 0]);
    assert_eq!(memory.read32(buffer), Ok(0x02a0_10de));
    // Direct3D's read-modify-write of register 0x4c, byte 3.
    memory.write32(buffer, 0x1f00_0000).unwrap();
    call(&mut kernel, &mut memory, 46, &[1, 0, 0x4c, buffer, 4, 1]);
    assert_eq!(memory.read32(0xfd00_184c), Ok(0x1f00_0000));
    // A single byte, from inside a register.
    call(
        &mut kernel,
        &mut memory,
        46,
        &[1, 0, 0x0a, buffer + 8, 1, 0],
    );
    assert_eq!(memory.read8(buffer + 8), Ok(0x00));
    call(
        &mut kernel,
        &mut memory,
        46,
        &[1, 0, 0x0b, buffer + 8, 1, 0],
    );
    assert_eq!(memory.read8(buffer + 8), Ok(0x03));
}

#[test]
fn av_capabilities_combine_the_hdtv_pack_the_pal_standard_and_60_hz() {
    let (mut kernel, mut memory) = kernel();
    let result = 0x12000;
    call(&mut kernel, &mut memory, 2, &[0, 6, 0, result]);
    // AV_PACK_HDTV (4) | PAL-I (0x300) | 60 Hz.
    assert_eq!(memory.read32(result), Ok(0x0040_0304));
    // Without the 60 Hz choice a PAL console reports 50 Hz; HDTV modes need
    // the HDTV pack.
    kernel.settings_profile.video_flags = xbox::settings::VIDEO_720P;
    kernel.av_pack = 6;
    call(&mut kernel, &mut memory, 2, &[0, 6, 0, result]);
    assert_eq!(memory.read32(result), Ok(0x0080_0301));
}

#[test]
fn a_write_back_cache_flush_completes_at_once() {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    let wbc = 0xfd10_0410;
    assert_eq!(memory.read32(wbc), Ok(0x1100_0016));
    memory.write32(wbc, 0x1101_0016).unwrap();
    assert_eq!(memory.read32(wbc), Ok(0x1100_0016));
}
