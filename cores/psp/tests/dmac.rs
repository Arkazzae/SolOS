use psp::kernel::{Kernel, KernelError};
use psp::{Cpu, Import, LoadedSegment, Memory};

const ENTRY: u32 = 0x0880_4000;
const SOURCE: u32 = ENTRY + 0x1000;
const DEST: u32 = ENTRY + 0x2000;

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x4000,
            flags: 7,
        }],
        ENTRY,
    )
    .unwrap();
    (kernel, cpu, memory)
}

fn copy(
    k: &mut Kernel,
    c: &mut Cpu,
    m: &mut Memory,
    dst: u32,
    src: u32,
    len: u32,
) -> Result<u32, KernelError> {
    let import = Import {
        library: "sceDmac".into(),
        nid: 0x617f_3fe6,
        stub: ENTRY,
    };
    assert!(Kernel::supports(&import));
    c.r[4..7].copy_from_slice(&[dst, src, len]);
    k.invoke(&import, c, m)?;
    Ok(c.r[2])
}

#[test]
fn exact_hardware_error_precedence_and_null_pointer_vectors() {
    let (mut k, mut c, mut m) = setup();
    let generation = m.write_generation();
    for (dst, src, len, expected) in [
        (0, 0, 0, 0x8000_0104),
        (0, 0, 4, 0x8000_0103),
        (DEST, SOURCE, 0, 0x8000_0104),
        (u32::MAX, 0, 0, 0x8000_0104),
    ] {
        assert_eq!(
            copy(&mut k, &mut c, &mut m, dst, src, len).unwrap(),
            expected
        );
        assert_eq!(m.write_generation(), generation);
    }
}

#[test]
fn odd_lengths_and_unaligned_buffers_copy_exactly_without_touching_canaries() {
    let (mut k, mut c, mut m) = setup();
    let bytes: Vec<u8> = (0..2048).map(|i| (i * 37) as u8).collect();
    m.load(SOURCE, &bytes).unwrap();
    for len in [1, 4, 256, 257, 271, 272, 512, 1024] {
        m.fill(DEST, 2048, 0xa5).unwrap();
        assert_eq!(
            copy(&mut k, &mut c, &mut m, DEST + 1, SOURCE + 3, len).unwrap(),
            0
        );
        assert_eq!(
            m.read_copy(DEST + 1, len as usize).unwrap(),
            bytes[3..3 + len as usize]
        );
        assert_eq!(m.read_u8(DEST).unwrap(), 0xa5);
        assert_eq!(m.read_u8(DEST + len + 1).unwrap(), 0xa5);
    }
}

#[test]
fn invalid_ranges_fail_before_any_partial_write_or_large_allocation() {
    let (mut k, mut c, mut m) = setup();
    m.fill(DEST, 32, 0xa5).unwrap();
    let generation = m.write_generation();
    for (dst, src, len) in [
        (DEST, 0x09ff_fff0, 32),
        (0x09ff_fff0, SOURCE, 32),
        (DEST, SOURCE, u32::MAX),
    ] {
        assert_eq!(
            copy(&mut k, &mut c, &mut m, dst, src, len).unwrap(),
            0x8000_0103
        );
        assert_eq!(m.read_copy(DEST, 32).unwrap(), [0xa5; 32]);
        assert_eq!(m.write_generation(), generation);
    }
}

#[test]
fn actual_ffii_ram_to_vram_transfer_and_hardware_vram_size_vector_copy_data() {
    let (mut k, mut c, mut m) = setup();
    let bytes: Vec<u8> = (0..4096).map(|i| (i ^ (i >> 8)) as u8).collect();
    m.load(0x0920_bf90, &bytes).unwrap();
    assert_eq!(
        copy(&mut k, &mut c, &mut m, 0x0418_1000, 0x0920_bf90, 0x1000).unwrap(),
        0
    );
    assert_eq!(m.read_copy(0x0418_1000, bytes.len()).unwrap(), bytes);
    m.fill(0x0410_0000, 0x10_0000, 0x73).unwrap();
    assert_eq!(
        copy(&mut k, &mut c, &mut m, 0x0400_0000, 0x0410_0000, 0x10_0000).unwrap(),
        0
    );
    assert!(
        m.read_copy(0x0400_0000, 0x10_0000)
            .unwrap()
            .iter()
            .all(|&b| b == 0x73)
    );
}

#[test]
fn physical_alias_overlap_is_diagnostic_for_ram_and_translated_vram() {
    let (mut k, mut c, mut m) = setup();
    m.fill(SOURCE, 128, 0x19).unwrap();
    let generation = m.write_generation();
    for (dst, src, len) in [
        (SOURCE, SOURCE, 64),
        (SOURCE + 1, SOURCE, 64),
        (SOURCE | 0x4000_0000, SOURCE, 64),
        (0x0440_0040, 0x0400_0040, 64),
        (0x0420_0000, 0x0400_2040, 32),
    ] {
        assert!(matches!(
            copy(&mut k, &mut c, &mut m, dst, src, len),
            Err(KernelError::State(
                "overlapping user DMAC copy is unsupported"
            ))
        ));
        assert_eq!(m.write_generation(), generation);
    }
}

#[test]
fn copies_through_uncached_and_translated_views_without_requiring_contiguous_reads() {
    let (mut k, mut c, mut m) = setup();
    let bytes: Vec<u8> = (0..96).map(|i| i as u8).collect();
    m.load(SOURCE, &bytes).unwrap();
    assert_eq!(
        copy(&mut k, &mut c, &mut m, DEST | 0x4000_0000, SOURCE, 96).unwrap(),
        0
    );
    assert_eq!(m.read_copy(DEST, 96).unwrap(), bytes);
    assert_eq!(
        copy(&mut k, &mut c, &mut m, 0x0420_0030, SOURCE, 96).unwrap(),
        0
    );
    assert!(m.read(0x0420_0030, 96).is_err());
    assert_eq!(m.read_copy(0x0420_0030, 96).unwrap(), bytes);
}

#[test]
fn try_memcpy_and_kernel_channel_functions_are_not_advertised() {
    for (library, nid) in [
        ("sceDmac", 0xd97f_94d8),
        ("DmacManForKernel", 0x3fad_5844),
        ("Other", 0x617f_3fe6),
    ] {
        assert!(!Kernel::supports(&Import {
            library: library.into(),
            nid,
            stub: ENTRY
        }));
    }
}
