use ps2::{Cpu, Memory};

#[test]
fn padduw_saturates_unsigned_lanes_independently_with_source_aliases() {
    let source = [0, 0xffff_fffe, 0x7fff_ffff, 0xffff_ffff];
    let other = [1, 2, 1, 1];
    let expected = [1, 0xffff_ffff, 0x8000_0000, 0xffff_ffff];
    let packed = |lanes: [u32; 4]| {
        lanes
            .into_iter()
            .enumerate()
            .fold(0, |value, (lane, bits)| {
                value | (u128::from(bits) << (lane * 32))
            })
    };
    for destination in [0, 1, 2, 3] {
        let mut memory = Memory::new();
        // MMI1 / PADDUW rd,r1,r2.
        let instruction = (28 << 26) | (1 << 21) | (2 << 16) | (destination << 11) | (16 << 6) | 40;
        memory.write_u32(0x1000, instruction).unwrap();
        let mut cpu = Cpu::new(0x1000);
        cpu.r[1] = packed(source);
        cpu.r[2] = packed(other);
        cpu.step(&mut memory).unwrap();
        assert_eq!(
            cpu.r[destination as usize],
            if destination == 0 {
                0
            } else {
                packed(expected)
            }
        );
    }
}

#[test]
fn padduw_zeroing_idiom_clears_the_complete_register() {
    let mut memory = Memory::new();
    memory.write_u32(0x1000, 0x7000_0c28).unwrap();
    let mut cpu = Cpu::new(0x1000);
    cpu.r[1] = u128::MAX;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.r[1], 0);
}
