use xbox::cpu::{
    AF, CF, Cpu, CpuError, DF, EAX, EBP, EBX, ECX, EDI, EDX, ESI, ESP, IF, OF, PF, SF, StepOutcome,
    ZF,
};
use xbox::fpu::{self, Ext80};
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

#[test]
fn counted_loop_preserves_cf_across_inc_and_calls_return() {
    // eax=0; ecx=3; add eax,ecx; dec ecx; jnz loop; call helper; hlt;
    // helper: stc; inc eax; ret.
    let code = [
        0x31, 0xc0, 0xb9, 3, 0, 0, 0, 0x01, 0xc8, 0x49, 0x75, 0xfb, 0xe8, 1, 0, 0, 0, 0xf4, 0xf9,
        0x40, 0xc3,
    ];
    let (mut cpu, mut memory) = machine(&code);
    run(&mut cpu, &mut memory, 40);
    assert_eq!(cpu.regs[EAX], 7);
    assert_eq!(cpu.regs[ECX], 0);
    assert_eq!(cpu.regs[ESP], 0x5000);
    assert_ne!(cpu.eflags & CF, 0);
}

#[test]
fn modrm_sib_displacements_lea_and_little_endian_memory() {
    // mov [ebx+ecx*4-4],eax; mov edx,[same]; lea edi,[ebx+ecx*4-4]; hlt
    let (mut cpu, mut memory) = machine(&[
        0x89, 0x44, 0x8b, 0xfc, 0x8b, 0x54, 0x8b, 0xfc, 0x8d, 0x7c, 0x8b, 0xfc, 0xf4,
    ]);
    cpu.regs[EAX] = 0x1234_abcd;
    cpu.regs[EBX] = 0x2000;
    cpu.regs[ECX] = 3;
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EDX], 0x1234_abcd);
    assert_eq!(cpu.regs[EDI], 0x2008);
    assert_eq!(memory.read8(0x2008).unwrap(), 0xcd);
}

#[test]
fn arithmetic_flags_have_carry_overflow_auxiliary_and_parity() {
    let (mut cpu, mut memory) = machine(&[0xb0, 0x7f, 0x04, 1, 0xf4]);
    run(&mut cpu, &mut memory, 4);
    assert_eq!(cpu.regs[EAX], 0x80);
    assert_eq!(cpu.eflags & (CF | OF | AF | ZF | SF | PF), OF | AF | SF);
    let (mut cpu, mut memory) = machine(&[0xb8, 0xff, 0xff, 0xff, 0xff, 0x05, 1, 0, 0, 0, 0xf4]);
    run(&mut cpu, &mut memory, 4);
    assert_eq!(cpu.regs[EAX], 0);
    assert_eq!(
        cpu.eflags & (CF | OF | AF | ZF | SF | PF),
        CF | AF | ZF | PF
    );
}

#[test]
fn adc_and_sbb_include_incoming_carry_in_result_and_flags() {
    // stc; adc al,0; stc; sbb bl,0; hlt
    let (mut cpu, mut memory) = machine(&[0xf9, 0x14, 0, 0xf9, 0x80, 0xdb, 0, 0xf4]);
    cpu.regs[EAX] = 0x7f;
    cpu.regs[EBX] = 0x80;
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.regs[EAX], 0x80);
    assert_eq!(cpu.eflags & (CF | OF | AF | SF | ZF | PF), OF | AF | SF);
    run(&mut cpu, &mut memory, 4);
    assert_eq!(cpu.regs[EBX], 0x7f);
    assert_eq!(cpu.eflags & (CF | OF | AF | SF | ZF | PF), OF | AF);
}

#[test]
fn signed_and_unsigned_conditions_are_distinct() {
    // cmp eax,1; setl bl; setb cl; setge dl; near jl skips ud2; hlt
    let (mut cpu, mut memory) = machine(&[
        0x83, 0xf8, 1, 0x0f, 0x9c, 0xc3, 0x0f, 0x92, 0xc1, 0x0f, 0x9d, 0xc2, 0x0f, 0x8c, 2, 0, 0,
        0, 0x0f, 0x0b, 0xf4,
    ]);
    cpu.regs[EAX] = u32::MAX;
    run(&mut cpu, &mut memory, 8);
    assert_eq!(cpu.regs[EBX], 1);
    assert_eq!(cpu.regs[ECX], 0);
    assert_eq!(cpu.regs[EDX], 0);
}

#[test]
fn ah_and_byte_movzx_do_not_overwrite_adjacent_register_bytes() {
    let (mut cpu, mut memory) = machine(&[
        0xb8, 0x44, 0x33, 0x22, 0x11, 0xb4, 0x80, 0x0f, 0xbe, 0xd4, 0x0f, 0xb6, 0xdc, 0xf4,
    ]);
    run(&mut cpu, &mut memory, 8);
    assert_eq!(cpu.regs[EAX], 0x1122_8044);
    assert_eq!(cpu.regs[EDX], 0xffff_ff80);
    assert_eq!(cpu.regs[EBX], 0x80);
}

