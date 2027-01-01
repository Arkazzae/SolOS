use psp::io::{FileInfo, FileSystem, NOT_FOUND};
use psp::kernel::{Kernel, THREAD_RETURN, ThreadState};
use psp::modules::{MAIN_MODULE_ID, ModuleManager, ModuleState};
use psp::{Cpu, Import, Memory, StepOutcome, elf};
#[path = "common/module_image.rs"]
mod module_image;
use module_image::{half, image, word};

const MAIN: u32 = 0x0880_4000;
const PATH: u32 = MAIN + 0x600;
const ARGS: u32 = MAIN + 0x700;
const STATUS: u32 = MAIN + 0x800;
const OPTIONS: u32 = MAIN + 0x900;
const INFO: u32 = MAIN + 0xa00;
const FILE: &str = "disc0:/PSP_GAME/USRDIR/PLUGIN.PRX";

#[derive(Debug)]
struct Files(Vec<u8>);
impl FileSystem for Files {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        if path == FILE || path == "ms0:/PLUGIN.PRX" {
            Ok(FileInfo {
                size: self.0.len() as u64,
                is_directory: false,
            })
        } else {
            Err(NOT_FOUND)
        }
    }
    fn read(&mut self, path: &str, offset: u64, data: &mut [u8]) -> Result<usize, u32> {
        self.stat(path)?;
        let offset = offset as usize;
        let count = data.len().min(self.0.len().saturating_sub(offset)).min(19);
        data[..count].copy_from_slice(&self.0[offset..offset + count]);
        Ok(count)
    }
}

fn plugin(status: u16) -> Vec<u8> {
    let mut bytes = image(0, true, "plugin", None, 0xd632_acdb);
    half(&mut bytes, 0x18a, 2);
    word(&mut bytes, 0x1c0, 0xd632_acdb);
    word(&mut bytes, 0x1c4, 0xcee8_593c);
    word(&mut bytes, 0x1c8, 0);
    word(&mut bytes, 0x1cc, 0x20);
    // module_start copies its argument through GP, then returns the requested
    // status. module_stop returns zero; both execute JR's delay slot.
    for (index, opcode) in [
        0x8ca8_0000,
        0xaf88_0000,
        0x2402_0000 | u32::from(status),
        0x03e0_0008,
        0,
    ]
    .into_iter()
    .enumerate()
    {
        word(&mut bytes, 0x100 + index * 4, opcode);
    }
    for (index, opcode) in [0x2402_0000, 0x03e0_0008, 0].into_iter().enumerate() {
        word(&mut bytes, 0x120 + index * 4, opcode);
    }
    let relocations = [0x60u32, 0x64, 0x68, 0x8c, 0xc8, 0xcc];
    word(&mut bytes, 100, relocations.len() as u32 * 8);
    for (index, offset) in relocations.into_iter().enumerate() {
        word(&mut bytes, 0x300 + index * 8, offset);
        word(&mut bytes, 0x304 + index * 8, 2);
    }
    bytes
}

fn setup(bytes: Vec<u8>) -> (Kernel, Cpu, Memory) {
    let mut memory = Memory::new();
    let mut main = image(MAIN, false, "main", None, 0xd632_acdb);
    word(&mut main, 72, 0x2000);
    let executable = elf::load(&mut memory, &main).unwrap();
    let mut cpu = Cpu::new(executable.entry);
    let mut kernel = Kernel::boot(
        &mut cpu,
        &mut memory,
        &executable.segments,
        executable.gp.unwrap_or(0),
    )
    .unwrap();
    kernel.modules = Some(ModuleManager::new(executable));
    kernel.io.attach(Box::new(Files(bytes)));
    memory.load(PATH, format!("{FILE}\0").as_bytes()).unwrap();
    memory.write_u32(ARGS, 0xfeed_beef).unwrap();
    (kernel, cpu, memory)
}

