use psp::io::{FileInfo, FileSystem, NOT_FOUND};
use psp::{CpuError, Psp, elf};
#[path = "common/module_image.rs"]
mod module_image;
use module_image::{half, image, word};

const MAIN: u32 = 0x0880_4000;
const RETURN: u32 = MAIN + 0x3c;
const LOAD: u32 = MAIN + 0x180;
const START: u32 = MAIN + 0x188;
const FUNCTION: u32 = MAIN + 0x190;
const PATH: u32 = MAIN + 0x1a0;
const NID: u32 = 0x1234_5678;
const VALUE: u32 = 0xfeed_cafe;
const FILE: &str = "disc0:/PSP_GAME/USRDIR/PLUGIN.PRX";

#[derive(Debug)]
struct Files(Vec<u8>);
impl FileSystem for Files {
    fn stat(&mut self, path: &str) -> Result<FileInfo, u32> {
        if path != FILE {
            return Err(NOT_FOUND);
        }
        Ok(FileInfo {
            size: self.0.len() as u64,
            is_directory: false,
        })
    }
    fn read(&mut self, path: &str, offset: u64, output: &mut [u8]) -> Result<usize, u32> {
        self.stat(path)?;
        let offset = usize::try_from(offset).map_err(|_| NOT_FOUND)?;
        let count = output.len().min(self.0.len().saturating_sub(offset));
        if count != 0 {
            output[..count].copy_from_slice(&self.0[offset..offset + count]);
        }
        Ok(count)
    }
}

fn main_image() -> Vec<u8> {
    let mut bytes = image(MAIN, false, "main", None, 0xd632_acdb);
    word(&mut bytes, 0x16c, MAIN + 0x100);
    word(&mut bytes, 0x170, MAIN + 0x128);
    for (offset, name, count, nids, stub) in [
        (0x200, MAIN + 0x130, 2, MAIN + 0x160, LOAD),
        (0x214, MAIN + 0x150, 1, MAIN + 0x168, FUNCTION),
    ] {
        word(&mut bytes, offset, name);
        bytes[offset + 8] = 5;
        half(&mut bytes, offset + 10, count);
        word(&mut bytes, offset + 12, nids);
        word(&mut bytes, offset + 16, stub);
    }
    bytes[0x230..0x241].copy_from_slice(b"ModuleMgrForUser\0");
    bytes[0x250..0x257].copy_from_slice(b"plugin\0");
    word(&mut bytes, 0x260, 0x977d_e386);
    word(&mut bytes, 0x264, 0x50f0_c1ec);
    word(&mut bytes, 0x268, NID);
    bytes[0x2a0..0x2a0 + FILE.len()].copy_from_slice(FILE.as_bytes());
    bytes
}

fn plugin(nonresident: bool) -> Vec<u8> {
    let mut bytes = image(0, true, "plugin", Some("plugin"), NID);
    // Function uses both PIC entry registers and produces integer/FPU results.
    for (i, opcode) in [0x8f82_0000, 0x0320_1821, 0x4482_0000, 0x03e0_0008, 0]
        .into_iter()
        .enumerate()
    {
        word(&mut bytes, 0x100 + i * 4, opcode);
    }
    word(&mut bytes, 0x250, VALUE);
    if nonresident {
        word(&mut bytes, 24, 0x20);
        word(&mut bytes, 0x168, 0xa0);
        bytes[0x198] = 4;
        half(&mut bytes, 0x19a, 1);
        word(&mut bytes, 0x19c, 0xd0);
        word(&mut bytes, 0x1d0, 0xd632_acdb);
        word(&mut bytes, 0x1d4, 0x20);
        for (i, opcode) in [0x2402_0001, 0x03e0_0008, 0].into_iter().enumerate() {
            word(&mut bytes, 0x120 + i * 4, opcode);
        }
        let relocations = [0x60, 0x64, 0x68, 0x8c, 0xc4, 0x80, 0x9c, 0xd4];
        word(&mut bytes, 100, relocations.len() as u32 * 8);
        for (i, offset) in relocations.into_iter().enumerate() {
            word(&mut bytes, 0x300 + i * 8, offset);
            word(&mut bytes, 0x304 + i * 8, 2);
        }
    }
    bytes
}

fn machine(nonresident: bool) -> Psp {
    let bytes = main_image();
    // Fixture metadata itself passes the production bounded loader.
    elf::prepare(&bytes).unwrap();
    let mut psp = Psp::boot_elf(&bytes).unwrap();
    psp.attach_filesystem(Box::new(Files(plugin(nonresident))))
        .unwrap();
    psp
}

fn call(psp: &mut Psp, stub: u32, args: &[u32]) -> u32 {
    let cpu = psp.cpu_mut();
    cpu.r[4..10].fill(0);
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    cpu.r[31] = RETURN;
    cpu.jump(stub);
    for _ in 0..100 {
        if psp.cpu().pc == RETURN {
            return psp.cpu().r[2];
        }
        psp.step().unwrap();
    }
    panic!("guest call did not return: {:#x}", psp.cpu().pc);
}