#[test]
fn cdq_and_idiv_produce_signed_quotient_and_remainder() {
    let (mut cpu, mut memory) = machine(&[0x99, 0xf7, 0xf9, 0xf4]);
    cpu.regs[EAX] = (-17i32) as u32;
    cpu.regs[ECX] = 5;
    run(&mut cpu, &mut memory, 4);
    assert_eq!(cpu.regs[EAX], (-3i32) as u32);
    assert_eq!(cpu.regs[EDX], (-2i32) as u32);
}

#[test]
fn divide_errors_do_not_panic_or_change_cpu() {
    let (mut cpu, mut memory) = machine(&[0xf7, 0xf9]);
    cpu.regs[EAX] = 10;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::DivideError { .. })
    ));
    assert_eq!(cpu, before);
    cpu.regs[EDX] = 0x8000_0000;
    cpu.regs[ECX] = u32::MAX;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::DivideError { .. })
    ));
    assert_eq!(cpu, before);
}

#[test]
fn rep_movsd_executes_one_iteration_per_budget_step() {
    let (mut cpu, mut memory) = machine(&[0xf3, 0xa5, 0xf4]);
    cpu.regs[ESI] = 0x2000;
    cpu.regs[EDI] = 0x3000;
    cpu.regs[ECX] = 2;
    memory.write32(0x2000, 0xaabb_ccdd).unwrap();
    memory.write32(0x2004, 0x1234_5678).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.eip, 0x1000);
    assert_eq!(cpu.regs[ECX], 1);
    assert_eq!(memory.read32(0x3000).unwrap(), 0xaabb_ccdd);
    run(&mut cpu, &mut memory, 3);
    assert_eq!(memory.read32(0x3004).unwrap(), 0x1234_5678);
    assert_eq!(cpu.regs[ESI], 0x2008);
    assert_eq!(cpu.regs[EDI], 0x3008);
}

#[test]
fn zero_count_rep_does_not_access_unmapped_data_and_df_goes_backward() {
    let (mut cpu, mut memory) = machine(&[0xf3, 0xaa, 0xf4]);
    run(&mut cpu, &mut memory, 3);
    let (mut cpu, mut memory) = machine(&[0xfd, 0xab, 0xf4]);
    cpu.regs[EDI] = 0x3004;
    cpu.regs[EAX] = 7;
    run(&mut cpu, &mut memory, 4);
    assert_ne!(cpu.eflags & DF, 0);
    assert_eq!(cpu.regs[EDI], 0x3000);
    assert_eq!(memory.read32(0x3004).unwrap(), 7);
}

#[test]
fn indirect_call_and_ret_imm_restore_argument_stack() {
    // push 7; call eax; hlt; helper: mov eax,[esp+4]; ret 4
    let (mut cpu, mut memory) =
        machine(&[0x6a, 7, 0xff, 0xd0, 0xf4, 0x8b, 0x44, 0x24, 4, 0xc2, 4, 0]);
    cpu.regs[EAX] = 0x1005;
    run(&mut cpu, &mut memory, 10);
    assert_eq!(cpu.regs[EAX], 7);
    assert_eq!(cpu.regs[ESP], 0x5000);
}

#[test]
fn leave_uses_ebp_and_sib_without_base_is_absolute_plus_scaled_index() {
    let (mut cpu, mut memory) = machine(&[0x8d, 0x3c, 0x8d, 0x00, 0x20, 0, 0, 0xc9, 0xf4]);
    cpu.regs[ECX] = 3;
    cpu.regs[EBP] = 0x4000;
    memory.write32(0x4000, 0x1234).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EDI], 0x200c);
    assert_eq!(cpu.regs[ESP], 0x4004);
    assert_eq!(cpu.regs[EBP], 0x1234);
}

#[test]
fn unsupported_prefix_sse_and_x87_are_explicit_and_cpu_is_unchanged() {
    for code in [
        &[0x67, 0x90][..],
        &[0x65, 0xa1, 0, 0, 0, 0][..],
        // MOVUPD is SSE2; D9 D9 is a reserved x87 encoding.
        &[0x66, 0x0f, 0x10, 0xc0][..],
        &[0xd9, 0xd9][..],
    ] {
        let (mut cpu, mut memory) = machine(code);
        let before = cpu;
        assert!(matches!(
            cpu.step(&mut memory),
            Err(CpuError::Unsupported { eip: 0x1000, .. })
        ));
        assert_eq!(cpu, before);
    }
}

#[test]
fn memory_failure_restores_cpu_state() {
    let (mut cpu, mut memory) = machine(&[0x50]);
    cpu.regs[ESP] = 0x9000;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory { eip: 0x1000, .. })
    ));
    assert_eq!(cpu, before);
}

#[test]
fn shifts_mask_counts_and_zero_preserves_every_flag() {
    for count in [0, 32] {
        let (mut cpu, mut memory) = machine(&[0xc1, 0xe8, count, 0xf4]);
        cpu.regs[EAX] = 0x8000_0001;
        cpu.eflags = 2 | CF | PF | AF | ZF | SF | OF | DF;
        let flags = cpu.eflags;
        run(&mut cpu, &mut memory, 3);
        assert_eq!(cpu.regs[EAX], 0x8000_0001);
        assert_eq!(cpu.eflags, flags);
    }
    let (mut cpu, mut memory) = machine(&[0xc1, 0xe8, 31, 0xf4]);
    cpu.regs[EAX] = 0xc000_0000;
    cpu.eflags |= OF;
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.regs[EAX], 1);
    assert_eq!(cpu.eflags & (CF | OF | SF | ZF | PF), CF | OF);
}