fn call(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import {
        library: "ModuleMgrForUser".into(),
        nid,
        stub: MAIN,
    };
    assert!(Kernel::supports(&import));
    kernel.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

fn finish_entry(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory) {
    for _ in 0..32 {
        if cpu.pc == THREAD_RETURN {
            kernel.handle_return(cpu, memory).unwrap();
            return;
        }
        assert_eq!(cpu.step(memory).unwrap(), StepOutcome::Executed);
    }
    panic!("module entry failed to return");
}

#[test]
fn terminating_a_module_start_thread_reports_failure_and_releases_its_helper_stack() {
    fn thread(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
        c.r[4..10].fill(0);
        c.r[4..4 + args.len()].copy_from_slice(args);
        k.invoke(
            &Import {
                library: "ThreadManForUser".into(),
                nid,
                stub: MAIN,
            },
            c,
            m,
        )
        .unwrap();
        k.calls().back().unwrap().result
    }
    let (mut k, mut c, mut m) = setup(plugin(0));
    let worker = thread(
        &mut k,
        &mut c,
        &mut m,
        0x446d_8de6,
        &[PATH, MAIN + 0x400, 0x10, 0x1000, 0, 0],
    );
    thread(&mut k, &mut c, &mut m, 0xf475_845d, &[worker, 0, 0]);
    thread(&mut k, &mut c, &mut m, 0x9ace_131e, &[]);
    let module = call(&mut k, &mut c, &mut m, 0x977d_e386, &[PATH, 0, 0]);
    let free = total_free(&mut k, &mut c, &mut m);
    m.write_u32(STATUS, 0xdead_beef).unwrap();
    call(
        &mut k,
        &mut c,
        &mut m,
        0x50f0_c1ec,
        &[module, 4, ARGS, STATUS, 0],
    );
    let helper = k.current_thread();
    assert!(
        k.threads()
            .find(|t| t.id == helper)
            .unwrap()
            .module_start
            .is_some()
    );
    thread(&mut k, &mut c, &mut m, 0xd59e_ad2f, &[worker]);
    assert_eq!(k.current_thread(), worker);
    assert_eq!(thread(&mut k, &mut c, &mut m, 0x6164_03ba, &[helper]), 0);
    assert!(k.threads().all(|t| t.id != helper));
    assert_eq!(m.read_u32(STATUS).unwrap(), 0x8002_01ac);
    assert_eq!(
        k.modules.as_ref().unwrap().get(module).unwrap().state,
        ModuleState::Loaded
    );
    thread(&mut k, &mut c, &mut m, 0x9ace_131e, &[]);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.r[2], 0x8002_01ac);
    assert_eq!(total_free(&mut k, &mut c, &mut m), free);
    // Failed startup leaves the real loaded module available to retry/unload.
    assert_eq!(call(&mut k, &mut c, &mut m, 0x2e09_11aa, &[module]), module);
}

