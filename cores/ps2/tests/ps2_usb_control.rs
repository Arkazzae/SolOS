//! Board control profile: primary drivers write0/1 to1680 and separately
//! control DPCR2.OHCI. Our clock/IRQ gating and preserved phase are explicit
//! functional policies; undocumented physical readback remains unsupported.
use ps2::{
    Memory,
    iop::Bus,
    ohci::{BASE, IOP_HZ, IRQ},
};

const ENABLE: u32 = BASE + 0x80;
const DPCR2: u32 = 0x1f80_1570;
const DMA_GATE: u32 = 1 << 27;
const I_STAT: u32 = 0x1f80_1070;
const FRAME: u64 = IOP_HZ / 1000 * 8;
const HCCA: u32 = 0x20000;
const ED: u32 = 0x20400;
const TD: u32 = 0x20500;
const TAIL: u32 = 0x20510;
const BUFFER: u32 = 0x21000;

fn write(m: &mut Memory, offset: u32, value: u32) {
    Bus::write32(m, BASE + offset, value).unwrap();
}
fn read(m: &mut Memory, offset: u32) -> u32 {
    Bus::read32(m, BASE + offset).unwrap()
}
fn ram(m: &Memory, address: u32) -> u32 {
    m.read_u32(0x1c00_0000 | address).unwrap()
}
fn code(m: &mut Memory, address: u32, words: &[u32]) {
    for (i, value) in words.iter().enumerate() {
        m.write_u32(0x1c00_0000 | (address + i as u32 * 4), *value)
            .unwrap();
    }
}
fn advance(m: &mut Memory, cycles: u64) {
    m.advance(cycles);
    assert_eq!(m.device_error, None);
}
fn dma(m: &mut Memory, enabled: bool) {
    let old = Bus::read32(m, DPCR2).unwrap();
    Bus::write32(
        m,
        DPCR2,
        if enabled {
            old | DMA_GATE
        } else {
            old & !DMA_GATE
        },
    )
    .unwrap();
}
fn registers(m: &mut Memory) -> Vec<u32> {
    (0..=0x58).step_by(4).map(|o| read(m, o)).collect()
}
fn configured(with_td: bool, dma_enabled: bool) -> Memory {
    let mut m = Memory::new();
    dma(&mut m, dma_enabled);
    if with_td {
        code(&mut m, ED, &[7 | (8 << 16), TAIL, TD, 0]);
        code(&mut m, TD, &[0xf008_0000, BUFFER, TAIL, BUFFER + 7]);
        code(&mut m, BUFFER, &[0x1122_3344, 0x5566_7788]);
        write(&mut m, 0x20, ED);
        write(&mut m, 8, 2);
    }
    write(&mut m, 0x18, HCCA);
    write(&mut m, 0x10, 0x8000_0006); // MIE, SF and WDH
    write(&mut m, 4, if with_td { 0x90 } else { 0x80 });
    Bus::write32(&mut m, 0x1f80_1074, IRQ).unwrap();
    Bus::write32(&mut m, 0x1f80_1078, 1).unwrap();
    m
}

#[test]
fn cold_gate_known_values_and_unknown_readback_are_real_bus_operations() {
    let mut m = configured(false, true);
    assert!(!m.usb_enabled());
    advance(&mut m, FRAME * 3);
    assert_eq!(read(&mut m, 0x3c), 0);
    assert_eq!(ram(&m, HCCA + 0x80), 0);
    assert!(!Bus::irq_pending(&m));
    assert!(Bus::read32(&mut m, ENABLE).is_err());
    assert!(Bus::read16(&mut m, ENABLE).is_err());
    assert!(!m.usb_enabled());
    assert!(Bus::write32(&mut m, ENABLE, 2).is_err());
    assert!(!m.usb_enabled());
    Bus::write16(&mut m, ENABLE, 1).unwrap(); // Linux intrelay uses16-bit write
    assert!(m.usb_enabled());
    assert!(Bus::write32(&mut m, ENABLE, 3).is_err());
    assert!(m.usb_enabled()); // rejected unknown bit did not clear/change latch
    assert!(Bus::write8(&mut m, ENABLE + 1, 1).is_err());
    assert!(m.usb_enabled());
    advance(&mut m, FRAME - 1);
    assert_eq!(read(&mut m, 0x3c), 0);
    advance(&mut m, 1);
    assert_eq!(read(&mut m, 0x3c), 1);
    assert_eq!(ram(&m, HCCA + 0x80), 1);
    assert!(Bus::irq_pending(&m));
    Bus::write32(&mut m, ENABLE, 0).unwrap();
    assert!(!m.usb_enabled());
    // Disabling the device never silently acknowledges an INTC latch.
    assert_eq!(Bus::read32(&mut m, I_STAT).unwrap() & IRQ, IRQ);
}

