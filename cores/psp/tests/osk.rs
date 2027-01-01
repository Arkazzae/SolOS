use psp::kernel::Kernel;
use psp::{Cpu, Import, Memory};

const PARAMS: u32 = 0x0881_0000;
const FIELD: u32 = 0x0881_0100;
const DESCRIPTION: u32 = 0x0881_0200;
const INITIAL: u32 = 0x0881_0300;
const OUTPUT: u32 = 0x0881_0400;
const INIT_START: u32 = 0xf626_9b82;
const SHUTDOWN_START: u32 = 0x3dfa_eba9;
const UPDATE: u32 = 0x4b85_c861;
const GET_STATUS: u32 = 0xf3f7_6017;

fn runtime() -> (Kernel, Cpu, Memory) {
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    let kernel = Kernel::boot(&mut cpu, &mut memory, &[], 0).unwrap();
    (kernel, cpu, memory)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..8].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import { library: "sceUtility".into(), nid, stub: 0x0880_1000 };
    assert!(Kernel::supports(&import), "{nid:08x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

fn utf16(m: &mut Memory, address: u32, text: &str) {
    let bytes: Vec<u8> = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    m.load(address, &bytes).unwrap();
}

fn read_utf16(m: &Memory, address: u32) -> String {
    let units: Vec<u16> = (0..).map(|n| m.read_u16(address + n * 2).unwrap()).take_while(|&u| u != 0).collect();
    String::from_utf16(&units).unwrap()
}

/// A keyboard for one field with `initial` text and an output of `length` units, limited to `limit`.
fn params(m: &mut Memory, initial: &str, length: u32, limit: u32) {
    m.load(PARAMS, &[0; 0x44]).unwrap();
    m.write_u32(PARAMS, 0x44).unwrap();
    m.write_u32(PARAMS + 0x1c, 0xdead).unwrap();
    m.write_u32(PARAMS + 0x30, 1).unwrap();
    m.write_u32(PARAMS + 0x34, FIELD).unwrap();
    m.load(FIELD, &[0; 0x34]).unwrap();
    for (offset, value) in [(0x14, 1), (0x1c, DESCRIPTION), (0x20, INITIAL), (0x24, length), (0x28, OUTPUT), (0x30, limit)] {
        m.write_u32(FIELD + offset, value).unwrap();
    }
    m.write_u32(FIELD + 0x2c, 0xdead).unwrap();
    utf16(m, DESCRIPTION, "Enter your codename");
    utf16(m, INITIAL, initial);
    m.load(OUTPUT, &[0x55; 64]).unwrap();
}

/// Starts the keyboard and runs it until it asks the host: the request.
fn open(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) -> psp::osk::KeyboardRequest {
    assert_eq!(call(k, c, m, INIT_START, &[PARAMS]), 0);
    assert_eq!(call(k, c, m, GET_STATUS, &[]), 1, "initializing");
    k.clock_us += 300_000;
    assert_eq!(call(k, c, m, GET_STATUS, &[]), 2, "running");
    assert!(k.osk.awaiting_response().is_none(), "asked only once the game updates it");
    assert_eq!(call(k, c, m, UPDATE, &[1]), 0);
    k.osk.awaiting_response().cloned().expect("a request")
}

fn close(k: &mut Kernel, c: &mut Cpu, m: &mut Memory) {
    assert_eq!(call(k, c, m, UPDATE, &[1]), 0);
    assert_eq!(call(k, c, m, GET_STATUS, &[]), 3, "finished");
    assert_eq!(call(k, c, m, SHUTDOWN_START, &[]), 0);
    assert_eq!(call(k, c, m, GET_STATUS, &[]), 4);
    k.clock_us += 40_000;
    assert_eq!(call(k, c, m, GET_STATUS, &[]), 0);
}

#[test]
fn the_keyboard_asks_the_host_and_writes_the_answer_into_the_games_field() {
    let (mut k, mut c, mut m) = runtime();
    params(&mut m, "Snake", 16, 0);
    let request = open(&mut k, &mut c, &mut m);
    assert_eq!((request.description.as_str(), request.initial.as_str()), ("Enter your codename", "Snake"));
    assert_eq!((request.max_length, request.lines), (15, 1), "the output's length less its terminator");
    assert_eq!(call(&mut k, &mut c, &mut m, UPDATE, &[1]), 0, "no answer yet");
    assert_eq!(call(&mut k, &mut c, &mut m, GET_STATUS, &[]), 2);
    k.osk.respond(request.token, Some("Big Boss".into())).unwrap();
    assert!(k.osk.respond(request.token, Some("again".into())).is_err(), "answered once");
    close(&mut k, &mut c, &mut m);
    assert_eq!(read_utf16(&m, OUTPUT), "Big Boss");
    assert_eq!(m.read_u16(OUTPUT + 18).unwrap(), 0x5555, "only the text and its terminator are written");
    assert_eq!((m.read_u32(FIELD + 0x2c).unwrap(), m.read_u32(PARAMS + 0x1c).unwrap()), (2, 0), "changed");
}

#[test]
fn an_unchanged_answer_a_cancel_and_the_limit_are_reported_as_the_psp_does() {
    let (mut k, mut c, mut m) = runtime();
    params(&mut m, "Snake", 16, 4);
    let request = open(&mut k, &mut c, &mut m);
    assert_eq!(request.max_length, 4);
    k.osk.respond(request.token, Some("Snake".into())).unwrap();
    close(&mut k, &mut c, &mut m);
    assert_eq!((read_utf16(&m, OUTPUT), m.read_u32(FIELD + 0x2c).unwrap()), ("Snak".into(), 0), "cut to the limit");
    params(&mut m, "Snake", 16, 0);
    let request = open(&mut k, &mut c, &mut m);
    k.osk.respond(request.token, None).unwrap();
    close(&mut k, &mut c, &mut m);
    assert_eq!((read_utf16(&m, OUTPUT), m.read_u32(FIELD + 0x2c).unwrap()), ("Snake".into(), 1), "cancelled");
}

#[test]
fn calls_out_of_turn_and_bad_parameters_are_refused() {
    let (mut k, mut c, mut m) = runtime();
    assert_eq!(call(&mut k, &mut c, &mut m, UPDATE, &[1]), 0x8011_0005, "no keyboard yet");
    params(&mut m, "", 16, 0);
    m.write_u32(PARAMS, 0x48).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAMS]), 0x8011_0004);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAMS + 2]), 0x8011_0002);
    m.write_u32(PARAMS, 0x40).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAMS]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_START, &[PARAMS]), 0x8011_0001, "already running");
    assert_eq!(call(&mut k, &mut c, &mut m, SHUTDOWN_START, &[]), 0x8011_0001, "not finished");
    assert_eq!(call(&mut k, &mut c, &mut m, 0x2ad8_e239, &[PARAMS]), 0x8011_0001, "one utility dialog at a time");
}
