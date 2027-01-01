//! SIFCMD 28 checked caller-header update and live DMA descriptor planning.
//! Primary: ps2sdk iop/system/sifcmd/src/sifcmd.c, _sceSifSendCmd.
use crate::{
    Memory, MemoryError,
    iop_sifman::{Descriptor, INT_O, TAG_BASE, TAG_STORAGE_BYTES},
    memory::ram_offset,
    sif_rpc::CommandHeader,
};

#[derive(Debug)]
pub enum Error {
    Memory(MemoryError),
    Invalid(&'static str),
    PeerNotReady,
    Wire(crate::sif_rpc::WireError),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "IOP command send: {self:?}")
    }
}
impl std::error::Error for Error {}
impl From<MemoryError> for Error {
    fn from(value: MemoryError) -> Self {
        Self::Memory(value)
    }
}
impl From<crate::sif_rpc::WireError> for Error {
    fn from(value: crate::sif_rpc::WireError) -> Self {
        Self::Wire(value)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub descriptors: [Descriptor; 2],
    pub count: usize,
    pub callback: u32,
    pub argument: u32,
}
fn physical(address: u32) -> Option<u32> {
    match address {
        0..=0x007fffff => Some(address),
        0x80000000..=0x807fffff | 0xa0000000..=0xa07fffff => Some(address & 0x1fffffff),
        _ => None,
    }
}
fn source(address: u32, size: u32) -> Result<(), Error> {
    let rounded = size
        .checked_add(3)
        .ok_or(Error::Invalid("source size overflow"))?
        & !3;
    let mut p = physical(address)
        .filter(|&p| p & 3 == 0 && rounded <= 0x800000 - p)
        .ok_or(Error::Invalid("source is not aligned IOP RAM"))?;
    let mut left = rounded;
    while left != 0 {
        let offset = p & 0x1fffff;
        let n = left.min(0x200000 - offset);
        if u64::from(offset) < u64::from(TAG_BASE + TAG_STORAGE_BYTES)
            && u64::from(TAG_BASE) < u64::from(offset) + u64::from(n)
        {
            return Err(Error::Invalid("source overlaps native DMA tag banks"));
        }
        p += n;
        left -= n;
    }
    Ok(())
}
fn destination(address: u32, size: u32) -> Result<(), Error> {
    let qwc = size.div_ceil(4).div_ceil(4);
    if qwc > u16::MAX as u32 || ram_offset(address & !15, qwc as usize * 16).is_none() {
        return Err(Error::Invalid(
            "destination/length is outside direct EE DMA support",
        ));
    }
    Ok(())
}
/// Eight O32 values: a0..a3, then SP+16/+20/+24/+28. No RPC pool is
/// allocated: both descriptors refer to actual caller RAM until DMA accepts it.
/// As in the primary implementation, the valid header is published before the
/// caller attempts enqueue; a full broker may still return zero afterward.
pub fn prepare(memory: &mut Memory, args: [u32; 8], peer: u32) -> Result<Option<Plan>, Error> {
    let [
        cid,
        packet,
        packet_size,
        extra_source,
        extra_destination,
        extra_size,
        callback,
        argument,
    ] = args;
    if !(16..=112).contains(&packet_size) {
        return Ok(None);
    }
    if peer == 0 {
        return Err(Error::PeerNotReady);
    }
    source(packet, packet_size)?;
    destination(peer, packet_size)?;
    if callback != 0 {
        source(callback, 4)?;
    }
    let p = physical(packet).unwrap() & 0x1fffff;
    if packet_size > 0x200000 - p {
        return Err(Error::Invalid("caller header crosses RAM mirror"));
    }
    let extra_size = if (extra_size as i32) > 0 {
        extra_size
    } else {
        0
    };
    if extra_size != 0 {
        source(extra_source, extra_size)?;
        destination(extra_destination, extra_size)?;
    }
    let mut bytes = memory.read(0x1c000000 | p, packet_size as usize)?.to_vec();
    let option = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    CommandHeader {
        packet_size: packet_size as u8,
        data_size: extra_size,
        destination: if extra_size != 0 {
            extra_destination
        } else {
            0
        },
        command: cid,
        option,
    }
    .encode_into(&mut bytes)?;
    let empty = Descriptor {
        source: 0,
        destination: 0,
        size: 0,
        attributes: 0,
    };
    let command = Descriptor {
        source: packet,
        destination: peer,
        size: packet_size as i32,
        attributes: INT_O,
    };
    let mut plan = Plan {
        descriptors: [command, empty],
        count: 1,
        callback,
        argument,
    };
    if extra_size != 0 {
        plan.descriptors = [
            Descriptor {
                source: extra_source,
                destination: extra_destination,
                size: extra_size as i32,
                attributes: 0,
            },
            command,
        ];
        plan.count = 2;
    }
    memory.load(0x1c000000 | p, &bytes)?;
    Ok(Some(plan))
}
