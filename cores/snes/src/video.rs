//! The PPU drawing on threads of their own, as the PlayStation's GPU and the
//! N64's RDP do. The machine keeps its PPU and applies every write, read,
//! counter latch and frame event to it as before, and sends the same calls,
//! in order, to a copy on each drawing thread: each copy changes exactly as
//! the machine's would have, and draws its share of the lines (every other
//! one, with two) into the machine's canvas. Every copy advances its raster
//! latches. STAT77's sprite flags accumulate independently, so the flags
//! of all copies together are those of drawing every line.
//! The machine leaves the canvas alone until it waits for the drawing
//! (`sync`): before it makes the frame's picture, before STAT77 is read,
//! and before it is copied or saved.

use crate::ppu::{MAX_HEIGHT, MAX_WIDTH, Ppu};
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Condvar, Mutex};

/// A call on the PPU, for the drawing threads' copies.
#[derive(Clone, Copy)]
pub(crate) enum Op {
    Write(u8, u8),
    DisplayChange(u16),
    Read(u8, u16, u16, bool),
    Latch(u16, u16),
    /// A line, drawn into the canvas at this address.
    Line(u16, usize),
    BeginVblank,
    EndVblank,
    BeginFrame,
}

enum Message {
    /// The same calls for every copy, read by all.
    Ops(Arc<Vec<Op>>),
    Replace(Box<Ppu>),
}

struct Shared {
    ppu: Mutex<Ppu>,
    /// Messages handled so far.
    done: Mutex<u64>,
    drawn: Condvar,
}

/// Lines gathered before the calls are sent.
const LINES: u32 = 16;
/// Calls gathered before they are sent without a line, as in a DMA to VRAM
/// during vertical blank, for the copies to apply meanwhile.
const CALLS: usize = 512;

/// One drawing thread.
struct Worker {
    sender: Option<SyncSender<Message>>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
    sent: Cell<u64>,
}

impl Worker {
    /// The thread that draws lines `index`, `index + count`, ... (`row % count == index`).
    fn start(ppu: &Ppu, index: usize, count: usize) -> Option<Worker> {
        let shared = Arc::new(Shared { ppu: Mutex::new(ppu.drawing_copy()), done: Mutex::new(0), drawn: Condvar::new() });
        let (sender, receiver) = sync_channel(64);
        let thread = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name(format!("snes-ppu{index}"))
                .spawn(move || draw(receiver, &shared, index, count))
                .ok()?
        };
        Some(Worker { sender: Some(sender), shared, thread: Some(thread), sent: Cell::new(0) })
    }

    fn send(&self, message: Message) {
        if let Some(sender) = &self.sender {
            sender.send(message).expect("the PPU's drawing thread stopped");
            self.sent.set(self.sent.get() + 1);
        }
    }

    fn wait(&self) {
        let mut done = self.shared.done.lock().unwrap();
        while *done < self.sent.get() {
            done = self.shared.drawn.wait(done).unwrap();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.sender = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(crate) struct Video {
    workers: Vec<Worker>,
    /// The calls gathered for all the copies.
    batch: RefCell<Vec<Op>>,
    lines: Cell<u32>,
}

impl Video {
    /// `count` drawing threads whose copies start as `ppu` is.
    pub(crate) fn start(ppu: &Ppu, count: usize) -> Option<Video> {
        let workers = (0..count).map(|n| Worker::start(ppu, n, count)).collect::<Option<Vec<_>>>()?;
        (!workers.is_empty()).then(|| Video { workers, batch: RefCell::new(Vec::new()), lines: Cell::new(0) })
    }

    pub(crate) fn push(&self, op: Op) {
        let mut batch = self.batch.borrow_mut();
        batch.push(op);
        if batch.len() >= CALLS {
            drop(batch);
            self.flush();
        }
    }

    /// A line for one of the copies to draw into `canvas` (the machine's).
    pub(crate) fn line(&self, row: usize, canvas: *mut u16) {
        self.push(Op::Line(row as u16, canvas as usize));
        self.lines.set(self.lines.get() + 1);
        if self.lines.get() >= LINES {
            self.flush();
        }
    }

    fn flush(&self) {
        let ops = std::mem::take(&mut *self.batch.borrow_mut());
        if !ops.is_empty() {
            let ops = Arc::new(ops);
            for worker in &self.workers {
                worker.send(Message::Ops(ops.clone()));
            }
        }
        self.lines.set(0);
    }

    /// Waits until everything sent is drawn: the canvas and the copies'
    /// state are then the machine's to read.
    pub(crate) fn sync(&self) {
        self.flush();
        for worker in &self.workers {
            worker.wait();
        }
    }

    /// STAT77's sprite flags as the drawing so far left them.
    pub(crate) fn sprite_flags(&self) -> u8 {
        self.sync();
        self.workers.iter().fold(0, |flags, worker| flags | worker.shared.ppu.lock().unwrap().sprite_flags())
    }

    /// The copies become `ppu` (a state was loaded).
    pub(crate) fn replace(&self, ppu: &Ppu) {
        self.flush();
        for worker in &self.workers {
            worker.send(Message::Replace(Box::new(ppu.drawing_copy())));
        }
    }
}

fn draw(receiver: Receiver<Message>, shared: &Shared, index: usize, count: usize) {
    while let Ok(message) = receiver.recv() {
        {
            let mut ppu = shared.ppu.lock().unwrap();
            match message {
                Message::Ops(ops) => {
                    for &op in ops.iter() {
                        match op {
                            Op::Write(reg, value) => ppu.write(reg, value),
                            Op::DisplayChange(h) => ppu.display_change(h),
                            Op::Read(reg, h, v, pal) => {
                                ppu.read(reg, h, v, pal);
                            }
                            Op::Latch(h, v) => ppu.latch_counters(h, v),
                            Op::Line(row, canvas) if usize::from(row) % count == index => {
                                let row = usize::from(row);
                                if let Some(target) = ppu.line_target(row) {
                                    assert!(target < MAX_HEIGHT);
                                    // Safety: a row of the machine's canvas, which it
                                    // neither touches nor frees until it has waited for
                                    // this line to be drawn; no other line draws there.
                                    let output = unsafe {
                                        std::slice::from_raw_parts_mut((canvas as *mut u16).add(target * MAX_WIDTH), MAX_WIDTH)
                                    };
                                    ppu.render_line_to(row, output);
                                }
                            }
                            // Another copy's line.
                            Op::Line(row, _) => ppu.note_line(usize::from(row)),
                            Op::BeginVblank => ppu.begin_vblank(),
                            Op::EndVblank => ppu.vblank = false,
                            Op::BeginFrame => ppu.begin_frame(),
                        }
                    }
                }
                Message::Replace(new) => *ppu = *new,
            }
        }
        *shared.done.lock().unwrap() += 1;
        shared.drawn.notify_all();
    }
}

/// The machine's drawing threads, if it has them: copies of the machine
/// draw on its own thread (a copy starts without them).
#[derive(Default)]
pub(crate) struct VideoSlot(pub Option<Video>);

impl Clone for VideoSlot {
    fn clone(&self) -> VideoSlot {
        VideoSlot(None)
    }
}
