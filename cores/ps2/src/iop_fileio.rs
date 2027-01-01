//! Native IOP `fileio` RPC service (`0x8000_0001`).
//!
//! Bridges EE `FILEIO` RPC client requests (`fioInit`, `fioOpen`, `fioClose`,
//! `fioRead`, `fioLseek`, `fioWrite`, `fioRemove`, `fioDopen`, `fioDclose`,
//! `fioDread`) to the IOP BIOS `Ioman` filesystem manager. File descriptors are shared directly with native `ioman`, as on a
//! retail PlayStation 2 console. Argument layouts and operation numbers follow
//! PS2SDK's common/include/fileio-common.h and ee/kernel/src/fileio.c.
//! Writes carry an EE pointer and up to 16 unaligned leading bytes, not an inline payload.

use crate::{
    Memory,
    disc_fs::DiscFs,
    iop_hle::{
        DmaSource, HleError, RpcOutcome, RpcService, ServiceCall, ServiceContext, ServiceDma,
    },
    sif_rpc as wire,
};

pub const SID: u32 = 0x8000_0001;
pub const CAPACITY: u32 = 0x880;

pub const FIO_OPEN: u32 = 0;
pub const FIO_CLOSE: u32 = 1;
pub const FIO_READ: u32 = 2;
pub const FIO_WRITE: u32 = 3;
pub const FIO_LSEEK: u32 = 4;
// ioctl 5, remove 6, mkdir 7, rmdir 8, dopen 9, dclose 10, dread 11.
pub const FIO_REMOVE: u32 = 6;
pub const FIO_DOPEN: u32 = 9;
pub const FIO_DCLOSE: u32 = 10;
pub const FIO_DREAD: u32 = 11;
/// The device control of FILEIO protocol 2200 and later (a header of an EE semaphore, a result
/// pointer and a result size, then the device name, the command and its buffers).
pub const FIO_DEVCTL: u32 = 23;
pub const FIO_INIT: u32 = 255;
/// The SIF command that tells the EE a protocol-2200 reply is in its buffer.
pub const CMD_FILEIO_REPLY: u32 = 0x8000_0011;

/// cdrom0:'s device control codes that set the drive's spin and retry behaviour and answer with
/// nothing but their result (cdvdman's CDIOC_SPINNOM, CDIOC_SPINSTM and CDIOC_TRYCNT).
const CDIOC_NO_DATA: &[u32] = &[0x4380, 0x4381, 0x4382];

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Fileio {
    extras: Vec<ServiceDma>,
    commands: Vec<Vec<u8>>,
    /// The module version the EE's library is told (FILEIO 3000 is the IOPRP300 generation's).
    version: [u8; 4],
    /// Where protocol 2200 replies go: the EE buffer its init call named.
    reply_pointer: u32,
}

impl Fileio {
    pub fn new() -> Self {
        Self {
            version: *b"3000",
            ..Self::default()
        }
    }
    pub fn with_version(version: [u8; 4]) -> Self {
        Self {
            version,
            ..Self::default()
        }
    }
}

pub fn service() -> (u32, u32, Box<dyn RpcService>) {
    (SID, CAPACITY, Box::new(Fileio::new()))
}

/// The FILEIO service reporting `version` (four ASCII digits) to the EE's library at its init.
pub fn service_with_version(version: [u8; 4]) -> (u32, u32, Box<dyn RpcService>) {
    (SID, CAPACITY, Box::new(Fileio::with_version(version)))
}

