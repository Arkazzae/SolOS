use psp::ge::{Ge, GeError, GeStop, ListStatus, framebuffer_rgba};
use psp::memory::{Memory, USER_BASE, USER_END, VRAM_BASE};

const LIST: u32 = USER_BASE + 0x4000;
const VERTICES: u32 = USER_BASE + 0x10000;
const TEXTURE: u32 = USER_BASE + 0x20000;
const PALETTE: u32 = USER_BASE + 0x30000;
const THROUGH_FLOAT: u32 = (1 << 23) | (3 << 7) | (7 << 2);

fn command(op: u32, value: u32) -> u32 {
    (op << 24) | (value & 0x00ff_ffff)
}
fn xy(x: u32, y: u32) -> u32 {
    x | (y << 10)
}
fn float(op: u32, value: f32) -> u32 {
    command(op, value.to_bits() >> 8)
}

fn words(memory: &mut Memory, address: u32, commands: &[u32]) {
    let bytes: Vec<u8> = commands
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    memory.load(address, &bytes).unwrap();
}

fn setup(format: u32, width: u32, height: u32) -> Vec<u32> {
    vec![
        command(0x9c, 0),
        command(0x9d, 64),
        command(0x9e, 0x1000),
        command(0x9f, 64),
        command(0xd2, format),
        command(0x15, 0),
        command(0x16, xy(width - 1, height - 1)),
        command(0xd4, 0),
        command(0xd5, xy(width - 1, height - 1)),
        command(0x10, (VERTICES >> 8) & 0x000f_0000),
        command(0x01, VERTICES),
    ]
}

fn execute(ge: &mut Ge, memory: &mut Memory, commands: &[u32]) -> u32 {
    let mut list = commands.to_vec();
    list.extend([command(0x0f, 0x1234), command(0x0c, 0)]);
    words(memory, LIST, &list);
    let id = ge.enqueue(LIST, 0).unwrap();
    assert_eq!(
        ge.run(memory, 10000).unwrap().reason,
        GeStop::Finished { id, signal: 0x1234 }
    );
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Done);
    id
}

fn vertex16(color: u32, x: i16, y: i16, z: u16) -> Vec<u8> {
    let mut bytes = color.to_le_bytes().to_vec();
    bytes.extend(x.to_le_bytes());
    bytes.extend(y.to_le_bytes());
    bytes.extend(z.to_le_bytes());
    bytes.extend([0, 0]);
    bytes
}

fn vertex(color: u32, x: f32, y: f32, z: f32) -> Vec<u8> {
    let mut bytes = color.to_le_bytes().to_vec();
    for value in [x, y, z] {
        bytes.extend(value.to_le_bytes());
    }
    bytes
}

fn textured_vertex(u: u16, v: u16, x: i16, y: i16) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(u.to_le_bytes());
    bytes.extend(v.to_le_bytes());
    bytes.extend(vertex16(0xffff_ffff, x, y, 0));
    bytes
}

fn rgb(memory: &Memory, x: u32, y: u32) -> u32 {
    memory.read_u32(VRAM_BASE + (y * 64 + x) * 4).unwrap() & 0x00ff_ffff
}

#[test]
fn stall_stops_before_fetch_and_update_resumes_the_same_list() {
    let mut memory = Memory::new();
    words(&mut memory, LIST, &[0, command(0x0f, 77), command(0x0c, 0)]);
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, LIST + 4).unwrap();
    let run = ge.run(&mut memory, 100).unwrap();
    assert_eq!(run.commands, 1);
    assert_eq!(run.reason, GeStop::Stalled { id });
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Stalled);
    assert_eq!(ge.list_pc(id).unwrap(), LIST + 4);
    ge.update_stall(id, 0).unwrap();
    let run = ge.run(&mut memory, 100).unwrap();
    assert_eq!(run.commands, 2);
    assert_eq!(run.reason, GeStop::Finished { id, signal: 77 });
    assert_eq!(ge.run(&mut memory, 1).unwrap().reason, GeStop::Idle);
}

#[test]
fn budgets_calls_and_return_offsets_preserve_execution_order() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        LIST,
        &[
            command(0x10, 0x80000),
            command(0x13, 0x10),
            command(0x0a, 0x804000),
            command(0x08, 0x803020),
            command(0xff, 0),
            command(0xff, 0),
            command(0xff, 0),
            command(0xff, 0),
            command(0x0f, 5),
            command(0x0c, 0),
        ],
    );
    words(
        &mut memory,
        LIST + 0x1000,
        &[command(0x14, 0), command(0x55, 0x123456), command(0x0b, 0)],
    );
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, 0).unwrap();
    assert_eq!(ge.run(&mut memory, 0).unwrap().commands, 0);
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Queued);
    assert_eq!(
        ge.run(&mut memory, 3).unwrap().reason,
        GeStop::BudgetExhausted
    );
    assert_eq!(ge.list_pc(id).unwrap(), LIST + 0x1000);
    let result = ge.run(&mut memory, 100).unwrap();
    assert_eq!(result.reason, GeStop::Finished { id, signal: 5 });
    assert_eq!(result.commands, 6);
    assert_eq!(ge.command(0x55), 0x123456);
    assert_eq!(ge.stats().commands, 9);
}

#[test]
fn signals_pause_until_host_resumes_and_cancellation_removes_queued_work() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        LIST,
        &[
            command(0x0e, 0x01002a),
            command(0x0c, 0),
            command(0x0f, 9),
            command(0x0c, 0),
        ],
    );
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, 0).unwrap();
    let cancelled = ge.enqueue(LIST, 0).unwrap();
    ge.cancel(cancelled).unwrap();
    assert_eq!(ge.list_status(cancelled).unwrap(), ListStatus::Cancelled);
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Signal {
            id,
            signal: 42,
            behavior: 1
        }
    );
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Stalled { id }
    );
    ge.resume(id).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished { id, signal: 9 }
    );
    assert!(!ge.busy());
}

#[test]
fn signal_sync_skips_one_finish_and_pause_waits_for_the_following_finish() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        LIST,
        &[
            command(0x0e, 0x080000),
            command(0x0c, 0),
            command(0x0f, 1),
            command(0x0c, 0),
            command(0x0e, 0x03002a),
            command(0x0c, 0),
            command(0x55, 0xabcdef),
            command(0x0f, 2),
            command(0x0c, 0),
            command(0x0f, 3),
            command(0x0c, 0),
        ],
    );
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, 0).unwrap();
    let run = ge.run(&mut memory, 100).unwrap();
    assert_eq!(run.commands, 9);
    assert_eq!(
        run.reason,
        GeStop::Signal {
            id,
            signal: 42,
            behavior: 3
        }
    );
    assert_eq!(ge.command(0x55), 0xabcdef);
    assert_eq!(ge.list_pc(id).unwrap(), LIST + 36);
    assert_eq!(ge.run(&mut memory, 100).unwrap().commands, 0);
    ge.resume(id).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished { id, signal: 3 }
    );
}

#[test]
fn bare_end_continues_and_jump_to_end_reads_the_adjacent_finish() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        LIST,
        &[
            command(0x0c, 0),
            command(0x55, 7),
            command(0x10, 0x80000),
            command(0x08, LIST + 20),
            command(0x0f, 42),
            command(0x0c, 0),
        ],
    );
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, 0).unwrap();
    let run = ge.run(&mut memory, 100).unwrap();
    assert_eq!(run.commands, 5);
    assert_eq!(run.reason, GeStop::Finished { id, signal: 42 });
    assert_eq!(ge.command_counts()[0x0f], 0);
    assert_eq!(ge.command(0x55), 7);
}

#[test]
fn enqueue_options_validate_all_buffers_before_saving_a_context() {
    let mut memory = Memory::new();
    let context = USER_BASE + 0x80000;
    memory.fill(context, 2048, 0x5a).unwrap();
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, LIST).unwrap();
    assert!(ge.configure_list(id, None, 256, Some(context)).is_err());
    assert!(ge.configure_list(id, None, 1, None).is_err());
    assert!(ge.configure_list(id, Some(context + 1), 0, None).is_err());
    ge.configure_list(id, Some(context), 32, Some(USER_END - 32))
        .unwrap();
    assert_eq!(ge.run(&mut memory, 0).unwrap().commands, 0);
    assert_eq!(memory.read(context, 2048).unwrap(), &[0x5a; 2048]);
    assert!(matches!(ge.run(&mut memory, 1), Err(GeError::Memory(_))));
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Faulted);
    assert_eq!(memory.read(context, 2048).unwrap(), &[0x5a; 2048]);
}

#[test]
fn killzone_stack_options_allow_an_initially_stalled_list() {
    let mut memory = Memory::new();
    let stacks = USER_BASE + 0x80000;
    memory.fill(stacks, 32 * 32, 0x5a).unwrap();
    words(&mut memory, LIST, &[command(0x0f, 9), command(0x0c, 0)]);
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST | 0x4000_0000, LIST | 0x4000_0000).unwrap();
    ge.configure_list(id, None, 32, Some(stacks)).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Stalled { id }
    );
    assert_eq!(memory.read(stacks, 1024).unwrap(), &[0x5a; 1024]);
    assert!(ge.configure_list(id, None, 0, None).is_err());
    ge.update_stall(id, 0).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished { id, signal: 9 }
    );
}

#[test]
fn sliced_list_restores_context_and_keeps_history_across_a_fault() {
    let mut memory = Memory::new();
    let mut ge = Ge::new();
    let history = execute(&mut ge, &mut memory, &[command(0x55, 11)]);
    let context = USER_BASE + 0x80000;
    words(
        &mut memory,
        LIST,
        &[
            command(0x13, 0x20),
            command(0x55, 22),
            command(0x0f, 9),
            command(0x0c, 0),
            command(0x55, 33),
            command(0x03, 0),
        ],
    );
    let first = ge.enqueue(LIST, LIST + 8).unwrap();
    let second = ge.enqueue(LIST + 16, 0).unwrap();
    ge.configure_list(first, Some(context), 0, None).unwrap();
    assert_eq!(
        ge.run(&mut memory, 1).unwrap().reason,
        GeStop::BudgetExhausted
    );
    assert_eq!(ge.save_context()[411], 0x2000);
    assert_eq!(
        ge.run(&mut memory, 99).unwrap().reason,
        GeStop::Stalled { id: first }
    );
    assert_eq!(ge.command(0x55), 22);
    ge.update_stall(first, 0).unwrap();
    let run = ge.run(&mut memory, 99).unwrap();
    assert_eq!(
        run.reason,
        GeStop::Finished {
            id: first,
            signal: 9
        }
    );
    assert_eq!(run.commands, 2);
    assert_eq!(ge.command(0x55), 11);
    assert_eq!(ge.list_status(second).unwrap(), ListStatus::Queued);
    assert!(matches!(
        ge.run(&mut memory, 99),
        Err(GeError::Unsupported { .. })
    ));
    assert_eq!(ge.list_status(second).unwrap(), ListStatus::Faulted);
    assert_eq!(ge.list_pc(second).unwrap(), LIST + 20);
    assert_eq!(ge.command(0x55), 33);
    assert_eq!(ge.list_status(first).unwrap(), ListStatus::Done);
    assert_eq!(ge.list_status(history).unwrap(), ListStatus::Done);
    assert_eq!(ge.command_counts()[0x55], 3);
    assert_eq!(ge.command_counts()[0x03], 0);
}

#[test]
fn context_restores_after_the_finish_callback_before_the_next_list_starts() {
    let mut memory = Memory::new();
    let context = USER_BASE + 0x80000;
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &[command(0x55, 11)]);
    words(
        &mut memory,
        LIST,
        &[command(0x55, 22), command(0x0f, 1), command(0x0c, 0)],
    );
    words(
        &mut memory,
        LIST + 0x100,
        &[command(0x55, 33), command(0x0f, 2), command(0x0c, 0)],
    );
    let first = ge.enqueue(LIST, 0).unwrap();
    let second = ge.enqueue(LIST + 0x100, 0).unwrap();
    ge.configure_list(first, Some(context), 0, None).unwrap();
    ge.set_finish_callback(first, true).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished {
            id: first,
            signal: 1
        }
    );
    assert_eq!(ge.command(0x55), 22);
    assert_eq!(memory.read_u32(context + 0x55 * 4).unwrap(), 11);
    let run = ge.run(&mut memory, 100).unwrap();
    assert_eq!(run.commands, 0);
    assert_eq!(run.reason, GeStop::Stalled { id: first });
    assert_eq!(ge.list_status(second).unwrap(), ListStatus::Queued);
    ge.complete_finish(first, &memory).unwrap();
    assert_eq!(ge.command(0x55), 11);
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished {
            id: second,
            signal: 2
        }
    );
    assert_eq!(ge.command(0x55), 33);
    assert!(ge.complete_finish(first, &memory).is_err());
}

#[test]
fn signal_call_saves_guest_hardware_slots_and_restores_them_on_return() {
    let mut memory = Memory::new();
    let [a, b, c, d] = [LIST + 0x2000, LIST + 0x3000, LIST + 0x4000, LIST + 0x5000];
    let stacks = USER_BASE + 0x80000;
    words(
        &mut memory,
        LIST,
        &[
            command(0x10, 0x80000),
            command(0x13, 0x10),
            command(0x0a, a - 0x1000),
            command(0x0f, 42),
            command(0x0c, 0),
        ],
    );
    words(
        &mut memory,
        a,
        &[
            command(0x13, 0x20),
            command(0x0a, b - 0x2000),
            command(0x0b, 0),
        ],
    );
    words(
        &mut memory,
        b,
        &[
            command(0x0e, 0x110000 | (c >> 16)),
            command(0x0c, c & 0xffff),
            command(0x0a, 0),
            command(0x55, 99),
            command(0x0b, 0),
        ],
    );
    words(
        &mut memory,
        c,
        &[
            command(0x0a, d - 0x2000),
            command(0x10, 0x90000),
            command(0x13, 0x30),
            command(0x0e, 0x120000),
            command(0x0c, 0),
        ],
    );
    words(&mut memory, d, &[command(0x56, 123), command(0x0b, 0)]);
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, 0).unwrap();
    ge.configure_list(id, None, 1, Some(stacks)).unwrap();
    assert_eq!(
        ge.run(&mut memory, 7).unwrap().reason,
        GeStop::BudgetExhausted
    );
    assert_eq!(ge.list_pc(id).unwrap(), c);
    assert_eq!(ge.stack_depth(), 1);
    let expected = [
        0x302,
        b + 8,
        0x2000,
        0x1000,
        0x2000,
        LIST + 12,
        a + 8,
        command(0x10, 0x80000),
    ];
    assert_eq!(ge.get_stack(0, &memory).unwrap(), Some(expected));
    for (index, word) in expected.into_iter().enumerate() {
        assert_eq!(memory.read_u32(stacks + index as u32 * 4).unwrap(), word);
    }
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished { id, signal: 42 }
    );
    assert_eq!(ge.command(0x55), 99);
    assert_eq!(ge.command(0x56), 123);
    assert_eq!(ge.command(0x10), 0x80000);
    assert_eq!(ge.stack_depth(), 0);
}

#[test]
fn signal_stack_limits_and_underflow_stop_without_a_successful_end() {
    for (behavior, expected) in [
        (0x11, "signal CALL stack overflow"),
        (0x12, "signal RET stack underflow"),
    ] {
        let mut memory = Memory::new();
        words(
            &mut memory,
            LIST,
            &[command(0x0e, behavior << 16), command(0x0c, 0)],
        );
        let mut ge = Ge::new();
        let id = ge.enqueue(LIST, 0).unwrap();
        ge.configure_list(id, None, 0, None).unwrap();
        assert_eq!(ge.run(&mut memory, 100), Err(GeError::Invalid(expected)));
        assert_eq!(ge.stats().commands, 1);
        assert_eq!(ge.list_pc(id).unwrap(), LIST + 4);
        assert_eq!(ge.list_status(id).unwrap(), ListStatus::Faulted);
    }
}

#[test]
fn get_command_returns_full_words_hardware_matrix_masks_and_checked_indices() {
    let mut memory = Memory::new();
    let mut ge = Ge::new();
    execute(
        &mut ge,
        &mut memory,
        &[
            command(0x00, 0x123456),
            command(0xff, 0xabcdef),
            command(0x2a, 127),
            float(0x2b, 1.0),
            command(0x3a, 15),
            float(0x3b, 2.0),
            float(0x3b, 3.0),
            command(0x3e, 15),
            float(0x3f, 4.0),
        ],
    );
    assert_eq!(ge.get_command(0).unwrap(), 0x00123456);
    assert_eq!(ge.get_command(255).unwrap(), 0xffabcdef);
    assert_eq!(ge.get_command(0x2a).unwrap(), command(0x2a, 0));
    assert_eq!(ge.get_command(0x3a).unwrap(), command(0x3a, 1));
    assert_eq!(ge.get_command(0x3e).unwrap(), command(0x3e, 0));
    for data in [0x2b, 0x3b, 0x3d, 0x3f, 0x41] {
        assert_eq!(ge.get_command(data).unwrap(), command(data, 0));
    }
    for invalid in [256, 0x10055, u32::MAX] {
        assert_eq!(
            ge.get_command(invalid),
            Err(GeError::Invalid("command index is out of range"))
        );
    }
}

