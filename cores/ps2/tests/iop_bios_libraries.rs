//! Guest-side integration: imports are actual R3000A JAL -> JR RA/NOP calls.
//! The programs create their own o32 argument areas and read real IOP data/MMIO.
use ps2::{
    Memory,
    iop::Bus,
    iop_bios::{Bios, NativeCall, RESERVED_END, Step},
    iop_heap::{ALIGNMENT, SharedSysmem},
    iop_kernel::{TH_C, ThreadConfig, ThreadId},
    iop_sysclib::CTYPE_TABLE_ADDRESS,
};

const CODE: u32 = 0x1000;
const FORMAT: u32 = 0x3000;
const TEXT: u32 = 0x3100;
const OUT: u32 = 0x5000;
const SENTINEL: u32 = 0xfeed_cafe;

fn imm(op: u32, rs: u32, rt: u32, value: u16) -> u32 {
    op << 26 | rs << 21 | rt << 16 | u32::from(value)
}
fn mov(rd: u32, rs: u32) -> u32 {
    rs << 21 | rd << 11 | 0x21
}
fn jal(address: u32) -> u32 {
    0x0c00_0000 | (address >> 2 & 0x03ff_ffff)
}
fn li(register: u32, value: u32) -> [u32; 2] {
    [
        imm(15, 0, register, (value >> 16) as u16),
        imm(13, register, register, value as u16),
    ]
}
fn write(memory: &mut Memory, offset: u32, bytes: &[u8]) {
    memory.load(0x1c00_0000 | offset, bytes).unwrap();
}
fn word(memory: &Memory, offset: u32) -> u32 {
    memory.read_u32(0x1c00_0000 | offset).unwrap()
}
fn setup() -> (Memory, Bios, SharedSysmem) {
    let mut memory = Memory::new();
    let sysmem = SharedSysmem::default();
    let bios = Bios::new(&mut memory, sysmem.clone()).unwrap();
    write(&mut memory, OUT, &SENTINEL.to_le_bytes().repeat(16));
    (memory, bios, sysmem)
}
fn start(memory: &mut Memory, bios: &mut Bios, words: &[u32]) -> ThreadId {
    let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
    write(memory, CODE, &bytes);
    let id = bios
        .create_thread(
            memory,
            ThreadConfig {
                entry: CODE,
                gp: 0x1234_5678,
                stack_base: 0,
                stack_size: 0x400,
                priority: 32,
                attr: TH_C,
                option: 0,
            },
        )
        .unwrap();
    bios.start_thread(id, 0).unwrap();
    id
}
fn finish(memory: &mut Memory, bios: &mut Bios, thread: ThreadId) -> Vec<Step> {
    let mut trace = Vec::new();
    for _ in 0..512 {
        if bios.kernel().thread_status(thread).is_err() {
            return trace;
        }
        trace.push(bios.step(memory).unwrap());
    }
    panic!("guest library program did not return");
}
fn call(bios: &Bios, library: [u8; 8], ordinal: u16) -> u32 {
    bios.native_target(library, ordinal).unwrap()
}
fn returned(trace: &[Step], library: [u8; 8], ordinal: u16) -> usize {
    trace
        .iter()
        .filter(|step| step.native_call == Some(NativeCall { library, ordinal }))
        .count()
}