#[test]
fn one_bit_shifts_set_defined_carry_and_overflow() {
    // Each tuple: ModRM, input, output, expected arithmetic flags.
    for (modrm, input, output, flags) in [
        (0xe0, 0x4000_0000, 0x8000_0000, OF | SF | PF),
        (0xe0, 0x8000_0001, 2, CF | OF),
        (0xe8, 0x8000_0001, 0x4000_0000, CF | OF | PF),
        (0xf8, 0x8000_0001, 0xc000_0000, CF | SF | PF),
    ] {
        let (mut cpu, mut memory) = machine(&[0xd1, modrm, 0xf4]);
        cpu.regs[EAX] = input;
        cpu.eflags |= OF;
        run(&mut cpu, &mut memory, 3);
        assert_eq!(cpu.regs[EAX], output);
        assert_eq!(cpu.eflags & (CF | OF | SF | ZF | PF), flags);
    }
}

#[test]
fn cl_shift_and_byte_high_register_sign_extension() {
    // sar ah,cl; shl al,1; shr bl,2; hlt
    let (mut cpu, mut memory) = machine(&[0xd2, 0xfc, 0xd0, 0xe0, 0xc0, 0xeb, 2, 0xf4]);
    cpu.regs[EAX] = 0x1122_8081;
    cpu.regs[EBX] = 0x1234_0080;
    cpu.regs[ECX] = 7;
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX], 0x1122_ff02);
    assert_eq!(cpu.regs[EBX], 0x1234_0020);
    assert_eq!(cpu.regs[ECX], 7);
}

#[test]
fn arithmetic_byte_shift_beyond_width_keeps_sign() {
    let (mut cpu, mut memory) = machine(&[0xc0, 0xf8, 31, 0xf4]);
    cpu.regs[EAX] = 0x1234_0080;
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.regs[EAX], 0x1234_00ff);
    assert_eq!(cpu.eflags & (CF | SF | ZF | PF), CF | SF | PF);
}

#[test]
fn fs_override_translates_moffs_modrm_and_sib_but_not_lea() {
    // mov eax,fs:[0x20]; mov ecx,fs:[ebx+4];
    // mov fs:[ebx+esi*2+8],eax; lea edx,fs:[ebx+4]; hlt
    let code = [
        0x64, 0xa1, 0x20, 0, 0, 0, 0x64, 0x8b, 0x4b, 4, 0x64, 0x89, 0x44, 0x73, 8, 0x64, 0x8d,
        0x53, 4, 0xf4,
    ];
    let (mut cpu, mut memory) = machine(&code);
    cpu.fs_base = 0x2000;
    cpu.regs[EBX] = 0x30;
    cpu.regs[ESI] = 2;
    memory.write32(0x2020, 0x1234_5678).unwrap();
    memory.write32(0x2034, 0xaabb_ccdd).unwrap();
    run(&mut cpu, &mut memory, 6);
    assert_eq!(cpu.regs[EAX], 0x1234_5678);
    assert_eq!(cpu.regs[ECX], 0xaabb_ccdd);
    assert_eq!(memory.read32(0x203c).unwrap(), 0x1234_5678);
    assert_eq!(cpu.regs[EDX], 0x34);
}

#[test]
fn last_segment_override_wins_and_does_not_change_register_operands() {
    // FS then DS reads flat [0x3000]; DS then FS reads fs:[0x3000].
    let (mut cpu, mut memory) = machine(&[
        0x64, 0x3e, 0xa1, 0, 0x30, 0, 0, 0x3e, 0x64, 0x8b, 0x0d, 0, 0x30, 0, 0, 0x64, 0x89, 0xc2,
        0xf4,
    ]);
    cpu.fs_base = 0x1000;
    memory.write32(0x3000, 0x11).unwrap();
    memory.write32(0x4000, 0x22).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX], 0x11);
    assert_eq!(cpu.regs[ECX], 0x22);
    assert_eq!(cpu.regs[EDX], 0x11);
}

#[test]
fn fs_string_override_changes_only_source_and_stack_stays_flat() {
    // rep movsw fs:[esi] -> es:[edi]; fs:push eax; pop edx; fs:stosd; hlt
    let (mut cpu, mut memory) =
        machine(&[0x66, 0xf3, 0x64, 0xa5, 0x64, 0x50, 0x5a, 0x64, 0xab, 0xf4]);
    cpu.fs_base = 0x2000;
    cpu.regs[ESI] = 0x20;
    cpu.regs[EDI] = 0x3000;
    cpu.regs[ECX] = 2;
    cpu.regs[EAX] = 0x9876_5432;
    memory.write32(0x2020, 0x4433_2211).unwrap();
    run(&mut cpu, &mut memory, 8);
    assert_eq!(memory.read32(0x3000).unwrap(), 0x4433_2211);
    assert_eq!(memory.read32(0x3004).unwrap(), 0x9876_5432);
    assert_eq!(cpu.regs[EDX], 0x9876_5432);
    assert_eq!(cpu.regs[ESP], 0x5000);
    assert_eq!(cpu.regs[ESI], 0x24);
}

