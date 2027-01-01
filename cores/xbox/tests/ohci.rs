// USB0's OHCI controller with nothing plugged in: OpenHCI 1.0a register
// semantics, the empty root hub and frames in virtual time.
use xbox::machine::Machine;
use xbox::memory::Memory;
use xbox::ohci::{self, MIE, OPERATIONAL, Ohci, RHSC, SF, SUSPEND, reg};

mod common;
use common::executable;

const BASE: u32 = ohci::MMIO_BASE;
const HCCA: u32 = 0x8000;

fn at(offset: u32) -> u32 {
    BASE + offset
}

fn controller() -> (Ohci, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x8000, 0x2000).unwrap();
    memory.enable_ohci();
    (Ohci::new(), memory)
}

#[test]
fn reset_values_and_an_empty_powered_root_hub() {
    let (device, _) = controller();
    assert_eq!(device.read32(at(reg::REVISION)), Ok(0x10));
    assert_eq!(device.read32(at(reg::FM_INTERVAL)), Ok(0x2edf));
    assert_eq!(device.read32(at(reg::LS_THRESHOLD)), Ok(0x628));
    assert_eq!(
        device.read32(at(reg::RH_DESCRIPTOR_A)),
        Ok(4 | (1 << 9) | (1 << 12) | (1 << 24))
    );
    for port in 0..4 {
        assert_eq!(device.read32(at(reg::RH_PORT_STATUS + 4 * port)), Ok(0x100));
    }
    assert!(device.read32(at(reg::RH_PORT_STATUS + 16)).is_err());
    assert_eq!(device.functional_state(), 0);
}

#[test]
fn software_reset_returns_registers_to_defaults_in_suspend() {
    let (mut device, _) = controller();
    device.write32(at(reg::HCCA), HCCA | 0xff).unwrap();
    device.write32(at(reg::FM_INTERVAL), 0x2778_2edf).unwrap();
    device.write32(at(reg::INTERRUPT_ENABLE), MIE | SF).unwrap();
    assert_eq!(device.read32(at(reg::HCCA)), Ok(HCCA));
    device.write32(at(reg::COMMAND_STATUS), 1).unwrap();
    assert_eq!(device.read32(at(reg::COMMAND_STATUS)), Ok(0));
    assert_eq!(device.functional_state(), SUSPEND);
    assert_eq!(device.read32(at(reg::HCCA)), Ok(0));
    assert_eq!(device.read32(at(reg::FM_INTERVAL)), Ok(0x2edf));
    assert_eq!(device.read32(at(reg::INTERRUPT_ENABLE)), Ok(0));
}

#[test]
fn interrupt_status_is_write_one_to_clear_and_the_line_needs_the_master_enable() {
    let (mut device, mut memory) = controller();
    device.write32(at(reg::HCCA), HCCA).unwrap();
    device.write32(at(reg::CONTROL), OPERATIONAL << 6).unwrap();
    let mut ram = memory_ram(&mut memory);
    device.advance(0, &mut ram).unwrap();
    assert_eq!(device.read32(at(reg::INTERRUPT_STATUS)), Ok(SF));
    assert!(!device.irq());
    device.write32(at(reg::INTERRUPT_ENABLE), SF).unwrap();
    assert!(!device.irq());
    device.write32(at(reg::INTERRUPT_ENABLE), MIE).unwrap();
    assert!(device.irq());
    device.write32(at(reg::INTERRUPT_DISABLE), MIE).unwrap();
    assert_eq!(device.read32(at(reg::INTERRUPT_ENABLE)), Ok(SF));
    device.write32(at(reg::INTERRUPT_STATUS), SF).unwrap();
    assert_eq!(device.read32(at(reg::INTERRUPT_STATUS)), Ok(0));
}

#[test]
fn port_commands_on_an_empty_port_report_a_connect_change() {
    let (mut device, _) = controller();
    // SetPortReset with nothing connected: ConnectStatusChange, RHSC.
    device.write32(at(reg::RH_PORT_STATUS), 1 << 4).unwrap();
    assert_eq!(
        device.read32(at(reg::RH_PORT_STATUS)),
        Ok(0x100 | (1 << 16))
    );
    assert_eq!(device.read32(at(reg::INTERRUPT_STATUS)), Ok(RHSC));
    device.write32(at(reg::RH_PORT_STATUS), 1 << 16).unwrap();
    assert_eq!(device.read32(at(reg::RH_PORT_STATUS)), Ok(0x100));
}