#[test]
fn invalid_fetch_and_unsupported_commands_report_faults() {
    let mut memory = Memory::new();
    let mut ge = Ge::new();
    assert!(ge.enqueue(LIST + 1, 0).is_err());
    let id = ge.enqueue(0x2000, 0).unwrap();
    assert_eq!(ge.run(&mut memory, 0).unwrap().commands, 0);
    assert!(matches!(ge.run(&mut memory, 1), Err(GeError::Memory(_))));
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Faulted);
    assert_eq!(ge.list_pc(id).unwrap(), 0x2000);
    ge.cancel(id).unwrap();
    words(&mut memory, LIST, &[command(0x03, 0x1234)]);
    let id = ge.enqueue(LIST, 0).unwrap();
    assert!(matches!(
        ge.run(&mut memory, 1),
        Err(GeError::Unsupported {
            pc: LIST,
            command: 0x03,
            value: 0x1234,
            ..
        })
    ));
    assert_eq!(ge.list_pc(id).unwrap(), LIST);
}

#[test]
fn clear_sprites_write_each_packed_format_and_respect_scissor() {
    for (format, expected) in [(0, 0x51a2), (1, 0xa8c2), (2, 0xa531), (3, 0xab563412)] {
        let mut memory = Memory::new();
        let mut data = vertex16(0xab563412, 0, 0, 1234);
        data.extend(vertex16(0xab563412, 8, 8, 1234));
        memory.load(VERTICES, &data).unwrap();
        let mut list = setup(format, 8, 8);
        list.extend([
            command(0xd4, xy(2, 1)),
            command(0xd5, xy(4, 3)),
            command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
            command(0xd3, 0x701),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut ge = Ge::new();
        execute(&mut ge, &mut memory, &list);
        let bpp = if format == 3 { 4 } else { 2 };
        let address = VRAM_BASE + (64 + 2) * bpp;
        let actual = if bpp == 4 {
            memory.read_u32(address).unwrap()
        } else {
            u32::from(memory.read_u16(address).unwrap())
        };
        assert_eq!(actual, expected, "pixel format {format}");
        let depth_view = if format == 3 {
            0x0460_0000
        } else {
            0x0420_0000
        };
        assert_eq!(
            memory.read_u16(depth_view + 0x1000 + (64 + 2) * 2).unwrap(),
            1234
        );
        assert_eq!(memory.read_u8(VRAM_BASE).unwrap(), 0);
        assert_eq!(ge.stats().pixels, 9);
    }
}

#[test]
fn framebuffer_conversion_skips_padding_and_preserves_packed_components() {
    let mut memory = Memory::new();
    memory.write_u16(VRAM_BASE, 0xf81f).unwrap();
    memory.write_u16(VRAM_BASE + 8, 0x07e0).unwrap();
    assert_eq!(
        framebuffer_rgba(&memory, VRAM_BASE, 4, 1, 2, 0).unwrap(),
        [255, 0, 255, 255, 0, 255, 0, 255]
    );
    memory.write_u16(VRAM_BASE, 0x8f21).unwrap();
    assert_eq!(
        framebuffer_rgba(&memory, VRAM_BASE, 1, 1, 1, 2).unwrap(),
        [17, 34, 255, 136]
    );
    assert!(framebuffer_rgba(&memory, VRAM_BASE, 1, 2, 1, 3).is_err());
    assert!(framebuffer_rgba(&memory, VRAM_BASE, usize::MAX, 1, 1, 3).is_err());
}

#[test]
fn lcd_rows_include_the_last_pixel_without_reading_padding_or_skipping_vram_mirrors() {
    let mut memory = Memory::new();
    let translated = VRAM_BASE + 3 * psp::memory::VRAM_SIZE as u32;
    for (format, bytes, color) in [
        (0, 2, [255, 0, 0, 255]),
        (1, 2, [255, 0, 0, 0]),
        (2, 2, [255, 17, 0, 0]),
        (3, 4, [31, 0, 0x55, 0xaa]),
    ] {
        let start = translated + 28;
        // 17 visible pixels, followed by three pixels of padding, then another 17.
        let mut data = vec![0xff; 37 * bytes];
        for i in (0..17).chain(20..37) {
            data[i * bytes..][..bytes].copy_from_slice(&[31, 0, 0x55, 0xaa][..bytes]);
        }
        memory.load(start, &data).unwrap();
        assert_eq!(framebuffer_rgba(&memory, start, 20, 17, 2, format).unwrap(), color.repeat(34));
    }

    // At the end of RAM only the visible pixels of the last row need to be mapped.
    memory.write_u32(USER_END - 4, 0x4433_2211).unwrap();
    let frame = framebuffer_rgba(&memory, USER_END - 20, 4, 1, 2, 3).unwrap();
    assert_eq!(&frame[4..], &[0x11, 0x22, 0x33, 0x44]);
}

#[test]
fn shared_triangle_edges_are_drawn_once_with_alpha_blending() {
    let mut memory = Memory::new();
    let data: Vec<u8> = [
        (0.0, 0.0),
        (4.0, 0.0),
        (0.0, 4.0),
        (4.0, 0.0),
        (4.0, 4.0),
        (0.0, 4.0),
    ]
    .into_iter()
    .flat_map(|(x, y)| vertex(0x800000ff, x, y, 0.0))
    .collect();
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    list.extend([
        command(0x12, THROUGH_FLOAT),
        command(0x21, 1),
        command(0xdf, 0x32),
        command(0x04, (3 << 16) | 6),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(rgb(&memory, x, y), 128, "pixel {x},{y}");
        }
    }
    assert_eq!(ge.stats().pixels, 16);
    assert_eq!(rgb(&memory, 4, 4), 0);
}

#[test]
fn depth_testing_rejects_farther_fragments_and_updates_z() {
    let mut memory = Memory::new();
    let data: Vec<u8> = [(0xff0000ff, 5.0), (0xff00ff00, 7.0), (0xffff0000, 2.0)]
        .into_iter()
        .flat_map(|(color, z)| {
            [(0.0, 0.0), (4.0, 0.0), (0.0, 4.0)]
                .into_iter()
                .flat_map(move |(x, y)| vertex(color, x, y, z))
        })
        .collect();
    memory.load(VERTICES, &data).unwrap();
    for index in 0..64 * 8 {
        memory.write_u16(0x0460_1000 + index * 2, 10).unwrap();
    }
    let mut list = setup(3, 8, 8);
    list.extend([
        command(0x12, THROUGH_FLOAT),
        command(0x23, 1),
        command(0xde, 4),
        command(0x04, (3 << 16) | 3),
        command(0x04, (3 << 16) | 3),
        command(0x04, (3 << 16) | 3),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 0, 0), 0xff0000);
    assert_eq!(memory.read_u16(0x0460_1000).unwrap(), 2);
}

#[test]
fn zero_depth_stride_clears_aliasing_rows_instead_of_skipping_depth_writes() {
    let mut memory = Memory::new();
    memory.fill(0x0460_1000, 256, 0xaa).unwrap();
    let mut bytes = vertex16(0xff0000ff, 0, 0, 123);
    bytes.extend(vertex16(0xff0000ff, 4, 4, 123));
    memory.load(VERTICES, &bytes).unwrap();
    let mut list = setup(3, 4, 4);
    list.extend([
        command(0x9f, 0),
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
        command(0xd3, 0x401),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    for x in 0..4 {
        assert_eq!(memory.read_u16(0x0460_1000 + x * 2).unwrap(), 123);
    }
    assert_eq!(memory.read_u16(0x0460_1008).unwrap(), 0xaaaa);
    assert_eq!(memory.read_u16(0x0460_1080).unwrap(), 0xaaaa);
    assert_eq!(rgb(&memory, 1, 1), 0);
}

#[test]
fn edram_translation_returns_previous_width_and_is_outside_list_contexts() {
    let mut memory = Memory::new();
    let mut ge = Ge::new();
    let context = ge.save_context();
    assert_eq!(ge.set_edram_translation(&mut memory, 2048).unwrap(), 1024);
    assert_eq!(ge.set_edram_translation(&mut memory, 4096).unwrap(), 2048);
    ge.restore_context(&context);
    assert_eq!(memory.edram_translation_width(), 4096);
    assert!(matches!(
        ge.set_edram_translation(&mut memory, 1536),
        Err(GeError::Invalid(_))
    ));
    assert_eq!(memory.edram_translation_width(), 4096);
    assert_eq!(ge.set_edram_translation(&mut memory, 0).unwrap(), 4096);
}

#[test]
fn ge_depth_clear_writes_measured_physical_layout_for_all_formats_and_widths() {
    // One depth pixel at absolute byte offset 0x1220, not relative to the
    // depth surface. These physical addresses are independent golden values.
    for (width, physical16, physical32) in [
        (0, 0x1420, 0x1220),
        (512, 0x0260, 0x0200),
        (1024, 0x3260, 0x3020),
        (2048, 0x5260, 0x5400),
        (4096, 0x9260, 0x9400),
    ] {
        for format in 0..4 {
            let mut memory = Memory::new();
            let mut ge = Ge::new();
            ge.set_edram_translation(&mut memory, width).unwrap();
            let mut data = vertex16(0, 16, 0, 0x1234);
            data.extend(vertex16(0, 17, 1, 0x1234));
            memory.load(VERTICES, &data).unwrap();
            let mut list = setup(format, 32, 1);
            list.extend([
                command(0x9e, 0x1200),
                command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
                command(0xd3, 0x401),
                command(0x04, (6 << 16) | 2),
            ]);
            execute(&mut ge, &mut memory, &list);
            let physical = if format == 3 { physical32 } else { physical16 };
            let view = if format == 3 {
                0x0460_0000
            } else {
                0x0420_0000
            };
            assert_eq!(
                memory.read_u16(VRAM_BASE + physical).unwrap(),
                0x1234,
                "width={width}, format={format}"
            );
            assert_eq!(memory.read_u16(view + 0x1220).unwrap(), 0x1234);
            assert_eq!(ge.stats().pixels, 1);
        }
    }
}

#[test]
fn textures_can_read_rendered_depth_through_its_translation_mirror() {
    for width in [2048, 4096] {
        let mut memory = Memory::new();
        let mut ge = Ge::new();
        ge.set_edram_translation(&mut memory, width).unwrap();
        let mut data = vertex16(0, 0, 0, 0xf800);
        data.extend(vertex16(0, 32, 1, 0xf800));
        memory.load(VERTICES, &data).unwrap();
        let mut list = setup(0, 32, 1);
        list.extend([
            command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
            command(0xd3, 0x401),
            command(0x04, (6 << 16) | 2),
        ]);
        execute(&mut ge, &mut memory, &list);
        sprite_data(&mut memory, 32, 1, 32, 1);
        let mut list = setup(3, 32, 1);
        list.extend(texture_commands(0, 5, 0, 64));
        list.extend([
            command(0xd3, 0),
            command(0xa0, 0x0420_1000),
            command(0xa8, 0x40000 | 64),
        ]);
        list.extend(textured_sprite_command());
        execute(&mut ge, &mut memory, &list);
        assert!((0..32).all(|x| rgb(&memory, x, 0) == 0xff0000));
    }
}

#[test]
fn image_transfers_copy_translated_depth_rows_in_both_directions() {
    let mut memory = Memory::new();
    let mut ge = Ge::new();
    ge.set_edram_translation(&mut memory, 4096).unwrap();
    let source = 0x0460_1000;
    let destination = 0x0461_0000;
    let data: Vec<u8> = (0..128).collect();
    memory.load(source, &data).unwrap();
    for (from, to) in [(source, TEXTURE), (TEXTURE, destination)] {
        execute(
            &mut ge,
            &mut memory,
            &[
                command(0xb2, from),
                command(0xb3, ((from >> 8) & 0xf0000) | 32),
                command(0xb4, to),
                command(0xb5, ((to >> 8) & 0xf0000) | 32),
                command(0xee, xy(31, 1)),
                command(0xea, 0),
            ],
        );
        assert_eq!(memory.read_copy(to, 128).unwrap(), data);
    }
}

#[test]
fn framebuffer_stride_zero_aliases_rows_and_ignores_the_two_low_stride_bits() {
    for stride in [0, 67] {
        let mut memory = Memory::new();
        let mut bytes = vertex(0xff0000ff, 1.0, 0.0, 0.0);
        bytes.extend(vertex(0xffff0000, 1.0, 1.0, 0.0));
        memory.load(VERTICES, &bytes).unwrap();
        let mut list = setup(3, 4, 4);
        list.extend([
            command(0x9d, stride),
            command(0x12, THROUGH_FLOAT),
            command(0x04, 2),
        ]);
        execute(&mut Ge::new(), &mut memory, &list);
        let effective_stride = stride & 0x7fc;
        assert_eq!(
            memory
                .read_u32(VRAM_BASE + (effective_stride + 1) * 4)
                .unwrap()
                & 0xffffff,
            0xff0000
        );
        if stride != 0 {
            assert_eq!(rgb(&memory, 1, 0), 0x0000ff);
        }
    }
}

fn texture_commands(format: u32, width_exp: u32, height_exp: u32, stride: u32) -> Vec<u32> {
    vec![
        command(0x1e, 1),
        command(0xa0, TEXTURE),
        command(0xa8, ((TEXTURE >> 8) & 0xf0000) | stride),
        command(0xb8, width_exp | (height_exp << 8)),
        command(0xc3, format),
        command(0xc9, 0x103),
        command(0xc7, 0x101),
    ]
}

fn identity_transform(list: &mut Vec<u32>) {
    for (number, data_command, size) in [(0x3a, 0x3b, 12), (0x3c, 0x3d, 12), (0x3e, 0x3f, 16)] {
        list.push(command(number, 0));
        for index in 0..size {
            let diagonal = if size == 12 {
                matches!(index, 0 | 4 | 8)
            } else {
                matches!(index, 0 | 5 | 10 | 15)
            };
            list.push(float(data_command, if diagonal { 1.0 } else { 0.0 }));
        }
    }
    list.extend([
        float(0x42, 4.0),
        float(0x43, 4.0),
        float(0x44, 32767.0),
        float(0x45, 4.0),
        float(0x46, 4.0),
        float(0x47, 32767.0),
    ]);
}

fn patch_plane(color: u32, normals: bool) -> Vec<u8> {
    let mut bytes = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            let position = [
                x as f32 * (2.0 / 3.0) - 1.0,
                y as f32 * (2.0 / 3.0) - 1.0,
                0.0,
            ];
            if normals {
                bytes.extend(lit_vertex(color, position, [0.0, 0.0, -1.0]));
            } else {
                bytes.extend(vertex(color, position[0], position[1], position[2]));
            }
        }
    }
    bytes
}

#[test]
fn bezier_tessellation_renders_a_plane_and_advances_the_control_point_stream() {
    let mut memory = Memory::new();
    let mut bytes = patch_plane(0xff0000ff, false);
    bytes.extend(vertex(0xff00ff00, 0.0, 0.0, 0.0));
    memory.load(VERTICES, &bytes).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x36, 0x0202),
        command(0x05, 0x0404),
        command(0x04, 1),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(ge.stats().draw_calls, 2);
    assert_eq!(ge.stats().primitives, 9);
    assert_eq!(ge.stats().pixels, 65);
    assert_eq!(rgb(&memory, 0, 0), 0x0000ff);
    assert_eq!(rgb(&memory, 7, 7), 0x0000ff);
    assert_eq!(rgb(&memory, 4, 4), 0x00ff00);
}

#[test]
fn clamped_spline_interpolates_edges_while_uniform_spline_stays_inside_the_control_hull() {
    for (edges, pixels) in [(0, 4), (0x000f_0000, 64)] {
        let mut memory = Memory::new();
        memory
            .load(VERTICES, &patch_plane(0xff0000ff, false))
            .unwrap();
        let mut list = setup(3, 8, 8);
        identity_transform(&mut list);
        list.extend([
            command(0x12, (3 << 7) | (7 << 2)),
            command(0x36, 0x0404),
            command(0x06, edges | 0x0404),
        ]);
        let mut ge = Ge::new();
        execute(&mut ge, &mut memory, &list);
        assert_eq!(ge.stats().primitives, 32);
        assert_eq!(ge.stats().pixels, pixels);
        assert_eq!(rgb(&memory, 4, 4), 0x0000ff);
        assert_eq!(rgb(&memory, 0, 0), if edges == 0 { 0 } else { 0x0000ff });
    }
}

#[test]
fn patches_generate_surface_normals_before_lighting_and_respect_patch_facing() {
    for (facing, expected) in [(0, 0x0000ff), (1, 0)] {
        let mut memory = Memory::new();
        memory
            .load(VERTICES, &patch_plane(0xffffffff, true))
            .unwrap();
        let mut list = setup(3, 8, 8);
        identity_transform(&mut list);
        list.extend([
            command(0x12, (3 << 7) | (3 << 5) | (7 << 2)),
            command(0x36, 0x0202),
            command(0x38, facing),
            command(0x17, 1),
            command(0x18, 1),
            command(0x56, 0x0000ff),
            command(0x58, 255),
            command(0x5d, 255),
            float(0x65, 1.0),
            command(0x90, 0xffffff),
            command(0x05, 0x0404),
        ]);
        execute(&mut Ge::new(), &mut memory, &list);
        // Supplied control normals point in the opposite direction; the
        // patch's derived surface normal is what reaches the lighting unit.
        assert_eq!(rgb(&memory, 4, 4), expected);
    }
}

#[test]
fn patches_without_texcoords_generate_their_parameter_grid() {
    let mut memory = Memory::new();
    memory
        .load(VERTICES, &patch_plane(0xffffffff, false))
        .unwrap();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend(texture_commands(3, 1, 1, 2));
    list.extend([
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x36, 0x0202),
        float(0x48, 1.0),
        float(0x49, 1.0),
        command(0x05, 0x0404),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 1, 1), 0x0000ff);
    assert_eq!(rgb(&memory, 6, 1), 0x00ff00);
    assert_eq!(rgb(&memory, 1, 6), 0xff0000);
    assert_eq!(rgb(&memory, 6, 6), 0xffffff);
}