#[test]
fn word_mov_alu_and_memory_store_preserve_upper_halves() {
    // mov ax,0x7fff; add ax,1; mov [0x3000],ax; hlt
    let (mut cpu, mut memory) = machine(&[
        0x66, 0xb8, 0xff, 0x7f, 0x66, 0x05, 1, 0, 0x66, 0xa3, 0, 0x30, 0, 0, 0xf4,
    ]);
    cpu.regs[EAX] = 0x1234_0000;
    memory.write32(0x3000, 0xaabb_ccdd).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.regs[EAX], 0x1234_8000);
    assert_eq!(memory.read32(0x3000).unwrap(), 0xaabb_8000);
    assert_eq!(
        cpu.eflags & (CF | OF | SF | AF | ZF | PF),
        OF | SF | AF | PF
    );
}

#[test]
fn word_stack_and_fs_word_load_use_two_bytes() {
    // mov ax,fs:[0x20]; push ax; pop bx; sar bx,15; hlt
    let (mut cpu, mut memory) = machine(&[
        0x64, 0x66, 0xa1, 0x20, 0, 0, 0, 0x66, 0x50, 0x66, 0x5b, 0x66, 0xc1, 0xfb, 15, 0xf4,
    ]);
    cpu.fs_base = 0x2000;
    cpu.regs[EAX] = 0x1122_0000;
    cpu.regs[EBX] = 0x3344_0000;
    memory.write16(0x2020, 0x8001).unwrap();
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.regs[ESP], 0x4ffe);
    run(&mut cpu, &mut memory, 4);
    assert_eq!(cpu.regs[EAX], 0x1122_8001);
    assert_eq!(cpu.regs[EBX], 0x3344_ffff);
    assert_eq!(cpu.regs[ESP], 0x5000);
}

#[test]
fn pushfd_popfd_round_trip_and_cli_sti_control_only_if() {
    let (mut cpu, mut memory) = machine(&[0x9c, 0xfa, 0xfc, 0xf8, 0x9d, 0xfb, 0xf4]);
    cpu.eflags = 2 | CF | DF | IF | OF;
    let original = cpu.eflags;
    cpu.step(&mut memory).unwrap();
    assert_eq!(memory.read32(0x4ffc).unwrap(), original);
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.eflags, original & !IF);
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.eflags, original);
    cpu.eflags &= !IF;
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.eflags, original);
}

#[test]
fn flags_stack_images_respect_reserved_and_protected_bits() {
    let (mut cpu, mut memory) = machine(&[0x9c, 0x58, 0x68, 0xff, 0xff, 0xff, 0xff, 0x9d, 0xf4]);
    cpu.eflags = 2 | (1 << 16) | (1 << 17) | (1 << 19) | (1 << 20);
    run(&mut cpu, &mut memory, 6);
    assert_eq!(cpu.regs[EAX], 2 | (1 << 19) | (1 << 20));
    // POPFD preserves VM/VIF/VIP, clears RF, and cannot introduce reserved bits.
    assert_eq!(
        cpu.eflags,
        2 | 0x0024_7fd5 | (1 << 17) | (1 << 19) | (1 << 20)
    );
    let (mut cpu, mut memory) = machine(&[0x66, 0x68, 0, 0, 0x66, 0x9d, 0xf4]);
    cpu.eflags = 2 | IF | CF | (1 << 18) | (1 << 21);
    run(&mut cpu, &mut memory, 4);
    assert_eq!(cpu.eflags, 2 | (1 << 18) | (1 << 21));
    assert_eq!(cpu.regs[ESP], 0x5000);
}

#[test]
fn unimplemented_word_control_flow_and_excess_prefixes_stop_without_changes() {
    for code in [
        &[0x66, 0xe8, 0, 0][..],
        &[0x66, 0xc3][..],
        // F2 0F is SSE2, which the Xbox's Pentium III does not have.
        &[0xf2, 0x0f, 0x58, 0xc0][..],
    ] {
        let (mut cpu, mut memory) = machine(code);
        cpu.fs_base = 0x2000;
        let original = cpu;
        assert!(matches!(
            cpu.step(&mut memory),
            Err(CpuError::Unsupported { .. })
        ));
        assert_eq!(cpu, original);
    }
    let (mut cpu, mut memory) = machine(&[0x66; 16]);
    let original = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Invalid { .. })
    ));
    assert_eq!(cpu, original);
}

#[test]
fn xbox_fpu_defaults_and_control_word_load_store_are_real_state() {
    let (mut cpu, mut memory) = machine(&[
        0xd9, 0x3d, 0, 0x30, 0, 0, 0xd9, 0x2d, 4, 0x30, 0, 0, 0xd9, 0x3d, 8, 0x30, 0, 0, 0xf4,
    ]);
    assert_eq!(cpu.fcw, 0x027f);
    assert_eq!(cpu.fsw, 0);
    assert_eq!(cpu.mxcsr, 0x1f80);
    assert_eq!(cpu.xmm, [0; 8]);
    memory.write16(0x3004, 0x007f).unwrap();
    memory.write32(0x3008, 0xaabb_ccdd).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(memory.read16(0x3000).unwrap(), 0x027f);
    assert_eq!(cpu.fcw, 0x007f);
    assert_eq!(memory.read32(0x3008).unwrap(), 0xaabb_007f);
}

