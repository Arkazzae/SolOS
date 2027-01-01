// Exercise USB through MMIO, physical memory and the virtual-time clock,
// as a title's USB stack would. Every request goes through OHCI TDs.
use xbox::memory::Memory;
use xbox::ohci::{MIE, MMIO_BASE, OPERATIONAL, Pad, RHSC, WDH, reg};

const HCCA: u32 = 0x8000;
const ED: u32 = 0x9000;
const SETUP: u32 = 0x9010;
const DATA: u32 = 0x9020;
const STATUS: u32 = 0x9030;
const TAIL: u32 = 0x9040;
const REQUEST: u32 = 0x9050;
const BUFFER: u32 = 0x9060;
const PORT: u32 = MMIO_BASE + reg::RH_PORT_STATUS + 8;
const INT: u32 = MMIO_BASE + reg::INTERRUPT_STATUS;

struct Bus {
    mem: Memory,
    now: u64,
}

impl Bus {
    fn new() -> Self {
        let mut mem = Memory::new();
        mem.map_zeroed(HCCA, 0x4000).unwrap();
        mem.set_pad(Some(Pad::default()));
        mem.write32(MMIO_BASE + reg::HCCA, HCCA).unwrap();
        mem.write32(MMIO_BASE + reg::INTERRUPT_ENABLE, MIE | WDH | RHSC)
            .unwrap();
        mem.write32(MMIO_BASE + reg::CONTROL, (OPERATIONAL << 6) | 0x14)
            .unwrap();
        mem.advance_ohci(0).unwrap();
        assert_eq!(mem.read32(PORT), Ok(0x10101));
        assert!(mem.ohci().unwrap().irq());
        mem.write32(PORT, 0x10010).unwrap();
        mem.write32(INT, RHSC).unwrap();
        assert_eq!(mem.ohci().unwrap().next_event(), Some(10_000));
        mem.advance_ohci(90_000).unwrap();
        assert_eq!(mem.read32(PORT), Ok(0x111));
        mem.advance_ohci(100_000).unwrap();
        assert_eq!(mem.read32(PORT), Ok(0x100103));
        mem.write32(PORT, 0x100000).unwrap();
        mem.write32(INT, RHSC).unwrap();
        Self { mem, now: 100_000 }
    }

    fn tick(&mut self, frames: u64) {
        self.now += frames * 10_000;
        self.mem.advance_ohci(self.now).unwrap();
    }

    fn descriptor(&mut self, address: u32, words: [u32; 4]) {
        for (i, word) in words.into_iter().enumerate() {
            self.mem.write32(address + i as u32 * 4, word).unwrap();
        }
    }

    fn control(&mut self, address: u32, request: [u8; 8]) {
        let len = u32::from(request[6]);
        let input = request[0] & 128 != 0;
        self.mem.write_bytes(REQUEST, &request).unwrap();
        self.descriptor(ED, [address | (8 << 16), TAIL, SETUP, 0]);
        self.descriptor(
            SETUP,
            [
                0xf2e00000,
                REQUEST,
                if len > 0 { DATA } else { STATUS },
                REQUEST + 7,
            ],
        );
        if len > 0 {
            self.descriptor(
                DATA,
                [
                    if input { 0xf3f40000 } else { 0xf3e80000 },
                    BUFFER,
                    STATUS,
                    BUFFER + len - 1,
                ],
            );
        }
        self.descriptor(
            STATUS,
            [if input { 0xf3080000 } else { 0xf3100000 }, 0, TAIL, 0],
        );
        self.mem
            .write32(MMIO_BASE + reg::CONTROL_HEAD_ED, ED)
            .unwrap();
        self.mem
            .write32(MMIO_BASE + reg::COMMAND_STATUS, 2)
            .unwrap();
        self.tick(1);
        assert!(self.mem.ohci().unwrap().irq());
        assert_eq!(self.mem.read32(HCCA + 0x84), Ok(STATUS));
        assert_eq!(
            self.mem.read32(STATUS + 8),
            Ok(if len > 0 { DATA } else { SETUP })
        );
        assert_eq!(self.mem.read32(SETUP + 8), Ok(0));
        assert_eq!(self.mem.read32(ED + 8).unwrap() & !2, TAIL);
        self.mem.write32(INT, WDH).unwrap();
    }