#[test]
fn disable_retains_fractional_frame_and_pending_irq_without_adding_paused_time() {
    let mut m = configured(false, true);
    write(&mut m, 0x80, 1);
    advance(&mut m, FRAME);
    assert_eq!(read(&mut m, 0x3c), 1);
    advance(&mut m, FRAME / 2);
    let remaining = read(&mut m, 0x38);
    let stopped = registers(&mut m);
    write(&mut m, 0x80, 0);
    Bus::write32(&mut m, I_STAT, !IRQ).unwrap();
    assert!(m.ohci.irq_pending()); // internal SF retained, physical output gated
    assert!(!Bus::irq_pending(&m));
    advance(&mut m, FRAME * 11);
    assert_eq!(registers(&mut m), stopped);
    assert_eq!(read(&mut m, 0x38), remaining);
    assert_eq!(ram(&m, HCCA + 0x80), 1);
    assert!(!Bus::irq_pending(&m));
    write(&mut m, 0x80, 1);
    assert!(Bus::irq_pending(&m)); // retained source, no fabricated new frame
    write(&mut m, 0x80, 1); // repeated enable does not reset phase
    advance(&mut m, FRAME / 2 - 1);
    assert_eq!(read(&mut m, 0x3c), 1);
    advance(&mut m, 1);
    assert_eq!(read(&mut m, 0x3c), 2);
    assert_eq!(ram(&m, HCCA + 0x80), 2);
}

#[test]
fn disabled_controller_does_not_touch_or_complete_a_real_td_and_resume_retries_it() {
    let mut m = configured(true, true);
    write(&mut m, 0x80, 1);
    advance(&mut m, FRAME);
    assert_eq!(ram(&m, TD) >> 26 & 3, 1);
    assert_eq!(ram(&m, ED + 8), TD);
    assert_eq!(read(&mut m, 0x30), 0);
    write(&mut m, 0x80, 0);
    Bus::write32(&mut m, I_STAT, !IRQ).unwrap();
    let frozen_ram = m.read(0x1c00_0000, 0x20_0000).unwrap().to_vec();
    let frozen_registers = registers(&mut m);
    advance(&mut m, FRAME * 100);
    assert_eq!(m.read(0x1c00_0000, 0x20_0000).unwrap(), frozen_ram);
    assert_eq!(registers(&mut m), frozen_registers);
    assert!(!Bus::irq_pending(&m));
    write(&mut m, 0x80, 1);
    advance(&mut m, FRAME);
    assert_eq!(ram(&m, TD) >> 26 & 3, 2);
    advance(&mut m, FRAME);
    assert_eq!(ram(&m, TD) >> 26 & 3, 3);
    assert_eq!(ram(&m, TD) >> 28, 5); // actual DeviceNotResponding
    assert_eq!(ram(&m, ED + 8), TAIL | 1);
    assert_eq!(read(&mut m, 0x30), TD);
    assert_eq!(ram(&m, HCCA + 0x84), 0); // deferred writeback, no fake WDH
    advance(&mut m, FRAME);
    assert_eq!(ram(&m, HCCA + 0x84) & !15, TD);
    assert_ne!(read(&mut m, 0x0c) & 2, 0);
    assert_eq!(ram(&m, BUFFER), 0x1122_3344);
}

#[test]
fn dpcr2_dma_gate_keeps_clock_and_irq_running_without_memory_access() {
    let mut m = configured(true, false);
    write(&mut m, 0x80, 1);
    // An invalid HCCA is harmless while DMA is disabled: not even a read is allowed.
    write(&mut m, 0x18, 0x400000);
    let untouched = m.read(0x1c00_0000, 0x20_0000).unwrap().to_vec();
    advance(&mut m, FRAME * 3 + FRAME / 2);
    assert_eq!(read(&mut m, 0x3c), 3);
    assert_ne!(read(&mut m, 0x0c) & 4, 0);
    assert!(Bus::irq_pending(&m));
    assert_eq!(m.read(0x1c00_0000, 0x20_0000).unwrap(), untouched);
    assert_eq!(ram(&m, TD) >> 26 & 3, 0);
    assert_eq!(read(&mut m, 0x30), 0);
    assert_eq!(read(&mut m, 0x0c) & 2, 0);
    write(&mut m, 0x18, HCCA);
    dma(&mut m, true);
    advance(&mut m, FRAME / 2 - 1);
    assert_eq!(ram(&m, TD) >> 26 & 3, 0);
    advance(&mut m, 1);
    assert_eq!(read(&mut m, 0x3c), 4);
    assert_eq!(ram(&m, HCCA + 0x80), 4);
    assert_eq!(ram(&m, TD) >> 26 & 3, 1);
}

#[test]
fn hcr_is_available_while_board_disabled_and_remains_separate_from_resume() {
    let mut m = configured(true, true);
    write(&mut m, 0x80, 1);
    advance(&mut m, FRAME / 2);
    write(&mut m, 0x80, 0);
    write(&mut m, 8, 1); // actual controller reset without requiring board enable
    assert!(!m.usb_enabled());
    assert_eq!(read(&mut m, 8), 0);
    assert_eq!(read(&mut m, 4) & 0xc0, 0xc0);
    assert_eq!(read(&mut m, 0x18), 0);
    assert_eq!(read(&mut m, 0x3c), 0);
    assert_eq!(ram(&m, TD) >> 26 & 3, 0);
    write(&mut m, 0x80, 1);
    advance(&mut m, FRAME * 2);
    assert_eq!(read(&mut m, 0x3c), 0); // enable alone does not enter OPERATIONAL
    write(&mut m, 0x18, HCCA);
    write(&mut m, 4, 0x80);
    advance(&mut m, FRAME / 2);
    assert_eq!(read(&mut m, 0x3c), 0); // old half-frame was cleared by HCR
    advance(&mut m, FRAME / 2);
    assert_eq!(read(&mut m, 0x3c), 1);
    assert_eq!(ram(&m, TD) >> 26 & 3, 0); // HCR cancelled the old descriptor list
}
