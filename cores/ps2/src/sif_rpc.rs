//! Checked SIF command/RPC wire packets; no memory access or service emulation.
//!
//! Independent serialization of the 32-bit little-endian ABI documented by:
//! <https://github.com/ps2dev/ps2sdk/blob/master/common/include/sifcmd-common.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/common/include/sifrpc-common.h>
//! <https://github.com/ps2dev/ps2sdk/blob/master/iop/system/sifcmd/src/sifrpc.c>
//! Guest addresses remain `u32`. Decoding a packet does not validate that its
//! addresses are mapped, that its extra DMA data arrived, or that a server exists.
use core::fmt;

pub const COMMAND_PACKET_MIN: usize = 16;
pub const COMMAND_PACKET_MAX: usize = 112;
pub const RPC_PACKET_SIZE: usize = 64;
pub const CMD_CHANGE_SADDR: u32 = 0x8000_0000;
pub const CMD_SET_SREG: u32 = 0x8000_0001;
pub const CMD_INIT: u32 = 0x8000_0002;
pub const CMD_RESET: u32 = 0x8000_0003;
pub const CMD_RPC_END: u32 = 0x8000_0008;
pub const CMD_RPC_BIND: u32 = 0x8000_0009;
pub const CMD_RPC_CALL: u32 = 0x8000_000a;
pub const CMD_RPC_RDATA: u32 = 0x8000_000c;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    Truncated { needed: usize, available: usize },
    InvalidPacketSize { size: u8 },
    InvalidDataSize { size: u32 },
    InvalidRpcPacketSize { size: u8 },
    WrongCommand { expected: u32, actual: u32 },
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Truncated { needed, available } => {
                write!(f, "SIF packet needs {needed} bytes, has {available}")
            }
            Self::InvalidPacketSize { size } => write!(f, "invalid SIF command size {size}"),
            Self::InvalidDataSize { size } => write!(f, "SIF data size exceeds 24 bits: {size}"),
            Self::InvalidRpcPacketSize { size } => {
                write!(f, "SIF RPC packet size is {size}, expected 64")
            }
            Self::WrongCommand { expected, actual } => {
                write!(f, "SIF command {actual:08x}, expected {expected:08x}")
            }
        }
    }
}

fn require(bytes: &[u8], needed: usize) -> Result<(), WireError> {
    if bytes.len() < needed {
        Err(WireError::Truncated {
            needed,
            available: bytes.len(),
        })
    } else {
        Ok(())
    }
}

fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CommandHeader {
    pub packet_size: u8,
    pub data_size: u32,
    pub destination: u32,
    pub command: u32,
    pub option: u32,
}