#[test]
fn pending_x87_exception_stops_wait_but_no_wait_clear_can_recover() {
    let (mut cpu, mut memory) = machine(&[0x9b, 0xdb, 0xe2, 0x9b, 0xf4]);
    cpu.fcw = 0x027e;
    cpu.fsw = 0x9581;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::FloatingPoint { eip: 0x1000, .. })
    ));
    assert_eq!(cpu, before);
    cpu.eip = 0x1001;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.fsw, 0x1500); // TOP/condition bits preserved; B/ES/IE cleared.
    run(&mut cpu, &mut memory, 3);
}

#[test]
fn fldcw_defers_newly_unmasked_exception_to_following_wait() {
    let (mut cpu, mut memory) = machine(&[0xd9, 0x2d, 0, 0x30, 0, 0, 0x9b]);
    cpu.fsw = 1;
    memory.write16(0x3000, 0x027e).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.fcw, 0x027e);
    assert_eq!(cpu.fsw, 1);
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::FloatingPoint { eip: 0x1006, .. })
    ));
    assert_eq!(cpu, before);
}

#[test]
fn non_waiting_status_control_stores_work_with_pending_exception() {
    // fnstcw fs:[0x20]; fnstsw ax; fnstsw fs:[0x24]; hlt
    let (mut cpu, mut memory) = machine(&[
        0x64, 0xd9, 0x3d, 0x20, 0, 0, 0, 0xdf, 0xe0, 0x64, 0xdd, 0x3d, 0x24, 0, 0, 0, 0xf4,
    ]);
    cpu.fs_base = 0x2000;
    cpu.fcw = 0x027e;
    cpu.fsw = 0x0581;
    cpu.regs[EAX] = 0x1122_0000;
    run(&mut cpu, &mut memory, 5);
    assert_eq!(memory.read16(0x2020).unwrap(), 0x027e);
    assert_eq!(memory.read16(0x2024).unwrap(), 0x0581);
    assert_eq!(cpu.regs[EAX], 0x1122_0581);
    assert_eq!(cpu.fsw, 0x0581);
}

#[test]
fn fninit_restores_architectural_control_without_touching_sse_state() {
    let (mut cpu, mut memory) = machine(&[0xdb, 0xe3, 0xf4]);
    cpu.fcw = 0;
    cpu.fsw = 0xffff;
    cpu.xmm[2] = 0x1234;
    cpu.mxcsr = 0x3f80;
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.fcw, 0x037f);
    assert_eq!(cpu.fsw, 0);
    assert_eq!(cpu.xmm[2], 0x1234);
    assert_eq!(cpu.mxcsr, 0x3f80);
}

#[test]
fn xorps_is_128_bit_logic_and_does_not_touch_mxcsr_or_integer_flags() {
    let (mut cpu, mut memory) = machine(&[0x0f, 0x57, 0xc1, 0xf4]);
    cpu.xmm[0] = 0x11223344_55667788_99aabbcc_ddeeff00;
    cpu.xmm[1] = 0xffeeddcc_bbaa9988_77665544_33221100;
    cpu.regs[EAX] = 0x1234;
    cpu.eflags = 2 | CF | OF | ZF;
    cpu.mxcsr = 0x5f80;
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.xmm[0], 0xeeccee88_eeccee00_eeccee88_eeccee00u128);
    assert_eq!(cpu.regs[EAX], 0x1234);
    assert_eq!(cpu.eflags, 2 | CF | OF | ZF);
    assert_eq!(cpu.mxcsr, 0x5f80);
}

#[test]
fn movss_register_and_memory_forms_have_distinct_upper_lane_rules() {
    // movss xmm0,xmm1; movss xmm3,xmm2 (store opcode); movss xmm4,[0x3000]; hlt
    let (mut cpu, mut memory) = machine(&[
        0xf3, 0x0f, 0x10, 0xc1, 0xf3, 0x0f, 0x11, 0xd3, 0xf3, 0x0f, 0x10, 0x25, 0, 0x30, 0, 0, 0xf4,
    ]);
    cpu.xmm[0] = 0x11112222_33334444_55556666_77778888;
    cpu.xmm[1] = 0x99990000_aaaabbbb_ccccdddd_eeeeffff;
    cpu.xmm[2] = 0x12345678;
    cpu.xmm[3] = 0x11112222_33334444_55556666_00000000;
    cpu.xmm[4] = u128::MAX;
    memory.write32(0x3000, 0x87654321).unwrap();
    run(&mut cpu, &mut memory, 5);
    assert_eq!(cpu.xmm[0], 0x11112222_33334444_55556666_eeeeffff);
    assert_eq!(cpu.xmm[3], 0x11112222_33334444_55556666_12345678);
    assert_eq!(cpu.xmm[4], 0x87654321);
}

