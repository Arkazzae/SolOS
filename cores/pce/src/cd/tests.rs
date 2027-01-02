use super::*;
use crate::{Error, Pce};

fn drive() -> Drive {
    let image = (0..3 * SECTOR).map(|i| (i / SECTOR + i * 31) as u8).collect::<Vec<_>>();
    Drive::new(Arc::new(image))
}

fn send(drive: &mut Drive, packet: &[u8]) {
    drive.write(0x1800, 0x81);
    for &byte in packet {
        assert_eq!(drive.read(0x1800), COMMAND);
        drive.write(0x1801, byte);
        drive.write(0x1802, ACK);
        assert_eq!(drive.read(0x1800), COMMAND & !REQ);
        drive.write(0x1801, 0xff); // the drive sampled the bus on the rising edge
        drive.write(0x1802, 0);
    }
    assert!(drive.validate());
}

fn end(drive: &mut Drive, status: u8) {
    for (phase, value) in [(STATUS, status), (MESSAGE, 0)] {
        assert_eq!(drive.read(0x1800), phase);
        assert_eq!(drive.read(0x1801), value);
        drive.write(0x1802, ACK);
        drive.write(0x1802, 0);
    }
    assert_eq!(drive.read(0x1800), FREE);
    assert!(drive.validate());
}

#[test]
fn two_sector_read_paces_the_host_and_preserves_a_manual_handshake() {
    let mut cd = drive();
    send(&mut cd, &[8, 0, 0, 1, 2, 0]);
    cd.write(0x1802, READY);
    cd.tick(SECTOR_CLOCKS - 1);
    assert_eq!(cd.read(0x1800), WAIT);
    assert!(!cd.irq());
    cd.tick(1);
    assert!(cd.irq());
    assert_eq!(cd.read(0x1800), DATA);
    assert_eq!(cd.read(0x1801), 1);
    assert_eq!(cd.read(0x1801), 1);
    cd.write(0x1802, ACK | READY);
    assert_eq!(cd.read(0x1800), DATA & !REQ);
    assert!(cd.validate());
    cd.write(0x1802, READY);
    for i in 1..SECTOR {
        assert_eq!(cd.read(0x1808), (1 + 31 * i) as u8);
    }
    assert!(!cd.irq());
    assert_eq!(cd.read(0x1800), WAIT);
    cd.tick(SECTOR_CLOCKS);
    assert!(cd.irq());
    cd.write(0x1802, DONE);
    assert!(!cd.irq());
    for i in 0..SECTOR {
        assert_eq!(cd.read(0x1808), (2 + 31 * i) as u8);
    }
    assert!(cd.irq());
    end(&mut cd, 0);
    assert!(!cd.irq());
}

#[test]
fn reset_aborts_a_pending_sector_and_cannot_consume_a_stale_ack() {
    let mut cd = drive();
    send(&mut cd, &[8, 0, 0, 1, 1, 0]);
    cd.write(0x1802, ACK);
    cd.tick(SECTOR_CLOCKS);
    cd.write(0x1802, 0);
    assert_eq!(cd.read(0x1808), 1);
    cd.write(0x180b, 1);
    cd.write(0x1804, 2);
    cd.write(0x1800, 0x81);
    cd.tick(SECTOR_CLOCKS);
    assert_eq!(cd.read(0x1800), FREE);
    assert_eq!(cd.read(0x180b), 0);
    cd.write(0x1804, 0);
    send(&mut cd, &[0; 6]);
    end(&mut cd, 0);
}