/// The test's RAM as the controller's DMA view.
struct TestRam<'a>(&'a mut Memory);

impl ohci::Ram for TestRam<'_> {
    fn read32(&mut self, address: u32) -> Result<u32, ohci::Error> {
        self.0
            .read32(address)
            .map_err(|_| ohci::Error::Ram { address })
    }
    fn write16(&mut self, address: u32, value: u16) -> Result<(), ohci::Error> {
        self.0
            .write16(address, value)
            .map_err(|_| ohci::Error::Ram { address })
    }
}

fn memory_ram(memory: &mut Memory) -> TestRam<'_> {
    TestRam(memory)
}

#[test]
fn operational_frames_follow_virtual_milliseconds_into_the_hcca() {
    let (mut device, mut memory) = controller();
    device.write32(at(reg::HCCA), HCCA).unwrap();
    device.write32(at(reg::CONTROL), OPERATIONAL << 6).unwrap();
    device.advance(5_000, &mut memory_ram(&mut memory)).unwrap();
    assert_eq!(device.frame_number(), 1);
    device
        .advance(14_999, &mut memory_ram(&mut memory))
        .unwrap();
    assert_eq!(device.frame_number(), 1);
    device
        .advance(35_000, &mut memory_ram(&mut memory))
        .unwrap();
    assert_eq!(device.frame_number(), 4);
    assert_eq!(memory.read16(HCCA + 0x80), Ok(4));
    assert_eq!(device.read32(at(reg::FM_NUMBER)), Ok(4));
    // Leaving the operational state stops the frames.
    device.write32(at(reg::CONTROL), SUSPEND << 6).unwrap();
    device
        .advance(100_000, &mut memory_ram(&mut memory))
        .unwrap();
    assert_eq!(device.frame_number(), 4);
}

#[test]
fn queued_transfer_descriptors_with_zero_max_packet_size_stop() {
    let (mut device, mut memory) = controller();
    let ed = 0x9000;
    // Control list: one ED with HeadP != TailP.
    memory.write32(ed, 0).unwrap();
    memory.write32(ed + 4, 0x9100).unwrap();
    memory.write32(ed + 8, 0x9040).unwrap();
    memory.write32(ed + 12, 0).unwrap();
    device.write32(at(reg::CONTROL_HEAD_ED), ed).unwrap();
    device.write32(at(reg::COMMAND_STATUS), 2).unwrap();
    device
        .write32(at(reg::CONTROL), (OPERATIONAL << 6) | (1 << 4))
        .unwrap();
    assert_eq!(
        device.advance(0, &mut memory_ram(&mut memory)),
        Err(ohci::Error::Transfer { ed })
    );
    // A skipped ED is passed over.
    memory.write32(ed, 1 << 14).unwrap();
    assert_eq!(device.advance(10_000, &mut memory_ram(&mut memory)), Ok(()));
}

#[test]
fn the_machine_maps_usb0_and_a_stall_moves_virtual_time() {
    let machine = Machine::load_xbe(&executable(&[0xc3], &[])).unwrap();
    assert_eq!(machine.memory.read32(at(reg::REVISION)), Ok(0x10));
    assert!(machine.memory.read8(at(reg::REVISION)).is_err());
    // push 1000; call [KeStallExecutionProcessor]; hlt
    let mut code = vec![0x68];
    code.extend_from_slice(&1000u32.to_le_bytes());
    code.extend_from_slice(&[0xff, 0x15]);
    code.extend_from_slice(&0x11080u32.to_le_bytes());
    code.push(0xf4);
    let mut machine = Machine::load_xbe(&executable(&code, &[151])).unwrap();
    machine.run(10);
    // 1 ms of stall is 733,333 instructions and 10,000 units of 100 ns.
    assert_eq!(machine.kernel.clocks().interrupt_100ns, 10_000);
}