fn invalid(reason: &'static str) -> HleError {
    HleError::Invalid {
        command: wire::CMD_RPC_CALL,
        reason,
    }
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn i32_word(bytes: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn mapped(address: u32, size: usize) -> Result<u32, HleError> {
    let physical = match address {
        0..=0x007f_ffff => address,
        0x8000_0000..=0x807f_ffff | 0xa000_0000..=0xa07f_ffff => address & 0x1fff_ffff,
        _ => return Err(invalid("FILEIO pointer is outside IOP RAM")),
    };
    let offset = physical & 0x001f_ffff;
    if size > 0x0020_0000 - offset as usize {
        return Err(invalid("FILEIO range crosses an IOP RAM mirror"));
    }
    Ok(0x1c00_0000 | offset)
}

/// Open has a mode word before its path; remove and dopen carry only the path.
fn path_arg(input: &[u8], offset: usize) -> Result<&[u8], HleError> {
    let path_bytes = &input[offset..];
    let end = path_bytes
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| invalid("FILEIO path is not null-terminated"))?;
    Ok(&path_bytes[..end])
}

fn write_reply_i32(memory: &mut Memory, reply_buffer: u32, value: i32) -> Result<(), HleError> {
    let mut bytes = [0u8; 16];
    bytes[..4].copy_from_slice(&value.to_le_bytes());
    memory.load(mapped(reply_buffer, bytes.len())?, &bytes)?;
    Ok(())
}

fn write_init_reply(memory: &mut Memory, reply_buffer: u32) -> Result<(), HleError> {
    let mut bytes = [0u8; 16];
    // Word 0 = 0 (status OK)
    // Word 1 = 2 (FILEIO protocol version 2)
    bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
    memory.load(mapped(reply_buffer, bytes.len())?, &bytes)?;
    Ok(())
}

impl Fileio {
    /// A protocol-2200 answer: the generic reply (the semaphore to signal, the command, where the
    /// EE wants the result and its size, then the result) into the EE buffer the init call named,
    /// and the SIF command that says it is there.
    fn reply(
        &mut self,
        semaphore: u32,
        command: u32,
        result_pointer: u32,
        result_size: u32,
        result: i32,
    ) {
        if self.reply_pointer != 0 {
            let mut bytes = vec![0u8; 32];
            for (at, value) in [
                semaphore,
                command,
                result_pointer,
                result_size,
                result as u32,
            ]
            .into_iter()
            .enumerate()
            {
                bytes[at * 4..at * 4 + 4].copy_from_slice(&value.to_le_bytes());
            }
            self.extras.push(ServiceDma {
                destination: self.reply_pointer,
                source: DmaSource::Bytes(bytes),
            });
        }
        let mut packet = vec![0u8; 16];
        wire::CommandHeader {
            packet_size: 16,
            data_size: 0,
            destination: 0,
            command: CMD_FILEIO_REPLY,
            option: 0,
        }
        .encode_into(&mut packet)
        .expect("a sixteen-byte command header");
        self.commands.push(packet);
    }
}

impl Fileio {
    /// The calls of protocol 2200, whose packets start with the EE semaphore, the result pointer
    /// and the result size. Each is answered by a generic reply in the EE's buffer and a SIF
    /// command, and the call itself only says it was taken (1).
    fn begin_2200(
        &mut self,
        call: &ServiceCall,
        input: &[u8],
        context: ServiceContext<'_>,
    ) -> Result<RpcOutcome, HleError> {
        let too_short = || invalid("FILEIO protocol 2200 packet too short");
        if input.len() < 12 {
            return Err(too_short());
        }
        let (semaphore, result_pointer, result_size) =
            (word(input, 0), word(input, 4), word(input, 8));
        let result: i32 = match call.function {
            FIO_OPEN => {
                if input.len() < 21 {
                    return Err(too_short());
                }
                let mode = word(input, 12);
                let path = path_arg(input, 20)?;
                match context.bios.ioman_mut().open(
                    context.disc.as_mut(),
                    context.memory.iop_hardware.sio2.cards_mut(),
                    path,
                    mode,
                ) {
                    Ok(fd) => fd,
                    Err(crate::iop_ioman::Error::Unsupported(reason)) => {
                        return Err(HleError::Invalid {
                            command: wire::CMD_RPC_CALL,
                            reason,
                        });
                    }
                }
            }
            FIO_CLOSE => {
                if input.len() < 16 {
                    return Err(too_short());
                }
                context.bios.ioman_mut().close(i32_word(input, 12))
            }
            FIO_READ => {
                if input.len() < 24 {
                    return Err(too_short());
                }
                let (fd, destination, size) =
                    (i32_word(input, 12), word(input, 16), i32_word(input, 20));
                let (result, bytes) = context.bios.ioman_mut().read(
                    context.disc.as_mut(),
                    context.memory.iop_hardware.sio2.cards_mut(),
                    fd,
                    size,
                );
                if result > 0 && !bytes.is_empty() {
                    self.extras.push(ServiceDma {
                        destination,
                        source: DmaSource::Bytes(bytes),
                    });
                }
                result
            }
            FIO_WRITE => {
                if input.len() < 28 {
                    return Err(too_short());
                }
                let (fd, source, size, unaligned) = (
                    i32_word(input, 12),
                    word(input, 16),
                    i32_word(input, 20),
                    word(input, 24),
                );
                match crate::memory::ram_offset(source, size.max(0) as usize) {
                    Some(offset) if size >= 0 && unaligned == 0 => {
                        let bytes = context.memory.read(offset as u32, size as usize)?.to_vec();
                        context.bios.ioman_mut().write(
                            context.memory.iop_hardware.sio2.cards_mut(),
                            fd,
                            &bytes,
                            size,
                        )
                    }
                    _ => {
                        return Err(invalid(
                            "FILEIO protocol 2200 write is outside EE RAM or has an unaligned head",
                        ));
                    }
                }
            }
            FIO_LSEEK => {
                if input.len() < 24 {
                    return Err(too_short());
                }
                context.bios.ioman_mut().lseek(
                    i32_word(input, 12),
                    i32_word(input, 16),
                    word(input, 20),
                )
            }
            _ => {
                return Err(HleError::UnsupportedCall {
                    server: SID,
                    function: call.function,
                });
            }
        };
        self.reply(
            semaphore,
            call.function,
            result_pointer,
            result_size,
            result,
        );
        write_reply_i32(context.memory, call.reply_buffer, 1)?;
        Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
    }
}

impl RpcService for Fileio {
    fn max_extra_dma(&self) -> usize {
        4
    }

    fn take_commands(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.commands)
    }

    fn take_extra_dma(&mut self) -> Vec<ServiceDma> {
        std::mem::take(&mut self.extras)
    }

    fn begin(
        &mut self,
        call: ServiceCall,
        context: ServiceContext<'_>,
    ) -> Result<RpcOutcome, HleError> {
        if !self.extras.is_empty() {
            return Err(HleError::Capacity("FILEIO extra DMA was not taken"));
        }
        let input = context
            .memory
            .read(mapped(call.buffer, call.size as usize)?, call.size as usize)?
            .to_vec();

        if self.reply_pointer != 0 && !matches!(call.function, FIO_INIT | FIO_DEVCTL) {
            return self.begin_2200(&call, &input, context);
        }

        match call.function {
            // A library of protocol 2200 names the buffer its replies go to and expects the
            // module's version as ASCII digits; an older one gets the old two-word answer.
            FIO_INIT if input.len() >= 8 && word(&input, 0) != 0 => {
                self.reply_pointer = word(&input, 0);
                let mut bytes = [0u8; 16];
                bytes[..4].copy_from_slice(&self.version);
                bytes[4..8].copy_from_slice(b"....");
                context
                    .memory
                    .load(mapped(call.reply_buffer, bytes.len())?, &bytes)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_INIT => {
                write_init_reply(context.memory, call.reply_buffer)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_DEVCTL if input.len() >= 0x81c => {
                let (semaphore, result_pointer, result_size) =
                    (word(&input, 0), word(&input, 4), word(&input, 8));
                let device = path_arg(&input, 12)?;
                let (command, input_size) = (word(&input, 0x80c), word(&input, 0x810));
                let result: i32 = match (device, command) {
                    (b"cdrom0:", code) if CDIOC_NO_DATA.contains(&code) => 0,
                    _ => {
                        return Err(HleError::Invalid {
                            command: wire::CMD_RPC_CALL,
                            reason: "FILEIO device control is not implemented for this device or command",
                        });
                    }
                };
                let _ = input_size;
                self.reply(semaphore, FIO_DEVCTL, result_pointer, result_size, result);
                write_reply_i32(context.memory, call.reply_buffer, 1)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_OPEN => {
                if input.len() < 5 {
                    return Err(invalid("FILEIO open packet too short"));
                }
                let mode = word(&input, 0);
                let path = path_arg(&input, 4)?;
                let fd = match context.bios.ioman_mut().open(
                    context.disc.as_mut(),
                    context.memory.iop_hardware.sio2.cards_mut(),
                    path,
                    mode,
                ) {
                    Ok(fd) => fd,
                    Err(crate::iop_ioman::Error::Unsupported(reason)) => {
                        return Err(HleError::Invalid {
                            command: wire::CMD_RPC_CALL,
                            reason,
                        });
                    }
                };
                write_reply_i32(context.memory, call.reply_buffer, fd)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_CLOSE => {
                if input.len() < 4 {
                    return Err(invalid("FILEIO close packet too short"));
                }
                let fd = i32_word(&input, 0);
                let result = context.bios.ioman_mut().close(fd);
                write_reply_i32(context.memory, call.reply_buffer, result)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_LSEEK => {
                if input.len() < 12 {
                    return Err(invalid("FILEIO lseek packet too short"));
                }
                let fd = i32_word(&input, 0);
                let offset = i32_word(&input, 4);
                let whence = word(&input, 8);
                let result = context.bios.ioman_mut().lseek(fd, offset, whence);
                write_reply_i32(context.memory, call.reply_buffer, result)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_READ => {
                if input.len() < 16 {
                    return Err(invalid("FILEIO read packet too short"));
                }
                let fd = i32_word(&input, 0);
                let ee_dest = word(&input, 4);
                let size = i32_word(&input, 8);
                let read_data = word(&input, 12);
                let (result, bytes) = context.bios.ioman_mut().read(
                    context.disc.as_mut(),
                    context.memory.iop_hardware.sio2.cards_mut(),
                    fd,
                    size,
                );
                if result > 0 && !bytes.is_empty() {
                    self.extras.push(ServiceDma {
                        destination: ee_dest,
                        source: DmaSource::Bytes(bytes),
                    });
                }
                if read_data != 0 {
                    // The native service copied the whole byte range, including its ends.
                    // Tell the EE completion callback there are no unaligned fragments left.
                    self.extras.push(ServiceDma {
                        destination: read_data,
                        source: DmaSource::Bytes(vec![0; 16]),
                    });
                }
                write_reply_i32(context.memory, call.reply_buffer, result)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_WRITE => {
                if input.len() < 32 {
                    return Err(invalid("FILEIO write packet too short"));
                }
                let fd = i32_word(&input, 0);
                let ee_src = word(&input, 4);
                let size = i32_word(&input, 8);
                let mis = word(&input, 12) as usize;
                let source = crate::memory::ram_offset(ee_src, size.max(0) as usize);
                let result = match source {
                    Some(source) if size >= 0 && mis <= 16 && mis <= size as usize => {
                        let mut bytes = context.memory.read(source as u32, size as usize)?.to_vec();
                        bytes[..mis].copy_from_slice(&input[16..16 + mis]);
                        context.bios.ioman_mut().write(
                            context.memory.iop_hardware.sio2.cards_mut(),
                            fd,
                            &bytes,
                            size,
                        )
                    }
                    _ => crate::iop_ioman::EINVAL,
                };
                write_reply_i32(context.memory, call.reply_buffer, result)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_REMOVE => {
                if input.is_empty() {
                    return Err(invalid("FILEIO remove packet too short"));
                }
                let path = path_arg(&input, 0)?;
                let result = context
                    .bios
                    .ioman_mut()
                    .remove(context.memory.iop_hardware.sio2.cards_mut(), path);
                write_reply_i32(context.memory, call.reply_buffer, result)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_DOPEN => {
                if input.is_empty() {
                    return Err(invalid("FILEIO dopen packet too short"));
                }
                let path = path_arg(&input, 0)?;
                let fd = match context
                    .bios
                    .ioman_mut()
                    .dopen(context.memory.iop_hardware.sio2.cards_mut(), path)
                {
                    Ok(fd) => fd,
                    Err(crate::iop_ioman::Error::Unsupported(reason)) => {
                        return Err(HleError::Invalid {
                            command: wire::CMD_RPC_CALL,
                            reason,
                        });
                    }
                };
                write_reply_i32(context.memory, call.reply_buffer, fd)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_DCLOSE => {
                if input.len() < 4 {
                    return Err(invalid("FILEIO dclose packet too short"));
                }
                let fd = i32_word(&input, 0);
                let result = context.bios.ioman_mut().close(fd);
                write_reply_i32(context.memory, call.reply_buffer, result)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            FIO_DREAD => {
                if input.len() < 8 {
                    return Err(invalid("FILEIO dread packet too short"));
                }
                let fd = i32_word(&input, 0);
                let ee_dest = word(&input, 4);
                let (result, bytes) = context
                    .bios
                    .ioman_mut()
                    .dread(context.memory.iop_hardware.sio2.cards_mut(), fd);
                if result == 1 && !bytes.is_empty() {
                    self.extras.push(ServiceDma {
                        destination: ee_dest,
                        source: DmaSource::Bytes(bytes),
                    });
                }
                write_reply_i32(context.memory, call.reply_buffer, result)?;
                Ok(RpcOutcome::Ready(Some(call.reply_buffer)))
            }
            other => Err(HleError::UnsupportedCall {
                server: SID,
                function: other,
            }),
        }
    }

    fn call(
        &mut self,
        _function: u32,
        _buffer: u32,
        _size: u32,
        _reply_buffer: u32,
        _memory: &mut Memory,
        _disc: &mut Option<DiscFs>,
    ) -> Result<Option<u32>, HleError> {
        Err(invalid("FILEIO requires full ServiceContext via begin"))
    }
}