#[test]
fn printf_is_a_real_guest_call_with_stack_varargs_and_output_only_after_jr_delay() {
    let (mut memory, mut bios, sysmem) = setup();
    let printf = call(&bios, *b"stdio\0\0\0", 4);
    assert_eq!(
        (word(&memory, printf), word(&memory, printf + 4)),
        (0x03e0_0008, 0)
    );
    write(&mut memory, FORMAT, b"guest %d %08lx %s %u %c\n\0");
    write(&mut memory, TEXT, b"stack\0");
    let words = [
        mov(16, 31),
        imm(9, 29, 29, (-32i16) as u16),
        li(4, 0xa000_0000 | FORMAT)[0],
        li(4, 0xa000_0000 | FORMAT)[1],
        imm(9, 0, 5, (-7i16) as u16),
        li(6, 0x89ab_cdef)[0],
        li(6, 0x89ab_cdef)[1],
        imm(9, 0, 7, TEXT as u16),
        imm(9, 0, 8, 99),
        imm(0x2b, 29, 8, 16),
        imm(9, 0, 8, b'!' as u16),
        imm(0x2b, 29, 8, 20),
        jal(printf),
        imm(9, 0, 2, 0x7777),
        imm(0x2b, 0, 2, OUT as u16),
        imm(9, 29, 29, 32),
        16 << 21 | 8,
        0,
    ];
    let id = start(&mut memory, &mut bios, &words);
    let mut trace = Vec::new();
    loop {
        assert!(
            bios.console().is_empty(),
            "output must await the actual thunk's delay slot"
        );
        let step = bios.step(&mut memory).unwrap();
        let done = step.native_call
            == Some(NativeCall {
                library: *b"stdio\0\0\0",
                ordinal: 4,
            });
        trace.push(step);
        if done {
            break;
        }
        assert!(trace.len() < 64);
    }
    let expected = b"guest -7 89abcdef stack 99 !\n";
    assert_eq!(bios.console().snapshot(), expected);
    assert_eq!(bios.console().total_written(), expected.len() as u64);
    assert_eq!(
        word(&memory, OUT),
        SENTINEL,
        "caller has not executed its store yet"
    );
    let tail = &trace[trace.len() - 2..];
    assert_eq!(tail[0].instruction.unwrap().pc, printf);
    assert_eq!(tail[0].instruction.unwrap().instruction, Some(0x03e0_0008));
    assert_eq!(tail[1].instruction.unwrap().pc, printf + 4);
    assert_eq!(tail[1].instruction.unwrap().instruction, Some(0));
    let caller = bios.step(&mut memory).unwrap();
    assert_eq!(caller.instruction.unwrap().pc, CODE + 14 * 4);
    assert_eq!(word(&memory, OUT), expected.len() as u32);
    finish(&mut memory, &mut bios, id);
    assert_eq!(bios.drain_console(), expected);
    assert!(bios.console().is_empty());
    assert!(sysmem.snapshot().allocations.is_empty());
}

#[test]
fn bios_boot_installs_ctype_table_and_guest_pointer_lookup_and_mutation_share_real_ram() {
    let (mut memory, mut bios, _) = setup();
    let get = call(&bios, *b"sysclib\0", 9);
    let lookup = call(&bios, *b"sysclib\0", 8);
    let words = [
        mov(16, 31),
        jal(get),
        0,
        mov(17, 2),
        imm(0x2b, 0, 2, OUT as u16),
        imm(0x24, 17, 8, b'A' as u16),
        0,
        imm(0x2b, 0, 8, (OUT + 4) as u16),
        imm(9, 0, 4, b'A' as u16),
        jal(lookup),
        0,
        imm(0x2b, 0, 2, (OUT + 8) as u16),
        imm(9, 0, 8, 0x63),
        imm(0x28, 17, 8, b'A' as u16),
        jal(lookup),
        0,
        imm(0x2b, 0, 2, (OUT + 12) as u16),
        imm(9, 0, 4, u16::MAX),
        jal(lookup),
        0,
        imm(0x2b, 0, 2, (OUT + 16) as u16),
        16 << 21 | 8,
        0,
    ];
    let id = start(&mut memory, &mut bios, &words);
    let trace = finish(&mut memory, &mut bios, id);
    assert_eq!(returned(&trace, *b"sysclib\0", 9), 1);
    assert_eq!(returned(&trace, *b"sysclib\0", 8), 3);
    assert_eq!(word(&memory, OUT), CTYPE_TABLE_ADDRESS);
    assert_eq!(
        (word(&memory, OUT + 4), word(&memory, OUT + 8)),
        (0x41, 0x41)
    );
    assert_eq!(word(&memory, OUT + 12), 0x63);
    assert_eq!(
        word(&memory, OUT + 16),
        0,
        "char(-1) selects our documented high-byte profile"
    );
    assert_eq!(
        memory
            .read(0x1c00_0000 | (CTYPE_TABLE_ADDRESS + u32::from(b'A')), 1)
            .unwrap(),
        [0x63]
    );
}