#[test]
fn self_unload_without_stop_export_deletes_caller_and_returns_exact_bootstrap_reservations() {
    let mut bytes = image(0, true, "plugin", None, 0xd632_acdb);
    word(&mut bytes, 0x100, 0x03e0_0008); // No module_stop export.
    let (mut k, mut c, mut m) = setup(bytes);
    let id = call(&mut k, &mut c, &mut m, 0x977d_e386, &[PATH, 0, 0]);
    let entry = k
        .modules
        .as_ref()
        .unwrap()
        .get(id)
        .unwrap()
        .executable
        .entry;
    c.r[4..10].copy_from_slice(&[PATH, entry, 0x30, 0x1000, 0, 0]);
    k.invoke(
        &Import {
            library: "ThreadManForUser".into(),
            nid: 0x446d_8de6,
            stub: MAIN,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    let worker = c.r[2];
    c.r[4..7].copy_from_slice(&[worker, 0, 0]);
    k.invoke(
        &Import {
            library: "ThreadManForUser".into(),
            nid: 0xf475_845d,
            stub: MAIN,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    let before = total_free(&mut k, &mut c, &mut m);
    c.jump(MAIN + 0x10);
    call(&mut k, &mut c, &mut m, 0x8f2d_f740, &[7, 0, 0, STATUS, 0]);
    assert_eq!(k.current_thread(), worker);
    assert_eq!(c.pc, entry);
    assert!(k.threads().all(|thread| thread.id != 1));
    assert!(k.modules.as_ref().unwrap().get(MAIN_MODULE_ID).is_none());
    assert!(k.modules.as_ref().unwrap().get(id).is_some());
    // The output itself belongs to unloaded text and is poisoned afterwards.
    assert_eq!(m.read_u32(STATUS).unwrap(), 0x4d);
    assert_eq!(
        total_free(&mut k, &mut c, &mut m),
        before + 0x2000 + 0x10000
    );
}

#[test]
fn self_unload_executes_real_stop_with_gp_and_args_then_deletes_the_calling_thread() {
    let (mut k, mut c, mut m) = setup(plugin(0));
    let id = call(&mut k, &mut c, &mut m, 0x977d_e386, &[PATH, 0, 0]);
    call(
        &mut k,
        &mut c,
        &mut m,
        0x50f0_c1ec,
        &[id, 4, ARGS, STATUS, 0],
    );
    finish_entry(&mut k, &mut c, &mut m);
    let module = &k.modules.as_ref().unwrap().get(id).unwrap().executable;
    let entry = module.entry;
    let gp = module.gp.unwrap();
    // The stop body copies the supplied argument through module GP.
    m.write_u32(gp, INFO).unwrap();
    for (index, opcode) in [
        0x8f88_0000,
        0x8ca9_0000,
        0xad09_0000,
        0x2402_0000,
        0x03e0_0008,
        0,
    ]
    .into_iter()
    .enumerate()
    {
        m.write_u32(entry + 0x20 + index as u32 * 4, opcode)
            .unwrap();
    }
    let before = total_free(&mut k, &mut c, &mut m);
    let allocation = k
        .modules
        .as_ref()
        .unwrap()
        .get(id)
        .unwrap()
        .allocations
        .iter()
        .map(|block| block.size)
        .sum::<u32>();
    c.jump(entry + 0x10);
    call(
        &mut k,
        &mut c,
        &mut m,
        0x8f2d_f740,
        &[9, 4, ARGS, STATUS, 0],
    );
    assert_ne!(k.current_thread(), 1);
    assert_eq!(c.pc, entry + 0x20);
    assert_eq!(c.r[28], gp);
    assert_eq!(m.read_u32(c.r[5]).unwrap(), 0xfeed_beef);
    finish_entry(&mut k, &mut c, &mut m);
    assert_eq!(m.read_u32(INFO).unwrap(), 0xfeed_beef);
    assert_eq!(m.read_u32(entry).unwrap(), 0x4d);
    assert_eq!(m.read_u32(STATUS).unwrap(), 0);
    assert!(k.modules.as_ref().unwrap().get(id).is_none());
    assert!(k.threads().all(|thread| thread.id != 1));
    assert_eq!(k.exit_status, Some(0)); // Helper's return completes the final thread.
    assert_eq!(
        total_free(&mut k, &mut c, &mut m),
        before + allocation + 0x10000
    );
}

#[test]
fn failed_stop_and_invalid_self_unload_leave_the_caller_and_module_resident() {
    let (mut k, mut c, mut m) = setup(plugin(0));
    let id = call(&mut k, &mut c, &mut m, 0x977d_e386, &[PATH, 0, 0]);
    call(
        &mut k,
        &mut c,
        &mut m,
        0x50f0_c1ec,
        &[id, 4, ARGS, STATUS, 0],
    );
    finish_entry(&mut k, &mut c, &mut m);
    let entry = k
        .modules
        .as_ref()
        .unwrap()
        .get(id)
        .unwrap()
        .executable
        .entry;
    m.write_u32(entry + 0x20, 0x2402_0001).unwrap();
    c.jump(entry + 0x10);
    let count = k.threads().count();
    for args in [
        [0, 0, 0, STATUS + 1, 0],
        [0, 4, u32::MAX, STATUS, 0],
        [0, 0, 0, STATUS, OPTIONS + 1],
    ] {
        assert_eq!(
            call(&mut k, &mut c, &mut m, 0x8f2d_f740, &args),
            0x8002_00d3
        );
        assert_eq!(k.threads().count(), count);
        assert_eq!(
            k.modules.as_ref().unwrap().get(id).unwrap().state,
            ModuleState::Started
        );
    }
    call(&mut k, &mut c, &mut m, 0x8f2d_f740, &[0, 0, 0, STATUS, 0]);
    finish_entry(&mut k, &mut c, &mut m);
    assert_eq!(k.current_thread(), 1);
    assert_eq!(c.pc, entry + 0x10);
    assert_eq!(c.r[2], 0x8002_0136);
    assert_eq!(m.read_u32(STATUS).unwrap(), 1);
    assert_eq!(
        k.modules.as_ref().unwrap().get(id).unwrap().state,
        ModuleState::Started
    );
}

#[test]
fn self_unload_refuses_other_live_code_users_and_nonstoppable_modules_without_mutation() {
    let (mut k, mut c, mut m) = setup(plugin(0));
    c.r[4..10].copy_from_slice(&[PATH, MAIN + 0x400, 0x30, 0x1000, 0, 0]);
    k.invoke(
        &Import {
            library: "ThreadManForUser".into(),
            nid: 0x446d_8de6,
            stub: MAIN,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    let worker = c.r[2];
    c.r[4..7].copy_from_slice(&[worker, 0, 0]);
    k.invoke(
        &Import {
            library: "ThreadManForUser".into(),
            nid: 0xf475_845d,
            stub: MAIN,
        },
        &mut c,
        &mut m,
    )
    .unwrap();
    c.jump(MAIN + 0x10);
    let free = total_free(&mut k, &mut c, &mut m);
    let generation = m.write_generation();
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x8f2d_f740, &[0, 0, 0, STATUS, 0]),
        0x8002_0131
    );
    assert_eq!(m.write_generation(), generation);
    assert_eq!(total_free(&mut k, &mut c, &mut m), free);
    assert_eq!(
        k.modules
            .as_ref()
            .unwrap()
            .get(MAIN_MODULE_ID)
            .unwrap()
            .state,
        ModuleState::Started
    );
    let mut bytes = plugin(0);
    half(&mut bytes, 0x140, 1);
    let (mut k, mut c, mut m) = setup(bytes);
    let id = call(&mut k, &mut c, &mut m, 0x977d_e386, &[PATH, 0, 0]);
    call(
        &mut k,
        &mut c,
        &mut m,
        0x50f0_c1ec,
        &[id, 4, ARGS, STATUS, 0],
    );
    finish_entry(&mut k, &mut c, &mut m);
    c.jump(
        k.modules
            .as_ref()
            .unwrap()
            .get(id)
            .unwrap()
            .executable
            .entry,
    );
    assert_eq!(
        call(&mut k, &mut c, &mut m, 0x8f2d_f740, &[0, 0, 0, STATUS, 0]),
        0x8002_0136
    );
    assert_eq!(k.current_thread(), 1);
    assert_eq!(
        k.modules.as_ref().unwrap().get(id).unwrap().state,
        ModuleState::Started
    );
}

fn io_call(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    kernel
        .io
        .invoke(
            &Import {
                library: "IoFileMgrForUser".into(),
                nid,
                stub: 0,
            },
            cpu,
            memory,
        )
        .unwrap();
    cpu.r[2]
}

#[test]
fn load_by_id_uses_the_open_disc_descriptor_position_and_keeps_it_open() {
    let mut container = vec![0xa5; 32];
    container.extend(plugin(0));
    let size = container.len() as u32;
    let (mut kernel, mut cpu, mut memory) = setup(container);
    let fd = io_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 0x4001, 0],
    );
    assert_eq!(fd, 3);
    assert_eq!(
        io_call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x6896_3324,
            &[fd, 32, 0]
        ),
        32
    );
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xb7f4_6618,
        &[fd, u32::MAX, 0],
    );
    assert!((0x100..0x8000_0000).contains(&id));
    let module = kernel.modules.as_ref().unwrap().get(id).unwrap();
    assert_eq!(module.executable.module_name.as_deref(), Some("plugin"));
    assert_ne!(module.executable.entry, MAIN);
    assert!(kernel.last_module_error.is_none());
    assert_eq!(
        io_call(&mut kernel, &mut cpu, &mut memory, 0x6896_3324, &[fd, 0, 1]),
        size
    );
    assert_eq!(
        io_call(&mut kernel, &mut cpu, &mut memory, 0x810c_4bc3, &[fd]),
        0
    );
}