#[test]
fn bezier_curvature_evaluates_interior_control_points_before_projection() {
    let mut memory = Memory::new();
    let mut bytes = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            let height = if (1..=2).contains(&x) && (1..=2).contains(&y) {
                1.0
            } else {
                0.0
            };
            bytes.extend(vertex(
                0xff0000ff,
                x as f32 * (2.0 / 3.0) - 1.0,
                y as f32 * (2.0 / 3.0) - 1.0,
                height,
            ));
        }
    }
    memory.load(VERTICES, &bytes).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x36, 0x0202),
        command(0x37, 2),
        command(0x23, 1),
        command(0xde, 1),
        command(0x05, 0x0404),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    // The center of this bicubic surface is 9/16 high; evaluating only its
    // four corners would incorrectly produce a flat patch at z=0.
    assert_eq!(
        memory.read_u16(0x0460_1000 + (4 * 64 + 4) * 2).unwrap(),
        51198
    );
}

#[test]
fn patch_index_stream_supports_shuffled_control_points() {
    let mut memory = Memory::new();
    let grid = patch_plane(0xff0000ff, false);
    let bytes: Vec<u8> = grid.chunks_exact(16).rev().flatten().copied().collect();
    memory.load(VERTICES, &bytes).unwrap();
    memory
        .load(VERTICES + 0x1000, &(0u8..16).rev().collect::<Vec<_>>())
        .unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x12, (1 << 11) | (3 << 7) | (7 << 2)),
        command(0x36, 0x0101),
        command(0x02, VERTICES + 0x1000),
        command(0x05, 0x0404),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(ge.stats().pixels, 64);
    assert_eq!(rgb(&memory, 7, 7), 0x0000ff);
}

#[test]
fn malformed_control_grids_and_unsupported_patch_culling_leave_the_surface_unchanged() {
    for (address, culling, dimensions) in [
        (USER_END - 16, 0, 0x0404),
        (VERTICES, 1, 0x0404),
        (VERTICES, 0, 0x0405),
    ] {
        let mut memory = Memory::new();
        memory
            .load(VERTICES, &patch_plane(0xff0000ff, false))
            .unwrap();
        memory.fill(VRAM_BASE, 64 * 8 * 4, 0x5a).unwrap();
        let mut list = setup(3, 8, 8);
        list.extend([
            command(0x10, (address >> 8) & 0xf0000),
            command(0x01, address),
            command(0x12, (3 << 7) | (7 << 2)),
            command(0x26, culling),
            command(0x36, 0x0202),
            command(0x05, dimensions),
        ]);
        words(&mut memory, LIST, &list);
        let mut ge = Ge::new();
        let id = ge.enqueue(LIST, 0).unwrap();
        assert!(ge.run(&mut memory, 1000).is_err());
        assert_eq!(ge.list_status(id).unwrap(), ListStatus::Faulted);
        assert_eq!(ge.stats().draw_calls, 0);
        assert_eq!(memory.read(VRAM_BASE, 64 * 8 * 4).unwrap(), &[0x5a; 2048]);
    }
}