#[test]
fn dmacman_guest_fifth_argument_programs_real_slice_dma_and_control_registers() {
    let (mut memory, mut bios, _) = setup();
    let initial_dpcr2 = Bus::read32(&mut memory, 0x1f80_1570).unwrap();
    let slice = call(&bios, *b"dmacman\0", 28);
    let priority = call(&bios, *b"dmacman\0", 33);
    let enable = call(&bios, *b"dmacman\0", 34);
    let disable = call(&bios, *b"dmacman\0", 35);
    let launch = call(&bios, *b"dmacman\0", 32);
    memory.iop_hardware.interrupt_control = 1;
    let words = [
        mov(16, 31),
        imm(9, 29, 29, (-32i16) as u16),
        imm(9, 0, 8, 0),
        imm(0x2b, 29, 8, 16),
        imm(9, 0, 4, 11),
        li(5, 0xa004_3210)[0],
        li(5, 0xa004_3210)[1],
        imm(9, 0, 6, 16),
        imm(9, 0, 7, 3),
        jal(slice),
        0,
        imm(0x2b, 0, 2, OUT as u16),
        li(17, 0xbf80_1540)[0],
        li(17, 0xbf80_1540)[1],
        imm(0x23, 17, 8, 0),
        0,
        imm(0x2b, 0, 8, (OUT + 4) as u16),
        imm(0x23, 17, 8, 4),
        0,
        imm(0x2b, 0, 8, (OUT + 8) as u16),
        imm(0x23, 17, 8, 8),
        0,
        imm(0x2b, 0, 8, (OUT + 12) as u16),
        imm(9, 0, 5, 6),
        jal(priority),
        imm(9, 0, 2, 0x4444),
        imm(0x2b, 0, 2, (OUT + 16) as u16),
        jal(enable),
        0,
        imm(0x23, 17, 8, 0x30),
        0,
        imm(0x2b, 0, 8, (OUT + 20) as u16),
        jal(disable),
        0,
        imm(0x23, 17, 8, 0x30),
        0,
        imm(0x2b, 0, 8, (OUT + 24) as u16),
        jal(launch),
        0,
        imm(0x23, 17, 8, 8),
        0,
        imm(0x2b, 0, 8, (OUT + 28) as u16),
        imm(9, 29, 29, 32),
        16 << 21 | 8,
        0,
    ];
    let id = start(&mut memory, &mut bios, &words);
    let trace = finish(&mut memory, &mut bios, id);
    for ordinal in [28, 32, 33, 34, 35] {
        assert_eq!(returned(&trace, *b"dmacman\0", ordinal), 1);
    }
    assert_eq!(word(&memory, OUT), 1);
    assert_eq!(word(&memory, OUT + 4), 0x0004_3210);
    assert_eq!(word(&memory, OUT + 8), 0x0003_0010);
    assert_eq!(
        word(&memory, OUT + 12),
        0x4000_0200,
        "direction comes from fifth argument, not a3=3"
    );
    assert_eq!(
        word(&memory, OUT + 16),
        0x4444,
        "void priority preserves actual guest v0"
    );
    assert_eq!(
        word(&memory, OUT + 20),
        (initial_dpcr2 & !(15 << 16)) | (0xe << 16)
    );
    assert_eq!(
        word(&memory, OUT + 24),
        (initial_dpcr2 & !(15 << 16)) | (6 << 16)
    );
    assert_eq!(word(&memory, OUT + 28), 0x4100_0200);
    assert_eq!(memory.iop_hardware.dma.channels[11].chcr, 0x4100_0200);
    assert_eq!(memory.iop_hardware.interrupt_control, 1);
    assert_eq!(
        Bus::read32(&mut memory, 0x1f80_1574).unwrap(),
        0,
        "configuration/start has not invented DMA completion"
    );
    // The real launch leaves STR set on the now-disabled channel. Advancing
    // devices cannot consume source RAM or fabricate an interrupt.
    memory.advance(1);
    assert_eq!(memory.device_error, None);
    assert_eq!(memory.iop_hardware.dma.channels[11].chcr, 0x4100_0200);
    assert_eq!(memory.iop_hardware.dma.channels[11].madr, 0x0004_3210);
}