#[test]
fn load_by_id_validates_busy_descriptor_options_and_device_before_loading() {
    let (mut kernel, mut cpu, mut memory) = setup(plugin(0));
    let before = kernel.modules.as_ref().unwrap().modules().count();
    for fd in [0, 2, 99, u32::MAX] {
        assert_eq!(
            call(&mut kernel, &mut cpu, &mut memory, 0xb7f4_6618, &[fd, 0, 0]),
            psp::io::BAD_FD
        );
    }
    let fd = io_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x89aa_9906,
        &[PATH, 1, 0],
    );
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0xb7f4_6618, &[fd, 0, 0]),
        psp::io::ASYNC_BUSY
    );
    io_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0xe23e_ec33,
        &[fd, STATUS],
    );
    memory.write_u32(OPTIONS, 19).unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0xb7f4_6618,
            &[fd, 0, OPTIONS]
        ),
        0x8002_01bc
    );
    assert_eq!(
        io_call(&mut kernel, &mut cpu, &mut memory, 0x6896_3324, &[fd, 0, 1]),
        0
    );
    assert_eq!(kernel.modules.as_ref().unwrap().modules().count(), before);
    io_call(&mut kernel, &mut cpu, &mut memory, 0x810c_4bc3, &[fd]);
    memory.load(PATH, b"ms0:/PLUGIN.PRX\0").unwrap();
    let fd = io_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 1, 0],
    );
    assert_eq!(fd, 3);
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0xb7f4_6618, &[fd, 0, 0]),
        0x8002_0146
    );
    assert_eq!(
        io_call(&mut kernel, &mut cpu, &mut memory, 0x6896_3324, &[fd, 0, 1]),
        0
    );
    assert_eq!(kernel.modules.as_ref().unwrap().modules().count(), before);
}