#[test]
fn sprite_samples_packed_texture_and_vertex_indices() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    let mut data = textured_vertex(2, 2, 2, 2); // Reversed by the index stream.
    data.extend(textured_vertex(0, 0, 0, 0));
    memory.load(VERTICES, &data).unwrap();
    memory.load(VERTICES + 0x100, &[1, 0]).unwrap();
    let mut list = setup(3, 4, 4);
    list.extend(texture_commands(3, 1, 1, 2));
    list.extend([
        command(0x02, VERTICES + 0x100),
        command(0x12, (1 << 23) | (1 << 11) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(
        [
            rgb(&memory, 0, 0),
            rgb(&memory, 1, 0),
            rgb(&memory, 0, 1),
            rgb(&memory, 1, 1)
        ],
        [0x0000ff, 0x00ff00, 0xff0000, 0xffffff]
    );
}

#[test]
fn swizzled_indexed_texture_uses_loaded_clut_snapshot() {
    let mut memory = Memory::new();
    memory.write_u8(TEXTURE, 0x10).unwrap();
    memory.write_u8(TEXTURE + 16, 0x32).unwrap();
    words(
        &mut memory,
        PALETTE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff, 0, 0, 0, 0],
    );
    let mut data = textured_vertex(0, 0, 0, 0);
    data.extend(textured_vertex(2, 2, 2, 2));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 4, 4);
    list.extend(texture_commands(4, 1, 1, 32));
    list.extend([
        command(0xc2, 1),
        command(0xb0, PALETTE),
        command(0xb1, (PALETTE >> 8) & 0xf0000),
        command(0xc5, 0xff03),
        command(0xc4, 1),
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    memory.fill(PALETTE, 32, 0).unwrap();
    // Rewind the vertex pointer and draw again without another CLUT_LOAD.
    let id = execute(
        &mut ge,
        &mut memory,
        &[command(0x01, VERTICES), command(0x04, (6 << 16) | 2)],
    );
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Done);
    assert_eq!(
        [
            rgb(&memory, 0, 0),
            rgb(&memory, 1, 0),
            rgb(&memory, 0, 1),
            rgb(&memory, 1, 1)
        ],
        [0x0000ff, 0x00ff00, 0xff0000, 0xffffff]
    );
}

#[test]
fn clut8_follows_loads_format_changes_and_context_restores() {
    let mut ge = Ge::new();
    let mut memory = Memory::new();
    memory.write_u8(TEXTURE, 1).unwrap();
    words(&mut memory, PALETTE, &[0xff0000ff, 0xff00ff00]);
    let mut data = textured_vertex(0, 0, 0, 0);
    data.extend(textured_vertex(1, 1, 1, 1));
    memory.load(VERTICES, &data).unwrap();
    let mut init = setup(3, 4, 4);
    init.extend(texture_commands(5, 0, 0, 16));
    init.extend([
        command(0xb0, PALETTE),
        command(0xb1, (PALETTE >> 8) & 0xf0000),
        command(0xc5, 0xff03),
        command(0xc4, 1),
        command(0x12, TEXTURED_SPRITE),
    ]);
    execute(&mut ge, &mut memory, &init);
    let draw = |ge: &mut Ge, m: &mut Memory| {
        m.write_u32(VRAM_BASE, 0).unwrap();
        execute(ge, m, &[command(0x01, VERTICES), command(0x04, (6 << 16) | 2)]);
        rgb(m, 0, 0)
    };
    assert_eq!(draw(&mut ge, &mut memory), 0x00ff00);
    memory.write_u32(PALETTE + 4, 0xffff0000).unwrap();
    assert_eq!(draw(&mut ge, &mut memory), 0x00ff00);
    execute(&mut ge, &mut memory, &[command(0xc4, 1)]);
    assert_eq!(draw(&mut ge, &mut memory), 0xff0000);
    let saved = ge.save_context();
    execute(&mut ge, &mut memory, &[command(0xc5, 3)]);
    assert_eq!(draw(&mut ge, &mut memory), 0x0000ff);
    ge.restore_context(&saved);
    assert_eq!(draw(&mut ge, &mut memory), 0xff0000);
}

#[test]
fn blended_clut4_sprite_draws_from_its_combined_palette() {
    // A nearest CLUT4 sprite over a written frame, with the usual source-alpha blend and a DECAL
    // combine taking the texture's own alpha (a modulate would drop it to the vertex's, which the
    // vertex formats here do not carry): the pipeline precomputes one entry per texel value, and
    // the row loop only extracts nibbles and blends. Every expectation here is the GE's own
    // arithmetic worked out by hand: a palette alpha of 128 makes the source `color * 128 / 255`
    // (128 or 0) and the destination `previous * 127 / 255` (127, 63, 31 over the frame below).
    let mut memory = Memory::new();
    // Two bytes hold each row of four texels, low nibble first, and the sprite's uv span of 4
    // stretches them over the 8x8 pixels two by two.
    let texture = [
        0x10, 0x32, // red, green, blue, black
        0x3e, 0x10, // white, black, red, green
        0x00, 0x00, // red across
        0x33, 0x33, // black across
    ];
    memory.load(TEXTURE, &texture).unwrap();
    words(
        &mut memory,
        PALETTE,
        &[
            0x8000_00ff, // red,   half transparent
            0x8000_ff00, // green
            0x80ff_0000, // blue
            0x8000_0000, // black, ...
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x80ff_ffff, // white, half transparent
            0x8000_0000, // black
        ],
    );
    let frame = 0xff40_80ffu32; // (255, 128, 64, 255)
    for y in 0..8u32 {
        words(&mut memory, VRAM_BASE + y * 64 * 4, &[frame; 8]);
    }
    let mut data = textured_vertex(0, 0, 0, 0);
    data.extend(textured_vertex(4, 4, 8, 8));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    list.extend(texture_commands(4, 2, 2, 4));
    list.extend([
        command(0xc9, 0x103), // decal, texture alpha
        command(0xb0, PALETTE),
        command(0xb1, (PALETTE >> 8) & 0xf_0000),
        command(0xc4, 2), // the sixteen 32-bit entries
        command(0xc5, 0xff03), // the full index, 8888 colors
        command(0x21, 1),
        command(0xdf, 0x32), // source alpha over one minus it
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    // `rgb` masks the alpha byte away; the blend keeps the frame's own, which `back` stores.
    let (red, green, blue, black, white) = (
        0x001f_3fff, // (255,  63,  31, 255)
        0x001f_bf7f, // (127, 191,  31, 255)
        0x009f_3f7f, // (127,  63, 159, 255)
        0x001f_3f7f, // (127,  63,  31, 255)
        0x009f_bfff, // (255, 191, 159, 255)
    );
    let rows = [
        [red, red, green, green, blue, blue, black, black],
        [red, red, green, green, blue, blue, black, black],
        [white, white, black, black, red, red, green, green],
        [white, white, black, black, red, red, green, green],
        [red, red, red, red, red, red, red, red],
        [red, red, red, red, red, red, red, red],
        [black, black, black, black, black, black, black, black],
        [black, black, black, black, black, black, black, black],
    ];
    for (y, row) in rows.into_iter().enumerate() {
        for (x, word) in row.into_iter().enumerate() {
            assert_eq!(rgb(&memory, x as u32, y as u32), word, "pixel {x},{y}");
        }
    }
}

#[test]
fn alpha_tested_clut4_sprite_draws_only_the_entries_that_pass() {
    // The same sprite and palette as the blended test, an alpha test over 0x60 added: the table
    // answers the test once per texel value, so entries at half transparent (0x80) draw exactly
    // as there while entries at 0x40 fail once per value and their pixels keep the frame's bytes,
    // where the general loop would have left them.
    let mut memory = Memory::new();
    let texture = [0x10, 0x32, 0x3e, 0x10, 0x00, 0x00, 0x33, 0x33];
    memory.load(TEXTURE, &texture).unwrap();
    words(
        &mut memory,
        PALETTE,
        &[
            0x4000_00ff, // red,   below the test
            0x8000_ff00, // green, half transparent
            0x80ff_0000, // blue
            0x8000_0000, // black, half transparent
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x8000_0000,
            0x40ff_ffff, // white, below the test
            0x8000_0000, // black
        ],
    );
    let frame = 0xff40_80ffu32; // (255, 128, 64, 255)
    for y in 0..8u32 {
        words(&mut memory, VRAM_BASE + y * 64 * 4, &[frame; 8]);
    }
    let mut data = textured_vertex(0, 0, 0, 0);
    data.extend(textured_vertex(4, 4, 8, 8));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    list.extend(texture_commands(4, 2, 2, 4));
    list.extend([
        command(0xc9, 0x103), // decal, texture alpha
        command(0xb0, PALETTE),
        command(0xb1, (PALETTE >> 8) & 0xf_0000),
        command(0xc4, 2), // the sixteen 32-bit entries
        command(0xc5, 0xff03), // the full index, 8888 colors
        command(0x22, 1), // the alpha test on,
        command(0xdb, (0xff << 16) | (0x60 << 8) | 6), // greater than 0x60, full mask
        command(0x21, 1),
        command(0xdf, 0x32), // source alpha over one minus it
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    let kept = 0x0040_80ff; // the frame's own bytes, as `rgb` masks them
    let (green, blue, black) = (0x001f_bf7f, 0x009f_3f7f, 0x001f_3f7f);
    let rows = [
        [kept, kept, green, green, blue, blue, black, black],
        [kept, kept, green, green, blue, blue, black, black],
        [kept, kept, black, black, kept, kept, green, green],
        [kept, kept, black, black, kept, kept, green, green],
        [kept, kept, kept, kept, kept, kept, kept, kept],
        [kept, kept, kept, kept, kept, kept, kept, kept],
        [black, black, black, black, black, black, black, black],
        [black, black, black, black, black, black, black, black],
    ];
    for (y, row) in rows.into_iter().enumerate() {
        for (x, word) in row.into_iter().enumerate() {
            assert_eq!(rgb(&memory, x as u32, y as u32), word, "pixel {x},{y}");
        }
    }
}

#[test]
fn alpha_tested_8888_sprite_blends_the_texels_that_pass() {
    // A nearest 8888 sprite, the same DECAL combine and alpha test as the CLUT4 test and the
    // fixed-color blend Final Fantasy's 183M window uses (factor 10 both sides): the row works
    // out per pixel what the general loop works out per pixel - the texel's own bytes through
    // the combine, the test over the result, `back`'s blend branch keeping the frame's alpha
    // byte. The left texels (alpha 128) pass and blend over the frame (255,128,64) at 128/255
    // source and 127/255 destination: (255*128/255 + 255*127/255, 0 + 128*127/255,
    // 127*128/255 + 64*127/255) = (255, 63, 94). The right texels (alpha 64) fail the test and
    // keep the frame.
    let mut memory = Memory::new();
    let texture: Vec<u8> = (0..64u32)
        .flat_map(|i| {
            if i % 8 < 4 { 0x807f_00ffu32 } else { 0x4000_8000 }
                .to_le_bytes()
        })
        .collect();
    memory.load(TEXTURE, &texture).unwrap();
    let frame = 0xff40_80ffu32; // (255, 128, 64, 255)
    for y in 0..8u32 {
        words(&mut memory, VRAM_BASE + y * 64 * 4, &[frame; 8]);
    }
    let mut data = textured_vertex(0, 0, 0, 0);
    data.extend(textured_vertex(8, 8, 8, 8));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    list.extend(texture_commands(3, 3, 3, 8));
    list.extend([
        command(0xc9, 0x103), // decal, texture alpha
        command(0x22, 1), // the alpha test on,
        command(0xdb, (0xff << 16) | (0x60 << 8) | 6), // greater than 0x60, full mask
        command(0x21, 1),
        command(0xdf, 0xaa), // the fixed color on both sides,
        command(0xe0, 0x0080_8080), // 128 over 255 of the source,
        command(0xe1, 0x007f_7f7f), // 127 over 255 of the destination
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    let (left, kept) = (0x005e_3fff, 0x0040_80ff);
    for y in 0..8u32 {
        for x in 0..8u32 {
            assert_eq!(
                rgb(&memory, x, y),
                if x < 4 { left } else { kept },
                "pixel {x},{y}"
            );
        }
    }
}

#[test]
fn untextured_sprite_answers_every_pixel_from_one_color() {
    // An untextured sprite of a 32-bit frame whose blend reads nothing but the pixel's own word:
    // the whole draw is one blend worked once. Over the frame's (200, 100, 50) at alpha 9, the
    // color (64, 128, 255) at alpha 128 contributes `color * 128 / 255` = (32, 64, 128) and the
    // frame `previous * 127 / 255` = (99, 49, 24), the frame's alpha byte kept. With blending off
    // the color's channels store alone, and an alpha test above the color's 128 fails at every
    // pixel - the whole draw then writes nothing.
    let mut memory = Memory::new();
    let frame = 0x0932_64c8u32; // (200, 100, 50, 9)
    for y in 0..8u32 {
        words(&mut memory, VRAM_BASE + y * 64 * 4, &[frame; 8]);
    }
    let mut data = vertex16(0x80ff_8040, 0, 0, 40);
    data.extend(vertex16(0x80ff_8040, 8, 8, 40));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    list.extend([
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
        command(0x21, 1),
        command(0xdf, 0x32), // source alpha over one minus it, added
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    for y in 0..8u32 {
        for x in 0..8u32 {
            assert_eq!(rgb(&memory, x, y), 0x0098_7183, "pixel {x},{y}");
        }
    }
    // The same sprite with blending off: the color's channels, the frame's alpha kept.
    let mut list = setup(3, 8, 8);
    list.extend([
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    for y in 0..8u32 {
        for x in 0..8u32 {
            assert_eq!(rgb(&memory, x, y), 0x00ff_8040, "pixel {x},{y}");
        }
    }
    // The color's alpha of 128 fails a test of greater-than 144 everywhere: nothing is written.
    let mut list = setup(3, 8, 8);
    list.extend([
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
        command(0x21, 1),
        command(0xdf, 0x32),
        command(0x22, 1), // the alpha test on,
        command(0xdb, (0xff << 16) | (0x90 << 8) | 6), // greater than 0x90, full mask
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    for y in 0..8u32 {
        for x in 0..8u32 {
            assert_eq!(rgb(&memory, x, y), 0x00ff_8040, "pixel {x},{y}");
        }
    }
}

#[test]
fn filtered_clut4_sprite_blends_the_texel_it_blends_to() {
    // A magnified CLUT4 sprite whose four texels share one palette entry, so the blend's fractions
    // cancel and the texel reaching the row is that entry exactly (the fractions' own arithmetic is
    // the magnification test's): the row answers the GE's steps by hand. DECAL takes the entry's
    // color and its alpha of 128; the source-alpha blend over the frame (200, 100, 50) gives
    // `color * 128 / 255` = (128, 64, 32) plus `previous * 127 / 255` = (99, 49, 24), and the word
    // keeps the frame's alpha byte. The alpha test above asks the question of the lerped color -
    // an entry at 0x40 fails it everywhere and the frame stays drawn over.
    let mut memory = Memory::new();
    memory.load(TEXTURE, &[0x11, 0x11]).unwrap();
    let mut palette = [0u32; 16];
    palette[1] = 0x8040_80ff; // (255, 128, 64) at half transparent
    palette[2] = 0x4040_80ff; // the same color below the test
    words(&mut memory, PALETTE, &palette);
    let frame = 0x0932_64c8u32; // (200, 100, 50, 9)
    for y in 0..8u32 {
        words(&mut memory, VRAM_BASE + y * 64 * 4, &[frame; 8]);
    }
    sprite_data(&mut memory, 2, 2, 8, 8);
    let mut list = setup(3, 8, 8);
    list.extend(texture_commands(4, 1, 1, 2));
    list.extend([
        command(0xb0, PALETTE),
        command(0xb1, (PALETTE >> 8) & 0xf_0000),
        command(0xc4, 2), // the sixteen 32-bit entries
        command(0xc5, 0xff03), // the full index, 8888 colors
        command(0x22, 1), // the alpha test on,
        command(0xdb, (0xff << 16) | (0x60 << 8) | 6), // greater than 0x60, full mask
        command(0x21, 1),
        command(0xdf, 0x32), // source alpha over one minus it
    ]);
    list.extend(textured_sprite_command());
    execute(&mut Ge::new(), &mut memory, &list);
    for y in 0..8u32 {
        for x in 0..8u32 {
            assert_eq!(rgb(&memory, x, y), 0x0038_71e3, "pixel {x},{y}");
        }
    }
    // The same sprite sampling the entry below the test: the second draw writes nothing, so the
    // first draw's pixels stay exactly as they were.
    memory.load(TEXTURE, &[0x22, 0x22]).unwrap();
    execute(&mut Ge::new(), &mut memory, &list);
    for y in 0..8u32 {
        for x in 0..8u32 {
            assert_eq!(rgb(&memory, x, y), 0x0038_71e3, "pixel {x},{y}");
        }
    }
}

#[test]
fn bilinear_filter_averages_four_texels() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    let mut data = textured_vertex(0, 0, 0, 0);
    data.extend(textured_vertex(2, 2, 1, 1));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 2, 2);
    list.extend(texture_commands(3, 1, 1, 2));
    list.extend([
        command(0xc6, 0x101),
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 0, 0), 0x7f7f7f);
}

#[test]
fn cull_register_selects_the_front_winding_in_screen_coordinates() {
    // Top left, top right, bottom left is clockwise on the LCD.
    for clockwise in [true, false] {
        let mut points = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0)];
        if !clockwise {
            points.swap(1, 2);
        }
        let data: Vec<u8> = points.into_iter().flat_map(|(x, y)| vertex(0xff0000ff, x, y, 0.0)).collect();
        for (enabled, mode) in [(0, 0), (1, 0), (1, 1)] {
            let mut memory = Memory::new();
            memory.load(VERTICES, &data).unwrap();
            let mut list = setup(3, 8, 8);
            identity_transform(&mut list);
            list.extend([
                command(0x1d, enabled),
                command(0x9b, mode),
                command(0x12, (3 << 7) | (7 << 2)),
                command(0x04, (3 << 16) | 3),
            ]);
            execute(&mut Ge::new(), &mut memory, &list);
            assert_eq!(rgb(&memory, 1, 1) == 0xff, enabled == 0 || mode == u32::from(clockwise));
        }
    }
}

#[test]
fn a_fully_clipped_batch_has_no_rows_to_stage() {
    let mut memory = Memory::new();
    let data: Vec<u8> = [(2.0, -1.0), (3.0, 0.0), (2.0, 1.0)]
        .into_iter()
        .flat_map(|(x, y)| vertex(0xff0000ff, x, y, 0.0))
        .collect();
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x04, (3 << 16) | 3),
    ]);
    let mut ge = Ge::new();
    ge.set_draw_threads(4);
    execute(&mut ge, &mut memory, &list);
    assert_eq!(ge.stats().banded_draws, 0);
    assert_eq!(ge.stats().pixels, 0);
}

#[test]
fn banded_triangles_include_the_edges_clipped_behind_the_eye() {
    // w = z. Only the two rightmost vertices project before clipping. The
    // third is behind the eye, and the clipped edges reach the left border.
    let data: Vec<u8> = [(0.0, -1.0, 1.0), (1.0, 1.0, 1.0), (-1.0, 0.0, -0.5)]
        .into_iter()
        .flat_map(|(x, y, z)| vertex(0xff0000ff, x, y, z))
        .collect();
    let mut list = setup(3, 256, 128);
    identity_transform(&mut list);
    list.extend([
        command(0x9d, 256),
        command(0x9e, 0x10_0000),
        command(0x9f, 256),
        command(0x3e, 10),
        float(0x3f, 0.0),
        float(0x3f, 1.0),
        command(0x3e, 15),
        float(0x3f, 0.0),
        float(0x42, 128.0),
        float(0x43, 64.0),
        float(0x45, 128.0),
        float(0x46, 64.0),
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x04, (3 << 16) | 3),
    ]);
    let draw = |threads| {
        let mut memory = Memory::new();
        memory.load(VERTICES, &data).unwrap();
        let mut ge = Ge::new();
        ge.set_draw_threads(threads);
        execute(&mut ge, &mut memory, &list);
        assert_eq!(ge.stats().banded_draws, u64::from(threads > 1));
        memory.read_copy(VRAM_BASE, 256 * 128 * 4).unwrap()
    };
    let direct = draw(1);
    assert!(direct.chunks_exact(256 * 4).any(|row| row[0] != 0));
    assert_eq!(draw(4), direct);
}

#[test]
fn transformed_triangle_clips_against_projection_planes() {
    let mut memory = Memory::new();
    let data: Vec<u8> = [(-2.0, 0.0), (0.0, -0.5), (0.0, 0.5)]
        .into_iter()
        .flat_map(|(x, y)| vertex(0xff0000ff, x, y, 0.0))
        .collect();
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    for (number, data_command, size) in [(0x3a, 0x3b, 12), (0x3c, 0x3d, 12), (0x3e, 0x3f, 16)] {
        list.push(command(number, 0));
        for index in 0..size {
            let diagonal = if size == 12 {
                matches!(index, 0 | 4 | 8)
            } else {
                matches!(index, 0 | 5 | 10 | 15)
            };
            list.push(float(data_command, if diagonal { 1.0 } else { 0.0 }));
        }
    }
    list.extend([
        float(0x42, 4.0),
        float(0x43, 4.0),
        float(0x44, 32767.0),
        float(0x45, 4.0),
        float(0x46, 4.0),
        float(0x47, 32767.0),
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x04, (3 << 16) | 3),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(rgb(&memory, 0, 3), 0x0000ff);
    assert_eq!(rgb(&memory, 7, 7), 0);
    assert!(ge.stats().pixels > 0);
}

#[test]
fn image_transfer_copies_rectangles_with_independent_strides() {
    let mut memory = Memory::new();
    for y in 0..4 {
        for x in 0..8 {
            memory
                .write_u32(TEXTURE + (y * 8 + x) * 4, 0xff000000 | (y * 16 + x))
                .unwrap();
        }
    }
    let list = [
        command(0xb2, TEXTURE),
        command(0xb3, ((TEXTURE >> 8) & 0xf0000) | 8),
        command(0xeb, xy(2, 1)),
        command(0xb4, VRAM_BASE),
        command(0xb5, ((VRAM_BASE >> 8) & 0xf0000) | 64),
        command(0xec, xy(3, 2)),
        command(0xee, xy(2, 1)),
        command(0xea, 1),
    ];
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 3, 2), 18);
    assert_eq!(rgb(&memory, 5, 3), 36);
    assert_eq!(rgb(&memory, 2, 2), 0);
}

#[test]
fn enabled_unsupported_features_stop_before_drawing_pixels() {
    let mut memory = Memory::new();
    memory
        .load(VERTICES, &vertex(0xffffffff, 0.0, 0.0, 0.0))
        .unwrap();
    let mut list = setup(3, 8, 8);
    list.extend([
        command(0x25, 1),
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x04, 1),
    ]);
    words(&mut memory, LIST, &list);
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, 0).unwrap();
    assert!(matches!(
        ge.run(&mut memory, 1000),
        Err(GeError::Unsupported {
            command: 4,
            feature: "line antialiasing",
            ..
        })
    ));
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Faulted);
    assert_eq!(ge.list_pc(id).unwrap(), LIST + (list.len() as u32 - 1) * 4);
    assert_eq!(rgb(&memory, 0, 0), 0);
    assert_eq!(ge.stats().draw_calls, 0);
}

#[test]
fn alpha_stencil_and_color_masks_apply_without_overwriting_other_components() {
    let mut memory = Memory::new();
    let data: Vec<u8> = [0x400000ff, 0xff00ff00, 0xff0000ff, 0xffff0000]
        .into_iter()
        .flat_map(|color| vertex(color, 0.0, 0.0, 0.0))
        .collect();
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 4, 4);
    list.extend([
        command(0x12, THROUGH_FLOAT),
        command(0x22, 1),
        command(0xdb, 0xff6406),
        command(0x24, 1),
        command(0xdc, 0xff8001),
        command(0xdd, 0x020004),
        command(0xe8, 0x00ff00),
        command(0x04, 1),
        command(0x04, 1),
        command(0xdc, 0xff8002),
        command(0x04, 1),
        command(0xdc, 0xff4002),
        command(0x04, 1),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    // The first red fragment fails alpha. Green is masked, the next red
    // replaces RGB, and the last fragment only increments failed stencil.
    assert_eq!(memory.read_u32(VRAM_BASE).unwrap(), 0x810000ff);
}

#[test]
fn logical_operations_follow_blending_and_preserve_stencil() {
    let mut memory = Memory::new();
    memory.write_u32(VRAM_BASE, 0x80000055).unwrap();
    memory
        .load(VERTICES, &vertex(0xff0000aa, 0.0, 0.0, 0.0))
        .unwrap();
    let mut list = setup(3, 4, 4);
    list.extend([
        command(0x12, THROUGH_FLOAT),
        command(0x28, 1),
        command(0xe6, 6),
        command(0x04, 1),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(memory.read_u32(VRAM_BASE).unwrap(), 0x800000ff);
}

#[test]
fn queued_head_cannot_preempt_a_list_stopped_at_its_stall() {
    let mut memory = Memory::new();
    words(&mut memory, LIST, &[0, command(0x0f, 11), command(0x0c, 0)]);
    words(
        &mut memory,
        LIST + 0x100,
        &[command(0x0f, 22), command(0x0c, 0)],
    );
    let mut ge = Ge::new();
    let first = ge.enqueue(LIST, LIST + 4).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Stalled { id: first }
    );
    let head = ge.enqueue_head(LIST + 0x100, 0).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Stalled { id: first }
    );
    ge.update_stall(first, 0).unwrap();
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished {
            id: first,
            signal: 11
        }
    );
    assert_eq!(
        ge.run(&mut memory, 100).unwrap().reason,
        GeStop::Finished {
            id: head,
            signal: 22
        }
    );
}

#[test]
fn malformed_image_transfer_leaves_every_destination_row_unchanged() {
    let mut memory = Memory::new();
    memory.fill(VRAM_BASE, 64, 0x55).unwrap();
    memory.fill(USER_END - 16, 16, 0xff).unwrap();
    let list = [
        command(0xb2, USER_END - 16),
        command(0xb3, (((USER_END - 16) >> 8) & 0xf0000) | 4),
        command(0xb4, VRAM_BASE),
        command(0xb5, ((VRAM_BASE >> 8) & 0xf0000) | 4),
        command(0xee, xy(3, 1)),
        command(0xea, 1),
    ];
    words(&mut memory, LIST, &list);
    let mut ge = Ge::new();
    let id = ge.enqueue(LIST, 0).unwrap();
    assert!(matches!(ge.run(&mut memory, 100), Err(GeError::Memory(_))));
    assert_eq!(ge.list_status(id).unwrap(), ListStatus::Faulted);
    assert!(
        memory
            .read(VRAM_BASE, 64)
            .unwrap()
            .iter()
            .all(|&byte| byte == 0x55)
    );
}

#[test]
fn opaque_context_restores_registers_matrices_and_address_cursors() {
    let mut memory = Memory::new();
    let mut ge = Ge::new();
    execute(
        &mut ge,
        &mut memory,
        &[command(0x55, 0x123456), command(0x3a, 4), float(0x3b, 1.5)],
    );
    let context = ge.save_context();
    execute(
        &mut ge,
        &mut memory,
        &[command(0x55, 0xabcdef), command(0x3a, 4), float(0x3b, -2.0)],
    );
    let pending = ge.enqueue(LIST, LIST).unwrap();
    ge.restore_context(&context);
    assert_eq!(ge.command(0x55), 0x123456);
    assert_eq!(ge.matrix(8).unwrap()[4], 1.5);
    assert_eq!(ge.current_list_id(), Some(pending));
    assert!(!ge.is_idle());
    ge.cancel(pending).unwrap();
    assert!(ge.is_idle());
    assert!(ge.matrix(12).is_err());
}

#[test]
fn bone_weights_transform_positions_before_world_view_projection() {
    let mut memory = Memory::new();
    let mut data = 1.0f32.to_le_bytes().to_vec();
    data.extend(vertex(0xff0000ff, -0.5, 0.0, 0.0));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.push(command(0x2a, 0));
    for value in [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.5, 0.0, 0.0] {
        list.push(float(0x2b, value));
    }
    list.extend([
        command(0x12, (3 << 9) | (3 << 7) | (7 << 2)),
        command(0x04, 1),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 4, 4), 0x0000ff);
    assert_eq!(rgb(&memory, 2, 4), 0);
}

#[test]
fn morph_weights_blend_vertex_positions_and_colors() {
    let mut memory = Memory::new();
    let mut data = vertex(0xff0000ff, -0.5, 0.0, 0.0);
    data.extend(vertex(0xffff0000, 0.5, 0.0, 0.0));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        float(0x2c, 0.25),
        float(0x2d, 0.75),
        command(0x12, (1 << 18) | (3 << 7) | (7 << 2)),
        command(0x04, 1),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 5, 4), 0xbf003f);
}

