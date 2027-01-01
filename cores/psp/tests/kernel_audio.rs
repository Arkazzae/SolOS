use psp::kernel::{CALLBACK_RETURN, Kernel, ThreadState};
use psp::{Cpu, Import, LoadedSegment, Memory, Psp};

#[path = "common/module_image.rs"]
mod module_image;
use module_image::{half, image, word};

const ENTRY: u32 = 0x0880_4000;
const RETURN: u32 = ENTRY + 0x30;
const STUB: u32 = ENTRY + 0x180;
const PCM: u32 = ENTRY + 0x10000;
const NEXT_PCM: u32 = PCM + 0x1000;

fn pcm(memory: &mut Memory, address: u32, sample: [i16; 2]) {
    let bytes: Vec<_> = [sample; 64]
        .iter()
        .flat_map(|sample| sample.iter().flat_map(|sample| sample.to_le_bytes()))
        .collect();
    memory.load(address, &bytes).unwrap();
}

fn machine() -> Psp {
    let mut bytes = image(ENTRY, false, "audio", None, 0xd632_acdb);
    word(&mut bytes, 0x16c, ENTRY + 0x100);
    word(&mut bytes, 0x170, ENTRY + 0x128);
    for (at, name, count, nids, stub) in [
        (0x200, ENTRY + 0x130, 3, ENTRY + 0x158, STUB),
        (0x214, ENTRY + 0x140, 1, ENTRY + 0x164, STUB + 24),
    ] {
        word(&mut bytes, at, name);
        bytes[at + 8] = 5;
        half(&mut bytes, at + 10, count);
        word(&mut bytes, at + 12, nids);
        word(&mut bytes, at + 16, stub);
    }
    bytes[0x230..0x239].copy_from_slice(b"sceAudio\0");
    bytes[0x240..0x251].copy_from_slice(b"ThreadManForUser\0");
    for (i, nid) in [0xa2be_aa6c, 0x5ec8_1c55, 0x136c_af51, 0xcead_eb47]
        .into_iter()
        .enumerate()
    {
        word(&mut bytes, 0x258 + i * 4, nid);
    }
    Psp::boot_elf(&bytes).unwrap()
}

fn guest_call(psp: &mut Psp, index: u32, args: &[u32]) -> u32 {
    let cpu = psp.cpu_mut();
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    cpu.r[31] = RETURN;
    cpu.jump(STUB + index * 8);
    for _ in 0..32 {
        psp.step().unwrap();
        if psp.cpu().pc == RETURN {
            return psp.cpu().r[2];
        }
    }
    panic!("audio syscall failed to return, PC={:#x}", psp.cpu().pc);
}

fn setup() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(ENTRY);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &[LoadedSegment {
            address: ENTRY,
            size: 0x5000,
            flags: 7,
        }],
        ENTRY + 0x4000,
    )
    .unwrap();
    (kernel, cpu, memory)
}
fn call(
    kernel: &mut Kernel,
    cpu: &mut Cpu,
    memory: &mut Memory,
    library: &str,
    nid: u32,
    args: &[u32],
) -> u32 {
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: library.into(),
        nid,
        stub: STUB,
    };
    assert!(Kernel::supports(&import));
    kernel.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