#[test]
fn load_by_id_format_failure_does_not_write_guest_memory_or_invent_a_module() {
    let (mut kernel, mut cpu, mut memory) = setup(b"unsupported encrypted data".to_vec());
    let fd = io_call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x109f_50bc,
        &[PATH, 1, 0],
    );
    memory.fill(MAIN + 0x2000, 0x1000, 0x5a).unwrap();
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0xb7f4_6618, &[fd, 0, 0]),
        0x8002_0148
    );
    assert_eq!(kernel.modules.as_ref().unwrap().modules().count(), 1);
    assert_eq!(memory.read(MAIN + 0x2000, 0x1000).unwrap(), [0x5a; 0x1000]);
    assert!(
        kernel
            .last_module_error
            .as_ref()
            .is_some_and(|error| error.contains("ELF"))
    );
    assert_eq!(
        io_call(&mut kernel, &mut cpu, &mut memory, 0x810c_4bc3, &[fd]),
        0
    );
}

#[test]
fn module_entry_copies_arguments_across_a_vram_mirror() {
    let (mut kernel, mut cpu, mut memory) = setup(plugin(0));
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x977d_e386,
        &[PATH, 0, 0],
    );
    let gp = kernel
        .modules
        .as_ref()
        .unwrap()
        .get(id)
        .unwrap()
        .executable
        .gp
        .unwrap();
    let source = 0x041f_fffe;
    memory.load(source, &0x1234_abcd_u32.to_le_bytes()).unwrap();
    call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x50f0_c1ec,
        &[id, 4, source, STATUS, 0],
    );
    finish_entry(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(memory.read_u32(gp).unwrap(), 0x1234_abcd);
    assert_eq!(memory.read_u32(STATUS).unwrap(), 0);
}

