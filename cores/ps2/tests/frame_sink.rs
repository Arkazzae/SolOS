//! The machine handing its shown picture to the host at field boundaries.

use ps2::{
    gs::{Frame, Gs},
    video_timing::VideoMode,
    Ps2,
};
use std::{cell::RefCell, rc::Rc};

const BASE: u32 = 8192;
const PITCH: u32 = 128;

fn colour(x: u32, y: u32) -> u32 {
    0x8000_0000 | (y << 8) | x
}

fn fill(gs: &mut Gs) {
    for y in 0..64 {
        for x in 0..PITCH {
            gs.write_pixel(BASE, PITCH, 0, x, y, colour(x, y)).unwrap();
        }
    }
}

/// Circuit 2 shows a progressive 3x5 window of the filled block: one frame
/// of `colour(2..5, 4..9)` at every field boundary.
fn show(machine: &mut Ps2) {
    let memory = machine.memory_mut();
    memory.write_u32(0x1000, 0x0800_0400).unwrap(); // j 0x1000
    memory.write_u32(0x1004, 0).unwrap(); // nop in the branch delay slot
    let gs = &mut memory.gs;
    gs.write_hw(0, 2).unwrap(); // PMODE: the second readout circuit on.
    gs.write_hw(0x90, 1 | (2 << 9) | (2u64 << 32) | (4 << 43))
        .unwrap(); // DISPFB2: buffer 1 at base 0, pitch 2, source at (2, 4).
    gs.write_hw(
        0xa0,
        (1 << 23) | (1 << 27) | (5u64 << 32) | (9 << 44) | 13 | (35 << 12),
    ) // DISPLAY2: 3x5 source at 2x2 magnification.
        .unwrap();
    fill(gs);
}

#[test]
fn the_frame_sink_delivers_each_shown_field() {
    let mut machine = Ps2::new(0x1000);
    machine.set_default_video_mode(VideoMode::NTSC);
    show(&mut machine);
    let delivered: Rc<RefCell<Vec<(u32, u32, u32)>>> = Rc::new(RefCell::new(Vec::new()));
    let counting = Rc::clone(&delivered);
    machine.set_frame_sink(move |frame: Frame| {
        counting.borrow_mut().push((frame.width, frame.height, frame.pixels[0]));
    });

    // Nothing has reached the host before the first field ends; an NTSC
    // field is just under 5 M clocks long.
    machine.run(4_000_000).unwrap();
    assert!(delivered.borrow().is_empty(), "the first field has not ended");

    machine.run(1_000_000).unwrap();
    assert_eq!(machine.video_timing().fields(), 1);
    assert_eq!(
        delivered.borrow().as_slice(),
        &[(3, 5, colour(2, 4) | 0xff00_0000)],
        "one frame per ended field"
    );

    machine.run(5_000_000).unwrap();
    let fields = machine.video_timing().fields();
    assert!(fields >= 2, "the run crossed another field");
    assert_eq!(delivered.borrow().len(), fields as usize);
}

#[test]
fn fields_pass_without_a_picture_when_no_circuit_is_shown() {
    let mut machine = Ps2::new(0x1000);
    machine.set_default_video_mode(VideoMode::NTSC);
    machine
        .memory_mut()
        .write_u32(0x1000, 0x0800_0400)
        .unwrap(); // j 0x1000
    machine.memory_mut().write_u32(0x1004, 0).unwrap(); // nop
    // No PMODE: there is no readout circuit, so the sink receives nothing
    // even though the field clock runs.
    let delivered = Rc::new(RefCell::new(0u32));
    let counting = Rc::clone(&delivered);
    machine.set_frame_sink(move |_frame: Frame| *counting.borrow_mut() += 1);
    machine.run(5_000_000).unwrap();
    assert!(machine.video_timing().fields() >= 1);
    assert_eq!(*delivered.borrow(), 0);
}
