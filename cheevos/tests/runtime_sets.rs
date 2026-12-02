//! A real set's achievements through the runtime: every MemAddr of a NES set from RetroAchievements parses, into one
//! runtime sharing their memory references, and frames over it judge them without trouble. The set is
//! RetroAchievements' data, read from the file `SOL_RA_SET` names and never kept here; the test is
//! skipped without it.

use cheevos::runtime::{EventKind, Runtime, State, Values};

/// The values of every "key": "string" in a JSON text, its escapes undone.
fn strings_of(json: &str, key: &str) -> Vec<String> {
    let quoted = format!("\"{key}\"");
    let mut found = Vec::new();
    let mut rest = json;
    while let Some(at) = rest.find(&quoted) {
        rest = rest[at + quoted.len()..].trim_start();
        let Some(after) = rest.strip_prefix(':').map(str::trim_start) else { continue };
        let Some(value) = after.strip_prefix('"') else { continue };
        let (mut text, mut chars) = (String::new(), value.char_indices());
        while let Some((i, c)) = chars.next() {
            match c {
                '"' => {
                    rest = &value[i + 1..];
                    break;
                }
                '\\' => match chars.next().map(|(_, e)| e) {
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some('r') => text.push('\r'),
                    Some('b') => text.push('\u{8}'),
                    Some('f') => text.push('\u{c}'),
                    Some('u') => {
                        let hex: String = chars.by_ref().take(4).map(|(_, h)| h).collect();
                        let unit = u32::from_str_radix(&hex, 16).expect("\\u escape");
                        text.push(char::from_u32(unit).unwrap_or(char::REPLACEMENT_CHARACTER));
                    }
                    Some(other) => text.push(other),
                    None => break,
                },
                _ => text.push(c),
            }
        }
        found.push(text);
    }
    found
}

#[test]
fn real_set_parses() {
    let Ok(path) = std::env::var("SOL_RA_SET") else {
        eprintln!("skipped: SOL_RA_SET is not set");
        return;
    };
    let Ok(json) = std::fs::read_to_string(&path) else {
        eprintln!("skipped: no set at {path}");
        return;
    };
    let memaddrs = strings_of(&json, "MemAddr");
    assert_eq!(memaddrs.len(), 95, "the set's achievements");

    let mut runtime = Runtime::new();
    for (i, memaddr) in memaddrs.iter().enumerate() {
        let id = i as u32 + 1;
        if let Err(error) = runtime.activate(id, memaddr) {
            panic!("achievement {id} ({memaddr}): {error}");
        }
    }

    // a few frames over memory of zeros, then of a pattern: every achievement is judged
    let mut events = 0;
    for frame in 0..4u32 {
        let mut peek = |address: u32, bytes: u32| {
            (0..bytes).fold(0, |v, i| v | (address.wrapping_add(i).wrapping_mul(frame) & 0xff) << (8 * i))
        };
        runtime.do_frame(&mut peek, |_| events += 1);
    }
    for id in 1..=memaddrs.len() as u32 {
        let state = runtime.achievement(id).expect("active").state;
        assert!(state != State::Inactive && state != State::Disabled, "achievement {id}: {state:?}");
    }
    eprintln!("{} achievements, {events} events in 4 frames", memaddrs.len());
}

/// Judging apart from the reading gives what do_frame gives, event for event: hit counts, deltas, a pointer read
/// through memory, Measured, a reset and an achievement let go on the way.
#[test]
fn read_and_judged_apart_as_do_frame() {
    let set = [
        (1, "0xH0001=5.3._0xH0002>d0xH0002"),
        (2, "I:0xH0003_0xH0010=7"),
        (3, "A:0xH0004_0xH0005=9.2."),
        (4, "M:0xH0006>=200"),
        (5, "0xH0007=1_R:0xH0008=2_0xH0009!=d0xH0009.4."),
        (6, "P:0xH000a=3_0xH000b=4SO:0xH000c=1_0xH000d=2S0xH000e=3"),
    ];
    let (mut whole, mut apart) = (Runtime::new(), Runtime::new());
    for (id, memaddr) in set {
        whole.activate(id, memaddr).unwrap();
        apart.activate(id, memaddr).unwrap();
    }
    let mut reader = apart.reader();
    let mut values = Values::default();
    let mut ram = [0u8; 64];
    let mut seed = 12345u32;
    let mut unlocks = 0;
    for frame in 0..200_000u32 {
        // a few bytes change a frame, to small values, so that conditions come true and go
        for _ in 0..3 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            ram[(seed >> 8) as usize % 17] = (seed >> 24) as u8 % 10;
        }
        ram[6] = (frame / 5 % 256) as u8;
        let snapshot = ram;
        let peek = |address: u32, bytes: u32| {
            (0..bytes).rev().fold(0, |v, i| v << 8 | u32::from(*snapshot.get((address + i) as usize).unwrap_or(&0)))
        };
        let (mut a, mut b) = (Vec::new(), Vec::new());
        whole.do_frame(&mut { peek }, |e| a.push(e));
        reader.read(&mut { peek }, &mut values);
        apart.judge(&values, |e| b.push(e));
        assert_eq!(a, b, "frame {frame}");
        // back in the running after an unlock, as a set kept judging would be
        if a.iter().any(|e| e.kind == EventKind::Triggered) {
            unlocks += 1;
            whole.reset();
            apart.reset();
        }
        if frame % 5000 == 4999 {
            whole.deactivate(6);
            apart.deactivate(6);
        }
    }
    assert!(unlocks > 100, "{unlocks} unlocks: the set hardly ran");
}