#[test]
fn sense_reflects_failed_commands_and_toc_uses_bcd() {
    let mut cd = drive();
    for (cmd, asc) in [([8, 0, 0, 2, 2, 0], 0x21), ([8, 0, 0, 0, 0, 0], 0x21), ([1, 0, 0, 0, 0, 0], 0x20)] {
        send(&mut cd, &cmd);
        end(&mut cd, 2);
        send(&mut cd, &[3, 0, 0, 0, 18, 0]);
        let response: [u8; 18] = std::array::from_fn(|_| cd.read(0x1808));
        assert_eq!((response[0], response[2], response[12]), (0x70, 5, asc));
        end(&mut cd, 0);
    }
    send(&mut cd, &[0xde, 1, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(std::array::from_fn(|_| cd.read(0x1808)), [0, 2, 3, 0]);
    end(&mut cd, 0);
    assert_eq!(msf(75 * (12 * 60 + 34) + 56), [0x12, 0x34, 0x56]);
}

#[test]
fn backup_gate_and_super_ram_are_independent() {
    let mut cd = drive();
    let bram = 0xf7 << 13;
    cd.write_ram(bram, 5);
    assert_eq!(cd.read_ram(bram), 0xff);
    cd.write(0x1807, 0x80);
    assert_eq!(cd.read_ram(bram), 0);
    cd.write_ram(bram, 0xaa);
    cd.read(0x1803);
    assert_eq!(cd.read_ram(bram), 0xff);
    cd.write_ram(bram, 0xbb);
    for bank in 0x68..=0x87 {
        cd.write_ram(bank << 13, bank as u8);
    }
    for bank in 0x68..=0x87 {
        assert_eq!(cd.read_ram(bank << 13), bank as u8);
    }
    cd.write(0x1807, 0x80);
    assert_eq!(cd.read_ram(bram), 0xaa);
}

#[test]
fn adpcm_ports_wrap_and_clock_high_nibbles_first() {
    let mut cd = drive();
    cd.write(0x180d, 2); // write at latch minus one
    cd.write(0x180a, 0x71);
    cd.write(0x180a, 0x8f);
    cd.write(0x180d, 8);
    cd.read(0x180a); // prefetch
    assert_eq!(cd.read(0x180a), 0x71);
    assert_eq!(cd.read(0x180a), 0x8f);
    cd.write(0x180d, 0x80);
    cd.write(0x180d, 8);
    cd.write(0x1808, 2);
    cd.write(0x180d, 0x10);
    cd.write(0x180e, 15);
    cd.write(0x180d, 0x60);
    cd.write(0x1802, 8); // half interrupt
    let clocks = MASTER.div_ceil(32000);
    cd.tick(clocks - 1);
    assert_eq!(cd.sample(), 0);
    cd.tick(1);
    assert_eq!(cd.sample(), 30 * 6);
    cd.tick(clocks);
    assert_eq!(cd.sample(), 42 * 6);
    assert!(cd.irq());
    cd.write(0x1802, 4); // end interrupt
    assert!(!cd.irq());
    cd.tick(clocks);
    cd.tick(clocks);
    assert_eq!(cd.read(0x180c), 1);
    assert!(cd.irq());
    assert_eq!(cd.sample(), 0);
}

#[test]
fn reject_tampered_transfer_cursors_transactionally() {
    let mut image = vec![0; 3 * SECTOR];
    image[SECTOR..SECTOR + 9].copy_from_slice(&[0, 0, 2, 1, 0, 0x40, 0, 0x40, 0x80]);
    image[SECTOR + 32..SECTOR + 55].copy_from_slice(b"PC Engine CD-ROM SYSTEM");
    let mut pce = Pce::new_cd(&image).unwrap();
    let cd = pce.hw.board.cd.as_mut().unwrap();
    send(cd, &[8, 0, 0, 2, 1, 0]);
    cd.tick(SECTOR_CLOCKS);
    let valid = pce.save_state();
    let mut changed = pce.clone();
    changed.hw.board.cd.as_mut().unwrap().bus.offset = 2048;
    assert_eq!(pce.load_state(&changed.save_state()), Err(Error::BadState));
    let bus = &mut changed.hw.board.cd.as_mut().unwrap().bus;
    bus.offset = 0;
    bus.lba = u32::MAX;
    assert_eq!(pce.load_state(&changed.save_state()), Err(Error::BadState));
    assert!(pce.save_state() == valid);
}