#[test]
fn load_and_query_a_real_relocated_module_from_the_supplied_filesystem() {
    let (mut kernel, mut cpu, mut memory) = setup(plugin(0));
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x977d_e386,
        &[PATH, 0, 0],
    );
    assert!((0x100..0x8000_0000).contains(&id));
    let entry = kernel
        .modules
        .as_ref()
        .unwrap()
        .get(id)
        .unwrap()
        .executable
        .entry;
    assert_ne!(entry, MAIN);
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0xd8b7_3127, &[entry]),
        id
    );
    memory.write_u32(INFO, 96).unwrap();
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x748c_bed9, &[id, INFO]),
        0
    );
    assert_eq!(memory.read_u32(INFO + 40).unwrap(), entry);
    assert_eq!(memory.read_u32(INFO + 44).unwrap(), entry + 0x150);
    assert_eq!(memory.read_u32(INFO + 52).unwrap(), 0x200);
    assert_eq!(memory.read_u32(INFO + 60).unwrap(), 0x100);
    assert_eq!(memory.read(INFO + 68, 7).unwrap(), b"plugin\0");
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x6443_95e2,
            &[INFO, 4, STATUS]
        ),
        0
    );
    assert_eq!(memory.read_u32(INFO).unwrap(), MAIN_MODULE_ID);
    assert_eq!(memory.read_u32(STATUS).unwrap(), 2); // Total count, despite a short buffer.
}

#[test]
fn start_and_stop_execute_module_code_with_its_gp_arguments_and_status() {
    let (mut kernel, mut cpu, mut memory) = setup(plugin(0));
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x977d_e386,
        &[PATH, 0, 0],
    );
    memory.write_u32(OPTIONS, 20).unwrap();
    memory.write_u32(OPTIONS + 4, 2).unwrap();
    memory.write_u32(OPTIONS + 8, 0x2000).unwrap();
    memory.write_u32(OPTIONS + 12, 0x30).unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x50f0_c1ec,
            &[id, 4, ARGS, STATUS, OPTIONS]
        ),
        0
    );
    let helper = kernel.current_thread();
    assert_ne!(helper, 1);
    assert_eq!(
        kernel
            .threads()
            .find(|thread| thread.id == 1)
            .unwrap()
            .state,
        ThreadState::WaitingModule(id)
    );
    let thread = kernel.threads().find(|thread| thread.id == helper).unwrap();
    assert_eq!(thread.stack.size, 0x2000);
    assert_eq!(thread.priority, 0x30);
    assert_eq!(cpu.r[4], 4);
    assert_ne!(cpu.r[5], ARGS);
    assert_eq!(memory.read_u32(cpu.r[5]).unwrap(), 0xfeed_beef);
    let gp = cpu.r[28];
    finish_entry(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(kernel.current_thread(), 1);
    assert_eq!(cpu.r[2], id);
    assert_eq!(memory.read_u32(STATUS).unwrap(), 0);
    assert_eq!(memory.read_u32(gp).unwrap(), 0xfeed_beef);
    assert_eq!(
        kernel.modules.as_ref().unwrap().get(id).unwrap().state,
        ModuleState::Started
    );
    assert!(kernel.threads().all(|thread| thread.id != helper)); // Helper stack was freed.
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0xd1ff_982a,
            &[id, 0, 0, STATUS, 0]
        ),
        0
    );
    finish_entry(&mut kernel, &mut cpu, &mut memory);
    assert_eq!(cpu.r[2], 0);
    assert_eq!(
        kernel.modules.as_ref().unwrap().get(id).unwrap().state,
        ModuleState::Stopped
    );
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x2e09_11aa, &[id]),
        id
    );
    assert!(kernel.modules.as_ref().unwrap().get(id).is_none());
}

#[test]
fn load_module_rejects_sfo_metadata_before_installing_a_module() {
    // An empty PSF table, deliberately under the fixture's .prx name.
    let bytes = [0x4653_5000u32, 0x101, 20, 20, 0]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    let (mut kernel, mut cpu, mut memory) = setup(bytes);
    assert_eq!(
        call(&mut kernel, &mut cpu, &mut memory, 0x977d_e386, &[PATH, 0, 0]),
        u32::MAX
    );
    assert_eq!(kernel.modules.as_ref().unwrap().modules().count(), 1);
    assert!(kernel.last_module_error.as_deref().unwrap().contains("SFO"));
}

