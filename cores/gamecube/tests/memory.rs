use gamecube::memory::{Memory, MemoryError, RAM_SIZE};

#[test]
fn aliases_share_big_endian_ram() {
    let mut memory = Memory::new();
    assert_eq!(memory.ram().len(), RAM_SIZE);
    memory.write_u32(0x8000_0100, 0x1234_abcd).unwrap();
    assert_eq!(
        memory.read_bytes(0x100, 4).unwrap(),
        &[0x12, 0x34, 0xab, 0xcd]
    );
    assert_eq!(memory.read_u32(0xc000_0100).unwrap(), 0x1234_abcd);
    memory.write_u8(0x101, 0xff).unwrap();
    assert_eq!(memory.read_u16(0x8000_0100).unwrap(), 0x12ff);
    memory
        .write_u64(0xc000_0108, 0x0123_4567_89ab_cdef)
        .unwrap();
    assert_eq!(memory.read_u64(0x108).unwrap(), 0x0123_4567_89ab_cdef);
}

#[test]
fn alias_boundaries_are_exact() {
    let mut memory = Memory::new();
    for base in [0u32, 0x8000_0000, 0xc000_0000] {
        let last = base + RAM_SIZE as u32 - 1;
        memory.write_u8(last, 0x7a).unwrap();
        assert_eq!(memory.read_u8(last).unwrap(), 0x7a);
        assert!(matches!(
            memory.read_u8(last + 1),
            Err(MemoryError::Unmapped { .. })
        ));
        assert!(memory.read_bytes(last, 2).is_err());
        assert!(memory.read_bytes(last, usize::MAX).is_err());
    }
    for address in [
        0x0200_0000,
        0x9000_0000,
        0xc900_0000,
        0xcc01_0000,
        0xffff_fffc,
    ] {
        assert!(matches!(
            memory.read_u32(address),
            Err(MemoryError::Unmapped { .. })
        ));
    }
}

#[test]
fn scalar_accesses_allow_misalignment_and_keep_big_endian_order() {
    let mut memory = Memory::new();
    memory.write_u16(1, 0x1234).unwrap();
    assert_eq!(memory.read_u16(1).unwrap(), 0x1234);
    assert_eq!(memory.read_bytes(1, 2).unwrap(), &[0x12, 0x34]);
    memory.write_u32(3, 0x1234_abcd).unwrap();
    assert_eq!(memory.read_u32(3).unwrap(), 0x1234_abcd);
    assert_eq!(memory.read_bytes(3, 4).unwrap(), &[0x12, 0x34, 0xab, 0xcd]);
    memory.write_u64(7, 0x0123_4567_89ab_cdef).unwrap();
    assert_eq!(memory.read_u64(7).unwrap(), 0x0123_4567_89ab_cdef);
}

#[test]
fn failing_writes_and_fills_do_not_change_ram() {
    let mut memory = Memory::new();
    let last = RAM_SIZE as u32 - 1;
    memory.write_u8(last, 0x55).unwrap();
    assert!(memory.write_bytes(last, &[1, 2]).is_err());
    assert!(memory.fill(last, 2, 0).is_err());
    assert_eq!(memory.read_u8(last).unwrap(), 0x55);
    assert!(memory.write_u64(0xffff_fffc, 0).is_err());
    assert_eq!(memory.read_bytes(0, 8).unwrap(), &[0; 8]);
}

/// The CPU reads and writes the EFB at 0xc8000000: x in bits 2 to 11, y in 12 to 21, the depth
/// when bit 22 is set; a colour is ARGB.
#[test]
fn the_cpu_peeks_and_pokes_the_efb() {
    let mut memory = Memory::new();
    let at = 0xc800_0000 | 5 << 12 | 7 << 2;
    memory.write_u32(at, 0x8012_3456).unwrap();
    // RGB8_Z24 (the reset format) holds no alpha: it reads 255.
    assert_eq!(memory.read_u32(at).unwrap(), 0xff12_3456);
    assert_eq!(memory.devices.gx.frame()[5 * gamecube::gx::WIDTH + 7], 0x12_3456);
    memory.write_u32(at | 0x40_0000, 0x00ab_cdef).unwrap();
    assert_eq!(memory.read_u32(at | 0x40_0000).unwrap(), 0xab_cdef);
    // RGBA6_Z24 holds alpha, each channel in six bits.
    memory.devices.gx.bp[0x43] = 1;
    assert_eq!(memory.read_u32(at).unwrap(), 0x8210_3455);
    // Past the EFB's 640 columns a read gives 0.
    assert_eq!(memory.read_u32(0xc800_0000 | 700 << 2).unwrap(), 0);
}