#[test]
fn guest_blocking_output_retries_once_after_idle_advance_and_psp_drains_real_pcm() {
    let mut psp = machine();
    assert_eq!(guest_call(&mut psp, 0, &[48000]), 0);
    assert_eq!(guest_call(&mut psp, 1, &[0, 64, 0]), 0);
    pcm(psp.memory_mut(), PCM, [111, -111]);
    pcm(psp.memory_mut(), NEXT_PCM, [222, -222]);
    assert_eq!(guest_call(&mut psp, 2, &[0, 0x8000, PCM]), 64);
    psp.cpu_mut().r[16] = 0x1234_5678;
    psp.cpu_mut().hi = 0x1122_3344;
    psp.cpu_mut().lo = 0x5566_7788;
    let gp = psp.cpu().r[28];
    let sp = psp.cpu().r[29];
    assert_eq!(guest_call(&mut psp, 2, &[0, 0x8000, NEXT_PCM]), 64);
    assert_eq!(psp.cpu().pc, RETURN);
    assert_eq!(psp.cpu().r[31], RETURN);
    assert_eq!(psp.cpu().r[16], 0x1234_5678);
    assert_eq!((psp.cpu().hi, psp.cpu().lo), (0x1122_3344, 0x5566_7788));
    assert_eq!((psp.cpu().r[28], psp.cpu().r[29]), (gp, sp));
    assert_eq!(psp.kernel().unwrap().clock_us, 1334);
    assert_eq!(psp.kernel().unwrap().audio.stats().submitted_frames, 128);
    assert_eq!(
        psp.kernel()
            .unwrap()
            .calls()
            .iter()
            .filter(|call| call.nid == 0x136c_af51)
            .count(),
        3
    );
    assert_eq!(psp.drain_audio(128), [[111, -111]; 64]);
    // A separate guest wait lets the accepted second buffer finish. No audio
    // syscall is needed to drive the mixer, and its retry did not queue it twice.
    assert_eq!(guest_call(&mut psp, 3, &[1333]), 0);
    assert_eq!(psp.kernel().unwrap().clock_us, 2667);
    assert_eq!(psp.drain_audio(128), [[222, -222]; 64]);
    assert!(psp.drain_audio(128).is_empty());
}

#[test]
fn callback_cannot_park_an_audio_buffer_and_original_caller_context_survives() {
    let (mut kernel, mut cpu, mut memory) = setup();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "sceAudio",
        0xa2be_aa6c,
        &[48000],
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "sceAudio",
        0x5ec8_1c55,
        &[0, 64, 0],
    );
    pcm(&mut memory, PCM, [111, -111]);
    pcm(&mut memory, NEXT_PCM, [222, -222]);
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceAudio",
            0x8c10_09b2,
            &[0, 0x8000, PCM]
        ),
        64
    );
    memory.load(ENTRY + 0x1000, b"audio callback\0").unwrap();
    let callback = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xe81c_af8f,
        &[ENTRY + 0x1000, ENTRY + 0x200, 77],
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "ThreadManForUser",
        0xc11b_a8c4,
        &[callback, 5],
    );
    cpu.r[16] = 0x1234_5678;
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "ThreadManForUser",
            0x349d_6d6c,
            &[]
        ),
        1
    );
    assert_eq!(cpu.pc, ENTRY + 0x200);
    assert_eq!(cpu.r[31], CALLBACK_RETURN);
    let before = kernel.audio.stats();
    cpu.jump(ENTRY + 0x240); // The callback's own caller continuation.
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            "sceAudio",
            0x136c_af51,
            &[0, 0x8000, NEXT_PCM]
        ),
        0x8002_01a7
    );
    assert_eq!(cpu.pc, ENTRY + 0x240);
    assert_eq!(kernel.audio.stats(), before);
    assert_eq!(
        kernel
            .threads()
            .find(|thread| thread.id == 1)
            .unwrap()
            .state,
        ThreadState::Running
    );
    kernel
        .handle_callback_return(&mut cpu, &mut memory)
        .unwrap();
    assert_eq!(cpu.pc, ENTRY);
    assert_eq!(cpu.r[16], 0x1234_5678);
    assert_eq!(cpu.r[2], 1);
    kernel.advance_cycles(222 * 2667);
    let output = kernel.audio.drain_pcm(128);
    assert_eq!(output.len(), 128);
    assert!(output[..64].iter().all(|sample| *sample == [111, -111]));
    assert!(output[64..].iter().all(|sample| *sample == [0, 0]));
    assert_eq!(kernel.audio.stats().submitted_frames, 64);
}

#[test]
fn ordinary_cpu_clock_progress_drives_audio_without_a_second_output_call() {
    let (mut kernel, mut cpu, mut memory) = setup();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "sceAudio",
        0xa2be_aa6c,
        &[48000],
    );
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "sceAudio",
        0x5ec8_1c55,
        &[0, 64, 0],
    );
    pcm(&mut memory, PCM, [321, -321]);
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        "sceAudio",
        0x8c10_09b2,
        &[0, 0x8000, PCM],
    );
    assert_eq!(kernel.audio.available_frames(), 0);
    kernel.advance_cycles(222 * 1334);
    assert_eq!(kernel.clock_us, 1334);
    assert_eq!(kernel.audio.available_frames(), 64);
    assert_eq!(kernel.audio.drain_pcm(64), [[321, -321]; 64]);
}
