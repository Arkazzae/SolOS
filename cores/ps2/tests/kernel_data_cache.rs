//! Native EE kernel integration observes cache through actual guest SW/LW.
//! Raw Memory remains the DMA-visible backing; syscalls must not flush it.
use ps2::{Cpu, Executable, Memory, StepOutcome, elf::LoadedSegment, kernel::Kernel};

const CODE: u32 = 0x00090000;
const DESCRIPTOR: u32 = 0x00400030; // Deliberately crosses a64-byte cache line.
const OUTPUT: u32 = 0x00400200;
const UNRELATED: u32 = 0x00400300;
const SHARED: u32 = 0x00400400;
const ENTRY: u32 = 0x00100040;
const CHILD_GP: u32 = 0x00107700;

fn alias(physical: u32) -> u32 {
    0x80000000 | physical
}
fn boot() -> (Kernel, Cpu, Memory) {
    let mut m = Memory::new();
    let mut c = Cpu::new(0);
    let exec = Executable {
        entry: 0x00100000,
        flags: 0,
        gp: Some(0x00107000),
        segments: vec![LoadedSegment {
            address: 0x00100000,
            file_size: 0x100,
            memory_size: 0x1000,
            flags: 7,
        }],
    };
    let mut k = Kernel::boot(&mut c, &mut m, &exec, b"").unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        0x3c,
        &[0x00107000, u32::MAX, 0x10000, 0x00100800, 0],
    );
    c.r[29] = c.r[2];
    call(&mut k, &mut c, &mut m, 0x29, &[0, 16]);
    (k, c, m)
}
fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, number: i32, args: &[u32]) {
    c.r[3] = number as i64 as u64 as u128;
    for (i, value) in args.iter().enumerate() {
        c.r[4 + i] = u128::from(*value);
    }
    k.invoke(c, m).unwrap();
}
fn enabled(c: &mut Cpu) {
    c.cop0.r[16] = (c.cop0.r[16] & !7) | 0x10003;
}
fn step(c: &mut Cpu, m: &mut Memory, instruction: u32) {
    m.write_u32(CODE, instruction).unwrap();
    c.jump(CODE);
    assert_eq!(c.step(m).unwrap(), StepOutcome::Executed);
}
fn store(c: &mut Cpu, m: &mut Memory, address: u32, value: u32) {
    c.r[8] = u128::from(alias(address));
    c.r[9] = u128::from(value);
    step(c, m, 0xad090000); // SW t1,0(t0), through the actual cached datapath.
}
fn load(c: &mut Cpu, m: &mut Memory, address: u32) -> u32 {
    c.r[8] = u128::from(alias(address));
    step(c, m, 0x8d0a0000); // LW t2,0(t0).
    c.r[10] as u32
}
fn thread_descriptor() -> [u32; 9] {
    [0, ENTRY, 0x00600000, 0x1000, CHILD_GP, 8, 0, 0, 0]
}
fn create_raw(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> u32 {
    for (i, word) in thread_descriptor().into_iter().enumerate() {
        m.write_u32(0x2000 + i as u32 * 4, word).unwrap();
    }
    call(k, c, m, 0x20, &[0x2000]);
    let id = c.r[2] as u32;
    assert_eq!(id, 2);
    id
}

#[test]
fn dirty_cross_line_descriptor_and_hle_output_use_cache_without_flushing_other_ram() {
    let (mut k, mut c, mut m) = boot();
    enabled(&mut c);
    m.fill(DESCRIPTOR & !63, 128, 0xa5).unwrap();
    m.fill(OUTPUT, 64, 0xa5).unwrap();
    for (i, word) in thread_descriptor().into_iter().enumerate() {
        store(&mut c, &mut m, DESCRIPTOR + i as u32 * 4, word);
    }
    store(&mut c, &mut m, UNRELATED, 0x44556677);
    store(&mut c, &mut m, OUTPUT + 60, 0x12345678);
    assert_eq!(m.read_u32(DESCRIPTOR + 4).unwrap(), 0xa5a5a5a5);
    assert_eq!(m.read_u32(UNRELATED).unwrap(), 0);
    call(&mut k, &mut c, &mut m, 0x20, &[alias(DESCRIPTOR)]);
    let child = c.r[2] as u32;
    assert_eq!(child, 2, "CreateThread must see the dirty-only descriptor");
    call(&mut k, &mut c, &mut m, 0x30, &[child, alias(OUTPUT)]);
    assert_eq!(load(&mut c, &mut m, OUTPUT), 16); // Dormant thread status.
    assert_eq!(load(&mut c, &mut m, OUTPUT + 60), 0x12345678);
    assert_eq!(m.read_u32(OUTPUT).unwrap(), 0xa5a5a5a5);
    assert_eq!(m.read_u32(OUTPUT + 60).unwrap(), 0xa5a5a5a5);
    assert_eq!(m.read_u32(UNRELATED).unwrap(), 0);
    assert_eq!(m.read_u32(DESCRIPTOR + 4).unwrap(), 0xa5a5a5a5);
    call(&mut k, &mut c, &mut m, 0x22, &[child, 0xabcdef]);
    assert_eq!(k.current_thread(), child);
    assert_eq!(c.pc, ENTRY);
    assert_eq!(c.r[28] as u32, CHILD_GP);
    assert_eq!(c.r[4] as u32, 0xabcdef);
    assert_eq!(c.r[29] as u32, 0x00600fe0);
    assert_eq!(m.read_u32(UNRELATED).unwrap(), 0);
}

#[test]
fn data_cache_is_one_live_physical_state_across_start_sleep_wakeup_and_exit() {
    let (mut k, mut c, mut m) = boot();
    let child = create_raw(&mut k, &mut c, &mut m);
    enabled(&mut c);
    store(&mut c, &mut m, SHARED, 11);
    assert_eq!(m.read_u32(SHARED).unwrap(), 0);
    call(&mut k, &mut c, &mut m, 0x22, &[child, 0]);
    assert_eq!(k.current_thread(), child);
    assert_ne!(c.cop0.r[16] & (1 << 16), 0);
    assert_eq!(load(&mut c, &mut m, SHARED), 11);
    store(&mut c, &mut m, SHARED, 22);
    call(&mut k, &mut c, &mut m, 0x32, &[]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(load(&mut c, &mut m, SHARED), 22);
    assert_eq!(m.read_u32(SHARED).unwrap(), 0);
    store(&mut c, &mut m, SHARED, 33);
    call(&mut k, &mut c, &mut m, 0x33, &[child]);
    assert_eq!(k.current_thread(), child);
    assert_eq!(load(&mut c, &mut m, SHARED), 33);
    store(&mut c, &mut m, SHARED, 44);
    call(&mut k, &mut c, &mut m, 0x23, &[]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(load(&mut c, &mut m, SHARED), 44);
    assert_eq!(m.read_u32(SHARED).unwrap(), 0);
    call(&mut k, &mut c, &mut m, 0x64, &[0]);
    assert_eq!(m.read_u32(SHARED).unwrap(), 44);
}

#[test]
fn actual_irq_guest_store_survives_context_restore_and_later_real_writeback() {
    let (mut k, mut c, mut m) = boot();
    for (i, word) in [0x24082222, 0xaca80000, 0x00001021, 0x03e00008, 0]
        .into_iter()
        .enumerate()
    {
        m.write_u32(0x00300000 + i as u32 * 4, word).unwrap();
    }
    call(
        &mut k,
        &mut c,
        &mut m,
        0x10,
        &[9, 0x00300000, u32::MAX, alias(SHARED)],
    );
    call(&mut k, &mut c, &mut m, 0x14, &[9]);
    enabled(&mut c);
    store(&mut c, &mut m, SHARED, 0x1111);
    store(&mut c, &mut m, UNRELATED, 0x44556677);
    c.jump(0x00100080);
    let saved_register = c.r[16];
    m.hardware.intc_stat |= 1 << 9;
    assert!(k.poll_interrupt(&mut c, &mut m).unwrap());
    assert_eq!(c.pc, 0x00300000);
    let mut returned = false;
    for _ in 0..64 {
        if matches!(c.step(&mut m).unwrap(), StepOutcome::Syscall { .. }) {
            k.invoke(&mut c, &mut m).unwrap();
        }
        if c.pc == 0x00100080 {
            returned = true;
            break;
        }
    }
    assert!(returned, "actual handler and return trampoline must run");
    assert_eq!(c.r[16], saved_register);
    assert_eq!(load(&mut c, &mut m, SHARED), 0x2222);
    assert_eq!(m.read_u32(SHARED).unwrap(), 0);
    assert_eq!(m.read_u32(UNRELATED).unwrap(), 0);
    assert_eq!(load(&mut c, &mut m, UNRELATED), 0x44556677);
    call(&mut k, &mut c, &mut m, 0x64, &[0]);
    assert_eq!(m.read_u32(SHARED).unwrap(), 0x2222);
    assert_eq!(m.read_u32(UNRELATED).unwrap(), 0x44556677);
}

#[test]
fn flush_modes_have_distinct_data_visibility_and_invalidation_effects() {
    let (mut k, mut c, mut m) = boot();
    enabled(&mut c);
    m.write_u32(OUTPUT, 22).unwrap();
    assert_eq!(load(&mut c, &mut m, OUTPUT), 22);
    store(&mut c, &mut m, SHARED, 11);
    call(&mut k, &mut c, &mut m, 0x64, &[2]); // Instruction-only maintenance.
    m.write_u32(OUTPUT, 33).unwrap(); // Actual DMA-visible backing changes.
    assert_eq!(load(&mut c, &mut m, OUTPUT), 22);
    assert_eq!(load(&mut c, &mut m, SHARED), 11);
    assert_eq!(m.read_u32(SHARED).unwrap(), 0);
    call(&mut k, &mut c, &mut m, 0x64, &[1]); // Discard data cache.
    assert_eq!(m.read_u32(SHARED).unwrap(), 0);
    assert_eq!(load(&mut c, &mut m, SHARED), 0);
    assert_eq!(load(&mut c, &mut m, OUTPUT), 33);
    store(&mut c, &mut m, SHARED, 44);
    // Own functional BIOS follows TGE's FlushCache0 -> bank-wide DXWBIN;
    // this ABI profile is explicit, not an assertion about Sony ROM identity.
    call(&mut k, &mut c, &mut m, 0x64, &[0]);
    assert_eq!(m.read_u32(SHARED).unwrap(), 44);
    m.write_u32(SHARED, 55).unwrap();
    assert_eq!(load(&mut c, &mut m, SHARED), 55);
}

#[test]
fn cache_control_syscalls_set_the_config_bits_and_the_kseg0_mode_and_read_cop0() {
    let (mut k, mut c, mut m) = boot();
    let config = c.cop0.r[16];
    assert_eq!(config & 0x3_0000, 0);
    // EnableCache(3): the data cache is Config bit 16, the instruction cache bit 17.
    call(&mut k, &mut c, &mut m, 0x61, &[3]);
    assert_eq!(c.cop0.r[16], config | 0x3_0000);
    call(&mut k, &mut c, &mut m, 0x62, &[1]);
    assert_eq!(c.cop0.r[16], config | 0x2_0000);
    call(&mut k, &mut c, &mut m, 0x62, &[2]);
    assert_eq!(c.cop0.r[16], config);
    // KSeg0(3) leaves the other Config bits as they were.
    call(&mut k, &mut c, &mut m, 0x60, &[3]);
    assert_eq!(c.cop0.r[16], (config & !7) | 3);
    // GetCop0(16) and its interrupt-safe twin read Config back.
    call(&mut k, &mut c, &mut m, 0x63, &[16]);
    assert_eq!(c.r[2] as u32, c.cop0.r[16]);
    call(&mut k, &mut c, &mut m, -0x67, &[16]);
    assert_eq!(c.r[2] as u32, c.cop0.r[16]);
}

/// The SIF DMA controller reads its source from RAM and allocates no line in the data cache. A
/// game writes its RPC argument back (FlushCache), sends it, and reads the reply the device put
/// in RAM over it: a line the kernel had pulled into the cache while sending would hide that reply.
#[test]
fn sif_dma_reads_its_source_from_ram_and_leaves_no_line_in_the_data_cache() {
    let (mut k, mut c, mut m) = boot();
    enabled(&mut c);
    store(&mut c, &mut m, SHARED, 0x1111_1111);
    call(&mut k, &mut c, &mut m, 0x64, &[0]); // FlushCache(0): write back and invalidate
    assert_eq!(m.read_u32(SHARED).unwrap(), 0x1111_1111);
    // One descriptor: 16 bytes from SHARED to IOP RAM.
    for (i, word) in [SHARED, 0x1c00_4000, 16, 0x40].into_iter().enumerate() {
        m.write_u32(0x2100 + i as u32 * 4, word).unwrap();
    }
    call(&mut k, &mut c, &mut m, 0x77, &[0x2100, 1]);
    assert_ne!(c.r[2] as u32, 0, "the transfer was accepted");
    // The reply lands in RAM behind the cache's back; the next load sees it.
    m.write_u32(SHARED, 0x2222_2222).unwrap();
    assert_eq!(load(&mut c, &mut m, SHARED), 0x2222_2222);
}