fn lit_vertex(color: u32, position: [f32; 3], normal: [f32; 3]) -> Vec<u8> {
    let mut bytes = color.to_le_bytes().to_vec();
    for value in normal.into_iter().chain(position) {
        bytes.extend(value.to_le_bytes());
    }
    bytes
}

#[test]
fn directional_lighting_uses_material_diffuse_and_normal_direction() {
    let mut memory = Memory::new();
    let mut data = lit_vertex(0xffffffff, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
    data.extend(lit_vertex(0xffffffff, [0.5, 0.0, 0.0], [0.0, 0.0, 1.0]));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x12, (3 << 7) | (3 << 5) | (7 << 2)),
        command(0x17, 1),
        command(0x18, 1),
        command(0x56, 0x0000ff),
        command(0x58, 255),
        command(0x5d, 255),
        float(0x65, 1.0),
        command(0x90, 0xffffff),
        command(0x04, 1),
        command(0x51, 1),
        command(0x04, 1),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(rgb(&memory, 4, 4), 0x0000ff);
    assert_eq!(rgb(&memory, 6, 4), 0);
    assert_eq!(ge.stats().pixels, 2);
}

#[test]
fn separate_specular_is_added_after_texture_replacement() {
    let mut memory = Memory::new();
    memory
        .load(
            VERTICES,
            &lit_vertex(0xffffffff, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]),
        )
        .unwrap();
    memory.write_u32(TEXTURE, 0xff000000).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend(texture_commands(3, 0, 0, 1));
    list.extend([
        command(0x12, (3 << 7) | (3 << 5) | (7 << 2)),
        command(0x17, 1),
        command(0x18, 1),
        command(0x57, 0xffffff),
        command(0x58, 255),
        command(0x5d, 255),
        command(0x5e, 1),
        command(0x5f, 1),
        float(0x5b, 4.0),
        float(0x65, 1.0),
        command(0x91, 0xffffff),
        command(0x04, 1),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 4, 4), 0xffffff);
}

#[test]
fn fog_blends_with_view_distance_and_leaves_alpha_for_stencil() {
    let mut memory = Memory::new();
    let mut data = vertex(0xff0000ff, -0.5, 0.0, -0.5);
    data.extend(vertex(0xff0000ff, 0.5, 0.0, -1.0));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x1f, 1),
        command(0xcf, 0xff0000),
        float(0xcd, 1.0),
        float(0xce, 1.0),
        command(0x04, 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 2, 4), 0x7f007f);
    assert_eq!(rgb(&memory, 6, 4), 0xff0000);
    assert_eq!(
        memory.read_u32(VRAM_BASE + (4 * 64 + 6) * 4).unwrap() >> 24,
        0
    );
}

#[test]
fn matrix_data_updates_query_cursors_without_wrapping_over_earlier_elements() {
    let mut memory = Memory::new();
    let mut list = vec![command(0x3a, 0)];
    list.extend((1..=20).map(|value| float(0x3b, value as f32)));
    list.push(command(0x3e, 0));
    list.extend((1..=20).map(|value| float(0x3f, value as f32)));
    list.extend([command(0x2a, 127), float(0x2b, 1.0)]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(ge.matrix(8).unwrap()[0], 1.0);
    assert_eq!(ge.matrix(8).unwrap()[11], 12.0);
    assert_eq!(ge.command(0x3a), 20);
    assert_eq!(ge.matrix(10).unwrap()[0], 1.0);
    assert_eq!(ge.matrix(10).unwrap()[15], 16.0);
    assert_eq!(ge.command(0x3e), 16);
    assert_eq!(ge.command(0x2a), 128);
    assert_eq!(ge.command(0x3b), 0);
    assert_eq!(ge.command(0x3f), 0);
}

fn sprite_data(
    memory: &mut Memory,
    texture_width: u16,
    texture_height: u16,
    width: i16,
    height: i16,
) {
    let mut data = textured_vertex(0, 0, 0, 0);
    data.extend(textured_vertex(
        texture_width,
        texture_height,
        width,
        height,
    ));
    memory.load(VERTICES, &data).unwrap();
}

fn textured_sprite_command() -> [u32; 2] {
    [
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]
}

fn two_mip_levels(memory: &mut Memory) -> Vec<u32> {
    words(memory, TEXTURE, &[0xff0000ff; 16]);
    words(memory, TEXTURE + 0x1000, &[0xff00ff00; 4]);
    let mut list = texture_commands(3, 2, 2, 4);
    list.extend([
        command(0xc2, 1 << 16),
        command(0xa1, TEXTURE + 0x1000),
        command(0xa9, ((TEXTURE >> 8) & 0xf0000) | 2),
        command(0xb9, 0x101),
    ]);
    list
}

#[test]
fn minification_selects_mipmap_from_texture_derivatives() {
    let mut memory = Memory::new();
    sprite_data(&mut memory, 4, 4, 2, 2);
    let mut list = setup(3, 4, 4);
    list.extend(two_mip_levels(&mut memory));
    list.push(command(0xc6, 4)); // NEAREST_MIPMAP_NEAREST, NEAREST magnification.
    list.extend(textured_sprite_command());
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 0, 0), 0x00ff00);
    assert_eq!(rgb(&memory, 1, 1), 0x00ff00);
}

#[test]
fn constant_fractional_lod_interpolates_between_two_mipmaps() {
    let mut memory = Memory::new();
    sprite_data(&mut memory, 4, 4, 4, 4);
    let mut list = setup(3, 4, 4);
    list.extend(two_mip_levels(&mut memory));
    list.extend([command(0xc6, 6), command(0xc8, (8 << 16) | 1)]);
    list.extend(textured_sprite_command());
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 1, 1), 0x007f7f);
}

#[test]
fn slope_lod_uses_clip_w_instead_of_uv_derivatives() {
    let mut memory = Memory::new();
    sprite_data(&mut memory, 4, 4, 8, 8);
    let mut list = setup(3, 8, 8);
    list.extend(two_mip_levels(&mut memory));
    list.extend([command(0xc6, 4), command(0xc8, 2), float(0xd0, 1.0)]);
    list.extend(textured_sprite_command());
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 1, 1), 0x00ff00);
}

#[test]
fn magnification_uses_its_own_filter_and_four_bit_blend_fractions() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    sprite_data(&mut memory, 2, 2, 4, 4);
    let mut list = setup(3, 4, 4);
    list.extend(texture_commands(3, 1, 1, 2));
    list.push(command(0xc6, 0x100));
    list.extend(textured_sprite_command());
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 1, 1), 0x3f3f9f);
}

#[test]
fn indexed_mipmaps_choose_shared_or_separate_clut_banks() {
    for (multiclut, expected) in [(0, 0x0000ff), (0x100, 0xff0000)] {
        let mut memory = Memory::new();
        let mut palette = [0u32; 24];
        palette[0] = 0xff0000ff;
        palette[16] = 0xffff0000;
        words(&mut memory, PALETTE, &palette);
        sprite_data(&mut memory, 4, 4, 1, 1);
        let mut list = setup(3, 2, 2);
        list.extend(texture_commands(4, 2, 2, 32));
        list.extend([
            command(0xc2, (1 << 16) | multiclut),
            command(0xa1, TEXTURE + 0x1000),
            command(0xa9, ((TEXTURE >> 8) & 0xf0000) | 32),
            command(0xb9, 0x101),
            command(0xb0, PALETTE),
            command(0xb1, (PALETTE >> 8) & 0xf0000),
            command(0xc5, 0xff03),
            command(0xc4, 3),
            command(0xc6, 4),
        ]);
        list.extend(textured_sprite_command());
        execute(&mut Ge::new(), &mut memory, &list);
        assert_eq!(rgb(&memory, 0, 0), expected);
    }
}

#[test]
fn sprite_decodes_psp_dxt1_blocks_from_texture_memory() {
    let mut memory = Memory::new();
    memory
        .load(TEXTURE, &[0xe4, 0xe4, 0xe4, 0xe4, 0, 0xf8, 0x1f, 0])
        .unwrap();
    sprite_data(&mut memory, 4, 4, 4, 4);
    let mut list = setup(3, 4, 4);
    list.extend(texture_commands(8, 2, 2, 4));
    list.extend(textured_sprite_command());
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(
        (0..4).map(|x| rgb(&memory, x, 0)).collect::<Vec<_>>(),
        [0x0000f8, 0xf80000, 0x5200a5, 0xa50052]
    );
}

#[test]
fn killzone_immediate_register_reset_finishes_without_a_fake_draw() {
    let mut memory = Memory::new();
    let commands: Vec<u32> = (0xf0..=0xf9).map(|op| command(op, 0)).collect();
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &commands);
    assert_eq!(ge.stats().commands, 12);
    assert_eq!(ge.stats().draw_calls, 0);
    assert_eq!(ge.stats().pixels, 0);
    assert_eq!(ge.command(0xf0), 0);
    assert_eq!(ge.command(0xf7), 0);
    let mut commands = setup(3, 4, 4);
    commands.extend([
        command(0x12, THROUGH_FLOAT),
        command(0xf0, 0x8010),
        command(0xf1, 0x8010),
        command(0xf6, 0x0000ff),
        command(0xf7, 0xff),
    ]);
    execute(&mut ge, &mut memory, &commands);
    assert_eq!(rgb(&memory, 1, 1), 0x0000ff);
    assert_eq!(ge.stats().draw_calls, 1);
}

#[test]
fn texture_matrix_uses_projective_q_without_uv_scale_or_offset() {
    let mut memory = Memory::new();
    memory
        .load(VERTICES, &vertex(0xffffffff, 0.0, 0.0, 0.0))
        .unwrap();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend(texture_commands(3, 1, 1, 2));
    list.extend([command(0xc0, 1), command(0x40, 0)]);
    for value in [0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.5, 0.5, 2.0] {
        list.push(float(0x41, value));
    }
    list.extend([command(0x12, (3 << 7) | (7 << 2)), command(0x04, 1)]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 4, 4), 0x00ff00);
}

