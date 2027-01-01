// The IA-32 integer set beyond the first startup subset. Expected values are
// worked from the Intel SDM instruction pages, defined flags only.
use xbox::cpu::{
    AF, CF, Cpu, CpuError, EAX, EBP, EBX, ECX, EDI, EDX, ESI, ESP, OF, StepOutcome, ZF,
};
use xbox::memory::Memory;

fn machine(code: &[u8]) -> (Cpu, Memory) {
    let mut memory = Memory::new();
    memory.map_zeroed(0x1000, 0x4000).unwrap();
    memory.write_bytes(0x1000, code).unwrap();
    (Cpu::new(0x1000, 0x5000), memory)
}

fn run(cpu: &mut Cpu, memory: &mut Memory, limit: usize) {
    for _ in 0..limit {
        if cpu.step(memory).unwrap() == StepOutcome::Halted {
            return;
        }
    }
    panic!("did not halt in {limit} steps");
}

fn flag(cpu: &Cpu, bit: u32) -> bool {
    cpu.eflags & bit != 0
}

#[test]
fn rotates_through_and_around_with_their_carry_and_overflow() {
    // mov al,0x81; rol al,1; hlt
    let (mut cpu, mut memory) = machine(&[0xb0, 0x81, 0xd0, 0xc0, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xff, 0x03);
    assert!(flag(&cpu, CF) && flag(&cpu, OF));
    // mov al,0x81; ror al,1
    let (mut cpu, mut memory) = machine(&[0xb0, 0x81, 0xd0, 0xc8, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xff, 0xc0);
    assert!(flag(&cpu, CF) && !flag(&cpu, OF));
    // stc; mov al,0x80; rcl al,1
    let (mut cpu, mut memory) = machine(&[0xf9, 0xb0, 0x80, 0xd0, 0xd0, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xff, 0x01);
    assert!(flag(&cpu, CF) && flag(&cpu, OF));
    // clc; mov al,1; rcr al,1
    let (mut cpu, mut memory) = machine(&[0xf8, 0xb0, 0x01, 0xd0, 0xd8, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xff, 0);
    assert!(flag(&cpu, CF) && !flag(&cpu, OF));
    // mov eax,0x80000001; rol eax,4; rcr ax,cl with cl=17 is a no-op (mod 17)
    let (mut cpu, mut memory) = machine(&[
        0xb8, 1, 0, 0, 0x80, 0xc1, 0xc0, 4, 0xb1, 17, 0x66, 0xd3, 0xd8, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 6);
    assert_eq!(cpu.regs[EAX], 0x18);
    assert!(!flag(&cpu, CF));
}

#[test]
fn repne_scasb_measures_a_string_and_repe_cmpsb_finds_the_first_difference() {
    // edi=0x3000 "abc\0"; al=0; ecx=-1; repne scasb
    let (mut cpu, mut memory) = machine(&[
        0xbf, 0, 0x30, 0, 0, 0x31, 0xc0, 0xb9, 0xff, 0xff, 0xff, 0xff, 0xf2, 0xae, 0xf4,
    ]);
    memory.write_bytes(0x3000, b"abc\0").unwrap();
    run(&mut cpu, &mut memory, 20);
    assert_eq!(cpu.regs[ECX], (-5i32) as u32);
    assert_eq!(cpu.regs[EDI], 0x3004);
    assert!(flag(&cpu, ZF));
    // esi=0x3000 "abcd", edi=0x3100 "abxd", ecx=4; repe cmpsb
    let (mut cpu, mut memory) = machine(&[
        0xbe, 0, 0x30, 0, 0, 0xbf, 0, 0x31, 0, 0, 0xb9, 4, 0, 0, 0, 0xf3, 0xa6, 0xf4,
    ]);
    memory.write_bytes(0x3000, b"abcd").unwrap();
    memory.write_bytes(0x3100, b"abxd").unwrap();
    run(&mut cpu, &mut memory, 20);
    assert_eq!(cpu.regs[ECX], 1);
    assert_eq!((cpu.regs[ESI], cpu.regs[EDI]), (0x3003, 0x3103));
    assert!(!flag(&cpu, ZF));
    // CF from "c" - "x": borrow.
    assert!(flag(&cpu, CF));
}

#[test]
fn lods_and_sixteen_bit_rep_movs_and_stos() {
    // esi=0x3000; lodsd; edi=0x3100; ecx=3; rep movsw (from 0x3004); mov ax,0x7777; stosw
    let (mut cpu, mut memory) = machine(&[
        0xbe, 0, 0x30, 0, 0, 0xad, 0xbf, 0, 0x31, 0, 0, 0xb9, 3, 0, 0, 0, 0xf3, 0x66, 0xa5, 0x66,
        0xb8, 0x77, 0x77, 0x66, 0xab, 0xf4,
    ]);
    memory
        .write_bytes(0x3000, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12])
        .unwrap();
    run(&mut cpu, &mut memory, 20);
    assert_eq!(cpu.regs[EAX] & 0xffff, 0x7777);
    let mut copy = [0; 8];
    memory.read_bytes(0x3100, &mut copy).unwrap();
    assert_eq!(copy, [5, 6, 7, 8, 9, 10, 0x77, 0x77]);
    assert_eq!(cpu.regs[ECX], 0);
    assert_eq!(cpu.regs[ESI], 0x300a);
}

#[test]
fn rep_with_a_zero_count_changes_nothing() {
    // xor ecx,ecx; cmp al,al (ZF=1 via xor eax,eax); repne scasb
    let (mut cpu, mut memory) = machine(&[0x31, 0xc9, 0xbf, 0, 0x30, 0, 0, 0xf2, 0xae, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EDI], 0x3000);
    // xor ecx,ecx set ZF; the zero-count scan leaves it.
    assert!(flag(&cpu, ZF));
}

#[test]
fn bit_tests_reach_beyond_the_addressed_dword_with_a_register_offset() {
    // mov eax,35; bts [0x3000],eax; mov eax,0x10; bt eax,4 (imm); btr eax,4; btc eax,0
    let (mut cpu, mut memory) = machine(&[
        0xb8, 35, 0, 0, 0, 0x0f, 0xab, 0x05, 0, 0x30, 0, 0, 0xb8, 0x10, 0, 0, 0, 0x0f, 0xba, 0xe0,
        4, 0x0f, 0xba, 0xf0, 4, 0x0f, 0xba, 0xf8, 0, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 10);
    assert_eq!(memory.read32(0x3000), Ok(0));
    assert_eq!(memory.read32(0x3004), Ok(8));
    assert_eq!(cpu.regs[EAX], 1);
    assert!(!flag(&cpu, CF));
    // A negative register offset selects a lower dword.
    // mov eax,-1; bt [0x3004],eax → bit 31 of 0x3000
    let (mut cpu, mut memory) = machine(&[
        0xb8, 0xff, 0xff, 0xff, 0xff, 0x0f, 0xa3, 0x05, 4, 0x30, 0, 0, 0xf4,
    ]);
    memory.write32(0x3000, 0x8000_0000).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert!(flag(&cpu, CF));
}

#[test]
fn bit_scans_and_a_zero_source_keeps_the_destination() {
    // mov eax,0xf0; bsf ecx,eax; bsr edx,eax; xor eax,eax; mov ebx,7; bsf ebx,eax
    let (mut cpu, mut memory) = machine(&[
        0xb8, 0xf0, 0, 0, 0, 0x0f, 0xbc, 0xc8, 0x0f, 0xbd, 0xd0, 0x31, 0xc0, 0xbb, 7, 0, 0, 0,
        0x0f, 0xbc, 0xd8, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 10);
    assert_eq!((cpu.regs[ECX], cpu.regs[EDX]), (4, 7));
    assert_eq!(cpu.regs[EBX], 7);
    assert!(flag(&cpu, ZF));
}

#[test]
fn double_precision_shifts_fill_from_the_second_register() {
    // mov eax,0x12345678; mov edx,0x9abcdef0; shld eax,edx,8
    let (mut cpu, mut memory) = machine(&[
        0xb8, 0x78, 0x56, 0x34, 0x12, 0xba, 0xf0, 0xde, 0xbc, 0x9a, 0x0f, 0xa4, 0xd0, 8, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX], 0x3456_789a);
    assert!(!flag(&cpu, CF));
    // mov eax,0x12345678; mov edx,0x9abcdef1; mov cl,4; shrd eax,edx,cl
    let (mut cpu, mut memory) = machine(&[
        0xb8, 0x78, 0x56, 0x34, 0x12, 0xba, 0xf1, 0xde, 0xbc, 0x9a, 0xb1, 4, 0x0f, 0xad, 0xd0, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 6);
    assert_eq!(cpu.regs[EAX], 0x1123_4567);
    assert!(flag(&cpu, CF));
}

#[test]
fn compare_exchange_and_exchange_add_with_lock() {
    // mov eax,5; mov ecx,9; lock cmpxchg [0x3000],ecx (equal); mov eax,6;
    // cmpxchg [0x3000],ecx (unequal); mov ebx,3; lock xadd [0x3004],ebx
    let (mut cpu, mut memory) = machine(&[
        0xb8, 5, 0, 0, 0, 0xb9, 9, 0, 0, 0, 0xf0, 0x0f, 0xb1, 0x0d, 0, 0x30, 0, 0, 0xb8, 6, 0, 0,
        0, 0x0f, 0xb1, 0x0d, 0, 0x30, 0, 0, 0xbb, 3, 0, 0, 0, 0xf0, 0x0f, 0xc1, 0x1d, 4, 0x30, 0,
        0, 0xf4,
    ]);
    memory.write32(0x3000, 5).unwrap();
    memory.write32(0x3004, 10).unwrap();
    run(&mut cpu, &mut memory, 10);
    assert_eq!(memory.read32(0x3000), Ok(9));
    assert_eq!(cpu.regs[EAX], 9);
    assert!(!flag(&cpu, ZF));
    assert_eq!(memory.read32(0x3004), Ok(13));
    assert_eq!(cpu.regs[EBX], 10);
}

#[test]
fn compare_exchange_8_bytes() {
    // edx:eax = 1:2; ecx:ebx = 3:4; cmpxchg8b [0x3000] twice
    let code = [
        0xba, 1, 0, 0, 0, 0xb8, 2, 0, 0, 0, 0xb9, 3, 0, 0, 0, 0xbb, 4, 0, 0, 0, 0x0f, 0xc7, 0x0d,
        0, 0x30, 0, 0, 0x0f, 0xc7, 0x0d, 0, 0x30, 0, 0, 0xf4,
    ];
    let (mut cpu, mut memory) = machine(&code);
    memory.write32(0x3000, 2).unwrap();
    memory.write32(0x3004, 1).unwrap();
    run(&mut cpu, &mut memory, 10);
    assert_eq!(
        (memory.read32(0x3000), memory.read32(0x3004)),
        (Ok(4), Ok(3))
    );
    // The second compare fails and loads the new value into EDX:EAX.
    assert_eq!((cpu.regs[EDX], cpu.regs[EAX]), (3, 4));
    assert!(!flag(&cpu, ZF));
}

#[test]
fn byte_swap_conditional_move_and_sixteen_bit_increment_of_memory() {
    // mov eax,0x11223344; bswap eax; xor ecx,ecx; mov edx,5; cmovz ecx,edx;
    // cmovnz ebx,edx; inc word [0x3000]
    let (mut cpu, mut memory) = machine(&[
        0xb8, 0x44, 0x33, 0x22, 0x11, 0x0f, 0xc8, 0x31, 0xc9, 0xba, 5, 0, 0, 0, 0x0f, 0x44, 0xca,
        0x0f, 0x45, 0xda, 0x66, 0xff, 0x05, 0, 0x30, 0, 0, 0xf4,
    ]);
    memory.write32(0x3000, 0x0001_ffff).unwrap();
    run(&mut cpu, &mut memory, 10);
    assert_eq!(cpu.regs[EAX], 0x4433_2211);
    assert_eq!((cpu.regs[ECX], cpu.regs[EBX]), (5, 0));
    // The word wraps without carrying into the next one.
    assert_eq!(memory.read32(0x3000), Ok(0x0001_0000));
    assert!(flag(&cpu, ZF));
}

#[test]
fn byte_and_word_multiply_and_divide() {
    // mov ax,0x00ff; mov bl,2; mul bl
    let (mut cpu, mut memory) = machine(&[0x66, 0xb8, 0xff, 0, 0xb3, 2, 0xf6, 0xe3, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xffff, 0x01fe);
    assert!(flag(&cpu, CF) && flag(&cpu, OF));
    // mov ax,0x0101; div bl (bl=2)
    let (mut cpu, mut memory) = machine(&[0x66, 0xb8, 1, 1, 0xb3, 2, 0xf6, 0xf3, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xffff, 0x0180);
    // dx:ax = -7; cx = 2; idiv cx → ax = -3, dx = -1
    let (mut cpu, mut memory) = machine(&[
        0x66, 0xba, 0xff, 0xff, 0x66, 0xb8, 0xf9, 0xff, 0x66, 0xb9, 2, 0, 0x66, 0xf7, 0xf9, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 6);
    assert_eq!(
        (cpu.regs[EAX] & 0xffff, cpu.regs[EDX] & 0xffff),
        (0xfffd, 0xffff)
    );
    // mov ax,0x0200; div bl (bl=2): the quotient does not fit AL
    let (mut cpu, mut memory) = machine(&[0x66, 0xb8, 0, 2, 0xb3, 2, 0xf6, 0xf3, 0xf4]);
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::DivideError { .. })
    ));
    assert_eq!(cpu, before);
    // imul cx,ax,-3 (16-bit, three operands) with ax=0x4000 overflows
    let (mut cpu, mut memory) = machine(&[0x66, 0xb8, 0, 0x40, 0x66, 0x6b, 0xc8, 0xfd, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[ECX] & 0xffff, 0x4000);
    assert!(flag(&cpu, CF) && flag(&cpu, OF));
}

#[test]
fn cpuid_describes_the_xbox_pentium_iii_and_rdtsc_counts_instructions() {
    // xor eax,eax; cpuid; hlt
    let (mut cpu, mut memory) = machine(&[0x31, 0xc0, 0x0f, 0xa2, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    let mut vendor = Vec::new();
    for reg in [EBX, EDX, ECX] {
        vendor.extend_from_slice(&cpu.regs[reg].to_le_bytes());
    }
    assert_eq!(vendor, b"GenuineIntel");
    // mov eax,1; cpuid
    let (mut cpu, mut memory) = machine(&[0xb8, 1, 0, 0, 0, 0x0f, 0xa2, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX], 0x68a);
    assert_ne!(cpu.regs[EDX] & (1 << 25), 0, "SSE");
    assert_eq!(cpu.regs[EDX] & (1 << 26), 0, "no SSE2");
    // rdtsc; mov ebx,eax; nop; nop; rdtsc
    let (mut cpu, mut memory) = machine(&[0x0f, 0x31, 0x89, 0xc3, 0x90, 0x90, 0x0f, 0x31, 0xf4]);
    run(&mut cpu, &mut memory, 10);
    assert_eq!(cpu.regs[EAX] - cpu.regs[EBX], 4);
}

#[test]
fn enter_pusha_popa_and_pop_to_memory_relative_to_esp() {
    // mov ebp,0x4800; enter 16,0; pusha; mov eax,1; popa; leave; hlt
    let (mut cpu, mut memory) = machine(&[
        0xbd, 0, 0x48, 0, 0, 0xc8, 16, 0, 0, 0x60, 0xb8, 1, 0, 0, 0, 0x61, 0xc9, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 10);
    assert_eq!(cpu.regs[ESP], 0x5000);
    assert_eq!(cpu.regs[EBP], 0x4800);
    assert_eq!(cpu.regs[EAX], 0);
    // push 7; push 9; pop dword [esp]: stored at ESP after the pop.
    let (mut cpu, mut memory) = machine(&[0x6a, 7, 0x6a, 9, 0x8f, 0x04, 0x24, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[ESP], 0x4ffc);
    assert_eq!(memory.read32(0x4ffc), Ok(9));
    // enter 8,2 with a nesting level copies the outer frame pointer.
    let (mut cpu, mut memory) = machine(&[0xbd, 0, 0x48, 0, 0, 0xc8, 8, 0, 2, 0xf4]);
    memory.write32(0x47fc, 0xabcd).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EBP], 0x4ffc);
    assert_eq!(memory.read32(0x4ff8), Ok(0xabcd));
    assert_eq!(memory.read32(0x4ff4), Ok(0x4ffc));
    assert_eq!(cpu.regs[ESP], 0x4ff4 - 8);
}

#[test]
fn loop_forms_and_jecxz() {
    // mov ecx,3; xor eax,eax; l: inc eax; loop l; jecxz +1; hlt; hlt
    let (mut cpu, mut memory) = machine(&[
        0xb9, 3, 0, 0, 0, 0x31, 0xc0, 0x40, 0xe2, 0xfd, 0xe3, 1, 0xf4, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 20);
    assert_eq!(cpu.regs[EAX], 3);
    assert_eq!(cpu.eip, 0x100e);
}

#[test]
fn decimal_adjust_and_flag_byte_transfers() {
    // mov al,0x79; add al,0x35; daa
    let (mut cpu, mut memory) = machine(&[0xb0, 0x79, 0x04, 0x35, 0x27, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xff, 0x14);
    assert!(flag(&cpu, CF) && flag(&cpu, AF));
    // mov al,0x35; sub al,0x47; das → 0x88, CF
    let (mut cpu, mut memory) = machine(&[0xb0, 0x35, 0x2c, 0x47, 0x2f, 0xf4]);
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX] & 0xff, 0x88);
    assert!(flag(&cpu, CF));
    // stc; lahf; clc; sahf; cmc
    let (mut cpu, mut memory) = machine(&[0xf9, 0x9f, 0xf8, 0x9e, 0xf5, 0xf4]);
    run(&mut cpu, &mut memory, 10);
    assert!(!flag(&cpu, CF));
    assert_eq!((cpu.regs[EAX] >> 8) & 0xff, 0x03);
}

#[test]
fn ud2_and_sse2_stay_explicit_stops() {
    let (mut cpu, mut memory) = machine(&[0x0f, 0x0b]);
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Invalid { .. })
    ));
    assert_eq!(cpu, before);
    let (mut cpu, mut memory) = machine(&[0x66, 0x0f, 0x57, 0xc0]);
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Unsupported { .. })
    ));
}