#[test]
fn sse_memory_uses_fs_and_movss_store_writes_only_four_bytes() {
    // xorps xmm0,fs:[0x20]; movss fs:[0x34],xmm0; hlt
    let (mut cpu, mut memory) = machine(&[
        0x64, 0x0f, 0x57, 0x05, 0x20, 0, 0, 0, 0x64, 0xf3, 0x0f, 0x11, 0x05, 0x34, 0, 0, 0, 0xf4,
    ]);
    cpu.fs_base = 0x2000;
    cpu.xmm[0] = u128::MAX;
    memory
        .write_bytes(
            0x2020,
            &0x11223344_55667788_99aabbcc_ddeeff00u128.to_le_bytes(),
        )
        .unwrap();
    memory.write32(0x2038, 0xaabb_ccdd).unwrap();
    run(&mut cpu, &mut memory, 4);
    assert_eq!(cpu.xmm[0], 0xeeddccbb_aa998877_66554433_221100ff);
    assert_eq!(memory.read32(0x2034).unwrap(), 0x2211_00ff);
    assert_eq!(memory.read32(0x2038).unwrap(), 0xaabb_ccdd);
}

#[test]
fn xorps_memory_requires_alignment_and_unknown_fp_math_stops() {
    let (mut cpu, mut memory) = machine(&[0x0f, 0x57, 0x05, 1, 0x30, 0, 0]);
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Alignment {
            address: 0x3001,
            ..
        })
    ));
    assert_eq!(cpu, before);
    for code in [
        &[0xd9, 0xd9][..],
        // ADDSD and XORPD are SSE2.
        &[0xf2, 0x0f, 0x58, 0xc1][..],
        &[0x66, 0x0f, 0x57, 0xc0][..],
    ] {
        let (mut cpu, mut memory) = machine(code);
        let before = cpu;
        assert!(matches!(
            cpu.step(&mut memory),
            Err(CpuError::Unsupported { .. })
        ));
        assert_eq!(cpu, before);
    }
}

fn logical_st(cpu: &Cpu, index: usize) -> Ext80 {
    cpu.st[((usize::from(cpu.fsw >> 11) & 7) + index) & 7]
}

#[test]
fn fild64_preserves_integer_bits_then_fmul_honors_pc53() {
    // fild qword[3000]; fmul dword[3008]; fstp qword[3010]; hlt
    let (mut cpu, mut memory) = machine(&[
        0xdf, 0x2d, 0, 0x30, 0, 0, 0xd8, 0x0d, 8, 0x30, 0, 0, 0xdd, 0x1d, 0x10, 0x30, 0, 0, 0xf4,
    ]);
    memory
        .write_bytes(0x3000, &((1i64 << 53) + 1).to_le_bytes())
        .unwrap();
    memory.write32(0x3008, 0x3f80_0000).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(
        logical_st(&cpu, 0),
        Ext80 {
            sign_exponent: 0x4034,
            significand: 0x8000_0000_0000_0400
        }
    );
    assert_eq!(cpu.fsw & 0x3f, 0);
    assert_eq!(cpu.ftw, 0x3fff);
    cpu.step(&mut memory).unwrap();
    assert_eq!(logical_st(&cpu, 0).significand, 0x8000_0000_0000_0000);
    assert_eq!(cpu.fsw & 0x23f, fpu::PE);
    run(&mut cpu, &mut memory, 3);
    assert_eq!(memory.read32(0x3010).unwrap(), 0);
    assert_eq!(memory.read32(0x3014).unwrap(), 0x4340_0000);
    assert_eq!(cpu.ftw, 0xffff);
    assert_eq!(cpu.fsw & 0x3800, 0);
}

#[test]
fn pc24_rounds_arithmetic_but_fild_and_fst_keep_their_own_precision() {
    let (mut cpu, mut memory) = machine(&[
        0xdf, 0x2d, 0, 0x30, 0, 0, 0xdd, 0x15, 0x10, 0x30, 0, 0, 0xd8, 0x0d, 8, 0x30, 0, 0, 0xdd,
        0x1d, 0x18, 0x30, 0, 0, 0xf4,
    ]);
    cpu.fcw = 0x007f;
    memory
        .write_bytes(0x3000, &16_777_217i64.to_le_bytes())
        .unwrap();
    memory.write32(0x3008, 0x3f80_0000).unwrap();
    run(&mut cpu, &mut memory, 6);
    assert_eq!(memory.read32(0x3014).unwrap(), 0x4170_0000);
    assert_eq!(memory.read32(0x3010).unwrap(), 0x1000_0000); // 16777217 exactly
    assert_eq!(memory.read32(0x301c).unwrap(), 0x4170_0000);
    assert_eq!(memory.read32(0x3018).unwrap(), 0); // rounded by FMUL to 16777216
    assert_eq!(cpu.fsw & 0x3f, fpu::PE);
}