#[test]
fn own_boot_kprintf_sink_formats_real_guest_arguments_and_does_not_expose_kprintf_set() {
    let (mut memory, mut bios, sysmem) = setup();
    let kprintf = call(&bios, *b"sysmem\0\0", 14);
    assert!(bios.native_target(*b"sysmem\0\0", 15).is_none());
    write(&mut memory, FORMAT, b"driver error %d at %x\n\0");
    let words = [
        mov(16, 31),
        imm(9, 0, 4, FORMAT as u16),
        imm(9, 0, 5, (-200i16) as u16),
        li(6, 0x1234_abcd)[0],
        li(6, 0x1234_abcd)[1],
        jal(kprintf),
        imm(9, 0, 2, 0x7777),
        imm(0x2b, 0, 2, OUT as u16),
        16 << 21 | 8,
        0,
    ];
    let id = start(&mut memory, &mut bios, &words);
    let trace = finish(&mut memory, &mut bios, id);
    let expected = b"driver error -200 at 1234abcd\n";
    assert_eq!(returned(&trace, *b"sysmem\0\0", 14), 1);
    assert_eq!(bios.console().snapshot(), expected);
    assert_eq!(word(&memory, OUT), expected.len() as u32);
    assert_eq!(bios.console().total_written(), expected.len() as u64);
    assert!(sysmem.snapshot().allocations.is_empty());
}

#[test]
fn bios_rejects_reserved_ram_overlap_before_writes_and_accepts_first_aligned_free_address() {
    for start in [
        0xc000,
        0xc100,
        0xf000,
        (RESERVED_END - 1) & !(ALIGNMENT - 1),
    ] {
        let mut memory = Memory::new();
        let original = vec![0xa5; 2 * 1024 * 1024];
        write(&mut memory, 0, &original);
        let sysmem = SharedSysmem::new(start).unwrap();
        let before = sysmem.snapshot();
        assert!(
            Bios::new(&mut memory, sysmem.clone()).is_err(),
            "heap {start:#x} overlaps actual native BIOS data/stack"
        );
        assert_eq!(memory.read(0x1c00_0000, original.len()).unwrap(), original);
        assert_eq!(sysmem.snapshot(), before);
    }
    let mut memory = Memory::new();
    let first_free = RESERVED_END.div_ceil(ALIGNMENT) * ALIGNMENT;
    let sysmem = SharedSysmem::new(first_free).unwrap();
    let bios = Bios::new(&mut memory, sysmem.clone()).unwrap();
    assert!(bios.native_target(*b"stdio\0\0\0", 4).is_some());
    assert_eq!(sysmem.snapshot().start, first_free);
    assert_eq!(sysmem.query_block_top_address(CTYPE_TABLE_ADDRESS), 0);
    assert_eq!(sysmem.query_block_top_address(0xefff), 0);
    assert_eq!(sysmem.query_block_top_address(RESERVED_END - 1), 0);
    assert_eq!(
        sysmem.query_block_top_address(first_free),
        0x8000_0000 | first_free
    );
}