#[test]
fn dynamically_bound_export_executes_with_gp_t9_and_restores_caller_context() {
    let mut psp = machine(false);
    let id = call(&mut psp, LOAD, &[PATH, 0, 0]);
    assert!(id < 0x8000_0000);
    let module = psp
        .kernel()
        .unwrap()
        .modules
        .as_ref()
        .unwrap()
        .get(id)
        .unwrap();
    let target = module
        .executable
        .exports
        .iter()
        .find(|e| e.nid == NID)
        .unwrap()
        .address;
    let module_gp = module.executable.gp.unwrap();
    assert_eq!(psp.memory().read_u32(module_gp).unwrap(), VALUE);
    let caller_gp = psp.cpu().r[28];
    assert_ne!(caller_gp, module_gp);
    assert_eq!(call(&mut psp, FUNCTION, &[]), VALUE);
    assert_eq!(psp.cpu().r[3], target);
    assert_eq!(psp.cpu().fpu.r[0], VALUE);
    assert_eq!(psp.cpu().r[28], caller_gp);
    assert_eq!(psp.cpu().r[31], RETURN);
    assert_eq!(psp.cpu().pc, RETURN);
}

#[test]
fn nonresident_module_start_removes_exports_before_the_parent_resumes() {
    let mut psp = machine(true);
    let id = call(&mut psp, LOAD, &[PATH, 0, 0]);
    assert!(id < 0x8000_0000);
    assert_eq!(call(&mut psp, FUNCTION, &[]), VALUE);
    assert_eq!(call(&mut psp, START, &[id, 0, 0, MAIN + 0x2f0, 0]), 0);
    assert_eq!(psp.memory().read_u32(MAIN + 0x2f0).unwrap(), 1);
    assert!(
        psp.kernel()
            .unwrap()
            .modules
            .as_ref()
            .unwrap()
            .get(id)
            .is_none()
    );
    psp.cpu_mut().jump(FUNCTION);
    assert!(
        matches!(psp.step(), Err(CpuError::UnresolvedImport { pc, nid:NID, library })
        if pc == FUNCTION && library == "plugin")
    );
}

#[test]
fn self_unload_removes_live_import_bindings_before_any_next_guest_instruction() {
    let mut bytes = plugin(false);
    // Resident initialization is separate from the exported test function.
    word(&mut bytes, 24, 0x20);
    for (i, opcode) in [0x2402_0000, 0x03e0_0008, 0].into_iter().enumerate() {
        word(&mut bytes, 0x120 + i * 4, opcode);
    }
    word(&mut bytes, 0x16c, 0x100);
    word(&mut bytes, 0x170, 0x114);
    word(&mut bytes, 0x200, 0x120);
    bytes[0x208] = 5;
    half(&mut bytes, 0x20a, 1);
    word(&mut bytes, 0x20c, 0x140);
    word(&mut bytes, 0x210, 0x160);
    bytes[0x220..0x231].copy_from_slice(b"ModuleMgrForUser\0");
    word(&mut bytes, 0x240, 0x8f2d_f740);
    let relocations = [
        0x60, 0x64, 0x68, 0x8c, 0xc4, 0x80, 0x6c, 0x70, 0x100, 0x10c, 0x110,
    ];
    word(&mut bytes, 100, relocations.len() as u32 * 8);
    for (i, offset) in relocations.into_iter().enumerate() {
        word(&mut bytes, 0x300 + i * 8, offset);
        word(&mut bytes, 0x304 + i * 8, 2);
    }
    let mut psp = Psp::boot_elf(&main_image()).unwrap();
    psp.attach_filesystem(Box::new(Files(bytes))).unwrap();
    let id = call(&mut psp, LOAD, &[PATH, 0, 0]);
    assert_eq!(call(&mut psp, START, &[id, 0, 0, MAIN + 0x2f0, 0]), id);
    assert_eq!(call(&mut psp, FUNCTION, &[]), VALUE);
    let module = psp
        .kernel()
        .unwrap()
        .modules
        .as_ref()
        .unwrap()
        .get(id)
        .unwrap();
    let base = module.executable.segments[0].address;
    let self_stub = base + 0x160;
    // Its original thread entry belongs to main. Firmware identifies the
    // module to remove from the syscall return PC in the callee instead.
    psp.cpu_mut().r[4..9].copy_from_slice(&[7, 0, 0, MAIN + 0x2f0, 0]);
    psp.cpu_mut().r[31] = base + 0x30;
    psp.cpu_mut().jump(self_stub);
    psp.step().unwrap();
    psp.step().unwrap();
    assert!(
        psp.kernel()
            .unwrap()
            .modules
            .as_ref()
            .unwrap()
            .get(id)
            .is_none()
    );
    assert!(psp.imports().iter().all(|import| import.stub != self_stub));
    assert_eq!(psp.memory().read_u32(MAIN + 0x2f0).unwrap(), 0);
    psp.cpu_mut().jump(FUNCTION);
    assert!(
        matches!(psp.step(),Err(CpuError::UnresolvedImport{pc,nid:NID,library}) if pc==FUNCTION && library=="plugin")
    );
}