#[test]
fn fs_fld64_and_fild16_signed_loads_then_register_fmulp() {
    // fld qword fs:[20]; fild word fs:[28]; fmulp st1,st0; fstp dword[3000]
    let (mut cpu, mut memory) = machine(&[
        0x64, 0xdd, 0x05, 0x20, 0, 0, 0, 0x64, 0xdf, 0x05, 0x28, 0, 0, 0, 0xde, 0xc9, 0xd9, 0x1d,
        0, 0x30, 0, 0, 0xf4,
    ]);
    cpu.fs_base = 0x2000;
    memory
        .write_bytes(0x2020, &0x3ff8_0000_0000_0000u64.to_le_bytes())
        .unwrap();
    memory.write16(0x2028, (-3i16) as u16).unwrap();
    run(&mut cpu, &mut memory, 6);
    assert_eq!(memory.read32(0x3000).unwrap(), 0xc090_0000); // -4.5
    assert_eq!(cpu.ftw, 0xffff);
    assert_eq!(cpu.fsw & 0x383f, 0);
}

#[test]
fn x87_extended_exponent_survives_register_multiply_without_f64_narrowing() {
    let (mut cpu, mut memory) = machine(&[0xd8, 0xc9, 0xf4]);
    cpu.fcw = 0x037f;
    cpu.ftw = 0xfff0;
    cpu.st[0] = Ext80 {
        sign_exponent: 16383 + 2000,
        significand: 1 << 63,
    };
    cpu.st[1] = Ext80 {
        sign_exponent: 16383 - 2000,
        significand: 1 << 63,
    };
    run(&mut cpu, &mut memory, 3);
    assert_eq!(cpu.st[0], Ext80::ONE);
    assert_eq!(cpu.fsw, 0);
}

#[test]
fn masked_stack_overflow_pushes_indefinite_and_sets_full_tag_word() {
    let mut code = vec![];
    for _ in 0..9 {
        code.extend_from_slice(&[0xd9, 0xe8]);
    }
    code.push(0xf4);
    let (mut cpu, mut memory) = machine(&code);
    run(&mut cpu, &mut memory, 11);
    assert_eq!(cpu.fsw, 0x3800 | 0x200 | 0x40 | fpu::IE);
    assert_eq!(cpu.ftw, 0x8000);
    assert_eq!(cpu.st[7], Ext80::INDEFINITE);
}

#[test]
fn unmasked_stack_overflow_preserves_stack_but_records_exception_status() {
    let mut code = vec![];
    for _ in 0..9 {
        code.extend_from_slice(&[0xd9, 0xee]);
    }
    let (mut cpu, mut memory) = machine(&code);
    cpu.fcw &= !fpu::IE;
    for _ in 0..8 {
        cpu.step(&mut memory).unwrap();
    }
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::FloatingPoint { .. })
    ));
    assert_eq!(cpu.eip, before.eip);
    assert_eq!(cpu.st, before.st);
    assert_eq!(cpu.ftw, before.ftw);
    assert_eq!(cpu.fsw, before.fsw | 0x8280 | 0x40 | fpu::IE);
}

#[test]
fn empty_fstp_has_masked_indefinite_result_and_unmasked_atomic_error() {
    for masked in [true, false] {
        let (mut cpu, mut memory) = machine(&[0xd9, 0x1d, 0, 0x30, 0, 0]);
        memory.write32(0x3000, 0x1234_5678).unwrap();
        if !masked {
            cpu.fcw &= !fpu::IE;
        }
        let result = cpu.step(&mut memory);
        if masked {
            result.unwrap();
            assert_eq!(memory.read32(0x3000).unwrap(), 0xffc0_0000);
            assert_eq!(cpu.fsw, 0x800 | 0x40 | fpu::IE);
            assert_eq!(cpu.ftw, 0xffff);
        } else {
            assert!(matches!(result, Err(CpuError::FloatingPoint { .. })));
            assert_eq!(memory.read32(0x3000).unwrap(), 0x1234_5678);
            assert_eq!(cpu.eip, 0x1000);
            assert_eq!(cpu.ftw, 0xffff);
            assert_eq!(cpu.fsw, 0x8080 | 0x40 | fpu::IE);
        }
    }
}

#[test]
fn fstp_memory_fault_and_unknown_x87_opcode_restore_all_cpu_state() {
    let (mut cpu, mut memory) = machine(&[0xd9, 0xe8, 0xdd, 0x1d, 0xfc, 0x4f, 0, 0]);
    cpu.step(&mut memory).unwrap();
    let before = cpu;
    memory.write32(0x4ffc, 0x8765_4321).unwrap();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory { .. })
    ));
    assert_eq!(cpu, before);
    assert_eq!(memory.read32(0x4ffc).unwrap(), 0x8765_4321);
    // D9 D9 is a reserved x87 encoding.
    memory.write_bytes(cpu.eip, &[0xd9, 0xd9]).unwrap();
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Unsupported { .. })
    ));
    assert_eq!(cpu, before);
}

#[test]
fn fld_denormal_and_snan_update_status_and_special_tags() {
    let (mut cpu, mut memory) =
        machine(&[0xd9, 0x05, 0, 0x30, 0, 0, 0xd9, 0x05, 4, 0x30, 0, 0, 0xf4]);
    memory.write32(0x3000, 1).unwrap();
    memory.write32(0x3004, 0x7f80_0001).unwrap();
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.fsw & 0x3f, fpu::DE);
    assert_eq!(cpu.ftw, 0x3fff); // IEEE subnormal becomes extended normal
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.fsw & 0x3f, fpu::DE | fpu::IE);
    assert_eq!((cpu.ftw >> 12) & 3, 2);
    assert_ne!(logical_st(&cpu, 0).significand & (1 << 62), 0);
}