#[test]
fn environment_coordinates_use_normals_even_when_lighting_is_disabled() {
    let mut memory = Memory::new();
    let mut data = lit_vertex(0xffffffff, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
    data.extend(lit_vertex(0xffffffff, [0.5, 0.0, 0.0], [0.0, 0.0, 1.0]));
    memory.load(VERTICES, &data).unwrap();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend(texture_commands(3, 1, 1, 2));
    list.extend([
        command(0xc0, 2),
        command(0xc1, 0x100),
        float(0x65, 1.0),
        float(0x68, -1.0),
        command(0x12, (3 << 7) | (3 << 5) | (7 << 2)),
        command(0x04, 1),
        command(0x51, 1),
        command(0x04, 1),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 4, 4), 0x00ff00);
    assert_eq!(rgb(&memory, 6, 4), 0xff0000);
}

#[test]
fn morphing_blends_bone_weights_as_well_as_attributes() {
    let mut memory = Memory::new();
    let mut data = Vec::new();
    for weight in [1.0f32, 0.0] {
        data.extend(weight.to_le_bytes());
        data.extend(vertex(0xffffffff, 0.0, 0.0, 0.0));
    }
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.push(command(0x2a, 0));
    for value in [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0] {
        list.push(float(0x2b, value));
    }
    list.extend([
        float(0x2c, 0.5),
        float(0x2d, 0.5),
        command(0x12, (1 << 18) | (3 << 9) | (3 << 7) | (7 << 2)),
        command(0x04, 1),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(rgb(&memory, 6, 4), 0xffffff);
}

#[test]
fn spot_light_uses_psp_direction_and_zero_attenuation_rejects_the_light() {
    let mut memory = Memory::new();
    let point = lit_vertex(0xffffffff, [0.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
    memory
        .load(VERTICES, &[point.as_slice(), point.as_slice()].concat())
        .unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x12, (3 << 7) | (3 << 5) | (7 << 2)),
        command(0x17, 1),
        command(0x18, 1),
        command(0x56, 0x0000ff),
        command(0x58, 255),
        command(0x5d, 255),
        command(0x5f, 0x200),
        float(0x65, 1.0),
        float(0x71, 1.0),
        float(0x7b, 1.0),
        float(0x87, 2.0),
        float(0x8b, 0.5),
        command(0x90, 0xffffff),
        command(0x04, 1),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(rgb(&memory, 4, 4), 0x0000ff);
    execute(&mut ge, &mut memory, &[float(0x7b, 0.0), command(0x04, 1)]);
    assert_eq!(rgb(&memory, 4, 4), 0);
}

fn immediate_position(list: &mut Vec<u32>, x: u32, y: u32) {
    list.extend([
        command(0xf0, 0x8000 + x * 16),
        command(0xf1, 0x8000 + y * 16),
    ]);
}

#[test]
fn immediate_triangle_continuations_use_first_vertex_flags_and_restore_state() {
    let mut memory = Memory::new();
    let mut list = setup(3, 8, 8);
    list.extend([command(0x12, THROUGH_FLOAT), float(0xf5, 1.0)]);
    immediate_position(&mut list, 0, 0);
    list.extend([
        command(0xf6, 0x0000ff),
        command(0xf7, 0x040000 | (3 << 8) | 255),
    ]);
    immediate_position(&mut list, 4, 0);
    list.extend([command(0xf6, 0x00ff00), command(0xf7, (7 << 8) | 255)]);
    immediate_position(&mut list, 0, 4);
    list.extend([command(0xf6, 0xff0000), command(0xf7, (7 << 8) | 255)]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(rgb(&memory, 0, 0), 0x1f1fbf);
    assert_eq!(ge.stats().draw_calls, 1);
    assert_eq!(ge.command(0x50), 0);
}

#[test]
fn immediate_sprite_uses_normalized_texture_coordinates() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    let mut list = setup(3, 4, 4);
    list.extend(texture_commands(3, 1, 1, 2));
    list.extend([
        command(0x1e, 0),
        command(0x12, THROUGH_FLOAT),
        float(0xf5, 1.0),
    ]);
    immediate_position(&mut list, 0, 0);
    list.extend([
        float(0xf3, 0.0),
        float(0xf4, 0.0),
        command(0xf6, 0xffffff),
        command(0xf7, 0x200000 | (6 << 8) | 255),
    ]);
    immediate_position(&mut list, 2, 2);
    list.extend([
        float(0xf3, 1.0),
        float(0xf4, 1.0),
        command(0xf7, (7 << 8) | 255),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(
        [
            rgb(&memory, 0, 0),
            rgb(&memory, 1, 0),
            rgb(&memory, 0, 1),
            rgb(&memory, 1, 1)
        ],
        [0x0000ff, 0x00ff00, 0xff0000, 0xffffff]
    );
    assert_eq!(ge.command(0x1e), 0);
}

#[test]
fn bounding_box_result_controls_bjump_without_issuing_a_draw() {
    for (center, visible) in [(-3.0, false), (0.0, true)] {
        let mut memory = Memory::new();
        let mut vertices = Vec::new();
        for z in [-0.25, 0.25] {
            for y in [-0.25, 0.25] {
                for x in [-0.25, 0.25] {
                    vertices.extend(vertex(0xffffffff, center + x, y, z));
                }
            }
        }
        memory.load(VERTICES, &vertices).unwrap();
        let mut list = setup(3, 8, 8);
        identity_transform(&mut list);
        list.extend([
            float(0x45, 2048.0),
            float(0x46, 2048.0),
            command(0x4c, 2044 * 16),
            command(0x4d, 2044 * 16),
            command(0x12, (3 << 7) | (7 << 2)),
            command(0x07, 8),
        ]);
        let branch = list.len();
        list.extend([command(0x09, 0), command(0x55, 0x123456)]);
        list[branch] = command(0x09, LIST + list.len() as u32 * 4);
        let mut ge = Ge::new();
        execute(&mut ge, &mut memory, &list);
        assert_eq!(ge.command(0x55), if visible { 0x123456 } else { 0 });
        assert_eq!(ge.stats().draw_calls, 0);
    }
}

#[test]
fn empty_bbox_resets_the_result_to_not_visible() {
    let mut memory = Memory::new();
    let mut ge = Ge::new();
    execute(
        &mut ge,
        &mut memory,
        &[
            command(0x10, 0x80000),
            command(0x07, 0),
            command(0x09, LIST + 16),
            command(0x55, 0x123456),
        ],
    );
    assert_eq!(ge.command(0x55), 0);
}

#[test]
fn thirty_two_bit_vertex_indices_ignore_their_upper_half() {
    let mut memory = Memory::new();
    words(
        &mut memory,
        TEXTURE,
        &[0xff0000ff, 0xff00ff00, 0xffff0000, 0xffffffff],
    );
    let mut data = textured_vertex(2, 2, 2, 2);
    data.extend(textured_vertex(0, 0, 0, 0));
    memory.load(VERTICES, &data).unwrap();
    words(&mut memory, VERTICES + 0x100, &[0xdead0001, 0xbeef0000]);
    let mut list = setup(3, 4, 4);
    list.extend(texture_commands(3, 1, 1, 2));
    list.extend([
        command(0x02, VERTICES + 0x100),
        command(0x12, (1 << 23) | (3 << 11) | (2 << 7) | (7 << 2) | 2),
        command(0x04, (6 << 16) | 2),
    ]);
    execute(&mut Ge::new(), &mut memory, &list);
    assert_eq!(
        [
            rgb(&memory, 0, 0),
            rgb(&memory, 1, 0),
            rgb(&memory, 0, 1),
            rgb(&memory, 1, 1)
        ],
        [0x0000ff, 0x00ff00, 0xff0000, 0xffffff]
    );
}

/// A whole 512x272 window - a clear, sprites, triangles and a depth-tested sprite over their depths -
/// worked out on four cores' bands writes byte for byte the framebuffer and the depth of the same
/// draws taken row by row on one core.
#[test]
fn row_bands_on_several_cores_draw_the_same_pixels() {
    let data: Vec<u8> = [
        (0u32, 0.0f32, 0.0f32, 65535.0f32),
        (0, 511.0, 271.0, 65535.0),
        (0xff0000ff, 0.0, 0.0, 100.0),
        (0xff0000ff, 255.0, 271.0, 100.0),
        (0xff00ff00, 0.0, 0.0, 50.0),
        (0xff00ff00, 127.0, 135.0, 50.0),
        (0xffff0000, 128.0, 0.0, 200.0),
        (0xffff0000, 255.0, 135.0, 200.0),
        (0xff00ffff, 256.0, 0.0, 100.0),
        (0xff00ffff, 511.0, 271.0, 100.0),
        (0xff00ffff, 256.0, 271.0, 100.0),
        (0xffffff00, 256.0, 0.0, 300.0),
        (0xffffff00, 511.0, 0.0, 300.0),
        (0xffffff00, 511.0, 271.0, 300.0),
        (0xffffffff, 128.0, 128.0, 150.0),
        (0xffffffff, 384.0, 271.0, 150.0),
    ]
    .into_iter()
    .flat_map(|(color, x, y, z)| vertex(color, x, y, z))
    .collect();
    // The depth lies over the framebuffer's rows in one run (the draws then go a row at a time, whatever the
    // cores), clear of it in the other (the bands).
    for depth_at in [0x1000u32, 0x10_0000] {
        let base = vec![
            command(0x9c, 0),
            command(0x9d, 512),
            command(0x9e, depth_at),
            command(0x9f, 512),
            command(0xd2, 3),
            command(0x15, 0),
            command(0x16, xy(511, 271)),
            command(0xd4, 0),
            command(0xd5, xy(511, 271)),
            command(0x12, THROUGH_FLOAT),
            command(0xe7, 0),
            command(0x10, (VERTICES >> 8) & 0x000f_0000),
            command(0x01, VERTICES),
        ];
        let mut clear = base.clone();
        clear.extend([command(0xd3, 0x701), command(0x04, (6 << 16) | 2)]);
        let mut shade = base;
        shade.extend([
            command(0xd3, 0),
            command(0x23, 1),
            command(0xde, 4),
            command(0x04, (6 << 16) | 8),
            command(0x02, (3 << 16) | 6),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut runs = Vec::new();
        for threads in [1, 4] {
            let mut memory = Memory::new();
            memory.load(VERTICES, &data).unwrap();
            let mut ge = Ge::new();
            ge.set_draw_threads(threads);
            execute(&mut ge, &mut memory, &clear);
            execute(&mut ge, &mut memory, &shade);
            runs.push(memory.read_copy(VRAM_BASE, 0x0020_0000).unwrap());
        }
        assert_eq!(runs[0], runs[1], "the bands draw what the rows draw");
    }
}

/// The next mipmap level's registers are unset in a game that blends between levels but has one: a plan
/// only ever reaches the levels up to the last, so the unset one beyond it does not keep a textured
/// triangle batch off the bands. A texture clear of the framebuffer and the depth takes the bands and
/// draws what one core draws; one lying over the depth the draw writes does not (a texel read from it sees
/// the draw's earlier depth writes, which only a pixel at a time orders).
#[test]
fn textured_triangles_take_the_bands_unless_the_texture_lies_over_what_they_write() {
    let corners = [(0i16, 0i16, 0u16, 0u16), (511, 0, 63, 0), (0, 271, 0, 63), (511, 271, 63, 63)];
    let mut data = Vec::new();
    for index in [0, 1, 2, 1, 3, 2] {
        let (x, y, u, v) = corners[index];
        data.extend(textured_vertex(u, v, x, y));
    }
    let texels: Vec<u8> = (0..64u32 * 64)
        .flat_map(|i| (0xff00_0000 | (i.wrapping_mul(2_654_435_761) >> 8)).to_le_bytes())
        .collect();
    // (the texture's offset in VRAM, whether the bands draw it)
    for (offset, banded) in [(0x18_0000u32, true), (0x10_1000, false)] {
        let mut runs = Vec::new();
        for threads in [1, 4] {
            let mut memory = Memory::new();
            memory.load(VERTICES, &data).unwrap();
            memory.load(VRAM_BASE + offset, &texels).unwrap();
            let mut ge = Ge::new();
            ge.set_draw_threads(threads);
            let address = VRAM_BASE + offset;
            let list = vec![
                command(0x9c, 0),
                command(0x9d, 512),
                command(0x9e, 0x10_0000),
                command(0x9f, 512),
                command(0xd2, 3),
                command(0x15, 0),
                command(0x16, xy(511, 271)),
                command(0xd4, 0),
                command(0xd5, xy(511, 271)),
                command(0x10, (VERTICES >> 8) & 0x000f_0000),
                command(0x01, VERTICES),
                command(0x1e, 1),
                command(0xa0, address),
                command(0xa8, ((address >> 8) & 0xf0000) | 64),
                command(0xb8, 6 | (6 << 8)),
                command(0xc3, 3),
                command(0xc9, 0x103),
                command(0xc7, 0x101),
                // Bilinear, blending between mipmap levels, no mipmaps in use: one level.
                command(0xc6, 0x103),
                command(0x12, (1 << 23) | (2 << 7) | (7 << 2) | 2),
                command(0xd3, 0),
                command(0x23, 1),
                command(0xde, 1),
                command(0xe7, 0),
                command(0x04, (3 << 16) | 6),
            ];
            execute(&mut ge, &mut memory, &list);
            let stats = ge.stats();
            let expected = u64::from(banded && threads > 1);
            assert_eq!(stats.banded_draws, expected, "texture at {offset:#x}, {threads} cores");
            runs.push(memory.read_copy(VRAM_BASE, 0x0020_0000).unwrap());
        }
        assert_eq!(runs[0], runs[1], "texture at {offset:#x}: the bands draw what the pixels draw");
        assert!(runs[0][..0x88000].iter().any(|&byte| byte != 0), "something was drawn");
    }
}

/// A stencil test, with and without a depth test, over a rectangle drawn as a sprite (its rows worked
/// out whole) leaves the framebuffer's stencil, color and the depth exactly as the same rectangle drawn
/// as two triangles (a pixel at a time) does, for every stencil function and a few operations.
#[test]
fn stencil_tests_over_a_sprites_rows_match_the_pixel_by_pixel_draw() {
    const COLOR: u32 = 0x8040_2010;
    let corners = [(8.0f32, 2.0f32), (56.0, 2.0), (8.0, 14.0), (56.0, 14.0)];
    let mut sprite: Vec<u8> = vertex(COLOR, corners[0].0, corners[0].1, 150.0);
    sprite.extend(vertex(COLOR, corners[3].0, corners[3].1, 150.0));
    let mut triangles: Vec<u8> = Vec::new();
    for index in [0, 1, 2, 1, 3, 2] {
        triangles.extend(vertex(COLOR, corners[index].0, corners[index].1, 150.0));
    }
    let combinations = [
        // (function, reference, mask, operations: fail | zfail << 8 | zpass << 16, depth test)
        (0u32, 0x40u32, 0xffu32, 0x0000_0000u32, false),
        (1, 0x40, 0xff, 0x0002_0000, false),
        (2, 0x80, 0xf0, 0x0001_0200, true),
        (3, 0x33, 0xff, 0x0003_0201, true),
        (4, 0x7f, 0xff, 0x0004_0302, false),
        (5, 0x20, 0x0f, 0x0005_0403, true),
        (6, 0x55, 0xff, 0x0002_0504, true),
        (7, 0x10, 0xff, 0x0003_0005, false),
    ];
    for (function, reference, mask, operations, depth_test) in combinations {
        let mut runs = Vec::new();
        for (data, primitive) in [(&sprite, (6u32 << 16) | 2), (&triangles, (3 << 16) | 6)] {
            let mut memory = Memory::new();
            memory.load(VERTICES, data).unwrap();
            // A pattern in the stencil (alpha) and the depth, so every outcome happens somewhere.
            let mut frame = Vec::new();
            let mut depth = Vec::new();
            for y in 0..16u32 {
                for x in 0..64u32 {
                    let alpha = (x * 5 + y * 11) & 0xff;
                    frame.extend((0x0010_2030u32 | (alpha << 24)).to_le_bytes());
                    depth.extend((((x * 37 + y * 101) % 300) as u16).to_le_bytes());
                }
            }
            memory.load(VRAM_BASE, &frame).unwrap();
            memory.load(VRAM_BASE + 0x1000, &depth).unwrap();
            let mut list = setup(3, 64, 16);
            list.extend([
                command(0x12, THROUGH_FLOAT),
                command(0xd3, 0),
                command(0x23, u32::from(depth_test)),
                command(0xde, 4),
                command(0xe7, 0),
                command(0x24, 1),
                command(0xdc, function | (reference << 8) | (mask << 16)),
                command(0xdd, operations),
                command(0x04, primitive),
            ]);
            execute(&mut Ge::new(), &mut memory, &list);
            runs.push((
                memory.read_copy(VRAM_BASE, 0x1000).unwrap(),
                memory.read_copy(VRAM_BASE + 0x1000, 0x800).unwrap(),
            ));
        }
        assert_eq!(runs[0], runs[1], "function {function}, operations {operations:#x}, depth {depth_test}");
    }
}

/// The same under a whole 512x272 window's bands: triangles with a stencil test and a depth test worked
/// out on four cores' bands write the framebuffer and the depth a one-core pixel-at-a-time draw does.
#[test]
fn stencil_tests_over_banded_triangles_match_the_pixel_by_pixel_draw() {
    const COLOR: u32 = 0x80c0_8040;
    let corners = [(0.0f32, 0.0f32), (511.0, 0.0), (0.0, 271.0), (511.0, 271.0)];
    let mut data: Vec<u8> = Vec::new();
    for index in [0, 1, 2, 1, 3, 2] {
        data.extend(vertex(COLOR, corners[index].0, corners[index].1, 150.0));
    }
    let mut runs = Vec::new();
    for threads in [1, 4] {
        let mut memory = Memory::new();
        memory.load(VERTICES, &data).unwrap();
        let mut frame = Vec::new();
        for y in 0..272u32 {
            for x in 0..512u32 {
                frame.extend((0x0010_2030u32 | (((x * 5 + y * 11) & 0xff) << 24)).to_le_bytes());
            }
        }
        memory.load(VRAM_BASE, &frame).unwrap();
        // The depth buffer apart from the framebuffer, holding a pattern around the triangles' depth.
        let mut depth = Vec::new();
        for y in 0..272u32 {
            for x in 0..512u32 {
                depth.extend((((x * 37 + y * 101) % 300) as u16).to_le_bytes());
            }
        }
        memory.load(VRAM_BASE + 0x10_0000, &depth).unwrap();
        let mut ge = Ge::new();
        ge.set_draw_threads(threads);
        let list = vec![
            command(0x9c, 0),
            command(0x9d, 512),
            command(0x9e, 0x10_0000),
            command(0x9f, 512),
            command(0xd2, 3),
            command(0x15, 0),
            command(0x16, xy(511, 271)),
            command(0xd4, 0),
            command(0xd5, xy(511, 271)),
            command(0x12, THROUGH_FLOAT),
            command(0xe7, 0),
            command(0x10, (VERTICES >> 8) & 0x000f_0000),
            command(0x01, VERTICES),
            command(0xd3, 0),
            command(0x23, 1),
            command(0xde, 4),
            command(0x24, 1),
            command(0xdc, 3 | (0x33 << 8) | (0xff << 16)),
            command(0xdd, 0x0003_0201),
            command(0x04, (3 << 16) | 6),
        ];
        execute(&mut ge, &mut memory, &list);
        runs.push(memory.read_copy(VRAM_BASE, 0x0020_0000).unwrap());
    }
    assert_eq!(runs[0], runs[1], "the bands draw what the pixels draw, stencil included");
}

type OfferedClear = (psp::ge::Surface, [i32; 4], [u8; 4], u32, u16);

/// The GPU renderer the tests attach: it records every draw it was offered and, like a
/// perfect one, hands back the colour and depth of the last draw covering each pixel -
/// and, like the board's, its buffer's alpha and depth bytes: a textured sprite writes
/// neither, so those keep what the last clear left there.
#[derive(Clone, Default)]
struct Recorder {
    /// Every clear ever offered, for the test to read after the run.
    offered: std::sync::Arc<std::sync::Mutex<Vec<OfferedClear>>>,
    /// Every textured sprite ever offered, same purpose.
    sprites: std::sync::Arc<std::sync::Mutex<Vec<psp::ge::SpriteDraw>>>,
    /// The draws offered since the last `take`, newest last.
    held: std::sync::Arc<std::sync::Mutex<Vec<Held>>>,
}

enum Held {
    Clear {
        rect: [i32; 4],
        color: [u8; 4],
        channels: u32,
        depth: u16,
    },
    Sprite(psp::ge::SpriteDraw),
}

impl Held {
    fn covers(&self, x: i32, y: i32) -> bool {
        let rect = match self {
            Held::Clear { rect, .. } => *rect,
            Held::Sprite(draw) => draw.rect,
        };
        x >= rect[0] && x < rect[2] && y >= rect[1] && y < rect[3]
    }

    /// The colour the renderer's buffer holds at a pixel it covers: a sprite's is the
    /// GE's own integer arithmetic, replayed on the texel the draw's indices point at.
    fn color(&self, x: i32, y: i32) -> [u8; 4] {
        match self {
            Held::Clear { color, .. } => *color,
            Held::Sprite(draw) => sprite_pixel(draw, x, y),
        }
    }
}

/// `Texture::combine` and `back`'s fast path, as the rows do them: the texel of the
/// draw's own column and row, the combine register's function over the vertex colour,
/// and the blend over the destination the device handed over with the draw.
fn sprite_pixel(draw: &psp::ge::SpriteDraw, x: i32, y: i32) -> [u8; 4] {
    let [left, top, right, _] = draw.rect;
    let column = usize::from(draw.columns[(x - left) as usize]);
    let row = usize::from(draw.rows[(y - top) as usize]);
    let at = (row * usize::from(draw.texture.width) + column) * 4;
    let t = &draw.texture.rgba[at..at + 4];
    let f = draw.color;
    let texel_alpha = u32::from(t[3]);
    let mode = draw.combine;
    let function = mode & 7;
    let alpha_bit = mode & 0x100 != 0;
    let mut color = [0u8; 4];
    for channel in 0..3 {
        let (f, t) = (u32::from(f[channel]), u32::from(t[channel]));
        let mut value = match function {
            0 => f * t / 255,
            1 if alpha_bit => (f * (255 - texel_alpha) + t * texel_alpha) / 255,
            1 | 3 => t,
            2 => (f * (255 - t) + u32::from(draw.constant[channel]) * t) / 255,
            _ => (f + t).min(255),
        } as u8;
        if mode & 0x1_0000 != 0 {
            value = value.saturating_mul(2);
        }
        color[channel] = value;
    }
    let a = if !alpha_bit {
        u32::from(f[3])
    } else {
        match function {
            1 => u32::from(f[3]),
            3 => u32::from(t[3]),
            _ => u32::from(f[3]) * u32::from(t[3]) / 255,
        }
    };
    if let Some(blend) = &draw.blend {
        let width = (right - left) as usize;
        let at = ((y - top) as usize * width + (x - left) as usize) * 4;
        let dest = &blend.dest[at..at + 4];
        for channel in 0..3 {
            let factor = if blend.fixed {
                u32::from(blend.fixed_rgb[channel])
            } else {
                255 - a
            };
            let source = u32::from(color[channel]) * a / 255;
            let previous = u32::from(dest[channel]) * factor / 255;
            color[channel] = (source + previous).min(255) as u8;
        }
    }
    color[3] = a as u8;
    color
}

impl Recorder {
    fn clear(&mut self, surface: psp::ge::Surface, rect: [i32; 4], color: [u8; 4], channels: u32, depth: u16) {
        self.offered.lock().unwrap().push((surface, rect, color, channels, depth));
        self.held.lock().unwrap().push(Held::Clear { rect, color, channels, depth });
    }
}

impl psp::ge::Renderer for Recorder {
    fn clear(&mut self, surface: psp::ge::Surface, rect: [i32; 4], color: [u8; 4], channels: u32, depth: u16) {
        Recorder::clear(self, surface, rect, color, channels, depth);
    }

    fn sprite(&mut self, _surface: psp::ge::Surface, draw: &psp::ge::SpriteDraw) {
        self.sprites.lock().unwrap().push(draw.clone());
        self.held.lock().unwrap().push(Held::Sprite(draw.clone()));
    }

    fn take(&mut self, _surface: psp::ge::Surface, rect: [i32; 4], pixels: &mut [u8], mut depth: Option<&mut [u16]>) {
        let width = (rect[2] - rect[0]) as usize;
        let held = self.held.lock().unwrap();
        for y in rect[1]..rect[3] {
            for x in rect[0]..rect[2] {
                let index = (y - rect[1]) as usize * width + (x - rect[0]) as usize;
                let drawn = held.iter().rev().find(|held| held.covers(x, y));
                // A pixel no draw covers keeps a sentinel: the write-back must never
                // reach one, and if it did the parity with the software run notices.
                let mut color = drawn.map(|held| held.color(x, y)).unwrap_or([0xaa; 4]);
                // The buffer's alpha is the last clear's, newest one wins: a textured
                // sprite writes no alpha at all, its mask says so, like the board's.
                color[3] = held
                    .iter()
                    .rev()
                    .find(|held| matches!(held, Held::Clear { .. }) && held.covers(x, y))
                    .map_or(0xaa, |held| match held {
                        Held::Clear { color, .. } => color[3],
                        Held::Sprite(_) => 0,
                    });
                pixels[index * 4..index * 4 + 4].copy_from_slice(&color);
                if let Some(depths) = depth.as_deref_mut() {
                    let stored = held
                        .iter()
                        .rev()
                        .find(|held| match held {
                            Held::Clear { channels, .. } => *channels & 0x400 != 0 && held.covers(x, y),
                            Held::Sprite(_) => false,
                        })
                        .map_or(0xaaaa, |held| match held {
                            Held::Clear { depth, .. } => *depth,
                            Held::Sprite(_) => 0,
                        });
                    depths[index] = stored;
                }
            }
        }
        drop(held);
        self.held.lock().unwrap().clear();
    }
}

/// Fills VRAM with a pattern whose alpha varies, so a clear that keeps a channel has a
/// previous of its own to keep.
fn prefill(memory: &mut Memory) {
    let pattern: Vec<u8> = (0..0x0020_0000u32).map(|byte| (byte * 31 + 7) as u8).collect();
    memory.load(VRAM_BASE, &pattern).unwrap();
}

fn vram(memory: &Memory) -> Vec<u8> {
    memory.read_copy(VRAM_BASE, 0x0020_0000).unwrap()
}

/// The first few bytes where two VRAM dumps differ, as (offset, gpu, software).
fn diffs(gpu: &[u8], software: &[u8]) -> Vec<(usize, u8, u8)> {
    gpu.iter()
        .zip(software)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .take(8)
        .map(|(offset, (a, b))| (offset, *a, *b))
        .collect()
}

#[test]
fn gpu_clear_sprites_write_what_the_software_rasterizer_writes() {
    for channels in [0x701u32, 0x501, 0x301, 0x201, 0x401] {
        let mut data = vertex16(0xab563412, 0, 0, 1234);
        data.extend(vertex16(0xab563412, 8, 8, 4321));

        let mut software = Memory::new();
        prefill(&mut software);
        software.load(VERTICES, &data).unwrap();
        let mut list = setup(3, 8, 8);
        list.extend([
            command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
            command(0xd3, channels),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut ge = Ge::new();
        execute(&mut ge, &mut software, &list);
        let pixels = ge.stats().pixels;

        let mut gpu = Memory::new();
        prefill(&mut gpu);
        gpu.load(VERTICES, &data).unwrap();
        let mut ge = Ge::new();
        let recorder = Recorder::default();
        ge.set_renderer(Some(Box::new(recorder.clone())));
        execute(&mut ge, &mut gpu, &list);

        let (dumped, written) = (vram(&gpu), vram(&software));
        assert!(diffs(&dumped, &written).is_empty(), "channels {channels:#x}: {:?}", diffs(&dumped, &written));
        assert_eq!(ge.stats().pixels, pixels);
        let offered = recorder.offered.lock().unwrap();
        assert_eq!(offered.len(), 1, "channels {channels:#x}");
        let (surface, rect, color, taken, depth) = &offered[0];
        assert_eq!(*rect, [0, 0, 8, 8]);
        assert_eq!(*color, [0x12, 0x34, 0x56, 0xab]);
        assert_eq!(*taken, channels);
        assert_eq!(*depth, 4321);
        assert_eq!(surface.stride, 256);
        assert_eq!(surface.depth_stride, 128);
    }
}

#[test]
fn gpu_batches_surfaces_and_leftover_draws_keep_parity() {
    let mut data = vertex16(0x11223344, 0, 0, 100);
    data.extend(vertex16(0x11223344, 4, 4, 200));
    data.extend(vertex16(0x55667788, 10, 10, 300));
    data.extend(vertex16(0x55667788, 15, 16, 400));
    data.extend(vertex16(0x99aabbcc, 2, 2, 500));
    data.extend(vertex16(0x99aabbcc, 8, 9, 600));
    data.extend(vertex16(0x0f1e2d3c, 5, 5, 700));
    data.extend(vertex16(0x0f1e2d3c, 7, 7, 800));
    let mut list = setup(3, 16, 16);
    list.extend([
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
        command(0xd3, 0x701),
        command(0x04, (6 << 16) | 4),
        command(0x9c, 0x2000),
        command(0x04, (6 << 16) | 2),
        command(0xd3, 0),
        command(0x04, (6 << 16) | 2),
    ]);

    let mut software = Memory::new();
    prefill(&mut software);
    software.load(VERTICES, &data).unwrap();
    let mut ge = Ge::new();
    execute(&mut ge, &mut software, &list);
    let pixels = ge.stats().pixels;

    let mut gpu = Memory::new();
    prefill(&mut gpu);
    gpu.load(VERTICES, &data).unwrap();
    let mut ge = Ge::new();
    let recorder = Recorder::default();
    ge.set_renderer(Some(Box::new(recorder.clone())));
    execute(&mut ge, &mut gpu, &list);

    // Two sprites of the first batch (the flush merges the gap between them), one on
    // the moved surface, and nothing of the plain draw the rows keep.
    let (dumped, written) = (vram(&gpu), vram(&software));
    assert!(diffs(&dumped, &written).is_empty(), "{:?}", diffs(&dumped, &written));
    assert_eq!(ge.stats().pixels, pixels);
    let offered = recorder.offered.lock().unwrap();
    assert_eq!(offered.len(), 3);
    assert_eq!(offered[0].1, [0, 0, 4, 4]);
    assert_eq!(offered[1].1, [10, 10, 15, 16]);
    assert_eq!(offered[2].0.frame, VRAM_BASE + 0x2000);
}

#[test]
fn gpu_renderer_leaves_the_rows_what_it_cannot_take() {
    // A clear whose rows spill over the stride: the renderer's buffer has no such
    // layout, so the software rasterizer draws the batch and the renderer sees none.
    let mut data = vertex16(0xab563412, 0, 0, 1234);
    data.extend(vertex16(0xab563412, 16, 16, 0));
    let mut list = setup(3, 16, 16);
    list.extend([
        command(0x9d, 8),
        command(0x12, (1 << 23) | (2 << 7) | (7 << 2)),
        command(0xd3, 0x701),
        command(0x04, (6 << 16) | 2),
    ]);

    let mut software = Memory::new();
    prefill(&mut software);
    software.load(VERTICES, &data).unwrap();
    let mut ge = Ge::new();
    execute(&mut ge, &mut software, &list);

    let mut gpu = Memory::new();
    prefill(&mut gpu);
    gpu.load(VERTICES, &data).unwrap();
    let mut ge = Ge::new();
    let recorder = Recorder::default();
    ge.set_renderer(Some(Box::new(recorder.clone())));
    execute(&mut ge, &mut gpu, &list);

    assert_eq!(vram(&gpu), vram(&software));
    assert!(recorder.offered.lock().unwrap().is_empty());
}

/// A sprite vertex in the textured through format: uv in raw texels, the draw's color,
/// the screen position and depth, as the 2D passes write them.
fn textured_vertex_at(color: u32, u: u16, v: u16, x: i16, y: i16, z: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(u.to_le_bytes());
    bytes.extend(v.to_le_bytes());
    bytes.extend(vertex16(color, x, y, z));
    bytes
}

/// The `0x12` format of the vertex above: through, sprite, 8888 colors, raw texel uv.
const TEXTURED_SPRITE: u32 = (1 << 23) | (2 << 7) | (7 << 2) | 2;

/// Loads the CLUT whole from `PALETTE`: this many 8888 colors.
fn clut_commands(colors: u32) -> Vec<u32> {
    vec![
        command(0xb0, PALETTE),
        command(0xb1, (PALETTE >> 8) & 0xf0000),
        command(0xc5, 0xff03),
        command(0xc4, colors / 8),
    ]
}

fn le_bytes(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// A palette whose every channel moves with the index.
fn palette(colors: u32) -> Vec<u32> {
    (0..colors)
        .map(|index| {
            let byte = |salt: u32, mul: u32| (index * mul + salt * 37) % 256;
            byte(1, 53) | (byte(2, 11) << 8) | (byte(3, 97) << 16) | (byte(4, 31) << 24)
        })
        .collect()
}

/// A `size` by `size` 8888 texture whose texels move in all four channels.
fn texture_rgba8(size: u32) -> Vec<u8> {
    (0..size)
        .flat_map(|y| {
            (0..size).map(move |x| [(x * 61 + 7) as u8, (y * 37 + 11) as u8, (x * y * 53 + 3) as u8, (x * 17 + y * 9 + 40) as u8])
        })
        .flatten()
        .collect()
}

/// The textured sprite batches the GPU shader draws are the pixels the rows would write,
/// byte for byte: every case is one corner of the sampling or the blending, run twice
/// over the same prefilled memory - once by the rows, once through the recorder.
#[test]
fn gpu_textured_sprites_draw_what_the_software_rasterizer_writes() {
    let texture2 = TEXTURE + 0x8000;
    let small = texture_rgba8(4);
    let big = texture_rgba8(8);
    // A swizzled CLUT4 8x8: rows of 16 bytes within blocks of 8 rows, the even column
    // in the byte's low nibble.
    let mut clut4_swizzled = vec![0u8; 128];
    for y in 0..8u32 {
        for x in 0..8u32 {
            let index = (x * 3 + y * 5) & 15;
            clut4_swizzled[(y * 16 + x / 2) as usize] |= (index << ((x & 1) * 4)) as u8;
        }
    }
    let clut8: Vec<u8> = (0..8u32)
        .flat_map(|y| (0..8u32).map(move |x| (x * 29 + y * 7) as u8))
        .collect();

    // A scene: name, what to store before the run, the vertices, the command list.
    type Scene = (&'static str, Vec<(u32, Vec<u8>)>, Vec<u8>, Vec<u32>);
    let mut cases: Vec<Scene> = Vec::new();

    // A magnified CLUT4 sprite, swizzled, modulating a colored vertex, uv clamped.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(4, 3, 3, 8));
        list.extend([command(0xc2, 1), command(0xc9, 0)]);
        list.extend(clut_commands(16));
        list.extend([command(0x12, TEXTURED_SPRITE), command(0x04, (6 << 16) | 2)]);
        let mut vertices = textured_vertex_at(0x40ff_c090, 0, 0, 0, 0, 0);
        vertices.extend(textured_vertex_at(0x40ff_c090, 8, 8, 12, 12, 0));
        cases.push((
            "clut4 swizzled modulate",
            vec![(TEXTURE, clut4_swizzled.clone()), (PALETTE, le_bytes(&palette(16)))],
            vertices,
            list,
        ));
    }
    // A CLUT8 sprite whose uv run past the texture: the repeat wrap masks every column.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(5, 3, 3, 8));
        list.extend([command(0xc7, 0)]);
        list.extend(clut_commands(256));
        list.extend([command(0x12, TEXTURED_SPRITE), command(0x04, (6 << 16) | 2)]);
        let mut vertices = textured_vertex_at(0xffff_ffff, 0, 0, 0, 0, 0);
        vertices.extend(textured_vertex_at(0xffff_ffff, 11, 11, 11, 11, 0));
        cases.push((
            "clut8 repeat replace",
            vec![(TEXTURE, clut8.clone()), (PALETTE, le_bytes(&palette(256)))],
            vertices,
            list,
        ));
    }
    // A DECAL sprite blending its own texel alpha over the prefilled pattern: the
    // destination read from memory, the source alpha's fast path (the windows FF paints).
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(3, 2, 2, 4));
        list.extend([
            command(0xc9, 0x101),
            command(0x21, 1),
            command(0xdf, 0x32),
            command(0x12, TEXTURED_SPRITE),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut vertices = textured_vertex_at(0xff80_4020, 0, 0, 2, 2, 0);
        vertices.extend(textured_vertex_at(0xff80_4020, 4, 4, 8, 8, 0));
        cases.push(("decal src-alpha blend", vec![(TEXTURE, small.clone())], vertices, list));
    }
    // The same blend with the fixed color at the destination.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(3, 2, 2, 4));
        list.extend([
            command(0xc9, 0x101),
            command(0x21, 1),
            command(0xdf, 0xa2),
            command(0xe7, 0x0030_5060),
            command(0x12, TEXTURED_SPRITE),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut vertices = textured_vertex_at(0xff80_4020, 0, 0, 1, 1, 0);
        vertices.extend(textured_vertex_at(0xff80_4020, 4, 4, 7, 7, 0));
        cases.push(("blend to the fixed color", vec![(TEXTURE, small.clone())], vertices, list));
    }
    // A sprite drawn backwards: its uv decrease with the columns.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(3, 2, 2, 4));
        list.extend([command(0xc9, 0x103), command(0x12, TEXTURED_SPRITE), command(0x04, (6 << 16) | 2)]);
        let mut vertices = textured_vertex_at(0xffff_ffff, 4, 4, 8, 8, 0);
        vertices.extend(textured_vertex_at(0xffff_ffff, 0, 0, 0, 0, 0));
        cases.push(("flipped sprite, reversed uv", vec![(TEXTURE, small.clone())], vertices, list));
    }
    // A sprite whose lod bias asks for the mipmap's second level.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(3, 3, 3, 8));
        list.extend([
            command(0xa1, texture2),
            command(0xa9, ((texture2 >> 8) & 0xf0000) | 4),
            command(0xb9, 2 | (2 << 8)),
            command(0xc2, 1 << 16),
            command(0xc6, 4),
            command(0xc8, 16 << 16),
            command(0xc9, 0x103),
            command(0x12, TEXTURED_SPRITE),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut vertices = textured_vertex_at(0xffff_ffff, 0, 0, 0, 0, 0);
        vertices.extend(textured_vertex_at(0xffff_ffff, 8, 8, 8, 8, 0));
        cases.push(("mip level one by bias", vec![(TEXTURE, big.clone()), (texture2, small.clone())], vertices, list));
    }
    // Two sprites in one batch whose second blends over the first: its destination is
    // the pixels the renderer still held, flushed back before the read.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(3, 2, 2, 4));
        list.extend([
            command(0xc9, 0x103),
            command(0x12, TEXTURED_SPRITE),
            command(0x04, (6 << 16) | 2),
            command(0x21, 1),
            command(0xdf, 0x32),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut vertices = textured_vertex_at(0xffff_ffff, 0, 0, 0, 0, 0);
        vertices.extend(textured_vertex_at(0xffff_ffff, 4, 4, 8, 8, 0));
        vertices.extend(textured_vertex_at(0xffc0_8040, 0, 0, 4, 4, 0));
        vertices.extend(textured_vertex_at(0xffc0_8040, 4, 4, 12, 12, 0));
        cases.push(("blend over the sprite before it", vec![(TEXTURE, small.clone())], vertices, list));
    }
    // The combine's BLEND function: vertex and texel mixed by the constant color.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(3, 2, 2, 4));
        list.extend([
            command(0xc9, 0x102),
            command(0xca, 0x0080_40c0),
            command(0x12, TEXTURED_SPRITE),
            command(0x04, (6 << 16) | 2),
        ]);
        let mut vertices = textured_vertex_at(0xff20_4080, 0, 0, 0, 0, 0);
        vertices.extend(textured_vertex_at(0xff20_4080, 4, 4, 6, 6, 0));
        cases.push(("combine blend by constant", vec![(TEXTURE, small.clone())], vertices, list));
    }
    // The doubled combine.
    {
        let mut list = setup(3, 16, 16);
        list.extend(texture_commands(3, 2, 2, 4));
        list.extend([command(0xc9, 0x0001_0103), command(0x12, TEXTURED_SPRITE), command(0x04, (6 << 16) | 2)]);
        let mut vertices = textured_vertex_at(0xffff_ffff, 0, 0, 0, 0, 0);
        vertices.extend(textured_vertex_at(0xffff_ffff, 4, 4, 8, 8, 0));
        cases.push(("doubled replace", vec![(TEXTURE, small.clone())], vertices, list));
    }

    for (name, stores, vertices, list) in &cases {
        let build = |memory: &mut Memory| {
            prefill(memory);
            memory.load(VERTICES, vertices).unwrap();
            for (at, bytes) in stores {
                memory.load(*at, bytes).unwrap();
            }
        };
        let mut software = Memory::new();
        build(&mut software);
        let mut ge = Ge::new();
        execute(&mut ge, &mut software, list);
        let pixels = ge.stats().pixels;

        let mut gpu = Memory::new();
        build(&mut gpu);
        let mut ge = Ge::new();
        let recorder = Recorder::default();
        ge.set_renderer(Some(Box::new(recorder.clone())));
        execute(&mut ge, &mut gpu, list);
        assert!(!recorder.sprites.lock().unwrap().is_empty(), "{name}: the renderer was offered nothing");
        assert_eq!(ge.stats().pixels, pixels, "{name}: the counted pixels");
        let (dumped, written) = (vram(&gpu), vram(&software));
        assert!(diffs(&dumped, &written).is_empty(), "{name}: {:?}", diffs(&dumped, &written));
    }
}

/// A decoded texture lives as long as the bytes and registers it was decoded from: the
/// batch that redraws untouched bytes holds the very image out of the cache, and the
/// batch whose bytes the CPU rewrote holds a new one - with the pixels the rows write.
#[test]
fn gpu_texture_cache_redecodes_what_the_cpu_rewrote() {
    let mut list = setup(3, 16, 16);
    list.extend(texture_commands(3, 2, 2, 4));
    list.extend([
        command(0xc9, 0x101),
        command(0x21, 1),
        command(0xdf, 0x32),
        command(0x12, TEXTURED_SPRITE),
        command(0x04, (6 << 16) | 2),
    ]);
    let mut vertices = textured_vertex_at(0xffff_ffff, 0, 0, 0, 0, 0);
    vertices.extend(textured_vertex_at(0xffff_ffff, 4, 4, 8, 8, 0));
    let original = texture_rgba8(4);
    let rewritten = original.iter().map(|byte| !byte).collect::<Vec<u8>>();

    let mut software = Memory::new();
    prefill(&mut software);
    software.load(VERTICES, &vertices).unwrap();
    software.load(TEXTURE, &original).unwrap();
    let mut reference = Ge::new();
    execute(&mut reference, &mut software, &list);
    execute(&mut reference, &mut software, &list);
    software.load(TEXTURE, &rewritten).unwrap();
    execute(&mut reference, &mut software, &list);

    let mut gpu = Memory::new();
    prefill(&mut gpu);
    gpu.load(VERTICES, &vertices).unwrap();
    gpu.load(TEXTURE, &original).unwrap();
    let mut ge = Ge::new();
    let recorder = Recorder::default();
    ge.set_renderer(Some(Box::new(recorder.clone())));
    execute(&mut ge, &mut gpu, &list);
    execute(&mut ge, &mut gpu, &list);
    gpu.load(TEXTURE, &rewritten).unwrap();
    execute(&mut ge, &mut gpu, &list);

    let sprites = recorder.sprites.lock().unwrap();
    assert_eq!(sprites.len(), 3, "every batch went to the renderer");
    assert!(
        std::sync::Arc::ptr_eq(&sprites[0].texture, &sprites[1].texture),
        "the untouched texture came back as the same image"
    );
    assert!(
        !std::sync::Arc::ptr_eq(&sprites[1].texture, &sprites[2].texture),
        "the rewritten texture decoded to a new one"
    );
    drop(sprites);
    let (dumped, written) = (vram(&gpu), vram(&software));
    assert!(diffs(&dumped, &written).is_empty(), "rewritten texture: {:?}", diffs(&dumped, &written));
}

/// A texture that lives in VRAM draws only after the renderer's held-back pixels went
/// back to memory: the batch whose clear still waits in the renderer decodes its texels
/// from memory as the rows would find it, and the pixels say so byte for byte.
#[test]
fn gpu_texture_decodes_after_the_held_pixels_go_back() {
    // The texture's rows sit past the frame's (16 rows of 64 pixels end at 0x1000), so
    // nothing of it overlaps what the clear paints - yet the flush before the decode is
    // the one order both paths must keep.
    let texture_at = VRAM_BASE + 0x1_0000;
    let mut list = setup(3, 16, 16);
    list.extend(texture_commands(5, 3, 3, 8));
    list.extend(clut_commands(256));
    list.extend([
        command(0xa0, texture_at),
        command(0xa8, ((texture_at >> 8) & 0xf0000) | 8),
        command(0xc9, 0x103),
        // Draw call one: a clear sprite with its depth bit - it writes the very rows the
        // texture reads, and the renderer holds its pixels back.
        command(0xd3, 0x501),
        command(0x12, TEXTURED_SPRITE),
        command(0x04, (6 << 16) | 2),
        // Draw call two: the sprite whose texture is VRAM, decoded after the flush.
        command(0xd3, 0),
        command(0x04, (6 << 16) | 2),
    ]);
    let mut vertices = textured_vertex_at(0xabcd_ef01, 0, 0, 0, 0, 4321);
    vertices.extend(textured_vertex_at(0xabcd_ef01, 4, 4, 16, 16, 4321));
    vertices.extend(textured_vertex_at(0xffff_ffff, 0, 0, 0, 0, 0));
    vertices.extend(textured_vertex_at(0xffff_ffff, 8, 8, 8, 8, 0));

    let mut software = Memory::new();
    prefill(&mut software);
    software.load(VERTICES, &vertices).unwrap();
    software.load(PALETTE, &le_bytes(&palette(256))).unwrap();
    software.load(VRAM_BASE + 0x1_0000, &texture_rgba8(8)).unwrap();
    execute(&mut Ge::new(), &mut software, &list);

    let mut gpu = Memory::new();
    prefill(&mut gpu);
    gpu.load(VERTICES, &vertices).unwrap();
    gpu.load(PALETTE, &le_bytes(&palette(256))).unwrap();
    gpu.load(VRAM_BASE + 0x1_0000, &texture_rgba8(8)).unwrap();
    let mut ge = Ge::new();
    let recorder = Recorder::default();
    ge.set_renderer(Some(Box::new(recorder.clone())));
    execute(&mut ge, &mut gpu, &list);

    let sprites = recorder.sprites.lock().unwrap();
    assert_eq!(sprites.len(), 1, "the textured draw went to the renderer");
    // The decoded texels are the texture's own bytes through the palette, come through
    // the flush: proof the decode read memory as the rows find it.
    let colors = palette(256);
    let bytes = texture_rgba8(8);
    for (texel, chunk) in sprites[0].texture.rgba.chunks_exact(4).enumerate() {
        assert_eq!(chunk, &colors[usize::from(bytes[texel])].to_le_bytes(), "texel {texel}");
    }
    let (dumped, written) = (vram(&gpu), vram(&software));
    assert!(diffs(&dumped, &written).is_empty(), "held pixels before decode: {:?}", diffs(&dumped, &written));
}

/// Every state the textured handoff must leave to the rows: the recorder sees nothing,
/// and the pixels stay what the rows made them.
#[test]
fn gpu_textured_handoff_refuses_the_states_it_cannot_draw() {
    for (name, format, extra) in [
        ("linear filter", 3, vec![command(0xc6, 0x101)]),
        ("alpha test", 3, vec![command(0x22, 1), command(0xdb, 0x7f00_0000)]),
        ("color test", 3, vec![command(0x27, 1), command(0xd8, 0), command(0xd9, 0)]),
        ("depth test", 3, vec![command(0x23, 1), command(0xdc, 7 | (0xffff << 8))]),
        ("stencil", 3, vec![command(0x24, 1), command(0xdd, 0x001f_1f1f)]),
        ("logic op", 3, vec![command(0x28, 1), command(0xe6, 3)]),
        ("write mask", 3, vec![command(0xe8, 0xff)]),
        ("general blend", 3, vec![command(0x21, 1), command(0xdf, 0x00_03_02)]),
        ("dithered 16-bit frame", 0, vec![]),
    ] {
        let mut list = setup(format, 16, 16);
        list.extend(texture_commands(3, 2, 2, 4));
        list.extend([
            command(0xc9, 0x101),
            command(0x21, 1),
            command(0xdf, 0x32),
        ]);
        list.extend(extra);
        list.extend([command(0x12, TEXTURED_SPRITE), command(0x04, (6 << 16) | 2)]);
        let mut vertices = textured_vertex_at(0xff80_4020, 0, 0, 0, 0, 0);
        vertices.extend(textured_vertex_at(0xff80_4020, 4, 4, 8, 8, 0));

        let mut software = Memory::new();
        prefill(&mut software);
        software.load(VERTICES, &vertices).unwrap();
        software.load(TEXTURE, &texture_rgba8(4)).unwrap();
        execute(&mut Ge::new(), &mut software, &list);

        let mut gpu = Memory::new();
        prefill(&mut gpu);
        gpu.load(VERTICES, &vertices).unwrap();
        gpu.load(TEXTURE, &texture_rgba8(4)).unwrap();
        let mut ge = Ge::new();
        let recorder = Recorder::default();
        ge.set_renderer(Some(Box::new(recorder.clone())));
        execute(&mut ge, &mut gpu, &list);

        assert!(recorder.sprites.lock().unwrap().is_empty(), "{name}: a sprite was offered anyway");
        let (dumped, written) = (vram(&gpu), vram(&software));
        assert!(diffs(&dumped, &written).is_empty(), "{name}: {:?}", diffs(&dumped, &written));
    }
}

#[test]
fn transformed_lines_clip_near_depth_before_shading() {
    // The projected line runs from x=2 to x=6. Its midpoint lies on z=-w.
    for (clip, gouraud, midpoint, last) in [
        (1, 0, 0xff0000, 0),
        (1, 1, 0x7f007f, 0),
        (0, 1, 0x7f007f, 0xff0000),
    ] {
        let mut memory = Memory::new();
        let mut data = vertex(0xff0000ff, -0.5, 0., 0.);
        data.extend(vertex(0xffff0000, 0.5, 0., -2.));
        memory.load(VERTICES, &data).unwrap();
        let mut list = setup(3, 8, 8);
        identity_transform(&mut list);
        list.extend([
            command(0x1c, clip),
            command(0x50, gouraud),
            command(0x12, (3 << 7) | (7 << 2)),
            command(0x04, (1 << 16) | 2),
        ]);
        execute(&mut Ge::new(), &mut memory, &list);
        // Flat shading always uses the original last vertex, even if it is outside.
        assert_eq!(
            rgb(&memory, 2, 4),
            if gouraud == 1 { 0xff } else { 0xff0000 }
        );
        assert_eq!(rgb(&memory, 4, 4), midpoint);
        assert_eq!(rgb(&memory, 6, 4), last);
    }
}

#[test]
fn a_line_strip_crossing_the_eye_clips_homogeneously_only_with_depth_clip() {
    for clip in [0, 1] {
        let mut memory = Memory::new();
        let data: Vec<u8> = [(-1., -1.), (0., 1.), (1., -1.)]
            .into_iter()
            .flat_map(|(x, z)| vertex(0xff00ff00, x, 0., z))
            .collect();
        memory.load(VERTICES, &data).unwrap();
        let mut list = setup(3, 8, 8);
        identity_transform(&mut list);
        // Clip Z = -0.5, W = input Z. At W=0.5 the two intersections
        // project to x=2 and x=6. The outside endpoints cannot be projected.
        list.extend([
            command(0x3e, 10),
            float(0x3f, 0.),
            float(0x3f, 1.),
            command(0x3e, 14),
            float(0x3f, -0.5),
            float(0x3f, 0.),
            command(0x1c, clip),
            command(0x12, (3 << 7) | (7 << 2)),
            command(0x04, (2 << 16) | 3),
        ]);
        let mut ge = Ge::new();
        execute(&mut ge, &mut memory, &list);
        assert_eq!(ge.stats().primitives, 2);
        for x in 0..8 {
            let visible = clip == 1 && (2..=6).contains(&x);
            assert_eq!(rgb(&memory, x, 4), if visible { 0x00ff00 } else { 0 });
        }
    }
}

#[test]
fn rejected_3d_lines_still_advance_to_the_next_draw() {
    let mut memory = Memory::new();
    let mut data = Vec::new();
    for axis in 0..3 {
        for value in [-2., 2.] {
            for t in [-0.5, 0.5] {
                let mut p = [0.; 3];
                p[axis] = value;
                p[(axis + 1) % 3] = t;
                data.extend(vertex(0xffff0000, p[0], p[1], p[2]));
            }
        }
    }
    data.extend(vertex(0xffff0000, f32::NAN, 0., 0.));
    data.extend(vertex(0xffff0000, 0., 0., 0.));
    data.extend(vertex(0xff00ff00, 0., 0., 0.));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    // Keep x/y=±2 in the scissor so culling cannot be hidden by bounds checks.
    list.extend([
        float(0x42, 1.),
        float(0x43, 1.),
        command(0x1c, 1),
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x04, (1 << 16) | 14),
        command(0x04, 1),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(ge.stats().draw_calls, 2);
    assert_eq!(ge.stats().primitives, 8);
    assert_eq!(ge.stats().pixels, 1);
    assert_eq!(rgb(&memory, 4, 4), 0x00ff00);
}

#[test]
fn bezier_wireframe_clips_crossing_edges_and_drops_the_outside_edge() {
    let mut memory = Memory::new();
    let mut data = patch_plane(0xff0000ff, false);
    for row in 0..4 {
        let z = (row * 4 + 3) * 16 + 12;
        data[z..z + 4].copy_from_slice(&(-2f32).to_le_bytes());
    }
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0x1c, 1),
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x36, 0x0101),
        command(0x37, 1),
        command(0x05, 0x0404),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(ge.stats().primitives, 3);
    assert_eq!(rgb(&memory, 0, 4), 0xff);
    assert_eq!(rgb(&memory, 4, 4), 0xff);
    assert_eq!(rgb(&memory, 5, 3), 0);
}

#[test]
fn lines_crossing_opposite_sides_use_the_screen_scissor() {
    let mut memory = Memory::new();
    let mut data = vertex(0xff0000ff, -2., 0., 0.);
    data.extend(vertex(0xff0000ff, 2., 0., 0.));
    // Both endpoints of the next line are in screen space, outside the
    // homogeneous cube. Through mode must bypass the common-plane test.
    data.extend(vertex(0xff00ff00, 1., 5., 100.));
    data.extend(vertex(0xff00ff00, 7., 5., 100.));
    memory.load(VERTICES, &data).unwrap();
    let mut list = setup(3, 8, 8);
    identity_transform(&mut list);
    list.extend([
        command(0xd4, xy(2, 0)),
        command(0xd5, xy(5, 7)),
        command(0x1c, 1),
        command(0x12, (3 << 7) | (7 << 2)),
        command(0x04, (1 << 16) | 2),
        command(0x12, THROUGH_FLOAT),
        command(0x04, (1 << 16) | 2),
    ]);
    let mut ge = Ge::new();
    execute(&mut ge, &mut memory, &list);
    assert_eq!(ge.stats().pixels, 8);
    for x in 0..8 {
        let visible = (2..=5).contains(&x);
        assert_eq!(rgb(&memory, x, 4), if visible { 0xff } else { 0 });
        assert_eq!(rgb(&memory, x, 5), if visible { 0xff00 } else { 0 });
    }
}
