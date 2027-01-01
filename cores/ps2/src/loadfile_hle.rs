//! LOADFILE RPC backed by our Rust BIOS and real R3000A module execution.
//!
//! A loaded module ID is returned only after its actual entry returns. No ROM0
//! image, native replacement ID or Sony version is invented. Unsupported RPCs
//! remain explicit, including EE ELF loading, encrypted modules and stop/unload.
//! ABI and error references, independently implemented:
//! <https://github.com/ps2dev/ps2sdk/blob/master/common/include/loadfile-common.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/loadfile/src/loadfile.c>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/modload/src/modload.c>

use crate::{
    Memory,
    disc_fs::{DiscError, DiscFs},
    iop_bios::{self, ModuleState},
    iop_hle::{HleError, RpcOutcome, RpcService, ServiceCall, ServiceContext},
};

pub const SID: u32 = 0x8000_0006;
pub const CAPACITY: u32 = 512;
pub const MAX_IRX_BYTES: usize = 2 * 1024 * 1024;
/// Revision of our independently written Rust backend, separate from RPC tags.
pub const IMPLEMENTATION_REVISION: u32 = 1;
const PATH_BYTES: usize = 252;
const ARGUMENT_OFFSET: usize = 260;
const MAX_ARGUMENTS: usize = 16; // Explicit native BIOS bound, including argv0.

/// Four-byte LOADFILE wire compatibility tag, separate from implementation or
/// firmware-code identity. The supplied EE libraries compare all four bytes
/// against `2800`/`3000`; only exactly recognized firmware content selects those
/// profiles during reboot. Our native baseline explicitly targets `3000`.
/// This remains a partial implementation: unsupported RPCs return an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct NativeLoadfileProfile {
    pub version: [u8; 4],
}
impl Default for NativeLoadfileProfile {
    fn default() -> Self {
        Self { version: *b"3000" }
    }
}
impl NativeLoadfileProfile {
    pub fn for_firmware(profile: crate::iop_reboot::NativeFirmwareProfile) -> Self {
        Self {
            version: profile.loadfile_version(),
        }
    }
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
struct Pending {
    module: u32,
    reply: u32,
}
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Loadfile {
    pending: Option<Pending>,
    profile: NativeLoadfileProfile,
}

pub fn service() -> (u32, u32, Box<dyn RpcService>) {
    service_with_profile(NativeLoadfileProfile::default())
}
pub fn service_with_profile(profile: NativeLoadfileProfile) -> (u32, u32, Box<dyn RpcService>) {
    (SID, CAPACITY, Box::new(Loadfile::with_profile(profile)))
}
fn invalid(reason: &'static str) -> HleError {
    HleError::Invalid {
        command: 0x8000_000a,
        reason,
    }
}
/// The drivers a game may load from its disc that our services replace, by the name inside the
/// IRX: `cdvd_st_driver` is cdvdstm.irx, the `cdrom_stm0:` device the stream calls (N command 9
/// of the CDVD service) are answered by natively.
const NATIVE_MODULES: &[&str] = &["cdvd_st_driver"];

fn unsupported(function: u32) -> HleError {
    HleError::UnsupportedCall {
        server: SID,
        function,
    }
}
fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}
fn half(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap())
}
fn mapped(address: u32, size: usize) -> Result<u32, HleError> {
    let physical = match address {
        0..=0x007f_ffff => address,
        0x8000_0000..=0x807f_ffff | 0xa000_0000..=0xa07f_ffff => address & 0x1fff_ffff,
        _ => return Err(invalid("LOADFILE pointer is outside IOP RAM")),
    };
    let offset = physical & 0x001f_ffff;
    if size > 0x0020_0000 - offset as usize {
        return Err(invalid("LOADFILE range crosses an IOP RAM mirror"));
    }
    Ok(0x1c00_0000 | offset)
}
fn text(bytes: &[u8]) -> Result<&str, HleError> {
    let end = bytes
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| invalid("LOADFILE string is not terminated"))?;
    std::str::from_utf8(&bytes[..end]).map_err(|_| invalid("LOADFILE path/name is not UTF-8"))
}
fn arguments<'a>(name: &'a [u8], bytes: &'a [u8], length: u32) -> Result<Vec<&'a [u8]>, HleError> {
    if length > PATH_BYTES as u32 {
        return Err(invalid("LOADFILE argument length is outside 0..252"));
    }
    let mut args = vec![name];
    let mut rest = &bytes[..length as usize];
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| invalid("LOADFILE arguments are not terminated within arg_len"))?;
        if args.len() == MAX_ARGUMENTS {
            return Err(HleError::Capacity(
                "LOADFILE exceeds the native BIOS 16-argument bound",
            ));
        }
        args.push(&rest[..end]);
        rest = &rest[end + 1..];
    }
    Ok(args)
}
fn reply(
    memory: &mut Memory,
    buffer: u32,
    result: i32,
    entry: i32,
) -> Result<RpcOutcome, HleError> {
    let mut bytes = [0; 16];
    bytes[..4].copy_from_slice(&result.to_le_bytes());
    bytes[4..8].copy_from_slice(&entry.to_le_bytes());
    memory.load(mapped(buffer, bytes.len())?, &bytes)?;
    Ok(RpcOutcome::Ready(Some(buffer)))
}
/// Answers the EE with RESULT and notes in the BIOS why PATH did not load.
fn failed(
    bios: &mut iop_bios::Bios,
    memory: &mut Memory,
    buffer: u32,
    path: &str,
    result: i32,
    reason: String,
) -> Result<RpcOutcome, HleError> {
    bios.note_failed_load(iop_bios::FailedLoad {
        path: path.to_owned(),
        result,
        reason,
    });
    reply(memory, buffer, result, 0)
}
fn loader_error(error: iop_bios::Error) -> Result<i32, HleError> {
    match error {
        iop_bios::Error::Irx(_) => Ok(-201),  // KE_ILLEGAL_OBJECT.
        iop_bios::Error::Link(_) => Ok(-200), // KE_LINKERR.
        iop_bios::Error::Kernel(code) => Ok(code),
        other => Err(other.into()),
    }
}
/// File-buffer loads have no wire size. Inspect only a bounded guest RAM view,
/// then copy the exact file extents referenced by its ELF tables. The actual IRX
/// loader subsequently validates format, relocation content and executable ABI.
fn buffer_image(memory: &Memory, address: u32) -> Result<Option<Vec<u8>>, HleError> {
    let available = 0x20_0000 - (address & 0x1f_ffff) as usize;
    let bytes = memory.read(mapped(address, available)?, available)?;
    let checked = || -> Option<usize> {
        if bytes.len() < 52 || &bytes[..4] != b"\x7fELF" {
            return None;
        }
        let phoff = word(bytes, 28) as usize;
        if half(bytes, 42) != 32 || half(bytes, 44) != 2 {
            return None;
        }
        let phend = phoff.checked_add(64)?;
        let headers = bytes.get(phoff..phend)?;
        let mut end = 52.max(phend);
        for ph in headers.chunks_exact(32) {
            end = end.max((word(ph, 4) as usize).checked_add(word(ph, 16) as usize)?);
        }
        let sections = half(bytes, 48) as usize;
        if sections != 0 {
            if half(bytes, 46) != 40 {
                return None;
            }
            let shoff = word(bytes, 32) as usize;
            let shend = shoff.checked_add(sections.checked_mul(40)?)?;
            let headers = bytes.get(shoff..shend)?;
            end = end.max(shend);
            for sh in headers.chunks_exact(40) {
                if word(sh, 4) != 8 && word(sh, 20) != 0 {
                    end = end.max((word(sh, 16) as usize).checked_add(word(sh, 20) as usize)?);
                }
            }
        }
        (end <= bytes.len() && end <= MAX_IRX_BYTES).then_some(end)
    };
    Ok(checked().map(|length| bytes[..length].to_vec()))
}

