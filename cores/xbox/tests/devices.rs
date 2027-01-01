// Device objects, interrupt objects, page locking and the memory XPP keeps
// in physical page 0: what the title's peripheral library sets up first.
use xbox::cpu::{Cpu, EAX, ESP};
use xbox::kernel::{Kernel, KernelError};
use xbox::machine::Machine;
use xbox::memory::Memory;

mod common;
use common::executable;

const STACK_TOP: u32 = 0x0400_0000;
const CODE: u32 = 0x10000;
const OUT: u32 = 0x12000;
const NAME: u32 = OUT + 0x10;
const DRIVER: u32 = OUT + 0x100;
const INTERRUPT: u32 = OUT + 0x200;

fn setup() -> (Kernel, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(CODE, 0x8000).unwrap();
    memory.map_zeroed(STACK_TOP - 0x10000, 0x10000).unwrap();
    let cpu = Cpu::new(CODE, STACK_TOP - 16);
    let kernel = Kernel::new(&mut memory, cpu, STACK_TOP, STACK_TOP - 0x10000).unwrap();
    (kernel, memory)
}

fn call(
    kernel: &mut Kernel,
    memory: &mut Memory,
    ordinal: u32,
    arguments: &[u32],
) -> Result<u32, KernelError> {
    let before = kernel.cpu.regs[ESP];
    let at = before - (arguments.len() as u32 + 1) * 4;
    memory.write32(at, CODE + 0x400).unwrap();
    for (n, &value) in arguments.iter().enumerate() {
        memory.write32(at + (n as u32 + 1) * 4, value).unwrap();
    }
    kernel.cpu.regs[ESP] = at;
    kernel.cpu.eip = 0x8000_0000 | ordinal;
    kernel.dispatch(ordinal, memory)?;
    assert_eq!(kernel.cpu.regs[ESP], before);
    Ok(kernel.cpu.regs[EAX])
}

fn name(memory: &mut Memory, text: &[u8]) {
    memory.write16(NAME, text.len() as u16).unwrap();
    memory.write16(NAME + 2, text.len() as u16).unwrap();
    memory.write32(NAME + 4, NAME + 8).unwrap();
    memory.write_bytes(NAME + 8, text).unwrap();
}

#[test]
fn a_memory_unit_device_object_is_initialised_and_its_name_is_unique() {
    let (mut kernel, mut memory) = setup();
    name(&mut memory, b"\\Device\\MU_0");
    let status = call(
        &mut kernel,
        &mut memory,
        65,
        &[DRIVER, 0x170, NAME, 0x3a, 0, OUT],
    );
    assert_eq!(status, Ok(0));
    let device = memory.read32(OUT).unwrap();
    assert_ne!(device, 0);
    assert_eq!(memory.read16(device), Ok(3));
    assert_eq!(memory.read16(device + 2), Ok(0x48 + 0x170));
    assert_eq!(memory.read32(device + 8), Ok(DRIVER));
    // A storage device: no self mount, a signalled synchronization event as lock.
    assert_eq!(memory.read32(device + 0x0c), Ok(0));
    assert_eq!(memory.read32(device + 0x14), Ok(0x80 | 0x40));
    assert_eq!(memory.read32(device + 0x18), Ok(device + 0x48));
    assert_eq!(memory.read32(device + 0x48), Ok(device));
    assert_eq!(
        (memory.read8(device + 0x1c), memory.read8(device + 0x1e)),
        (Ok(0x3a), Ok(1))
    );
    assert_eq!(memory.read32(device + 0x2c), Ok(device + 0x2c));
    assert_eq!(
        (memory.read8(device + 0x34), memory.read32(device + 0x38)),
        (Ok(1), Ok(1))
    );
    assert_eq!(memory.read32(device + 0x3c), Ok(device + 0x3c));
    name(&mut memory, b"\\device\\mu_0");
    assert_eq!(
        call(
            &mut kernel,
            &mut memory,
            65,
            &[DRIVER, 0, NAME, 0x3a, 0, OUT]
        ),
        Ok(0xc000_0035)
    );
    assert_eq!(memory.read32(OUT), Ok(0));
    // Another kind of device mounts on itself and has no lock event.
    assert_eq!(
        call(&mut kernel, &mut memory, 65, &[DRIVER, 0, 0, 0x22, 1, OUT]),
        Ok(0)
    );
    let other = memory.read32(OUT).unwrap();
    assert_eq!(memory.read32(other + 0x0c), Ok(other));
    assert_eq!(memory.read32(other + 0x14), Ok(0x80 | 0x08));
    assert_eq!(memory.read32(other + 0x18), Ok(0));
}

#[test]
fn interrupt_vectors_objects_connect_once_per_level() {
    let (mut kernel, mut memory) = setup();
    assert_eq!(call(&mut kernel, &mut memory, 44, &[1, OUT]), Ok(0x31));
    assert_eq!(memory.read8(OUT), Ok(26));
    assert_eq!(call(&mut kernel, &mut memory, 44, &[27, OUT]), Ok(0));
    let init = [INTERRUPT, 0x11223344, 0x55667788, 0x31, 26, 1, 0];
    call(&mut kernel, &mut memory, 109, &init).unwrap();
    assert_eq!(memory.read32(INTERRUPT), Ok(0x11223344));
    assert_eq!(memory.read32(INTERRUPT + 8), Ok(1));
    assert_eq!(memory.read32(INTERRUPT + 0x0c), Ok(26));
    assert_eq!(call(&mut kernel, &mut memory, 98, &[INTERRUPT]), Ok(1));
    assert_eq!(memory.read8(INTERRUPT + 0x10), Ok(1));
    assert_eq!(kernel.interrupt_object(1), Some(INTERRUPT));
    assert_eq!(call(&mut kernel, &mut memory, 98, &[INTERRUPT]), Ok(0));
    assert_eq!(call(&mut kernel, &mut memory, 100, &[INTERRUPT]), Ok(1));
    assert_eq!(kernel.interrupt_object(1), None);
    assert!(
        call(
            &mut kernel,
            &mut memory,
            109,
            &[INTERRUPT, 0, 0, 0x20, 0, 0, 0]
        )
        .is_err()
    );
}

#[test]
fn locking_buffer_pages_needs_real_memory() {
    let (mut kernel, mut memory) = setup();
    assert_eq!(
        call(&mut kernel, &mut memory, 175, &[CODE + 0x10, 0x3000, 0]).map(|_| ()),
        Ok(())
    );
    assert!(call(&mut kernel, &mut memory, 175, &[0x0100_0000, 0x1000, 0]).is_err());
}

#[test]
fn physical_page_0_is_ram_for_the_titles_libraries() {
    let machine = Machine::load_xbe(&executable(&[0xc3], &[])).unwrap();
    assert_eq!(machine.memory.read32(0x8000_0020), Ok(0));
    assert_eq!(machine.memory.physical_address(0x8000_0ffc), Ok(0xffc));
}