impl CommandHeader {
    /// Requires the complete advertised command packet. Trailing DMA padding
    /// is allowed and is not part of the packet. A 20-byte INIT is valid.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        require(bytes, COMMAND_PACKET_MIN)?;
        let packed = word(bytes, 0);
        let packet_size = packed as u8;
        Self::validate_size(packet_size)?;
        require(bytes, usize::from(packet_size))?;
        Ok(Self {
            packet_size,
            data_size: packed >> 8,
            destination: word(bytes, 4),
            command: word(bytes, 8),
            option: word(bytes, 12),
        })
    }

    fn validate_size(size: u8) -> Result<(), WireError> {
        if (COMMAND_PACKET_MIN..=COMMAND_PACKET_MAX).contains(&usize::from(size)) {
            Ok(())
        } else {
            Err(WireError::InvalidPacketSize { size })
        }
    }

    /// Writes only the header and leaves its body/padding intact. Every check
    /// precedes mutation; the destination must hold the advertised packet.
    pub fn encode_into(&self, bytes: &mut [u8]) -> Result<(), WireError> {
        Self::validate_size(self.packet_size)?;
        if self.data_size > 0x00ff_ffff {
            return Err(WireError::InvalidDataSize {
                size: self.data_size,
            });
        }
        require(bytes, usize::from(self.packet_size))?;
        put(
            bytes,
            0,
            u32::from(self.packet_size) | (self.data_size << 8),
        );
        put(bytes, 4, self.destination);
        put(bytes, 8, self.command);
        put(bytes, 12, self.option);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RpcHeader {
    pub command: CommandHeader,
    /// Opaque caller pool index and flags; EE and IOP use different alloc bits.
    pub rec_id: u32,
    pub pkt_addr: u32,
    pub rpc_id: u32,
}

impl RpcHeader {
    fn decode(bytes: &[u8], expected: u32) -> Result<Self, WireError> {
        let command = CommandHeader::decode(bytes)?;
        if usize::from(command.packet_size) != RPC_PACKET_SIZE {
            return Err(WireError::InvalidRpcPacketSize {
                size: command.packet_size,
            });
        }
        if command.command != expected {
            return Err(WireError::WrongCommand {
                expected,
                actual: command.command,
            });
        }
        Ok(Self {
            command,
            rec_id: word(bytes, 16),
            pkt_addr: word(bytes, 20),
            rpc_id: word(bytes, 24),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RpcBind {
    pub header: RpcHeader,
    pub client: u32,
    pub server_id: u32,
}

impl RpcBind {
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        Ok(Self {
            header: RpcHeader::decode(bytes, CMD_RPC_BIND)?,
            client: word(bytes, 28),
            server_id: word(bytes, 32),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RpcCall {
    pub header: RpcHeader,
    pub client: u32,
    pub function: u32,
    pub send_size: u32,
    pub receive_buffer: u32,
    pub receive_size: u32,
    pub response_mode: u32,
    pub server: u32,
}

impl RpcCall {
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        Ok(Self {
            header: RpcHeader::decode(bytes, CMD_RPC_CALL)?,
            client: word(bytes, 28),
            function: word(bytes, 32),
            send_size: word(bytes, 36),
            receive_buffer: word(bytes, 40),
            receive_size: word(bytes, 44),
            response_mode: word(bytes, 48),
            server: word(bytes, 52),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RpcOther {
    pub header: RpcHeader,
    pub receive_data: u32,
    pub source: u32,
    pub destination: u32,
    pub size: u32,
}

impl RpcOther {
    /// RDATA is a remote byte copy. The transport must check both complete
    /// address ranges in their respective CPUs' maps before copying anything.
    /// A zero size does not authorize dereferencing either pointer.
    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        Ok(Self {
            header: RpcHeader::decode(bytes, CMD_RPC_RDATA)?,
            receive_data: word(bytes, 28),
            source: word(bytes, 32),
            destination: word(bytes, 36),
            size: word(bytes, 40),
        })
    }
}

fn end(header: RpcHeader, client: u32, original_command: u32) -> [u8; RPC_PACKET_SIZE] {
    let mut packet = [0; RPC_PACKET_SIZE];
    put(&mut packet, 0, RPC_PACKET_SIZE as u32);
    put(&mut packet, 8, CMD_RPC_END);
    put(&mut packet, 16, header.rec_id);
    put(&mut packet, 20, header.pkt_addr);
    put(&mut packet, 24, header.rpc_id);
    put(&mut packet, 28, client);
    put(&mut packet, 32, original_command);
    packet
}

/// A missing server is a completed, unsuccessful bind. Its advertised buffers
/// must also be null; no server handle is manufactured by this layer.
pub fn bind_end(
    request: &RpcBind,
    server: u32,
    buffer: u32,
    callback_buffer: u32,
) -> [u8; RPC_PACKET_SIZE] {
    let mut packet = end(request.header, request.client, CMD_RPC_BIND);
    put(&mut packet, 36, server);
    if server != 0 {
        put(&mut packet, 40, buffer);
        put(&mut packet, 44, callback_buffer);
    }
    packet
}

/// The transport must complete reply-data DMA before delivering this command.
pub fn call_end(request: &RpcCall) -> [u8; RPC_PACKET_SIZE] {
    end(request.header, request.client, CMD_RPC_CALL)
}

pub fn other_end(request: &RpcOther) -> [u8; RPC_PACKET_SIZE] {
    end(request.header, request.receive_data, CMD_RPC_RDATA)
}

/// For CALL rmode=0, DMA this block directly to request.header.pkt_addr after
/// its reply data. It is not dispatched as a command and raises no command IRQ.
/// Clearing both fields retires EE/IOP SifCheckStatRpc's original request slot.
pub fn completion(request: &RpcCall) -> [u8; RPC_PACKET_SIZE] {
    let mut packet = call_end(request);
    put(&mut packet, 16, 0);
    put(&mut packet, 24, 0);
    packet
}
