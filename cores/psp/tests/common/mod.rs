#![allow(dead_code)]
use psp::mpeg::{GuestCallback, Mpeg, MpegCall, MpegError};
use psp::{Cpu, Import, Memory};
pub const RING: u32 = 0x08810000;
pub const HANDLE: u32 = RING + 0x100;
pub const WORK: u32 = RING + 0x10020;
pub const DATA: u32 = RING + 0x30000;
pub const CALLBACK: u32 = RING + 0x1000;
pub const SOURCE: u32 = DATA + 0x10000;
pub const AU: u32 = RING + 0x200;
pub const GP: u32 = 0x1234abcd;
pub fn invoke(
    mpeg: &mut Mpeg,
    memory: &mut Memory,
    nid: u32,
    args: &[u32],
    thread: u32,
) -> Result<MpegCall, MpegError> {
    let mut cpu = Cpu::new(CALLBACK);
    cpu.r[28] = GP;
    cpu.r[4..4 + args.len()].copy_from_slice(args);
    mpeg.invoke(
        &Import {
            library: "sceMpeg".into(),
            nid,
            stub: CALLBACK + 0x100,
        },
        &cpu,
        memory,
        thread,
    )
}
pub fn call(mpeg: &mut Mpeg, memory: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    let MpegCall::Return { value } = invoke(mpeg, memory, nid, args, 1).unwrap() else {
        panic!("unexpected callback")
    };
    value
}
pub fn setup(capacity: u32) -> (Mpeg, Memory) {
    let mut mpeg = Mpeg::new();
    let mut memory = Memory::new();
    assert_eq!(call(&mut mpeg, &mut memory, 0x682a619b, &[]), 0);
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0x37295ed8,
            &[RING, capacity, DATA, capacity * 0x868, CALLBACK, SOURCE]
        ),
        0
    );
    assert_eq!(
        call(
            &mut mpeg,
            &mut memory,
            0xd8c5f121,
            &[HANDLE, WORK, 0x10000, RING, 512, 0, 0]
        ),
        0
    );
    (mpeg, memory)
}
pub fn action(call: MpegCall) -> GuestCallback {
    let MpegCall::GuestCallback(action) = call else {
        panic!("missing callback")
    };
    action
}
pub fn timestamp(value: i64, prefix: u8) -> [u8; 5] {
    [
        prefix << 4 | ((value >> 29) as u8 & 0xe) | 1,
        (value >> 22) as u8,
        ((value >> 14) as u8 & 0xfe) | 1,
        (value >> 7) as u8,
        ((value << 1) as u8 & 0xfe) | 1,
    ]
}
pub fn pes(stream: u8, payload: &[u8], pts: Option<i64>, dts: Option<i64>) -> Vec<u8> {
    let mut times = Vec::new();
    if let Some(pts) = pts {
        times.extend_from_slice(&timestamp(pts, if dts.is_some() { 3 } else { 2 }));
    }
    if let Some(dts) = dts {
        times.extend_from_slice(&timestamp(dts, 1));
    }
    let length = (3 + times.len() + payload.len()) as u16;
    let mut bytes = vec![0, 0, 1, stream];
    bytes.extend_from_slice(&length.to_be_bytes());
    bytes.extend_from_slice(&[
        0x80,
        if dts.is_some() {
            0xc0
        } else if pts.is_some() {
            0x80
        } else {
            0
        },
        times.len() as u8,
    ]);
    bytes.extend(times);
    bytes.extend_from_slice(payload);
    bytes
}
pub fn padded(mut bytes: Vec<u8>, total: usize) -> Vec<u8> {
    let remaining = total - bytes.len();
    assert!(remaining >= 6);
    bytes.extend_from_slice(&[0, 0, 1, 0xbe]);
    bytes.extend_from_slice(&((remaining - 6) as u16).to_be_bytes());
    bytes.resize(total, 0xff);
    bytes
}