#[test]
fn missing_and_unsupported_files_return_guest_errors_without_fake_modules() {
    let (mut kernel, mut cpu, mut memory) = setup(b"not an executable".to_vec());
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x977d_e386,
            &[PATH, 0, 0]
        ),
        0x8002_0148
    );
    assert!(kernel.last_module_error.is_some());
    assert_eq!(kernel.modules.as_ref().unwrap().modules().count(), 1);
    memory.load(PATH, b"disc0:/missing.prx\0").unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x977d_e386,
            &[PATH, 0, 0]
        ),
        NOT_FOUND
    );
    assert_eq!(kernel.modules.as_ref().unwrap().modules().count(), 1);
}

#[test]
fn failed_and_nonresident_entry_results_are_propagated_to_the_parent() {
    for (status, expected, present) in [(0xffffu16, u32::MAX, true), (1u16, 0, false)] {
        let (mut kernel, mut cpu, mut memory) = setup(plugin(status));
        let id = call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x977d_e386,
            &[PATH, 0, 0],
        );
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x50f0_c1ec,
            &[id, 4, ARGS, STATUS, 0],
        );
        finish_entry(&mut kernel, &mut cpu, &mut memory);
        assert_eq!(cpu.r[2], expected);
        assert_eq!(
            memory.read_u32(STATUS).unwrap(),
            status as i16 as i32 as u32
        );
        assert_eq!(kernel.modules.as_ref().unwrap().get(id).is_some(), present);
        if present {
            assert_eq!(
                kernel.modules.as_ref().unwrap().get(id).unwrap().state,
                ModuleState::Loaded
            );
        }
    }
}

#[test]
fn invalid_module_uid_options_and_pointers_do_not_spawn_threads() {
    let (mut kernel, mut cpu, mut memory) = setup(plugin(0));
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x977d_e386,
        &[PATH, 0, 0],
    );
    for args in [
        [0x777, 0, 0, 0, 0],
        [id, 4, 0xdead_beef, STATUS, 0],
        [id, 0, 0, STATUS + 1, 0],
    ] {
        assert!(call(&mut kernel, &mut cpu, &mut memory, 0x50f0_c1ec, &args) >= 0x8000_0000);
        assert_eq!(kernel.current_thread(), 1);
        assert_eq!(kernel.threads().count(), 1);
    }
    memory.write_u32(OPTIONS, 20).unwrap();
    memory.write_u32(OPTIONS + 12, 0x78).unwrap();
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x50f0_c1ec,
            &[id, 0, 0, 0, OPTIONS]
        ),
        0x8002_0193
    );
    assert_eq!(kernel.threads().count(), 1);
    assert_eq!(
        call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x2e09_11aa,
            &[MAIN_MODULE_ID]
        ),
        0x8002_0138
    );
}

#[test]
fn retail_lmoption_ignores_unused_flags_and_reserved_bytes() {
    // Exact LMOption words read from Patapon and Patapon2 before LIBCCC.PRX.
    for words in [
        [20, 2, 2, u32::MAX, 0xffff_0100],
        [20, 2, 2, 0x08b8_0000, 0x08ad_0100],
    ] {
        let (mut kernel, mut cpu, mut memory) = setup(plugin(0));
        for (i, word) in words.into_iter().enumerate() {
            memory.write_u32(OPTIONS + i as u32 * 4, word).unwrap();
        }
        let id = call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x977d_e386,
            &[PATH, u32::MAX, OPTIONS],
        );
        assert!(id < 0x8000_0000);
        assert!(kernel.modules.as_ref().unwrap().get(id).is_some());
        assert_eq!(kernel.last_module_error, None);
        assert_eq!(kernel.threads().count(), 1);
    }
}

fn total_free(kernel: &mut Kernel, cpu: &mut Cpu, memory: &mut Memory) -> u32 {
    let import = Import {
        library: "SysMemUserForUser".into(),
        nid: 0xf919_f628,
        stub: MAIN,
    };
    kernel.invoke(&import, cpu, memory).unwrap();
    cpu.r[2]
}