    fn enumerate(&mut self) {
        self.control(0, [0x80, 6, 0, 1, 0, 0, 18, 0]);
        assert_eq!(self.mem.read8(BUFFER + 4), Ok(9)); // hub
        self.control(0, [0, 5, 1, 0, 0, 0, 0, 0]);
        self.control(1, [0, 9, 1, 0, 0, 0, 0, 0]);
        self.control(1, [0xa0, 6, 0, 0x29, 0, 0, 9, 0]);
        assert_eq!(self.mem.read8(BUFFER + 2), Ok(3));
        self.control(1, [0x23, 1, 16, 0, 1, 0, 0, 0]);
        self.control(1, [0x23, 3, 4, 0, 1, 0, 0, 0]);
        self.tick(10);
        self.control(1, [0xa3, 0, 0, 0, 1, 0, 4, 0]);
        assert_eq!(self.mem.read32(BUFFER), Ok(0x100103));
        self.control(1, [0x23, 1, 20, 0, 1, 0, 0, 0]);
        self.control(0, [0x80, 6, 0, 1, 0, 0, 18, 0]);
        assert_eq!(self.mem.read32(BUFFER + 8), Ok(0x0202045e));
        self.control(0, [0, 5, 2, 0, 0, 0, 0, 0]);
        self.control(2, [0, 9, 1, 0, 0, 0, 0, 0]);
        self.control(2, [0xc1, 6, 0, 0x42, 0, 0, 16, 0]);
        assert_eq!(self.mem.read32(BUFFER + 4), Ok(0x06140101));
        self.control(2, [0xc1, 1, 0, 1, 0, 0, 20, 0]);
        assert_eq!(self.mem.read32(BUFFER), Ok(0x00ff1400));
    }

    fn periodic(&mut self, input: bool, delay: u32, start: u32, end: u32) {
        let direction = if input { 2 } else { 1 };
        self.descriptor(
            ED,
            [2 | (2 << 7) | (direction << 11) | (32 << 16), TAIL, DATA, 0],
        );
        self.descriptor(DATA, [0xf0040000 | (delay << 21), start, TAIL, end]);
        for i in 0..32 {
            self.mem.write32(HCCA + i * 4, ED).unwrap();
        }
    }
}

#[test]
fn periodic_input_crosses_pages_and_naks_unchanged_input() {
    let mut bus = Bus::new();
    bus.enumerate();
    bus.mem.write32(0xbffc, u32::MAX).unwrap();
    bus.mem.write32(0xa010, u32::MAX).unwrap();
    // 32 requested, 20 delivered. CBP advances onto a noncontiguous second page.
    bus.periodic(true, 0, 0xbffd, 0xa01c);
    bus.tick(1);
    assert_eq!(bus.mem.read32(0xbffc), Ok(0x1400ff));
    assert_eq!(bus.mem.read32(0xa010), Ok(0xffffff00));
    assert_eq!(bus.mem.read32(DATA + 4), Ok(0xa011));
    assert_eq!(bus.mem.read32(ED + 8), Ok(TAIL | 2));
    assert_eq!(bus.mem.read32(HCCA + 0x84), Ok(DATA));
    bus.mem.write32(INT, WDH).unwrap();
    bus.periodic(true, 0, BUFFER, BUFFER + 19);
    bus.tick(3);
    assert_eq!(bus.mem.read32(ED + 8), Ok(DATA));
    assert!(!bus.mem.ohci().unwrap().irq());
    bus.mem.set_pad(Some(Pad {
        buttons: 0xb1,
        analog: [255, 0, 255, 0, 0, 255, 32, 100],
        left: [-32768, 32767],
        right: [-2300, 800],
    }));
    bus.tick(1);
    assert_eq!(bus.mem.read32(BUFFER), Ok(0xb11400));
    assert_eq!(bus.mem.read32(BUFFER + 8), Ok(0x6420ff00));
    assert_eq!(bus.mem.read32(BUFFER + 12), Ok(0x7fff8000));
    assert_eq!(bus.mem.read16(BUFFER + 16), Ok(-2300i16 as u16));
    assert_eq!(bus.mem.ohci().unwrap().pad_reports(), 2);
    assert!(bus.mem.ohci().unwrap().irq());
    bus.mem.set_pad(None);
    assert_eq!(bus.mem.read32(PORT), Ok(0x10100));
    assert_ne!(bus.mem.read32(INT).unwrap() & RHSC, 0);
}

#[test]
fn rumble_via_control_and_interrupt_and_delayed_done_head() {
    let mut bus = Bus::new();
    bus.enumerate();
    bus.mem.write_bytes(BUFFER, &[0, 6, 1, 2, 3, 4]).unwrap();
    bus.control(2, [0x21, 9, 0, 2, 0, 0, 6, 0]);
    assert_eq!(bus.mem.ohci().unwrap().rumble(), [0x201, 0x403]);
    bus.mem
        .write_bytes(BUFFER, &[0, 6, 0, 0, 255, 255])
        .unwrap();
    bus.periodic(false, 2, BUFFER, BUFFER + 5);
    bus.tick(2);
    assert_eq!(bus.mem.ohci().unwrap().rumble(), [0, 65535]);
    assert!(!bus.mem.ohci().unwrap().irq());
    assert_eq!(bus.mem.read32(MMIO_BASE + reg::DONE_HEAD), Ok(DATA));
    bus.tick(1);
    assert!(bus.mem.ohci().unwrap().irq());
    assert_eq!(bus.mem.read32(HCCA + 0x84), Ok(DATA));
}