#[test]
fn fmul_memory_snan_keeps_quiet_destination_nan_payload() {
    let (mut cpu, mut memory) =
        machine(&[0xdd, 0x05, 0, 0x30, 0, 0, 0xd8, 0x0d, 8, 0x30, 0, 0, 0xf4]);
    memory
        .write_bytes(0x3000, &0x7ff8_0000_1234_0000u64.to_le_bytes())
        .unwrap();
    memory.write32(0x3008, 0x7f80_0001).unwrap();
    cpu.step(&mut memory).unwrap();
    let nan = logical_st(&cpu, 0);
    run(&mut cpu, &mut memory, 3);
    assert_eq!(logical_st(&cpu, 0), nan);
    assert_eq!(cpu.fsw & 0x3f, fpu::IE);
}

#[test]
fn cvtsi2ss_respects_all_mxcsr_rounding_modes_and_preserves_upper_lanes() {
    let upper = 0x11223344_55667788_99aabbcc_00000000u128;
    for (integer, expected) in [
        (
            16_777_217i32,
            [0x4b80_0000u32, 0x4b80_0000, 0x4b80_0001, 0x4b80_0000],
        ),
        (
            -16_777_217,
            [0xcb80_0000, 0xcb80_0001, 0xcb80_0000, 0xcb80_0000],
        ),
        (
            i32::MAX,
            [0x4f00_0000, 0x4eff_ffff, 0x4f00_0000, 0x4eff_ffff],
        ),
        (i32::MIN, [0xcf00_0000; 4]),
    ] {
        for (rounding, expected_bits) in expected.iter().enumerate() {
            let (mut cpu, mut memory) = machine(&[0xf3, 0x0f, 0x2a, 0xc1, 0xf4]);
            cpu.mxcsr |= (rounding as u32) << 13;
            cpu.regs[ECX] = integer as u32;
            cpu.xmm[0] = upper | 0xdead_beef;
            cpu.fsw = 0x8081; // x87 pending state is separate from SSE
            cpu.fcw &= !fpu::IE;
            run(&mut cpu, &mut memory, 3);
            assert_eq!(cpu.xmm[0], upper | u128::from(*expected_bits));
            assert_eq!(
                cpu.mxcsr & 0x3f,
                if integer == i32::MIN {
                    0
                } else {
                    fpu::PE as u32
                }
            );
            assert_eq!(cpu.fsw, 0x8081);
        }
    }
}

#[test]
fn cvtsi2ss_fs_memory_and_unmasked_precision_are_atomic_with_sticky_mxcsr() {
    let (mut cpu, mut memory) = machine(&[0x64, 0xf3, 0x0f, 0x2a, 0x05, 0x20, 0, 0, 0]);
    cpu.fs_base = 0x2000;
    memory.write32(0x2020, 16_777_217).unwrap();
    cpu.mxcsr &= !(1 << 12); // unmask precision
    cpu.xmm[0] = u128::MAX;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::SimdFloatingPoint {
            exceptions: fpu::PE,
            ..
        })
    ));
    assert_eq!(cpu.eip, before.eip);
    assert_eq!(cpu.xmm, before.xmm);
    assert_eq!(cpu.st, before.st);
    assert_eq!(cpu.fsw, before.fsw);
    assert_eq!(cpu.mxcsr, before.mxcsr | u32::from(fpu::PE));
}

#[test]
fn instruction_fetch_sees_physical_code_writes_and_stops_at_page_end() {
    let (mut cpu, mut memory) = machine(&[0x40]); // inc eax
    cpu.step(&mut memory).unwrap();
    memory.write_physical(0x1000, &[0x48]).unwrap(); // dec eax
    cpu.eip = 0x1000;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.regs[EAX], 0);

    memory.write8(0x4fff, 0x90).unwrap();
    cpu.eip = 0x4fff;
    cpu.step(&mut memory).unwrap();
    assert_eq!(cpu.eip, 0x5000);
    memory.write8(0x4fff, 0xb8).unwrap(); // mov eax, imm32
    cpu.eip = 0x4fff;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory {
            eip: 0x4fff,
            source: xbox::memory::MemoryError::Unmapped { address: 0x5000 }
        })
    ));
    assert_eq!(cpu, before);
}

#[test]
fn integer_faults_restore_registers_and_flags() {
    let (mut cpu, mut memory) = machine(&[0xc9, 0x01, 0x08]); // leave; add [eax], ecx
    cpu.regs[EBP] = 0x7000;
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory { .. })
    ));
    assert_eq!(cpu, before);

    cpu.eip += 1;
    cpu.regs[EAX] = 0x2000;
    cpu.regs[ECX] = 1;
    memory.write32(0x2000, u32::MAX).unwrap();
    memory
        .protect_user_pages(0x2000, 4096, xbox::memory::UserProtection::ReadOnly)
        .unwrap();
    let before = cpu;
    assert!(matches!(
        cpu.step(&mut memory),
        Err(CpuError::Memory { .. })
    ));
    assert_eq!(cpu, before);
    assert_eq!(memory.read32(0x2000), Ok(u32::MAX));
}