impl Loadfile {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn with_profile(profile: NativeLoadfileProfile) -> Self {
        Self {
            pending: None,
            profile,
        }
    }
}
impl RpcService for Loadfile {
    // A synchronous call without access to Bios cannot actually execute IRX.
    fn call(
        &mut self,
        function: u32,
        _buffer: u32,
        _size: u32,
        _reply_buffer: u32,
        _memory: &mut Memory,
        _disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        Err(unsupported(function))
    }
    fn begin(
        &mut self,
        call: ServiceCall,
        context: ServiceContext<'_>,
    ) -> Result<RpcOutcome, HleError> {
        if self.pending.is_some() {
            return Err(HleError::Capacity("LOADFILE entry is still running"));
        }
        // The primary handler never dereferences its input for GET_VERSION.
        // Only the actual four-byte result is writable or required here.
        if call.function == 0xff {
            context
                .memory
                .load(mapped(call.reply_buffer, 4)?, &self.profile.version)?;
            return Ok(RpcOutcome::Ready(Some(call.reply_buffer)));
        }
        let required = match call.function {
            0 | 6 => 512,
            9 => 260,
            10 => 4,
            other => return Err(unsupported(other)),
        };
        if (call.size as usize) < required {
            return Err(invalid("LOADFILE request is truncated"));
        }
        let ServiceContext { memory, disc, bios } = context;
        // Preflight the complete reply before allocating or starting anything.
        memory.check_range(mapped(call.reply_buffer, 16)?, 16)?;
        let input = memory
            .read(mapped(call.buffer, required)?, required)?
            .to_vec();
        if call.function == 9 {
            let name = text(&input[8..260])?;
            let id = bios
                .module_statuses()
                .filter(|m| m.name.as_deref() == Some(name))
                .map(|m| m.id)
                .max();
            return reply(
                memory,
                call.reply_buffer,
                id.map_or(-202, |id| id as i32),
                0,
            );
        }
        if call.function == 10 {
            let address = word(&input, 0);
            // Module ranges are physical addresses. Accept the IOP's RAM aliases
            // while excluding allocator padding beyond the executable image.
            let physical = match address {
                0..=0x007f_ffff => Some(address & 0x1f_ffff),
                0x8000_0000..=0x807f_ffff | 0xa000_0000..=0xa07f_ffff => Some(address & 0x1f_ffff),
                _ => None,
            };
            let id = physical.and_then(|address| {
                bios.module_statuses()
                    .find(|m| address >= m.base && address - m.base < m.image_size)
                    .map(|m| m.id)
            });
            return reply(
                memory,
                call.reply_buffer,
                id.map_or(-202, |id| id as i32),
                0,
            );
        }
        let name = if call.function == 0 {
            text(&input[8..260])?
        } else {
            "LBbyEE"
        };
        let length = word(&input, if call.function == 0 { 0 } else { 4 });
        let args = arguments(name.as_bytes(), &input[ARGUMENT_OFFSET..512], length)?;
        let image = if call.function == 0 {
            if name
                .get(..5)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("rom0:"))
            {
                return Err(HleError::UnavailableModule {
                    path: name.to_owned(),
                });
            }
            let Some(disc) = disc else {
                let reason = "no disc".into();
                return failed(bios, memory, call.reply_buffer, name, -203, reason);
            };
            match disc.read_file(name, MAX_IRX_BYTES) {
                Ok(bytes) => bytes,
                Err(
                    error @ (DiscError::NotFound(_)
                    | DiscError::NotDirectory
                    | DiscError::IsDirectory),
                ) => {
                    let reason = error.to_string();
                    return failed(bios, memory, call.reply_buffer, name, -203, reason);
                }
                Err(error @ (DiscError::Backend(_) | DiscError::Invalid(_))) => {
                    let reason = error.to_string();
                    return failed(bios, memory, call.reply_buffer, name, -204, reason);
                }
                Err(other) => return Err(other.into()),
            }
        } else {
            let Some(bytes) = buffer_image(memory, word(&input, 0))? else {
                let reason = "no IRX in the buffer".into();
                return failed(bios, memory, call.reply_buffer, name, -201, reason);
            };
            bytes
        };
        // A Sony driver whose work our own services do is not run: the game finds it by its name.
        if let Some(native) = crate::irx::load(&image, 0x0004_0000)
            .ok()
            .and_then(|image| image.module.name)
            .filter(|name| NATIVE_MODULES.contains(&name.as_str()))
        {
            return match bios.load_native_module(&native) {
                Ok(id) => reply(memory, call.reply_buffer, id as i32, 2),
                Err(error) => {
                    let reason = error.to_string();
                    let result = loader_error(error)?;
                    failed(bios, memory, call.reply_buffer, name, result, reason)
                }
            };
        }
        let id = match bios.load_module(memory, &image) {
            Ok(id) => id,
            Err(error) => {
                let reason = error.to_string();
                let result = loader_error(error)?;
                return failed(bios, memory, call.reply_buffer, name, result, reason);
            }
        };
        if let Err(error) = bios.start_module(memory, id, &args) {
            let reason = error.to_string();
            let result = loader_error(error)?;
            return failed(bios, memory, call.reply_buffer, name, result, reason);
        }
        self.pending = Some(Pending {
            module: id,
            reply: call.reply_buffer,
        });
        Ok(RpcOutcome::Pending)
    }
    fn poll(&mut self, context: ServiceContext<'_>) -> Result<RpcOutcome, HleError> {
        let pending = self
            .pending
            .ok_or_else(|| invalid("LOADFILE has no pending module entry"))?;
        if let Some(value) = context.bios.module_return(pending.module) {
            let result = reply(context.memory, pending.reply, pending.module as i32, value)?;
            context.bios.take_module_return(pending.module);
            self.pending = None;
            return Ok(result);
        }
        let module = context
            .bios
            .module_status(pending.module)
            .ok_or_else(|| invalid("LOADFILE pending module disappeared"))?;
        match module.state {
            ModuleState::Starting(_) => Ok(RpcOutcome::Pending),
            ModuleState::Returned(_) => Err(invalid("LOADFILE module return receipt is missing")),
            ModuleState::ExitedWithoutReturn => Err(invalid(
                "LOADFILE module exited without returning from _start",
            )),
            ModuleState::Loaded => Err(invalid("LOADFILE pending module was not started")),
        }
    }
}