#[test]
fn malformed_output_stalls_and_halts_endpoint() {
    let mut bus = Bus::new();
    bus.enumerate();
    bus.mem.write_bytes(BUFFER, &[0, 4, 0, 1]).unwrap();
    bus.periodic(false, 0, BUFFER, BUFFER + 3);
    bus.tick(1);
    assert_eq!(bus.mem.read32(DATA).unwrap() >> 28, 4);
    assert_eq!(bus.mem.read32(ED + 8), Ok(TAIL | 1));
    assert_eq!(bus.mem.ohci().unwrap().rumble(), [0; 2]);
}

#[test]
fn short_configuration_interrupts_even_with_no_interrupt_requested() {
    // The Xbox stack requests 48 bytes and leaves rounding off. A 25-byte
    // response must wake its driver to release the halted status stage.
    let mut bus = Bus::new();
    bus.mem
        .write_bytes(REQUEST, &[0x80, 6, 0, 2, 0, 0, 48, 0])
        .unwrap();
    bus.descriptor(ED, [8 << 16, TAIL, SETUP, 0]);
    bus.descriptor(SETUP, [0xe2e00000, REQUEST, DATA, REQUEST + 7]);
    bus.descriptor(DATA, [0xe3f00000, BUFFER, STATUS, BUFFER + 47]);
    bus.descriptor(STATUS, [0xe3080000, 0, TAIL, 0]);
    bus.mem
        .write32(MMIO_BASE + reg::CONTROL_HEAD_ED, ED)
        .unwrap();
    bus.mem.write32(MMIO_BASE + reg::COMMAND_STATUS, 2).unwrap();
    bus.tick(1);
    assert!(bus.mem.ohci().unwrap().irq());
    assert_eq!(bus.mem.read32(DATA).unwrap() >> 28, 9);
    assert_eq!(bus.mem.read32(DATA + 4), Ok(BUFFER + 25));
    assert_eq!(bus.mem.read32(ED + 8), Ok(STATUS | 3));
    assert_eq!(bus.mem.read32(HCCA + 0x84), Ok(DATA));
    // Re-enable without acknowledging WDH. The second list stays in the HC.
    bus.mem.write32(ED + 8, STATUS | 2).unwrap();
    bus.mem.write32(MMIO_BASE + reg::COMMAND_STATUS, 2).unwrap();
    bus.tick(1);
    assert_eq!(bus.mem.read32(HCCA + 0x84), Ok(DATA));
    assert_eq!(bus.mem.read32(MMIO_BASE + reg::DONE_HEAD), Ok(STATUS));
    bus.mem.write32(INT, WDH).unwrap();
    bus.tick(1);
    assert_eq!(bus.mem.read32(HCCA + 0x84), Ok(STATUS));
}

#[test]
fn get_report_reads_current_pad_and_interrupt_reports_are_independent() {
    let mut bus = Bus::new();
    bus.enumerate();
    bus.mem.set_pad(Some(Pad {
        buttons: 0x10,
        analog: [1, 2, 3, 4, 5, 6, 7, 8],
        ..Pad::default()
    }));
    bus.control(2, [0xa1, 1, 0, 1, 0, 0, 20, 0]);
    assert_eq!(bus.mem.read32(BUFFER), Ok(0x00101400));
    assert_eq!(bus.mem.read32(BUFFER + 4), Ok(0x04030201));
    assert_eq!(bus.mem.ohci().unwrap().pad_reports(), 1);
    bus.periodic(true, 0, BUFFER, BUFFER + 19);
    bus.tick(1);
    assert_eq!(bus.mem.ohci().unwrap().pad_reports(), 2);
}

#[test]
fn unplugged_controller_stops_answering_and_is_retried_three_times() {
    let mut bus = Bus::new();
    bus.enumerate();
    bus.periodic(true, 0, BUFFER, BUFFER + 19);
    bus.mem.set_pad(None);
    bus.mem.write32(INT, RHSC).unwrap();
    bus.tick(2);
    assert_eq!(bus.mem.read32(DATA).unwrap() >> 26, (5 << 2) | 2);
    assert_eq!(bus.mem.read32(ED + 8), Ok(DATA));
    assert!(!bus.mem.ohci().unwrap().irq());
    bus.tick(1);
    assert_eq!(bus.mem.read32(DATA).unwrap() >> 26, (5 << 2) | 3);
    assert_eq!(bus.mem.read32(ED + 8), Ok(TAIL | 1));
    assert!(bus.mem.ohci().unwrap().irq());
}
