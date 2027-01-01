// The NV2A registers Direct3D's initialisation reads and writes: the chip's
// identity, the BIOS-programmed memory controller and PLLs, PTIMER, the VGA
// byte ports, PGRAPH's RDI window, and the instance memory the kernel hands
// over.
use xbox::cpu::{Cpu, EAX, ESP};
use xbox::kernel::Kernel;
use xbox::memory::Memory;

const NV: u32 = 0xfd00_0000;

fn gpu() -> Memory {
    let mut memory = Memory::new();
    memory.enable_nv2a();
    memory
}

#[test]
fn identification_registers_are_constant_and_ignore_writes() {
    let mut memory = gpu();
    assert_eq!(memory.read32(NV), Ok(0x02a0_00a1));
    assert_eq!(memory.read32(NV + 0x1800), Ok(0x02a0_10de));
    assert_eq!(memory.read32(NV + 0x1808), Ok(0x0300_00a1));
    assert_eq!(memory.read32(NV + 0x10_020c), Ok(64 << 20));
    memory.write32(NV + 0x1800, 0).unwrap();
    assert_eq!(memory.read32(NV + 0x1800), Ok(0x02a0_10de));
}

#[test]
fn the_bios_programmed_memory_controller_and_plls_read_back() {
    let mut memory = gpu();
    assert_eq!(memory.read32(NV + 0x10_0200), Ok(0x0307_0103));
    assert_eq!(memory.read32(NV + 0x10_0204), Ok(0x1144_8000));
    assert_eq!(memory.read32(NV + 0x68_0500), Ok(0x0001_1c01));
    // Direct3D reads the PLL fields a byte at a time.
    assert_eq!(memory.read8(NV + 0x68_0501), Ok(0x1c));
    assert_eq!(memory.read8(NV + 0x68_0502), Ok(0x01));
    memory.write32(NV + 0x10_0200, 0x1234_5678).unwrap();
    assert_eq!(memory.read32(NV + 0x10_0200), Ok(0x1234_5678));
    // PCI command: the low half is writable, the status half is not.
    memory.write32(NV + 0x1804, 0xffff_ffff).unwrap();
    assert_eq!(memory.read32(NV + 0x1804), Ok(0x02b0_0547));
}

#[test]
fn ptimer_counts_nanoseconds_of_virtual_time_and_can_be_set() {
    let mut memory = gpu();
    memory.nv2a_mut().unwrap().set_time(12_345);
    assert_eq!(memory.read32(NV + 0x9400), Ok(1_234_500 & !0x1f));
    assert_eq!(memory.read32(NV + 0x9410), Ok(0));
    memory.write32(NV + 0x9410, 2).unwrap();
    assert_eq!(memory.read32(NV + 0x9410), Ok(2));
    memory.nv2a_mut().unwrap().set_time(22_345);
    assert_eq!(memory.read32(NV + 0x9400), Ok(2_234_500 & !0x1f));
}

#[test]
fn interrupt_status_registers_clear_by_writing_ones() {
    let mut memory = gpu();
    memory.write32(NV + 0x40_0100, 0x10).unwrap();
    assert_eq!(memory.read32(NV + 0x40_0100), Ok(0));
    assert_eq!(memory.read32(NV + 0x40_0700), Ok(0)); // PGRAPH idle
}

#[test]
fn vga_crtc_and_dac_palette_byte_ports() {
    let mut memory = gpu();
    memory.write8(NV + 0x60_13d4, 0x1f).unwrap();
    memory.write8(NV + 0x60_13d5, 0x57).unwrap();
    memory.write8(NV + 0x60_13d4, 0x52).unwrap();
    memory.write8(NV + 0x60_13d5, 0x04).unwrap();
    memory.write8(NV + 0x60_13d4, 0x1f).unwrap();
    assert_eq!(memory.read8(NV + 0x60_13d5), Ok(0x57));
    assert_eq!(memory.read8(NV + 0x60_13d4), Ok(0x1f));
    // Palette: index, then R, G, B; the index steps to the next entry.
    memory.write8(NV + 0x68_13c8, 5).unwrap();
    for byte in [1, 2, 3, 4] {
        memory.write8(NV + 0x68_13c9, byte).unwrap();
    }
    assert_eq!(memory.read8(NV + 0x68_13c8), Ok(6));
    // Byte writes elsewhere are not register semantics this model knows.
    assert!(memory.write8(NV + 0x10_0200, 1).is_err());
}

#[test]
fn pgraph_rdi_steps_its_index_by_four() {
    let mut memory = gpu();
    memory.write32(NV + 0x40_0750, 0x0010_0000).unwrap();
    memory.write32(NV + 0x40_0754, 0xaa).unwrap();
    memory.write32(NV + 0x40_0754, 0xbb).unwrap();
    assert_eq!(memory.read32(NV + 0x40_0750), Ok(0x0010_0008));
    memory.write32(NV + 0x40_0750, 0x0010_0004).unwrap();
    assert_eq!(memory.read32(NV + 0x40_0754), Ok(0xbb));
}

#[test]
fn direct3d_claims_the_top_of_the_instance_memory() {
    let mut memory = Memory::new();
    memory.map_zeroed(0x10000, 0x8000).unwrap();
    memory.map_zeroed(0x03ff_0000, 0x10000).unwrap();
    let cpu = Cpu::new(0x10000, 0x03ff_fff0);
    let mut kernel = Kernel::new(&mut memory, cpu, 0x0400_0000, 0x03ff_0000).unwrap();
    let out = 0x12000;
    let sp = kernel.cpu.regs[ESP] - 12;
    for (index, value) in [0x10400, 0x5000, out].into_iter().enumerate() {
        memory.write32(sp + index as u32 * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = sp;
    kernel.dispatch(168, &mut memory).unwrap();
    // The region ends 64 KiB below the top of RAM; that distance is also
    // its offset in PRAMIN.
    assert_eq!(kernel.cpu.regs[EAX], 0x83ff_0000);
    assert_eq!(memory.read32(out), Ok(0x10000));
    assert_eq!(kernel.cpu.regs[ESP], sp + 12);
}
