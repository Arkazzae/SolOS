use xbox::cpu::{Cpu, EAX, StepOutcome};
use xbox::kernel_image::{self, BASE, KernelImageError, SIZE};
use xbox::memory::Memory;

fn section_table(memory: &Memory) -> (u32, u16) {
    assert_eq!(memory.read16(BASE).unwrap(), 0x5a4d);
    let nt = BASE + memory.read32(BASE + 0x3c).unwrap();
    assert_eq!(memory.read32(nt).unwrap(), 0x0000_4550);
    assert_eq!(memory.read16(nt + 4).unwrap(), 0x014c);
    let count = memory.read16(nt + 6).unwrap();
    let optional_size = memory.read16(nt + 20).unwrap();
    assert_eq!(optional_size, 0xe0);
    assert_eq!(memory.read16(nt + 24).unwrap(), 0x10b);
    assert_eq!(memory.read32(nt + 24 + 28).unwrap(), BASE);
    assert_eq!(memory.read32(nt + 24 + 56).unwrap(), SIZE);
    (nt + 24 + u32::from(optional_size), count)
}

#[test]
fn own_pe32_descriptor_has_resident_hle_code_and_no_retail_exports_or_init() {
    let mut memory = Memory::new();
    kernel_image::install(&mut memory).unwrap();
    assert_eq!(memory.mapped_bytes(), SIZE as usize);
    let (sections, count) = section_table(&memory);
    assert_eq!(count, 1);
    let mut name = [0; 8];
    memory.read_bytes(sections, &mut name).unwrap();
    assert_eq!(&name, b".hle\0\0\0\0");
    let virtual_size = memory.read32(sections + 8).unwrap();
    let rva = memory.read32(sections + 12).unwrap();
    let characteristics = memory.read32(sections + 36).unwrap();
    assert_eq!(virtual_size, 0x1000);
    assert_eq!(rva + virtual_size, SIZE);
    assert_eq!(characteristics & 0x6000_0020, 0x6000_0020); // CODE|READ|EXEC.
    assert_eq!(characteristics & 0x0200_0000, 0); // Not discardable INIT.
    let nt = BASE + memory.read32(BASE + 0x3c).unwrap();
    assert_eq!(memory.read32(nt + 8).unwrap(), 0); // No retail timestamp.
    let mut directories = [0xff; 16 * 8];
    memory.read_bytes(nt + 24 + 96, &mut directories).unwrap();
    assert_eq!(directories, [0; 16 * 8]); // No claimed exports/crypto/resources.
    let entry = BASE + memory.read32(nt + 24 + 16).unwrap();
    assert_eq!(entry, BASE + rva);
    let mut cpu = Cpu::new(entry, 0);
    assert_eq!(cpu.step(&mut memory).unwrap(), StepOutcome::Interrupt(3));
}

#[test]
fn guest_xapi_equivalent_walks_real_pe_headers_and_observes_last_section_not_init() {
    let mut memory = Memory::new();
    kernel_image::install(&mut memory).unwrap();
    const CODE: u32 = 0x20000;
    memory.map_virtual_zeroed(CODE, 4096).unwrap();
    let mut code = vec![0xbb]; // mov ebx,kernel base
    code.extend(BASE.to_le_bytes());
    code.extend([
        0x8b, 0x43, 0x3c, // mov eax,[ebx+e_lfanew]
        0x03, 0xc3, // add eax,ebx -> NT headers
        0x0f, 0xb7, 0x48, 0x06, // movzx ecx,word [eax+NumberOfSections]
        0x0f, 0xb7, 0x50, 0x14, // movzx edx,word [eax+SizeOfOptionalHeader]
        0x6b, 0xc9, 0x28, // imul ecx,ecx,40
        0x03, 0xc2, // add eax,edx
        0x03, 0xc1, // add eax,ecx
        0x83, 0xe8, 0x10, // sub eax,16 -> last section (24+40*(n-1))
        0x81, 0x38, b'I', b'N', b'I', b'T', // cmp dword [eax],'INIT'
        0x0f, 0x94, 0xc0, // sete al
        0x0f, 0xb6, 0xc0, // movzx eax,al
    ]);
    memory.write_bytes(CODE, &code).unwrap();
    let mut cpu = Cpu::new(CODE, 0);
    for _ in 0..12 {
        assert_eq!(cpu.step(&mut memory).unwrap(), StepOutcome::Continue);
    }
    assert_eq!(cpu.eip, CODE + code.len() as u32);
    assert_eq!(cpu.regs[EAX], 0); // HLE has no discarded INIT code to truncate.
}

#[test]
fn title_header_user_va_and_cached_kernel_header_have_distinct_physical_storage() {
    let mut memory = Memory::new();
    const TITLE: u32 = 0x10000;
    memory.map_virtual_zeroed(TITLE, 4096).unwrap();
    memory.write_bytes(TITLE, b"XBEH").unwrap();
    memory.write32(TITLE + 0x3c, 0xdead_beef).unwrap();
    kernel_image::install(&mut memory).unwrap();
    assert_eq!(memory.read32(TITLE).unwrap(), u32::from_le_bytes(*b"XBEH"));
    assert_eq!(memory.read32(TITLE + 0x3c).unwrap(), 0xdead_beef);
    assert_eq!(memory.read16(BASE).unwrap(), 0x5a4d);
    assert_eq!(memory.read32(BASE + 0x3c).unwrap(), 0x40);
    assert_ne!(
        memory.physical_address(TITLE).unwrap(),
        memory.physical_address(BASE).unwrap()
    );
    assert_eq!(memory.physical_address(BASE).unwrap(), 0x10000);
    assert_eq!(memory.read_physical32(0x1003c).unwrap(), 0x40);
    memory.write32(TITLE + 0x3c, 0x0123_4567).unwrap();
    assert_eq!(memory.read32(BASE + 0x3c).unwrap(), 0x40);
}

#[test]
fn preflight_checks_both_physical_pages_before_mapping_or_overwriting_any_bytes() {
    for occupied in [BASE, BASE + 0x1000] {
        let mut memory = Memory::new();
        memory.map_zeroed(occupied, 4096).unwrap();
        memory.write32(occupied, 0x1234_5678).unwrap();
        assert_eq!(
            kernel_image::install(&mut memory),
            Err(KernelImageError::AddressConflict(occupied))
        );
        assert_eq!(memory.mapped_bytes(), 4096);
        assert_eq!(memory.read32(occupied).unwrap(), 0x1234_5678);
        assert!(
            memory
                .read8(if occupied == BASE {
                    BASE + 0x1000
                } else {
                    BASE
                })
                .is_err()
        );
    }
}

#[test]
fn reinstall_is_an_explicit_conflict_and_keeps_the_existing_descriptor() {
    let mut memory = Memory::new();
    kernel_image::install(&mut memory).unwrap();
    let mut original = vec![0; SIZE as usize];
    memory.read_bytes(BASE, &mut original).unwrap();
    assert_eq!(
        kernel_image::install(&mut memory),
        Err(KernelImageError::AddressConflict(BASE))
    );
    let mut after = vec![0; SIZE as usize];
    memory.read_bytes(BASE, &mut after).unwrap();
    assert_eq!(original, after);
    assert_eq!(memory.mapped_bytes(), SIZE as usize);
}
