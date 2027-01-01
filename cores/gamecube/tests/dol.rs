use gamecube::dol::{self, DolError};
use gamecube::memory::{Memory, RAM_SIZE};

fn word(data: &mut [u8], offset: usize, value: u32) {
    data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn section(data: &mut [u8], index: usize, offset: u32, address: u32, size: u32) {
    word(data, index * 4, offset);
    word(data, 0x48 + index * 4, address);
    word(data, 0x90 + index * 4, size);
}

fn executable() -> Vec<u8> {
    let mut data = vec![0; 0x124];
    section(&mut data, 0, 0x100, 0x8000_3100, 8);
    section(&mut data, 7, 0x120, 0x8000_3200, 4);
    word(&mut data, 0xe0, 0x8000_3100);
    data[0x100..0x108].copy_from_slice(&[0x38, 0x60, 0, 42, 0x48, 0, 0, 0]);
    data[0x120..0x124].copy_from_slice(&[1, 2, 3, 4]);
    data
}

#[test]
fn loads_text_data_and_bss_without_erasing_other_ram() {
    let mut data = executable();
    word(&mut data, 0xd8, 0x8000_3300);
    word(&mut data, 0xdc, 8);
    let mut memory = Memory::new();
    memory.fill(0x3000, 0x400, 0xaa).unwrap();
    let info = dol::load(&data, &mut memory).unwrap();
    assert_eq!(info.entry_point, 0x8000_3100);
    assert_eq!(
        (info.text_sections, info.data_sections, info.loaded_bytes),
        (1, 1, 12)
    );
    assert_eq!(memory.read_u32(0x3100).unwrap(), 0x3860_002a);
    assert_eq!(memory.read_bytes(0xc000_3200, 4).unwrap(), &[1, 2, 3, 4]);
    assert_eq!(memory.read_bytes(0x3300, 8).unwrap(), &[0; 8]);
    assert_eq!(memory.read_u8(0x3000).unwrap(), 0xaa);
}

#[test]
fn initialized_sections_survive_bss_overlap_in_any_alias() {
    let mut data = executable();
    word(&mut data, 0xd8, 0xc000_3000);
    word(&mut data, 0xdc, 0x400);
    let mut memory = Memory::new();
    memory.fill(0x3000, 0x400, 0xaa).unwrap();
    dol::load(&data, &mut memory).unwrap();
    assert_eq!(memory.read_u32(0x3100).unwrap(), 0x3860_002a);
    assert_eq!(memory.read_bytes(0x3200, 4).unwrap(), &[1, 2, 3, 4]);
    assert_eq!(memory.read_u8(0x3000).unwrap(), 0);
    assert_eq!(memory.read_u8(0x33ff).unwrap(), 0);
}

#[test]
fn rejects_short_headers_and_section_offsets_inside_header() {
    let mut memory = Memory::new();
    assert!(matches!(
        dol::load(&[0; 0xff], &mut memory),
        Err(DolError::HeaderTooShort { .. })
    ));
    let mut data = executable();
    word(&mut data, 0, 0xfc);
    assert!(matches!(
        dol::load(&data, &mut memory),
        Err(DolError::SectionInHeader { .. })
    ));
}

#[test]
fn invalid_later_section_does_not_load_earlier_text_or_clear_bss() {
    let mut data = executable();
    word(&mut data, 0xd8, 0x8000_3300);
    word(&mut data, 0xdc, 8);
    word(&mut data, 7 * 4, 0x121);
    let mut memory = Memory::new();
    memory.fill(0x3000, 0x400, 0xaa).unwrap();
    assert!(matches!(
        dol::load(&data, &mut memory),
        Err(DolError::TruncatedSection { index: 7, .. })
    ));
    assert_eq!(memory.read_bytes(0x3000, 0x400).unwrap(), &[0xaa; 0x400]);
}

#[test]
fn rejects_overflowing_file_and_ram_ranges_and_invalid_bss() {
    let mut memory = Memory::new();
    let mut data = executable();
    word(&mut data, 0, 0xffff_fffc);
    assert!(matches!(
        dol::load(&data, &mut memory),
        Err(DolError::TruncatedSection { .. })
    ));
    let mut data = executable();
    word(&mut data, 0x48, 0x8000_0000 + RAM_SIZE as u32 - 4);
    assert!(matches!(
        dol::load(&data, &mut memory),
        Err(DolError::SectionAddress { .. })
    ));
    let mut data = executable();
    word(&mut data, 0xd8, 0xffff_fffc);
    word(&mut data, 0xdc, 8);
    assert!(matches!(
        dol::load(&data, &mut memory),
        Err(DolError::BssAddress { .. })
    ));
    assert!(memory.ram().iter().all(|&byte| byte == 0));
}

#[test]
fn rejects_section_overlap_including_different_ram_aliases() {
    let mut data = executable();
    word(&mut data, 0x48 + 7 * 4, 0xc000_3104);
    assert!(matches!(
        dol::load(&data, &mut Memory::new()),
        Err(DolError::OverlappingSections {
            first: 0,
            second: 7
        })
    ));
}

#[test]
fn entry_must_be_an_aligned_complete_instruction_in_loaded_text() {
    let mut memory = Memory::new();
    for entry in [0x8000_3102, 0x8000_3108, 0x8000_3200, 0xcc00_0000] {
        let mut data = executable();
        word(&mut data, 0xe0, entry);
        assert!(matches!(
            dol::load(&data, &mut memory),
            Err(DolError::InvalidEntryPoint { .. })
        ));
    }
    let mut data = executable();
    word(&mut data, 0xe0, 0xc000_3104);
    assert_eq!(
        dol::load(&data, &mut memory).unwrap().entry_point,
        0xc000_3104
    );
}

#[test]
fn rejects_misaligned_text_address_or_size() {
    let mut memory = Memory::new();
    let mut data = executable();
    word(&mut data, 0x48, 0x8000_3101);
    assert!(matches!(
        dol::load(&data, &mut memory),
        Err(DolError::MisalignedText { .. })
    ));
    let mut data = executable();
    word(&mut data, 0x90, 7);
    assert!(matches!(
        dol::load(&data, &mut memory),
        Err(DolError::MisalignedText { .. })
    ));
}

#[test]
fn ignores_unused_section_addresses_and_zero_length_bss() {
    let mut data = executable();
    word(&mut data, 4, u32::MAX);
    word(&mut data, 0x4c, u32::MAX);
    word(&mut data, 0xd8, u32::MAX);
    dol::load(&data, &mut Memory::new()).unwrap();
}