#[test]
fn a_library_without_init_starts_without_spawning_or_executing_a_thread() {
    for sentinel in [0, u32::MAX] {
        let mut bytes = image(0, true, "library", Some("LibraryAPI"), 0x1234);
        word(&mut bytes, 24, sentinel);
        assert!(psp::Psp::boot_elf(&bytes).is_err()); // A library cannot be the main program.
        let (mut kernel, mut cpu, mut memory) = setup(bytes);
        let before = total_free(&mut kernel, &mut cpu, &mut memory);
        let id = call(
            &mut kernel,
            &mut cpu,
            &mut memory,
            0x977d_e386,
            &[PATH, 0, 0],
        );
        let after_load = total_free(&mut kernel, &mut cpu, &mut memory);
        assert!(after_load < before);
        let entry = kernel
            .modules
            .as_ref()
            .unwrap()
            .lookup_export("LibraryAPI", 0x1234)
            .unwrap()
            .address;
        memory.write_u32(STATUS, 0xdead_beef).unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut cpu,
                &mut memory,
                0x50f0_c1ec,
                &[id, 0, 0, STATUS, 0]
            ),
            id
        );
        assert_eq!(kernel.current_thread(), 1);
        assert_eq!(kernel.threads().count(), 1);
        assert_eq!(memory.read_u32(STATUS).unwrap(), 0);
        assert_eq!(memory.read_u32(entry).unwrap(), 13); // BREAK export was not run.
        assert_eq!(
            kernel.modules.as_ref().unwrap().get(id).unwrap().state,
            ModuleState::Started
        );
        assert_eq!(total_free(&mut kernel, &mut cpu, &mut memory), after_load);
        assert_eq!(
            call(
                &mut kernel,
                &mut cpu,
                &mut memory,
                0xd1ff_982a,
                &[id, 0, 0, STATUS, 0]
            ),
            0
        );
        assert_eq!(kernel.threads().count(), 1);
        assert_eq!(
            call(&mut kernel, &mut cpu, &mut memory, 0x2e09_11aa, &[id]),
            id
        );
        assert_eq!(total_free(&mut kernel, &mut cpu, &mut memory), before);
    }
}

#[test]
fn a_thread_created_for_dynamic_module_code_uses_that_modules_gp() {
    let (mut kernel, mut cpu, mut memory) = setup(plugin(0));
    let id = call(
        &mut kernel,
        &mut cpu,
        &mut memory,
        0x977d_e386,
        &[PATH, 0, 0],
    );
    let module = &kernel.modules.as_ref().unwrap().get(id).unwrap().executable;
    let entry = module.entry + 0x20;
    let expected_gp = module.gp.unwrap();
    assert_ne!(expected_gp, cpu.r[28]);
    cpu.r[4..10].copy_from_slice(&[PATH, entry, 0x30, 0x2000, 0, 0]);
    let import = Import {
        library: "ThreadManForUser".into(),
        nid: 0x446d_8de6,
        stub: MAIN,
    };
    kernel.invoke(&import, &mut cpu, &mut memory).unwrap();
    let thread = kernel
        .threads()
        .find(|thread| thread.id == cpu.r[2])
        .unwrap();
    assert_eq!(thread.cpu.r[28], expected_gp);
}

#[test]
fn a_sony_library_the_kernel_serves_is_loaded_but_not_run() {
    // Tony Hawk's Underground 2 Remix loads Sony's mpeg.prx from its disc; its module_start needs the
    // firmware's video codec driver, and the game's sceMpeg calls go to the kernel's own service.
    let mut bytes = plugin(7);
    let name = b"sceMpeg_library\0";
    bytes[0x144..0x144 + name.len()].copy_from_slice(name);
    let (mut kernel, mut cpu, mut memory) = setup(bytes);
    let id = call(&mut kernel, &mut cpu, &mut memory, 0x977d_e386, &[PATH, 0, 0]);
    assert!((0x100..0x8000_0000).contains(&id));
    memory.write_u32(STATUS, 0xdead).unwrap();
    let threads = kernel.threads().count();
    let started = call(&mut kernel, &mut cpu, &mut memory, 0x50f0_c1ec, &[id, 4, ARGS, STATUS, 0]);
    assert_eq!(started, id, "started at once, without a module_start thread");
    assert_eq!(kernel.threads().count(), threads);
    assert_eq!(memory.read_u32(STATUS).unwrap(), 0, "a success status, not module_start's 7");
    assert_eq!(kernel.modules.as_ref().unwrap().get(id).unwrap().state, ModuleState::Started);
}
