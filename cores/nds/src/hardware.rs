//! Shared DS address space. A BusView applies one CPU's WRAM/TCM permissions.

use crate::audio::Apu;
use crate::cart::Cart;
use crate::cpu::{Bus, Cpu};
use crate::devices::{Ipc, Maths, Spi, Timer};
use crate::gpu3d::{Frame, Geometry};
use crate::raster3d;
use crate::rtc::Rtc;
use crate::video::{self, Video};
use savestate::state;

#[derive(Clone, Copy, Default)]
pub struct Dma {
    source: u32,
    destination: u32,
    remaining: u32,
    pub pending: bool,
}
state!(Dma {
    source,
    destination,
    remaining,
    pending
});

#[derive(Clone)]
pub struct Ports {
    pub io: Vec<u8>,
    pub ie: u32,
    pub requested: u32,
    pub ime: bool,
    pub timers: [Timer; 4],
    pub dma: [Dma; 4],
    pub halt_requested: bool,
}
state!(Ports {
    io,
    ie,
    requested,
    ime,
    timers,
    dma,
    halt_requested
});
impl Ports {
    fn new() -> Self {
        Self {
            io: vec![0; 0x2000],
            ie: 0,
            requested: 0,
            ime: false,
            timers: [Timer::default(); 4],
            dma: [Dma::default(); 4],
            halt_requested: false,
        }
    }
    pub fn word(&self, offset: usize) -> u32 {
        u32::from_le_bytes(self.io[offset..offset + 4].try_into().unwrap())
    }
    pub fn half(&self, offset: usize) -> u16 {
        u16::from_le_bytes(self.io[offset..offset + 2].try_into().unwrap())
    }
}

/// Pages the dynarec watches: main RAM 1024, ITCM 8, shared WRAM 8, ARM7 WRAM 16, and one for the
/// BIOS, which nothing writes.
const CODE_PAGES: usize = 1057;

/// `Hardware::code_write` for callers that hold the fields apart.
#[inline]
fn code_written(pages: &mut [u8], versions: &mut [u32], fast: (&mut FastSlot, &mut FastSlot), chain: &mut Chain, page: usize) {
    if pages[page] != 0 {
        pages[page] = 0;
        versions[page] = versions[page].wrapping_add(1);
        chain.stamp = chain.stamp.wrapping_add(1);
        for slot in [fast.0, fast.1] {
            if let Some(fast) = &mut slot.0 {
                fast.main_page(page, true);
            }
        }
    }
}

/// Pages of the ARM9's address space the recompiler's fast paths cover: everything below the
/// I/O registers, 4 KiB each.
const FAST_PAGES: usize = 0x4000;

/// The ARM9's page tables for the recompiler's loads and stores: for each page the host address
/// of its memory, or 0 for one a helper has to handle. A page of main RAM with translated code
/// in it has 0 for writes, so the write that invalidates the code takes the slow way once.
#[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
pub struct FastPages {
    pub read: Vec<usize>,
    pub write: Vec<usize>,
    tcm: Tcm,
    main: usize,
    /// The ARM7's own WRAM, which its table maps for writes (the ARM9's table has no use for it).
    private7: usize,
}

impl FastPages {
    /// Opens or closes page `page` of main RAM (a `code_pages` index; the others do not apply)
    /// for writes, in each of its mirrors no TCM covers. (A window that covers part of a page
    /// covers its first byte, as windows start on a page.)
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    fn main_page(&mut self, page: usize, open: bool) {
        if self.private7 != 0 && (1040..1056).contains(&page) {
            // The ARM7's WRAM: 64 KiB, mirrored through 0x0380_0000-0x03ff_ffff.
            let host = self.private7.wrapping_add((page - 1040) << 12);
            for mirror in 0..128 {
                self.write[(0x0380_0000usize >> 12) + mirror * 16 + (page - 1040)] = if open { host } else { 0 };
            }
        }
        if page >= 1024 {
            return;
        }
        let host = self.main.wrapping_add(page << 12);
        for mirror in 0..4 {
            let address = 0x0200_0000 + mirror * 0x40_0000 + ((page as u32) << 12);
            if self.tcm.dtcm_index(address, true).is_none() && self.tcm.itcm_index(address, true).is_none() {
                self.write[address as usize >> 12] = if open { host } else { 0 };
            }
        }
    }
}

/// A machine's tables point into its own memory: a copy starts without any.
#[derive(Default)]
pub struct FastSlot(Option<Box<FastPages>>);

impl Clone for FastSlot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

/// Byte writes caught by the write watch.
#[derive(Clone)]
pub struct Watch {
    pub range: std::ops::Range<u32>,
    pub log: Vec<(u8, u32, u32, u8)>,
}

/// Access counts keyed by (core, address, write).
pub type IoTrace = std::collections::BTreeMap<(u8, u32, bool), u64>;

/// What translated blocks that run one after another share with the scheduler (see `jit`): the
/// cycles they may spend before the scheduler must see the machine again, which entries of the
/// block tables are known good, and the clock for the accesses they make. Read and written by
/// generated code at fixed offsets, so it comes first in `Hardware`.
#[repr(C)]
#[derive(Clone, Default)]
pub struct Chain {
    /// The chain goes on while the cycles it has spent are fewer than this; anything the
    /// scheduler must handle (an I/O access, a change of the status register) sets it to 0.
    pub deadline: u32,
    /// An entry whose `chain` is another value is looked at by Rust again before it runs from a
    /// chain: a watched page was written, or what lives at an address changed.
    pub stamp: u32,
    /// The cycles the chain had spent when the running block started, and the clock's scale.
    pub spent: u32,
    pub shift: u32,
    /// The clock when the chain started.
    pub base: u64,
    /// Whether a block of the chain may have written memory.
    pub stored: u32,
}

#[repr(C)]
#[derive(Clone)]
pub struct Hardware {
    pub chain: Chain,
    /// Raised by every access to the I/O registers and the inter-processor queues, which the
    /// scheduler must see before the translated code goes on.
    pub io_touch: u32,
    pub cart: Cart,
    pub video: Video,
    pub apu: Apu,
    pub main: Vec<u8>,
    pub shared: Vec<u8>,
    pub private7: Vec<u8>,
    pub itcm: Vec<u8>,
    pub dtcm: Vec<u8>,
    pub ports: [Ports; 2],
    pub ipc: Ipc,
    pub spi: Spi,
    pub maths: Maths,
    pub rtc: Rtc,
    pub wramcnt: u8,
    pub exmemcnt: u16,
    pub buttons: u16,
    pub now: u64,
    timer_phase: u64,
    pub geometry_commands: u64,
    pub gpu: Geometry,
    /// The swapped polygons being drawn, and whether they still need drawing.
    pub frame3d: Frame,
    pub frame3d_dirty: bool,
    target3d: raster3d::Target,
    /// Draws the 3D frames on a thread of their own, when the host can start one.
    worker3d: raster3d::Worker,
    /// Draws a frame's 2D lines on a thread of their own while nothing they show changes.
    lines2d: video::LineWorker,
    /// Lines of this frame whose turn to be drawn has come.
    pub lines_due: usize,
    /// Polygons swapped at vblank while the line thread still had the 3D rows: they become
    /// `frame3d` when the lines come back, at the end of the frame.
    swapped3d: Option<Frame>,
    /// Whether 2D lines and 3D frames may be drawn on threads of their own.
    pub threads: bool,
    /// The frame the line thread has captures the picture into VRAM: reads and writes of VRAM
    /// wait for it, since what they see depends on the lines drawn so far.
    capture2d: bool,
    /// Time up to which timers, the RTC and the GX FIFO have been advanced.
    serviced: u64,
    /// Earliest time a timer overflow or a GX FIFO event needs `advance`.
    pub next_service: u64,
    /// Whether a channel of each core is pending or timed by the card.
    pub dma_hot: [bool; 2],
    /// Bus accesses that were more than a read of plain RAM (every write, I/O, anything past the
    /// RAM fast path), counted for loops that look idle: one that made none changed nothing.
    pub impure: u64,
    /// The dynarec's translated code sits in these 4 KiB pages of RAM (main, ITCM, shared and
    /// ARM7 WRAM, in that order); a write into one stops watching it and raises its entry in
    /// `code_versions`, so blocks from that page check their source before they run again.
    pub code_pages: Vec<u8>,
    pub code_versions: Vec<u32>,
    /// What the recompiler's fast paths read and write through, once it has started: the ARM9's
    /// tables and the ARM7's.
    fast: FastSlot,
    fast7: FastSlot,
    /// Raised when what lives at an address changes (the TCMs move, WRAM is split anew, a state
    /// is loaded): every block checks its source and the pages it sits in.
    pub code_epoch: u32,
    bios7: Vec<u8>,
    bios9: Vec<u8>,
    /// Debug aid: counts accesses nothing models (key: core, address, write).
    /// Not part of the machine state.
    pub io_trace: Option<Box<IoTrace>>,
    /// Debug aid: logs byte writes into an address range with the writer's PC.
    pub watch: Option<Box<Watch>>,
    /// Address of the instruction each CPU is executing, for the watch.
    pub pc: [u32; 2],
}
state!(Hardware {
    cart,
    video,
    apu,
    main,
    shared,
    private7,
    itcm,
    dtcm,
    ports,
    ipc,
    spi,
    maths,
    rtc,
    wramcnt,
    exmemcnt,
    buttons,
    now,
    timer_phase,
    geometry_commands,
    gpu,
    frame3d,
    frame3d_dirty
});

#[derive(Clone, Copy)]
pub struct Tcm {
    pub control: u32,
    pub dtcm: u32,
    pub itcm: u32,
}
impl Tcm {
    pub fn from_cpu(cpu: &Cpu) -> Self {
        Self {
            control: cpu.cp15_control,
            dtcm: cpu.dtcm_control,
            itcm: cpu.itcm_control,
        }
    }
    pub fn dtcm_base(self) -> u32 {
        self.dtcm & 0xffff_f000
    }
    #[inline]
    fn dtcm_index(self, address: u32, write: bool) -> Option<usize> {
        if self.control & (1 << 16) == 0 || (!write && self.control & (1 << 17) != 0) {
            return None;
        }
        let pages = 1u32 << ((self.dtcm >> 1) & 31);
        (address.wrapping_sub(self.dtcm_base()) >> 9 < pages).then_some(address as usize & 0x3fff)
    }
    #[inline]
    fn itcm_index(self, address: u32, write: bool) -> Option<usize> {
        if self.control & (1 << 18) == 0 || (!write && self.control & (1 << 19) != 0) {
            return None;
        }
        let pages = 1u32 << ((self.itcm >> 1) & 31);
        (address >> 9 < pages).then_some(address as usize & 0x7fff)
    }
}

#[repr(C)]
pub struct BusView<'a> {
    pub hw: &'a mut Hardware,
    pub core: usize,
    pub tcm: Tcm,
}

fn put_byte16(word: &mut u16, address: u32, value: u8) {
    let shift = (address & 1) * 8;
    *word = (*word & !(0xff << shift)) | (u16::from(value) << shift);
}
fn put_byte32(word: &mut u32, address: u32, value: u8) {
    let shift = (address & 3) * 8;
    *word = (*word & !(0xff << shift)) | (u32::from(value) << shift);
}
fn lane(word: u32, address: u32) -> u8 {
    (word >> ((address & 3) * 8)) as u8
}
fn half_lane(word: u16, address: u32) -> u8 {
    (word >> ((address & 1) * 8)) as u8
}

impl Hardware {
    pub fn new(cart: Cart) -> Self {
        let bios = |size: usize| {
            let mut out = vec![0; size];
            // An original IRQ trampoline. Game code handles IF and the BIOS
            // check word; ARM9's handler may be Thumb.
            for (address, opcode) in [
                (0x18, 0xea00_0038u32), // b 0x100
                (0x100, 0xe92d_500f),   // stmdb sp!,{r0-r3,r12,lr}
                (0x104, 0xe59f_0014),   // ldr r0,[pc,#0x14] -> 0x120
                (0x108, 0xe590_c000),   // ldr r12,[r0]
                (0x10c, 0xe28f_e000),   // add lr,pc,#0 -> 0x114
                (0x110, 0xe12f_ff1c),   // bx r12
                (0x114, 0xe8bd_500f),   // ldmia sp!,{r0-r3,r12,lr}
                (0x118, 0xe25e_f004),   // subs pc,lr,#4
            ] {
                out[address..address + 4].copy_from_slice(&opcode.to_le_bytes());
            }
            out
        };
        let mut hw = Self {
            cart,
            video: Video::new(),
            apu: Apu::new(),
            main: vec![0; 0x400000],
            shared: vec![0; 0x8000],
            private7: vec![0; 0x10000],
            itcm: vec![0; 0x8000],
            dtcm: vec![0; 0x4000],
            ports: [Ports::new(), Ports::new()],
            ipc: Ipc::default(),
            spi: Spi::new(),
            maths: Maths::default(),
            rtc: Rtc::new(),
            wramcnt: 3,
            exmemcnt: 0x6000,
            buttons: 0,
            now: 0,
            timer_phase: 0,
            geometry_commands: 0,
            gpu: Geometry::new(),
            frame3d: Frame::default(),
            frame3d_dirty: false,
            target3d: raster3d::Target::new(),
            worker3d: raster3d::Worker::default(),
            lines2d: video::LineWorker::default(),
            lines_due: 0,
            swapped3d: None,
            threads: true,
            capture2d: false,
            serviced: 0,
            next_service: 0,
            dma_hot: [false; 2],
            impure: 0,
            code_pages: vec![0; CODE_PAGES],
            code_versions: vec![0; CODE_PAGES],
            fast: FastSlot::default(),
            code_epoch: 0,
            fast7: FastSlot::default(),
            chain: Chain::default(),
            io_touch: 0,
            bios7: bios(0x4000),
            bios9: bios(0x1000),
            io_trace: None,
            watch: None,
            pc: [0; 2],
        };
        hw.ports[0].io[0x300] = 1;
        hw.ports[1].io[0x300] = 1;
        hw.video.powcnt = 0x820f;
        hw
    }
    pub fn sample_audio(&mut self) {
        let Self {
            apu,
            main,
            shared,
            private7,
            video,
            wramcnt,
            code_pages,
            code_versions,
            fast,
            fast7,
            chain,
            ..
        } = self;
        apu.sample(|address, write| match write {
            // Sound capture writes main RAM; translated code there must notice.
            Some(value) => {
                if (0x0200_0000..=0x02ff_ffff).contains(&address) {
                    let i = address as usize & 0x3fffff;
                    main[i] = value;
                    code_written(code_pages, code_versions, (fast, fast7), chain, i >> 12);
                }
                0
            }
            None => match address {
                0x0200_0000..=0x02ff_ffff => main[address as usize & 0x3fffff],
                0x0300_0000..=0x037f_ffff => match *wramcnt {
                    0 => private7[address as usize & 0xffff],
                    1 => shared[address as usize & 0x3fff],
                    2 => shared[(address as usize & 0x3fff) + 0x4000],
                    _ => shared[address as usize & 0x7fff],
                },
                0x0380_0000..=0x03ff_ffff => private7[address as usize & 0xffff],
                0x0600_0000..=0x06ff_ffff => video.read_vram(false, address),
                _ => 0,
            },
        });
    }
    pub fn refresh_ipc(&mut self) {
        for core in 0..2 {
            self.ports[core].requested |= self.ipc.irqs(core);
        }
    }
    /// Vblank: polygons frozen by SWAP_BUFFERS become the frame to draw (once the frame drawn
    /// now is back from the 3D threads, which may wait until the line thread is done).
    pub fn vblank_3d(&mut self) {
        if let Some(frame) = self.gpu.take_pending() {
            self.swapped3d = Some(frame);
        }
        if !self.lines2d.busy() {
            self.next_frame3d();
        }
    }
    fn next_frame3d(&mut self) {
        self.finish_3d();
        if let Some(frame) = self.swapped3d.take() {
            let drawn = std::mem::replace(&mut self.frame3d, frame);
            self.gpu.recycle(drawn.polygons.0);
            self.frame3d_dirty = true;
        }
    }
    /// Draws the current 3D frame into the video layer when engine A shows it.
    pub fn render_3d(&mut self) {
        self.finish_3d();
        let display = u32::from_le_bytes(self.video.regs[..4].try_into().unwrap());
        if !self.frame3d_dirty || display & 8 == 0 {
            return;
        }
        self.frame3d_dirty = false;
        let regs = raster3d::Registers::read(&self.video.regs, &self.ports[0].io);
        let textured = regs.control & 1 != 0
            && self.frame3d.polygons.0.iter().any(|p| p.tex_param >> 26 & 7 != 0);
        if !self.threads || !self.worker3d.available() {
            let mut layer = std::mem::take(&mut self.video.layer3d);
            let memory = self.video.texture_memory(textured);
            self.target3d.render(&self.frame3d, &regs, &memory, &mut layer);
            self.video.layer3d = layer;
            return;
        }
        // The thread draws from what the frame's inputs are now, as drawing here would: the
        // polygons go with it until vblank and the texture memory is copied (the CPUs may
        // write VRAM while it draws), where it changed since the last frame.
        let mut job = self.worker3d.spare.take().unwrap_or_default();
        if textured || regs.control & (1 << 14) != 0 {
            self.video.copy_texture_memory(&mut job, textured);
        }
        job.regs = regs;
        job.frame = std::mem::take(&mut self.frame3d);
        self.worker3d.start(job);
    }
    /// At line 0: the line thread draws this frame's 2D lines from a copy of the video state,
    /// unless display capture (which writes VRAM as lines are drawn) is on. Whether it does.
    pub fn start_2d(&mut self) -> bool {
        if !self.threads || !self.lines2d.available() {
            return false;
        }
        let mut lines = self.lines2d.spare.take().unwrap_or_else(|| Box::new(video::Lines::new()));
        let rows3d = self.worker3d.lend();
        // (A 3D frame is on its way only if one was handed to the 3D thread.)
        let coming = rows3d.as_ref().is_some_and(raster3d::Rows::drawing);
        self.video.copy_into(&mut lines.video, coming);
        lines.rows3d = rows3d;
        self.lines2d.start(lines);
        self.capture2d = self.video.capturing();
        self.lines2d.busy()
    }
    /// Whether the line thread has this frame's lines.
    pub fn drawing_2d(&self) -> bool {
        self.lines2d.busy()
    }
    /// The lines whose turn has come are taken from the line thread, which stops; the rest of
    /// the frame is drawn here.
    pub fn sync_2d(&mut self) {
        if !self.lines2d.busy() {
            return;
        }
        let due = self.lines_due.min(video::HEIGHT);
        let taken = match self.lines2d.finish(due) {
            // A capture the thread ran ahead of the lines due has written VRAM: those lines'
            // captures are not what they would have been, so none of it is taken.
            Some(lines) if due < video::HEIGHT && Video::captured(&lines.video) => {
                let mut lines = lines;
                if let Some(rows) = lines.rows3d.take() {
                    self.worker3d.take_back(rows);
                }
                std::mem::swap(&mut self.video.layer3d, &mut lines.video.layer3d);
                self.lines2d.spare = Some(lines);
                false
            }
            Some(mut lines) => {
                self.video.take_lines(&mut lines.video, due);
                if let Some(rows) = lines.rows3d.take() {
                    self.worker3d.take_back(rows);
                }
                self.lines2d.spare = Some(lines);
                true
            }
            None => false,
        };
        if !taken {
            // Nothing they show has changed yet, so the lines due are drawn here.
            for line in 0..due {
                self.wait_3d(line);
                self.video.render_line(line);
            }
        }
        // At the end of the frame the 3D frame comes back too, swapped or not.
        if self.lines_due >= video::HEIGHT {
            self.next_frame3d();
        }
    }
    /// Before anything the 2D lines show is written: lines whose turn has not come must see it,
    /// so they are drawn here from now on. (Once every line is due the thread draws the rest
    /// from its own copy, which the write does not reach.)
    #[inline]
    pub fn before_video_write(&mut self) {
        if self.lines2d.busy() && self.lines_due < video::HEIGHT {
            self.sync_2d();
        }
    }
    /// The same for what display capture's results come back through: the bank layout and the
    /// power control, and a read of the capture control, whose enable bit the thread's finished
    /// capture clears when it is taken. While the thread captures, they wait for it.
    #[inline]
    pub fn before_capture_write(&mut self) {
        if self.lines2d.busy() && (self.lines_due < video::HEIGHT || self.capture2d) {
            self.sync_2d();
        }
    }
    /// The same for a write to VRAM: the bank display capture writes to is the thread's until
    /// it is taken back, any other is not touched by that.
    #[inline]
    pub fn before_vram_write(&mut self, arm9: bool, address: u32) {
        if self.lines2d.busy()
            && (self.lines_due < video::HEIGHT || self.capture2d && self.video.captures_into(arm9, address))
        {
            self.sync_2d();
        }
    }
    /// Before VRAM is read: while the line thread captures into it, what is there depends on
    /// the lines drawn so far.
    #[inline]
    pub fn before_vram_read(&mut self) {
        if self.capture2d && self.lines2d.busy() {
            self.sync_2d();
        }
    }
    /// Before the 2D engine composes row `row`: the 3D layer has it.
    pub fn wait_3d(&mut self, row: usize) {
        self.worker3d.wait_row(row, &mut self.video.layer3d);
    }
    /// The frame the thread draws is finished and its polygons back in `frame3d`.
    pub fn finish_3d(&mut self) {
        if let Some(mut job) = self.worker3d.finish(&mut self.video.layer3d) {
            self.frame3d = std::mem::take(&mut job.frame);
            self.worker3d.spare = Some(job);
        }
    }
    /// A write into RAM page `page` (see `code_pages`): blocks translated from it may be stale.
    #[inline]
    pub fn code_write(&mut self, page: usize) {
        code_written(&mut self.code_pages, &mut self.code_versions, (&mut self.fast, &mut self.fast7), &mut self.chain, page);
    }

    /// What lives at some addresses changed (the TCMs moved, `tcm`, or WRAM was split anew):
    /// blocks check their source and the fast paths' tables follow.
    pub fn remap_code(&mut self, tcm: Option<Tcm>) {
        self.code_epoch = self.code_epoch.wrapping_add(1);
        self.chain.stamp = self.chain.stamp.wrapping_add(1);
        self.code_pages.fill(0);
        let tcm = tcm.or(self.fast.0.as_ref().map(|fast| fast.tcm));
        if let Some(tcm) = tcm.filter(|_| self.fast.0.is_some()) {
            self.build_fast_pages(tcm);
        }
        if self.fast7.0.is_some() {
            self.build_fast_pages7();
        }
    }

    /// The tables' addresses, read and write, once they exist.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub fn fast_pages(&self) -> Option<(usize, usize)> {
        self.fast.0.as_ref().map(|fast| (fast.read.as_ptr() as usize, fast.write.as_ptr() as usize))
    }

    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub fn fast_pages7(&self) -> Option<(usize, usize)> {
        self.fast7.0.as_ref().map(|fast| (fast.read.as_ptr() as usize, fast.write.as_ptr() as usize))
    }

    /// The same for the ARM7: it reads what its `ram` gives and writes main RAM and its own WRAM
    /// (the pages without translated code).
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub fn build_fast_pages7(&mut self) {
        let (main, private7) = (self.main.as_ptr() as usize, self.private7.as_ptr() as usize);
        let tcm = Tcm { control: 0, dtcm: 0, itcm: 0 };
        let mut fast = self.fast7.0.take().unwrap_or_else(|| {
            Box::new(FastPages { read: vec![0; FAST_PAGES], write: vec![0; FAST_PAGES], tcm, main, private7 })
        });
        let view = BusView { hw: self, core: 1, tcm };
        let whole = |at: &dyn Fn(u32) -> Option<*const u8>, address: u32| match (at(address), at(address + 0xfff)) {
            (Some(first), Some(last)) if last as usize == first as usize + 0xfff => first as usize,
            _ => 0,
        };
        let read = |a: u32| view.ram(a, false).map(<[u8]>::as_ptr);
        let write = |a: u32| match a >> 24 {
            2 => {
                let i = a as usize & 0x3fffff;
                (view.hw.code_pages[i >> 12] == 0).then(|| view.hw.main[i..].as_ptr())
            }
            3 if a >= 0x0380_0000 => {
                let i = a as usize & 0xffff;
                (view.hw.code_pages[1040 + (i >> 12)] == 0).then(|| view.hw.private7[i..].as_ptr())
            }
            _ => None,
        };
        for page in 0..FAST_PAGES {
            let address = (page as u32) << 12;
            fast.read[page] = whole(&read, address);
            fast.write[page] = whole(&write, address);
        }
        self.fast7.0 = Some(fast);
    }

    /// (Re)builds the ARM9's fast-path tables for the TCM layout `tcm`, in place: translated code
    /// holds their addresses.
    pub fn build_fast_pages(&mut self, tcm: Tcm) {
        let main = self.main.as_ptr() as usize;
        let mut fast = self.fast.0.take().unwrap_or_else(|| {
            Box::new(FastPages { read: vec![0; FAST_PAGES], write: vec![0; FAST_PAGES], tcm, main, private7: 0 })
        });
        fast.tcm = tcm;
        let view = BusView { hw: self, core: 0, tcm };
        // A page is covered when it is one run of host memory from its first byte to its last.
        let whole = |at: &dyn Fn(u32) -> Option<*const u8>, address: u32| match (at(address), at(address + 0xfff)) {
            (Some(first), Some(last)) if last as usize == first as usize + 0xfff => first as usize,
            _ => 0,
        };
        let read = |a: u32| view.ram(a, false).map(<[u8]>::as_ptr);
        let write = |a: u32| {
            if let Some(i) = tcm.dtcm_index(a, true) {
                return Some(view.hw.dtcm[i..].as_ptr());
            }
            let i = a as usize & 0x3fffff;
            (tcm.itcm_index(a, true).is_none() && a >> 24 == 2 && view.hw.code_pages[i >> 12] == 0)
                .then(|| view.hw.main[i..].as_ptr())
        };
        for page in 0..FAST_PAGES {
            let address = (page as u32) << 12;
            fast.read[page] = whole(&read, address);
            fast.write[page] = whole(&write, address);
        }
        self.fast.0 = Some(fast);
    }

    /// Rebuilds what a loaded state does not carry.
    pub fn after_load(&mut self) {
        self.serviced = self.now;
        self.next_service = self.now;
        self.code_pages.fill(0);
        self.code_epoch = self.code_epoch.wrapping_add(1);
        self.chain.stamp = self.chain.stamp.wrapping_add(1);
        self.fast = FastSlot::default();
        self.fast7 = FastSlot::default();
        self.refresh_dma_hot();
        self.video.rebuild_layout();
    }
    /// Brings timers, the RTC and the GX FIFO up to `now`.
    pub fn advance(&mut self, now: u64) {
        if self.gpu.tick(now) {
            self.ports[0].requested |= 1 << 21;
        }
        let delta = now.saturating_sub(self.serviced);
        self.serviced = now.max(self.serviced);
        self.rtc.advance(delta);
        self.now = now;
        self.timer_phase += delta;
        let ticks = self.timer_phase / 2;
        self.timer_phase &= 1;
        for port in &mut self.ports {
            let mut previous = 0;
            for n in 0..4 {
                previous = port.timers[n].tick(ticks, previous, n != 0);
                if previous != 0 && port.timers[n].control & 0x40 != 0 {
                    port.requested |= 1 << (3 + n);
                }
            }
        }
        self.refresh_ipc();
        self.card_irq();
        let gx_pending = self.ports[0].requested & (1 << 21) != 0;
        self.next_service = self.next_timer().min(self.gpu.next_event(gx_pending).max(now));
    }
    /// Moves the clock without servicing anything: only valid before
    /// `next_service`.
    pub fn advance_lazy(&mut self, now: u64) {
        if now >= self.next_service {
            self.advance(now);
        } else {
            self.now = now;
        }
    }
    /// Services everything due up to the present moment, for a register
    /// read or write that depends on it.
    pub fn sync(&mut self) {
        self.advance(self.now);
    }
    /// The same for the geometry engine's FIFO alone, which is all a geometry port depends on
    /// (the timers, the RTC and the rest wait for their own turn).
    #[inline]
    pub fn sync_gpu(&mut self) {
        if self.gpu.tick(self.now) {
            self.ports[0].requested |= 1 << 21;
        }
    }
    /// After a write to the geometry engine: when the FIFO's next event is due may have moved,
    /// and nothing else's has.
    #[inline]
    pub fn gpu_changed(&mut self) {
        let pending = self.ports[0].requested & (1 << 21) != 0;
        self.next_service = self.next_service.min(self.gpu.next_event(pending).max(self.now));
    }
    /// Recomputes which DMA channels may have work: pending ones, and any
    /// enabled channel timed by the cartridge.
    pub fn refresh_dma_hot(&mut self) {
        for core in 0..2 {
            self.refresh_dma_hot_of(core);
        }
    }
    /// The same for one core, which is all a transfer of its own changes.
    pub fn refresh_dma_hot_of(&mut self, core: usize) {
        self.dma_hot[core] = (0..4).any(|n| {
            let control = self.ports[core].word(0xb8 + n * 12);
            let timing = if core == 0 { control >> 27 & 7 } else { control >> 28 & 3 };
            let card = if core == 0 { timing == 5 } else { timing == 2 };
            control & 0x8000_0000 != 0 && (self.ports[core].dma[n].pending || card)
        });
    }
    pub fn next_timer(&self) -> u64 {
        self.ports
            .iter()
            .flat_map(|p| p.timers.iter().enumerate())
            .map(|(n, t)| {
                t.next_overflow(n != 0)
                    .saturating_mul(2)
                    .saturating_sub(self.timer_phase)
            })
            .min()
            .unwrap_or(u64::MAX)
            .saturating_add(self.now)
    }
    pub fn card_owner(&self) -> usize {
        usize::from(self.exmemcnt & 0x800 != 0)
    }
    pub fn card_irq(&mut self) {
        if self.cart.irq_pending {
            self.ports[self.card_owner()].requested |= 1 << 19;
            self.cart.irq_pending = false;
        }
    }
    pub fn set_display_status(&mut self, line: u16, hblank: bool) {
        for core in 0..2 {
            self.set_display_core(core, line, hblank);
        }
    }
    pub fn set_display_core(&mut self, core: usize, line: u16, hblank: bool) {
        self.video.line = line;
        {
            let port = &mut self.ports[core];
            let old = port.half(4);
            let compare = ((old >> 8) | ((old & 0x80) << 1)) & 0x1ff;
            let matches = line == compare;
            let vblank = (192..262).contains(&line);
            let value = (old & !7)
                | u16::from(vblank)
                | (u16::from(hblank) << 1)
                | (u16::from(matches) << 2);
            port.io[4..6].copy_from_slice(&value.to_le_bytes());
            if value & 1 != 0 && old & 1 == 0 && value & 8 != 0 {
                port.requested |= 1;
            }
            if hblank && old & 2 == 0 && value & 0x10 != 0 {
                port.requested |= 2;
            }
            if matches && old & 4 == 0 && value & 0x20 != 0 {
                port.requested |= 4;
            }
        }
    }
    pub fn trigger_dma(&mut self, timing: u32) {
        for core in 0..2 {
            if core == 1 && timing != 1 {
                continue;
            }
            for n in 0..4 {
                let control = self.ports[core].word(0xb8 + n * 12);
                let selected = if core == 0 {
                    (control >> 27) & 7
                } else {
                    (control >> 28) & 3
                };
                if control & 0x8000_0000 != 0 && selected == timing {
                    self.ports[core].dma[n].pending = true;
                }
            }
        }
        self.refresh_dma_hot();
    }
    pub fn keypad_irq(&mut self) {
        for port in &mut self.ports {
            let control = port.half(0x132);
            let selected = control & 0x3ff;
            let held = self.buttons & selected;
            let pressed = if control & 0x8000 != 0 {
                selected != 0 && held == selected
            } else {
                held != 0
            };
            if control & 0x4000 != 0 && pressed {
                port.requested |= 1 << 12;
            }
        }
    }
    fn shared_index(&self, core: usize, address: u32) -> Option<usize> {
        let offset = address as usize;
        match (core, self.wramcnt & 3) {
            (0, 0) | (1, 3) => Some(offset & 0x7fff),
            (0, 1) | (1, 2) => Some((offset & 0x3fff) + 0x4000),
            (0, 2) | (1, 1) => Some(offset & 0x3fff),
            _ => None,
        }
    }
    pub fn peek(&self, core: usize, tcm: Tcm, address: u32) -> u8 {
        if core == 0 {
            if let Some(i) = tcm.dtcm_index(address, false) {
                return self.dtcm[i];
            }
            if let Some(i) = tcm.itcm_index(address, false) {
                return self.itcm[i];
            }
        }
        match address {
            0x0200_0000..=0x02ff_ffff => self.main[address as usize & 0x3fffff],
            0x0300_0000..=0x037f_ffff => self.shared_index(core, address).map_or_else(
                || {
                    if core == 1 {
                        self.private7[address as usize & 0xffff]
                    } else {
                        0
                    }
                },
                |i| self.shared[i],
            ),
            0x0380_0000..=0x03ff_ffff if core == 1 => self.private7[address as usize & 0xffff],
            0x0380_0000..=0x03ff_ffff => self
                .shared_index(core, address)
                .map_or(0, |i| self.shared[i]),
            0x0500_0000..=0x05ff_ffff if core == 0 => self.video.palette[address as usize & 0x7ff],
            0x0600_0000..=0x06ff_ffff => self.video.read_vram(core == 0, address),
            0x0700_0000..=0x07ff_ffff if core == 0 => self.video.oam[address as usize & 0x7ff],
            0x0800_0000..=0x0aff_ffff => 0xff,
            0..=0x3fff if core == 1 => {
                if (0x120..0x124).contains(&address) {
                    lane(0x0380_fffc, address)
                } else {
                    self.bios7[address as usize]
                }
            }
            0xffff_0000..=0xffff_0fff if core == 0 => {
                if (0xffff_0120..0xffff_0124).contains(&address) {
                    lane(tcm.dtcm_base().wrapping_add(0x3ffc), address)
                } else {
                    self.bios9[address as usize & 0xfff]
                }
            }
            _ => 0,
        }
    }
}

/// Addresses a real console decodes to something this core does not model.
fn unmodelled(core: usize, address: u32) -> bool {
    let known = match address {
        // Main RAM, WRAM, I/O registers, then the IPC and card data ports.
        0x0200_0000..=0x0400_1fff | 0x0410_0000..=0x0410_0013 => true,
        // Palette, VRAM, OAM and the GBA slot.
        0x0500_0000..=0x0aff_ffff => true,
        // ARM9's ITCM region and BIOS, ARM7's BIOS.
        _ if core == 0 => !(0x0200_0000..0xffff_0000).contains(&address),
        _ => address < 0x4000,
    };
    !known
}

impl BusView<'_> {
    /// Records an access in the optional debug trace.
    #[inline(always)]
    fn note(&mut self, address: u32, write: bool) {
        if self.hw.io_trace.is_some() {
            self.note_slow(address, write);
        }
    }
    #[cold]
    fn note_slow(&mut self, address: u32, write: bool) {
        let core = self.core as u8;
        if let Some(trace) = self.hw.io_trace.as_mut() {
            *trace.entry((core, address, write)).or_insert(0) += 1;
        }
    }
    /// Plain RAM behind an aligned address, as a slice starting at it, for
    /// accesses with no side effects; None for I/O, VRAM, BIOS and anything
    /// unmapped. TCM windows come first, as on the ARM9.
    #[inline(always)]
    fn ram(&self, address: u32, fetch: bool) -> Option<&[u8]> {
        let hw = &*self.hw;
        if self.core == 0 {
            // An instruction fetch never sees the data TCM.
            if !fetch && let Some(i) = self.tcm.dtcm_index(address, false) {
                return Some(&hw.dtcm[i..]);
            }
            if let Some(i) = self.tcm.itcm_index(address, false) {
                return Some(&hw.itcm[i..]);
            }
        }
        match address >> 24 {
            2 => Some(&hw.main[address as usize & 0x3fffff..]),
            3 if address < 0x0380_0000 => match hw.shared_index(self.core, address) {
                Some(i) => Some(&hw.shared[i..]),
                None if self.core == 1 => Some(&hw.private7[address as usize & 0xffff..]),
                None => None,
            },
            3 if self.core == 1 => Some(&hw.private7[address as usize & 0xffff..]),
            3 => hw.shared_index(self.core, address).map(|i| &hw.shared[i..]),
            _ => None,
        }
    }
    /// Where an instruction fetch at `address` lands in the pages `code_pages` counts: the first
    /// page of its region and the byte index in it.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    fn code_region(&self, address: u32) -> Option<(usize, usize)> {
        if matches!((self.core, address), (0, 0xffff_0000..=0xffff_0fff) | (1, 0..=0x3fff)) {
            return Some((CODE_PAGES - 1, 0));
        }
        if self.core == 0
            && let Some(i) = self.tcm.itcm_index(address, false)
        {
            return Some((1024, i));
        }
        match address >> 24 {
            2 => Some((0, address as usize & 0x3fffff)),
            3 if address < 0x0380_0000 => match self.hw.shared_index(self.core, address) {
                Some(i) => Some((1032, i)),
                None if self.core == 1 => Some((1040, address as usize & 0xffff)),
                None => None,
            },
            3 if self.core == 1 => Some((1040, address as usize & 0xffff)),
            3 => self.hw.shared_index(self.core, address).map(|i| (1032, i)),
            _ => None,
        }
    }
    /// Watches the pages of the code at `address`, `len` bytes of it (at most a page): writes
    /// there now count. The first and the last of those pages, as `code_pages` indices.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub fn watch_code(&mut self, address: u32, len: usize) -> Option<[usize; 2]> {
        let (base, i) = self.code_region(address)?;
        let pages = [base + (i >> 12), (base + ((i + len.max(1) - 1) >> 12)).min(CODE_PAGES - 1)];
        for page in pages {
            self.hw.code_pages[page] = 1;
            for slot in [&mut self.hw.fast, &mut self.hw.fast7] {
                if let Some(fast) = &mut slot.0 {
                    fast.main_page(page, false);
                }
            }
        }
        Some(pages)
    }
    /// The guest code at `address`, up to `len` bytes, when it sits in plain RAM the CPU fetches
    /// from (the translator's source, and what a block checks before it runs).
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub fn code(&self, address: u32, len: usize) -> Option<&[u8]> {
        if let Some(m) = self.ram(address, true) {
            return Some(&m[..len.min(m.len())]);
        }
        // The BIOS (the interrupt entry runs there many times a frame): read-only, so blocks from
        // it never go stale.
        let bios = match (self.core, address) {
            (0, 0xffff_0000..=0xffff_0fff) => &self.hw.bios9[(address & 0xfff) as usize..],
            (1, 0..=0x3fff) => &self.hw.bios7[address as usize..],
            _ => return None,
        };
        Some(&bios[..len.min(bios.len())])
    }
    /// The same for writes (TCM load mode still writes internally).
    #[inline]
    fn ram_mut(&mut self, address: u32) -> Option<&mut [u8]> {
        if self.hw.watch.is_some() {
            return None;
        }
        let (core, tcm) = (self.core, self.tcm);
        let hw = &mut *self.hw;
        if core == 0 {
            if let Some(i) = tcm.dtcm_index(address, true) {
                return Some(&mut hw.dtcm[i..]);
            }
            if let Some(i) = tcm.itcm_index(address, true) {
                hw.code_write(1024 + (i >> 12));
                return Some(&mut hw.itcm[i..]);
            }
        }
        match address >> 24 {
            2 => {
                let i = address as usize & 0x3fffff;
                hw.code_write(i >> 12);
                Some(&mut hw.main[i..])
            }
            3 if address < 0x0380_0000 => match hw.shared_index(core, address) {
                Some(i) => {
                    hw.code_write(1032 + (i >> 12));
                    Some(&mut hw.shared[i..])
                }
                None if core == 1 => {
                    let i = address as usize & 0xffff;
                    hw.code_write(1040 + (i >> 12));
                    Some(&mut hw.private7[i..])
                }
                None => None,
            },
            3 if core == 1 => {
                let i = address as usize & 0xffff;
                hw.code_write(1040 + (i >> 12));
                Some(&mut hw.private7[i..])
            }
            3 => match hw.shared_index(core, address) {
                Some(i) => {
                    hw.code_write(1032 + (i >> 12));
                    Some(&mut hw.shared[i..])
                }
                None => None,
            },
            _ => None,
        }
    }
    /// A word read of one of the registers a game reads that way all the time (the interrupt
    /// registers, the divider and the square-root unit): what the four byte reads give.
    #[inline]
    fn io_word_read(&mut self, a: u32) -> Option<u32> {
        let c = self.core;
        let hw = &mut *self.hw;
        Some(match a {
            0x0400_0208 => u32::from(hw.ports[c].ime),
            0x0400_0210 => hw.ports[c].ie,
            0x0400_0214 => {
                hw.refresh_ipc();
                hw.ports[c].requested
            }
            _ if c != 0 => return None,
            0x0400_0290 => hw.maths.numerator as u32,
            0x0400_0294 => (hw.maths.numerator >> 32) as u32,
            0x0400_0298 => hw.maths.denominator as u32,
            0x0400_029c => (hw.maths.denominator >> 32) as u32,
            0x0400_02a0 | 0x0400_02a4 => {
                hw.maths.settle_divide();
                (hw.maths.quotient >> ((a & 4) * 8)) as u32
            }
            0x0400_02a8 | 0x0400_02ac => {
                hw.maths.settle_divide();
                (hw.maths.remainder >> ((a & 4) * 8)) as u32
            }
            0x0400_02b4 => {
                hw.maths.settle_root();
                hw.maths.root
            }
            0x0400_02b8 => hw.maths.parameter as u32,
            0x0400_02bc => (hw.maths.parameter >> 32) as u32,
            _ => return None,
        })
    }

    /// The same for word writes, whose four byte writes would each start the operation anew.
    #[inline]
    fn io_word_write(&mut self, a: u32, value: u32) -> bool {
        let c = self.core;
        let hw = &mut *self.hw;
        match a {
            0x0400_0208 => hw.ports[c].ime = value & 1 != 0,
            0x0400_0210 => hw.ports[c].ie = value,
            0x0400_0214 => {
                hw.ports[c].requested &= !value;
                hw.refresh_ipc();
                if c == 0 && value & (1 << 21) != 0 {
                    // GXFIFO's request is acknowledged: its events matter again.
                    hw.next_service = hw.now;
                }
            }
            _ if c != 0 => return false,
            0x0400_0290 => {
                hw.maths.numerator = hw.maths.numerator & !0xffff_ffff | u64::from(value);
                hw.maths.divide(hw.now);
            }
            0x0400_0294 => {
                hw.maths.numerator = hw.maths.numerator & 0xffff_ffff | u64::from(value) << 32;
                hw.maths.divide(hw.now);
            }
            0x0400_0298 => {
                hw.maths.denominator = hw.maths.denominator & !0xffff_ffff | u64::from(value);
                hw.maths.divide(hw.now);
            }
            0x0400_029c => {
                hw.maths.denominator = hw.maths.denominator & 0xffff_ffff | u64::from(value) << 32;
                hw.maths.divide(hw.now);
            }
            0x0400_02b8 => {
                hw.maths.parameter = hw.maths.parameter & !0xffff_ffff | u64::from(value);
                hw.maths.square_root(hw.now);
            }
            0x0400_02bc => {
                hw.maths.parameter = hw.maths.parameter & 0xffff_ffff | u64::from(value) << 32;
                hw.maths.square_root(hw.now);
            }
            _ => return false,
        }
        true
    }

    // Polls of the maths units and IME use both lanes together. Keep the
    // same I/O accounting as two byte accesses, including on an unaligned load.
    #[inline]
    fn io_half_read(&mut self, a: u32) -> u16 {
        let hw = &mut *self.hw;
        let result = match a {
            0x0400_0208 => u16::from(hw.ports[self.core].ime),
            0x0400_0280 if self.core == 0 => hw.maths.divcnt | (u16::from(hw.now < hw.maths.div_ready) << 15),
            0x0400_02b0 if self.core == 0 => hw.maths.sqrtcnt | (u16::from(hw.now < hw.maths.sqrt_ready) << 15),
            _ => return u16::from(self.io_read(a)) | (u16::from(self.io_read(a + 1)) << 8),
        };
        hw.io_touch = hw.io_touch.wrapping_add(2);
        result
    }

    fn io_read(&mut self, address: u32) -> u8 {
        self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
        let reg = address as usize & 0x1fff;
        let c = self.core;
        let hw = &mut self.hw;
        match reg {
            4..=5 => hw.ports[c].io[reg],
            6..=7 => half_lane(hw.video.line, address),
            0x130..=0x131 => half_lane(!hw.buttons & 0x3ff, address),
            0x136..=0x137 if c == 1 => {
                let value = 0x34 | ((!hw.buttons >> 10) & 3) | (u16::from(!hw.spi.touching) << 6);
                half_lane(value, address)
            }
            0x138 if c == 1 => {
                hw.sync();
                hw.rtc.read()
            }
            0x180..=0x181 => half_lane(hw.ipc.sync_read(c), address),
            0x184..=0x185 => half_lane(hw.ipc.control_read(c), address),
            0x1a0..=0x1bb if c == hw.card_owner() => hw.cart.read_register(address),
            0x1a0..=0x1bb => 0,
            0x1c0..=0x1c1 if c == 1 => half_lane(hw.spi.control, address),
            0x1c2 if c == 1 => hw.spi.data,
            0x204..=0x205 => half_lane(hw.exmemcnt, address),
            0x208..=0x20b => lane(u32::from(hw.ports[c].ime), address),
            0x210..=0x213 => lane(hw.ports[c].ie, address),
            0x214..=0x217 => {
                hw.refresh_ipc();
                lane(hw.ports[c].requested, address)
            }
            0x240 if c == 1 => {
                u8::from(hw.video.vramcnt[2] & 0x87 == 0x82)
                    | (u8::from(hw.video.vramcnt[3] & 0x87 == 0x82) << 1)
            }
            0x241 if c == 1 => hw.wramcnt,
            0x240..=0x246 if c == 0 => hw.video.vramcnt[reg - 0x240],
            0x247 if c == 0 => hw.wramcnt,
            0x248..=0x249 if c == 0 => hw.video.vramcnt[reg - 0x241],
            0x280..=0x281 if c == 0 => half_lane(
                hw.maths.divcnt | (u16::from(hw.now < hw.maths.div_ready) << 15),
                address,
            ),
            0x290..=0x297 if c == 0 => (hw.maths.numerator >> ((reg - 0x290) * 8)) as u8,
            0x298..=0x29f if c == 0 => (hw.maths.denominator >> ((reg - 0x298) * 8)) as u8,
            0x2a0..=0x2a7 if c == 0 => {
                hw.maths.settle_divide();
                (hw.maths.quotient >> ((reg - 0x2a0) * 8)) as u8
            }
            0x2a8..=0x2af if c == 0 => {
                hw.maths.settle_divide();
                (hw.maths.remainder >> ((reg - 0x2a8) * 8)) as u8
            }
            0x2b0..=0x2b1 if c == 0 => half_lane(
                hw.maths.sqrtcnt | (u16::from(hw.now < hw.maths.sqrt_ready) << 15),
                address,
            ),
            0x2b4..=0x2b7 if c == 0 => {
                hw.maths.settle_root();
                lane(hw.maths.root, address)
            }
            0x2b8..=0x2bf if c == 0 => (hw.maths.parameter >> ((reg - 0x2b8) * 8)) as u8,
            0x304..=0x305 if c == 0 => half_lane(hw.video.powcnt, address),
            0x400..=0x51f if c == 1 => hw.apu.read_register(address),
            0x600..=0x6a3 if c == 0 => {
                hw.sync_gpu();
                let word = reg & !3;
                let value = match word {
                    0x600 => hw.gpu.status(),
                    0x604 => hw.gpu.polygon_count() | (hw.gpu.vertex_total() << 16),
                    _ => hw.gpu.result(word),
                };
                lane(value, address)
            }
            0x100..=0x10f => {
                hw.sync();
                let t = &hw.ports[c].timers[(reg - 0x100) / 4];
                half_lane(if reg & 2 == 0 { t.counter } else { t.control }, address)
            }
            0..=0x6f | 0x1000..=0x106f if c == 0 => {
                // (A capture the thread finished shows in the control only once it is taken.)
                if (0x64..=0x67).contains(&reg) && hw.lines_due >= video::HEIGHT {
                    hw.before_capture_write();
                }
                hw.video.read_register(reg)
            }
            _ => {
                self.note(address, false);
                self.hw.ports[c].io[reg]
            }
        }
    }
    fn io_write(&mut self, address: u32, value: u8) {
        self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
        let reg = address as usize & 0x1fff;
        let c = self.core;
        let hw = &mut self.hw;
        match reg {
            4..=5 => {
                hw.ports[c].io[reg] = if reg == 4 {
                    (hw.ports[c].io[reg] & 7) | (value & 0xf8)
                } else {
                    value
                };
            }
            6..=7 | 0x130..=0x131 | 0x136..=0x137 => {}
            0x138 if c == 1 => {
                hw.sync();
                hw.rtc.write(value);
            }
            0x180..=0x181 => {
                let mut sync = hw.ipc.sync[c];
                put_byte16(&mut sync, address, value);
                if hw.ipc.sync_write(c, sync) {
                    hw.ports[c ^ 1].requested |= 1 << 16;
                }
            }
            0x184..=0x185 => {
                let mut control = hw.ipc.control[c] & !0x4000;
                put_byte16(&mut control, address, value);
                hw.ipc.control_write(c, control);
                hw.refresh_ipc();
            }
            0x1a0..=0x1bb if c == hw.card_owner() => hw.cart.write_register(address, value),
            0x1a0..=0x1bb => {}
            0x1c0..=0x1c1 if c == 1 => {
                let mut control = hw.spi.control;
                put_byte16(&mut control, address, value);
                hw.spi.set_control(control);
            }
            0x1c2 if c == 1 => {
                if hw.spi.transfer(value) {
                    hw.ports[1].requested |= 1 << 23;
                }
            }
            0x204..=0x205 => {
                let mut exmem = hw.exmemcnt;
                put_byte16(&mut exmem, address, value);
                hw.exmemcnt = if c == 0 {
                    exmem
                } else {
                    (hw.exmemcnt & !0x7f) | (exmem & 0x7f)
                };
            }
            0x208 => hw.ports[c].ime = value & 1 != 0,
            0x209..=0x20b => {}
            0x210..=0x213 => put_byte32(&mut hw.ports[c].ie, address, value),
            0x214..=0x217 => {
                hw.ports[c].requested &= !(u32::from(value) << ((address & 3) * 8));
                hw.refresh_ipc();
                if c == 0 && reg == 0x216 && value & 0x20 != 0 {
                    // GXFIFO's request is acknowledged: its events matter again.
                    hw.next_service = hw.now;
                }
            }
            0x240..=0x246 if c == 0 => {
                hw.before_capture_write();
                hw.video.set_vramcnt(reg - 0x240, value)
            }
            0x247 if c == 0 => {
                hw.wramcnt = value & 3;
                // A different WRAM split changes what lives at those addresses.
                hw.remap_code(None);
            }
            0x248..=0x249 if c == 0 => {
                hw.before_capture_write();
                hw.video.set_vramcnt(reg - 0x241, value)
            }
            0x240..=0x249 => {}
            0x280..=0x281 if c == 0 => {
                put_byte16(&mut hw.maths.divcnt, address, value);
                hw.maths.divide(hw.now);
            }
            0x290..=0x29f if c == 0 => {
                let target = if reg < 0x298 {
                    &mut hw.maths.numerator
                } else {
                    &mut hw.maths.denominator
                };
                let shift = (reg & 7) * 8;
                *target = (*target & !(0xff << shift)) | (u64::from(value) << shift);
                hw.maths.divide(hw.now);
            }
            0x2b0..=0x2b1 if c == 0 => {
                hw.maths.sqrtcnt = if reg == 0x2b0 {
                    u16::from(value) & 1
                } else {
                    hw.maths.sqrtcnt
                };
                hw.maths.square_root(hw.now);
            }
            0x2b8..=0x2bf if c == 0 => {
                let shift = (reg - 0x2b8) * 8;
                hw.maths.parameter =
                    (hw.maths.parameter & !(0xff << shift)) | (u64::from(value) << shift);
                hw.maths.square_root(hw.now);
            }
            0x600..=0x603 if c == 0 => {
                hw.sync();
                hw.gpu.write_status_byte(reg & 3, value);
                hw.next_service = hw.now;
            }
            0x301 if c == 1 => {
                hw.ports[c].halt_requested = value & 0xc0 != 0;
                hw.ports[c].io[reg] = value;
            }
            0x304..=0x305 if c == 0 => {
                hw.before_capture_write();
                put_byte16(&mut hw.video.powcnt, address, value)
            }
            0x400..=0x51f if c == 1 => hw.apu.write_register(address, value),
            0x100..=0x10f => {
                hw.sync();
                let timer = &mut hw.ports[c].timers[(reg - 0x100) / 4];
                if reg & 2 == 0 {
                    put_byte16(&mut timer.reload, address, value);
                } else if reg & 1 == 0 {
                    timer.write_control(u16::from(value));
                }
                hw.next_service = hw.now;
            }
            0xb0..=0xdf => {
                let n = (reg - 0xb0) / 12;
                let offset = (reg - 0xb0) % 12;
                let was = hw.ports[c].word(0xb8 + n * 12) & 0x8000_0000 != 0;
                hw.ports[c].io[reg] = value;
                if offset == 11 && !was && value & 0x80 != 0 {
                    let source = hw.ports[c].word(0xb0 + n * 12) & 0x0fff_ffff;
                    let destination = hw.ports[c].word(0xb4 + n * 12) & 0x0fff_ffff;
                    let control = hw.ports[c].word(0xb8 + n * 12);
                    let mask = if c == 0 {
                        0x1fffff
                    } else if n == 3 {
                        0xffff
                    } else {
                        0x3fff
                    };
                    let count = control & mask;
                    let remaining = if count == 0 { mask + 1 } else { count };
                    let timing = if c == 0 {
                        control >> 27 & 7
                    } else {
                        control >> 28 & 3
                    };
                    hw.ports[c].dma[n] = Dma {
                        source,
                        destination,
                        remaining,
                        pending: timing == 0,
                    };
                }
                hw.refresh_dma_hot();
            }
            0..=0x6f | 0x1000..=0x106f if c == 0 => {
                hw.before_video_write();
                hw.video.write_register(reg, value)
            }
            _ => {
                hw.ports[c].io[reg] = value;
                self.note(address, true);
            }
        }
    }
    fn write_byte(&mut self, address: u32, value: u8, wide: bool) {
        if let Some(watch) = self.hw.watch.as_mut()
            && watch.range.contains(&address)
            && watch.log.len() < 100_000
        {
            watch.log.push((self.core as u8, self.hw.pc[self.core], address, value));
        }
        let hw = &mut self.hw;
        if self.core == 0 {
            if let Some(i) = self.tcm.dtcm_index(address, true) {
                hw.dtcm[i] = value;
                return;
            }
            if let Some(i) = self.tcm.itcm_index(address, true) {
                hw.code_write(1024 + (i >> 12));
                hw.itcm[i] = value;
                return;
            }
        }
        match address {
            0x0200_0000..=0x02ff_ffff => {
                hw.code_write((address as usize & 0x3fffff) >> 12);
                hw.main[address as usize & 0x3fffff] = value
            }
            0x0300_0000..=0x037f_ffff => {
                if let Some(i) = hw.shared_index(self.core, address) {
                    hw.code_write(1032 + (i >> 12));
                    hw.shared[i] = value;
                } else if self.core == 1 {
                    hw.code_write(1040 + ((address as usize & 0xffff) >> 12));
                    hw.private7[address as usize & 0xffff] = value;
                }
            }
            0x0380_0000..=0x03ff_ffff if self.core == 1 => {
                hw.code_write(1040 + ((address as usize & 0xffff) >> 12));
                hw.private7[address as usize & 0xffff] = value
            }
            0x0380_0000..=0x03ff_ffff => {
                if let Some(i) = hw.shared_index(self.core, address) {
                    hw.code_write(1032 + (i >> 12));
                    hw.shared[i] = value;
                }
            }
            0x0400_0000..=0x0400_1fff => self.io_write(address, value),
            0x0500_0000..=0x05ff_ffff if self.core == 0 && wide => {
                hw.before_video_write();
                hw.video.palette[address as usize & 0x7ff] = value
            }
            0x0600_0000..=0x06ff_ffff if wide || self.core == 1 => {
                hw.before_vram_write(self.core == 0, address);
                hw.video.write_vram(self.core == 0, address, value)
            }
            0x0700_0000..=0x07ff_ffff if self.core == 0 && wide => {
                hw.before_video_write();
                hw.video.oam[address as usize & 0x7ff] = value
            }
            _ if unmodelled(self.core, address) => self.note(address, true),
            _ => {}
        }
    }
    /// A DMA channel's words from RAM at `source` into the geometry FIFO (up to `count`, as far
    /// as the RAM is contiguous); how many went. The first word of a transfer has been through
    /// the register write; the others are written in one go, with only what the register write
    /// does to the FIFO's model that is not the same again: the clock stands still during a
    /// transfer, so `sync_gpu` has nothing to bring up once entries are in the FIFO (while it is
    /// empty, as a command waits for its parameters, every call clears the credit towards the
    /// next entry to leave), and `gpu_changed` only ever makes the next event earlier, so the
    /// first call with an entry in does it for all (see `armed`).
    fn feed_geometry(&mut self, source: u32, count: u32) -> u32 {
        const CHUNK: usize = 128;
        let mut words = [0u32; CHUNK];
        let mut moved = 0;
        // Until the FIFO has an entry (a command is still waiting for its parameters) every word
        // is written the ordinary way; its next event, which is none while it is empty, is
        // earliest with the fewest entries in it, so the first call with one in is the last.
        let mut armed = self.hw.gpu.fifo_level() > 0;
        while moved < count {
            let Some(ram) = self.ram(source.wrapping_add(moved * 4), false) else {
                break;
            };
            let take = (ram.len() / 4).min(CHUNK).min((count - moved) as usize);
            if take == 0 {
                break;
            }
            for (word, bytes) in words.iter_mut().zip(ram.chunks_exact(4)).take(take) {
                *word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            }
            let hw = &mut *self.hw;
            hw.impure = hw.impure.wrapping_add(take as _);
            hw.io_touch = hw.io_touch.wrapping_add(take as _);
            hw.geometry_commands += take as u64;
            for &word in &words[..take] {
                if !armed {
                    hw.sync_gpu();
                }
                hw.gpu.write_fifo(word);
                if !armed {
                    hw.gpu_changed();
                    armed = hw.gpu.fifo_level() > 0;
                }
            }
            moved += take as u32;
        }
        moved
    }
    pub fn dma(&mut self) -> u64 {
        // DMA is an external bus master and cannot access either TCM.
        let cpu_tcm = self.tcm;
        self.tcm.control &= !((1 << 16) | (1 << 18));
        let c = self.core;
        let mut cycles = 0;
        for n in 0..4 {
            let mut channel = self.hw.ports[c].dma[n];
            let control = self.hw.ports[c].word(0xb8 + n * 12);
            if control & 0x8000_0000 == 0 {
                continue;
            }
            let timing = if c == 0 {
                control >> 27 & 7
            } else {
                control >> 28 & 3
            };
            let card = if c == 0 { timing == 5 } else { timing == 2 };
            if !(channel.pending || card && c == self.hw.card_owner() && self.hw.cart.data_ready())
            {
                continue;
            }
            channel.pending = false;
            let width = if control & (1 << 26) != 0 { 4 } else { 2 };
            channel.source &= !(width - 1);
            channel.destination &= !(width - 1);
            let src_mode = (control >> 23) & 3;
            let dst_mode = (control >> 21) & 3;
            // Words into the geometry FIFO from RAM, once the first has gone the ordinary way:
            // they are written in one go (see `feed_geometry`).
            let to_fifo = c == 0
                && width == 4
                && !card
                && src_mode == 0
                && dst_mode == 2
                && (0x0400_0400..0x0400_0440).contains(&channel.destination)
                && self.hw.watch.is_none();
            while channel.remaining != 0 {
                if card && !self.hw.cart.data_ready() {
                    break;
                }
                if width == 4 {
                    let data = self.read32(channel.source);
                    self.write32(channel.destination, data);
                } else {
                    let data = self.read16(channel.source);
                    self.write16(channel.destination, data);
                }
                channel.source = match src_mode {
                    0 => channel.source.wrapping_add(width),
                    1 => channel.source.wrapping_sub(width),
                    _ => channel.source,
                };
                channel.destination = match dst_mode {
                    0 | 3 => channel.destination.wrapping_add(width),
                    1 => channel.destination.wrapping_sub(width),
                    _ => channel.destination,
                };
                channel.remaining -= 1;
                cycles += 2;
                if to_fifo && channel.remaining != 0 {
                    let moved = self.feed_geometry(channel.source, channel.remaining);
                    channel.source = channel.source.wrapping_add(moved * 4);
                    channel.remaining -= moved;
                    cycles += 2 * u64::from(moved);
                }
            }
            if channel.remaining == 0 {
                if control & (1 << 30) != 0 {
                    self.hw.ports[c].requested |= 1 << (8 + n);
                }
                if control & (1 << 25) != 0 && timing != 0 {
                    let mask = if c == 0 {
                        0x1fffff
                    } else if n == 3 {
                        0xffff
                    } else {
                        0x3fff
                    };
                    channel.remaining = if control & mask == 0 {
                        mask + 1
                    } else {
                        control & mask
                    };
                    if dst_mode == 3 {
                        channel.destination = self.hw.ports[c].word(0xb4 + n * 12) & 0x0fff_ffff;
                    }
                } else {
                    self.hw.ports[c].io[0xbb + n * 12] &= !0x80;
                }
            }
            self.hw.ports[c].dma[n] = channel;
        }
        self.hw.card_irq();
        self.hw.refresh_dma_hot_of(c);
        self.tcm = cpu_tcm;
        cycles
    }
}

impl Bus for BusView<'_> {
    // Every mapping, including the smallest TCM window, is aligned to
    // 512 bytes. Staying in one such region also keeps code invalidation
    // on one 4 KiB page. Watchpoints use the ordinary word path.
    fn read_words(&mut self, addr: u32, words: &mut [u32]) {
        let bytes = std::mem::size_of_val(words);
        if (addr as usize & 511) + bytes <= 512
            && let Some(src) = self.ram(addr, false)
        {
            for (word, chunk) in words.iter_mut().zip(src[..bytes].as_chunks::<4>().0) {
                *word = u32::from_le_bytes(*chunk);
            }
            return;
        }
        for (i, word) in words.iter_mut().enumerate() {
            *word = self.read32(addr.wrapping_add(i as u32 * 4));
        }
    }

    fn write_words(&mut self, addr: u32, words: &[u32]) {
        let bytes = std::mem::size_of_val(words);
        if (addr as usize & 511) + bytes <= 512
            && let Some(dst) = self.ram_mut(addr)
        {
            for (&word, chunk) in words.iter().zip(dst[..bytes].as_chunks_mut::<4>().0) {
                *chunk = word.to_le_bytes();
            }
            self.hw.impure += words.len() as u64;
            return;
        }
        for (i, &word) in words.iter().enumerate() {
            self.write32(addr.wrapping_add(i as u32 * 4), word);
        }
    }


    fn fetch16(&mut self, address: u32) -> u16 {
        let a = address & !1;
        if let Some(m) = self.ram(a, true) {
            return u16::from_le_bytes([m[0], m[1]]);
        }
        self.hw.impure += 1;
        let tcm = Tcm {
            control: self.tcm.control & !(1 << 16),
            ..self.tcm
        };
        u16::from(self.hw.peek(self.core, tcm, a))
            | (u16::from(self.hw.peek(self.core, tcm, a + 1)) << 8)
    }
    fn fetch32(&mut self, address: u32) -> u32 {
        let a = address & !3;
        if let Some(m) = self.ram(a, true) {
            return u32::from_le_bytes([m[0], m[1], m[2], m[3]]);
        }
        self.hw.impure += 1;
        let tcm = Tcm {
            control: self.tcm.control & !(1 << 16),
            ..self.tcm
        };
        u32::from_le_bytes(std::array::from_fn(|i| {
            self.hw.peek(self.core, tcm, a + i as u32)
        }))
    }
    fn read8(&mut self, address: u32) -> u8 {
        if let Some(m) = self.ram(address, false) {
            return m[0];
        }
        self.hw.impure += 1;
        if address >> 24 == 6 {
            self.hw.before_vram_read();
        }
        if (0x0400_0000..=0x0400_1fff).contains(&address) {
            self.io_read(address)
        } else {
            if self.hw.io_trace.is_some() && unmodelled(self.core, address) {
                self.note(address, false);
            }
            self.hw.peek(self.core, self.tcm, address)
        }
    }
    fn read16(&mut self, address: u32) -> u16 {
        let a = address & !1;
        if let Some(m) = self.ram(a, false) {
            return u16::from_le_bytes([m[0], m[1]]);
        }
        if (0x0400_0000..=0x0400_1fff).contains(&a) {
            self.hw.impure += 1;
            return self.io_half_read(a);
        }
        u16::from(self.read8(a)) | (u16::from(self.read8(a + 1)) << 8)
    }
    fn read32(&mut self, address: u32) -> u32 {
        let a = address & !3;
        if let Some(m) = self.ram(a, false) {
            return u32::from_le_bytes([m[0], m[1], m[2], m[3]]);
        }
        self.hw.impure += 1;
        if a == 0x0410_0000 {
            self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
            let value = self.hw.ipc.receive(self.core);
            self.hw.refresh_ipc();
            return value;
        }
        if a == 0x0410_0010 && self.core == self.hw.card_owner() {
            self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
            let value = self.hw.cart.read_data();
            self.hw.card_irq();
            return value;
        }
        if (0x0400_0000..=0x0400_1fff).contains(&a) {
            if let Some(word) = self.io_word_read(a) {
                self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
                return word;
            }
            return u32::from(self.io_half_read(a))
                | (u32::from(self.io_read(a + 2)) << 16)
                | (u32::from(self.io_read(a + 3)) << 24);
        }
        u32::from(self.read16(a)) | (u32::from(self.read16(a + 2)) << 16)
    }
    fn write8(&mut self, address: u32, value: u8) {
        self.hw.impure += 1;
        self.write_byte(address, value, false);
    }
    fn write16(&mut self, address: u32, value: u16) {
        self.hw.impure += 1;
        let a = address & !1;
        if let Some(m) = self.ram_mut(a) {
            m[..2].copy_from_slice(&value.to_le_bytes());
            return;
        }
        if (0x0400_0000..=0x0400_1fff).contains(&a) && self.hw.watch.is_none() {
            // (A TCM window over the registers would have answered ram_mut.)
            let hw = &mut *self.hw;
            match a {
                0x0400_0208 => hw.ports[self.core].ime = value & 1 != 0,
                0x0400_0280 if self.core == 0 => {
                    hw.maths.divcnt = value;
                    hw.maths.divide(hw.now);
                }
                0x0400_02b0 if self.core == 0 => {
                    hw.maths.sqrtcnt = value & 1;
                    hw.maths.square_root(hw.now);
                }
                _ => {
                    self.io_write(a, value as u8);
                    self.io_write(a + 1, (value >> 8) as u8);
                    return;
                }
            }
            hw.io_touch = hw.io_touch.wrapping_add(2);
            return;
        }
        self.write_byte(a, value as u8, true);
        self.write_byte(a + 1, (value >> 8) as u8, true);
    }
    fn write32(&mut self, address: u32, value: u32) {
        self.hw.impure += 1;
        let a = address & !3;
        if let Some(m) = self.ram_mut(a) {
            m[..4].copy_from_slice(&value.to_le_bytes());
            return;
        }
        if a == 0x0400_0188 {
            self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
            self.hw.ipc.send(self.core, value);
            self.hw.refresh_ipc();
            return;
        }
        if self.core == 0 && (0x0400_0400..0x0400_0600).contains(&a) {
            self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
            self.hw.sync_gpu();
            self.hw.geometry_commands += 1;
            if let Some(watch) = self.hw.watch.as_mut()
                && watch.range.contains(&a)
                && watch.log.len() < 100_000
            {
                watch.log.push((0, self.hw.pc[0], a, value as u8));
            }
            if a < 0x0400_0440 {
                self.hw.gpu.write_fifo(value);
            } else {
                self.hw.gpu.write_port(a - 0x0400_0400, value);
            }
            self.hw.gpu_changed();
            return;
        }
        if self.core == 0 && a == 0x0400_0600 {
            self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
            self.hw.sync_gpu();
            // The watch logs a word write as its most significant byte here:
            // that is where GXSTAT's interrupt mode sits.
            if let Some(watch) = self.hw.watch.as_mut()
                && watch.range.contains(&a)
                && watch.log.len() < 100_000
            {
                watch.log.push((0, self.hw.pc[0], a, (value >> 24) as u8));
            }
            self.hw.gpu.write_status(value);
            self.hw.next_service = self.hw.now;
            return;
        }
        if (0x0400_0000..=0x0400_1fff).contains(&a) && self.hw.watch.is_none() {
            if self.io_word_write(a, value) {
                self.hw.io_touch = self.hw.io_touch.wrapping_add(1);
                return;
            }
            for i in 0..4 {
                self.io_write(a + i, (value >> (i * 8)) as u8);
            }
            return;
        }
        for i in 0..4 {
            self.write_byte(a + i, (value >> (i * 8)) as u8, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cpu::{C, Core, SYSTEM, T};

    #[test]
    fn the_arm7_tables_map_its_ram_and_close_a_page_that_holds_code() {
        let mut hw = hardware();
        hw.build_fast_pages7();
        let (read, write) = hw.fast_pages7().unwrap();
        let (read, write) = (read as *const usize, write as *const usize);
        let entry = |table: *const usize, address: u32| unsafe { *table.add(address as usize >> 12) };
        let main = hw.main.as_ptr() as usize;
        let private7 = hw.private7.as_ptr() as usize;
        // Main RAM reads and writes, mirrors included; the ARM7's WRAM in every mirror.
        assert_eq!(entry(read, 0x0200_3000), main + 0x3000);
        assert_eq!(entry(write, 0x0240_3000), main + 0x3000);
        assert_eq!(entry(write, 0x0380_2000), private7 + 0x2000);
        assert_eq!(entry(write, 0x03ff_2000), private7 + 0x2000);
        assert_eq!(entry(read, 0x0380_1000), private7 + 0x1000);
        // The BIOS and the registers are for the helpers.
        assert_eq!(entry(read, 0x0000_0000), 0);
        assert_eq!(entry(write, 0x0400_0000), 0);
        // Code in a page of the WRAM: its writes take the slow way, in each mirror, until written.
        let bus = BusView { hw: &mut hw, core: 1, tcm: Tcm { control: 0, dtcm: 0, itcm: 0 } };
        let mut bus = bus;
        bus.watch_code(0x0380_2010, 16).unwrap();
        assert_eq!(entry(write, 0x0380_2000), 0);
        assert_eq!(entry(write, 0x03ff_2000), 0);
        assert_eq!(entry(read, 0x0380_2000), private7 + 0x2000);
        assert_eq!(entry(write, 0x0380_3000), private7 + 0x3000);
        bus.hw.code_write(1040 + 2);
        assert_eq!(entry(write, 0x0380_2000), private7 + 0x2000);
        assert_eq!(entry(write, 0x03ff_2000), private7 + 0x2000);
    }

    fn hardware() -> Hardware {
        let mut rom = vec![0; 0x208];
        for (offset, value) in [
            (0x20, 0x200u32),
            (0x24, 0x0200_0000),
            (0x28, 0x0200_0000),
            (0x2c, 4),
            (0x30, 0x204),
            (0x34, 0x0380_0000),
            (0x38, 0x0380_0000),
            (0x3c, 4),
        ] {
            rom[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        Hardware::new(Cart::parse(&rom).unwrap())
    }
    fn view(hw: &mut Hardware, core: usize) -> BusView<'_> {
        BusView {
            hw,
            core,
            tcm: Tcm {
                control: 0,
                dtcm: 0,
                itcm: 0,
            },
        }
    }

    #[test]
    fn main_ram_mirrors_are_shared_between_processors() {
        let mut hw = hardware();
        view(&mut hw, 0).write32(0x0200_0100, 0x1234_5678);
        assert_eq!(view(&mut hw, 1).read32(0x0240_0100), 0x1234_5678);
        view(&mut hw, 1).write16(0x02c0_0100, 0xabcd);
        assert_eq!(view(&mut hw, 0).read32(0x0200_0100), 0x1234_abcd);
    }

    #[test]
    fn all_wram_ownership_modes_and_private_arm7_mirrors() {
        let mut hw = hardware();
        hw.shared[0] = 0x11;
        hw.shared[0x4000] = 0x22;
        hw.private7[0] = 0x33;
        for (mode, arm9, arm7) in [
            (0, 0x11, 0x33),
            (1, 0x22, 0x11),
            (2, 0x11, 0x22),
            (3, 0, 0x11),
        ] {
            view(&mut hw, 0).write8(0x0400_0247, mode);
            assert_eq!(
                view(&mut hw, 0).read8(0x0300_0000),
                arm9,
                "ARM9 mode {mode}"
            );
            assert_eq!(
                view(&mut hw, 1).read8(0x0300_0000),
                arm7,
                "ARM7 mode {mode}"
            );
            assert_eq!(
                view(&mut hw, 1).read8(0x0300_8000),
                if mode == 0 { 0 } else { arm7 }
            );
            assert_eq!(view(&mut hw, 1).read8(0x0380_0000), 0x33);
            assert_eq!(view(&mut hw, 1).read8(0x03ff_0000), 0x33);
        }
        view(&mut hw, 0).write8(0x0300_0000, 0x99); // WRAMCNT=3: ARM9 has none.
        assert_eq!(hw.shared[0], 0x11);
    }

    #[test]
    fn block_transfers_respect_tcm_edges_and_invalidate_code() {
        let mut hw = hardware();
        let mut bus = view(&mut hw, 0);
        let words = [0x1234_5678, 0x1122_3344, 0x7654_3210];
        let mut result = [0; 3];
        let start = 0x0200_0000;
        bus.watch_code(start, 12).unwrap();
        bus.write_words(start, &words);
        assert_eq!(bus.hw.code_pages[0], 0);
        assert_eq!(bus.hw.impure, 3);
        bus.read_words(start, &mut result);
        assert_eq!(result, words);

        // A 512-byte DTCM overlay ends between the first two words.
        bus.tcm.control = 1 << 16;
        bus.tcm.dtcm = start;
        bus.write_words(start + 508, &words);
        assert_eq!(bus.hw.impure, 6);
        assert_eq!(bus.hw.dtcm[508..512], words[0].to_le_bytes());
        assert_eq!(bus.hw.main[508..512], [0; 4]);
        assert_eq!(bus.hw.main[512..516], words[1].to_le_bytes());
        result.fill(0);
        bus.read_words(start + 508, &mut result);
        assert_eq!(result, words);
    }

    #[test]
    fn halfword_control_accesses_match_individual_byte_lanes() {
        for c in 0..2 {
            let (mut hw, mut reference) = (hardware(), hardware());
            let (mut bus, mut bytes) = (view(&mut hw, c), view(&mut reference, c));
            for a in [0x0400_0208, 0x0400_0280, 0x0400_02b0] {
                for value in [0u16, 1, 2, 0xffff] {
                    bus.write16(a, value);
                    bytes.write8(a, value as u8);
                    bytes.write8(a + 1, (value >> 8) as u8);
                    for dt in [0, 26, 10, 32] {
                        bus.hw.now += dt;
                        bytes.hw.now += dt;
                        let expected = u16::from_le_bytes([bytes.read8(a), bytes.read8(a + 1)]);
                        assert_eq!(bus.read16(a + 1), expected);
                        assert_eq!(bus.hw.io_touch, bytes.hw.io_touch);
                    }
                }
            }
        }
    }

    #[test]
    fn arm9_fetch_bypasses_dtcm_while_data_load_uses_it() {
        let mut hw = hardware();
        let mut cpu = Cpu::new(Core::Arm9, 0x0200_0000, 0x0200_3000);
        cpu.dtcm_control = 0x0200_000a;
        cpu.cp15_control = 1 << 16;
        hw.main[..4].copy_from_slice(&0xe3a0_0007u32.to_le_bytes()); // mov r0,#7
        hw.dtcm[..4].copy_from_slice(&0xe3a0_0063u32.to_le_bytes()); // mov r0,#99
        let mut bus = BusView {
            hw: &mut hw,
            core: 0,
            tcm: Tcm::from_cpu(&cpu),
        };
        assert_eq!(bus.read32(0x0200_0000), 0xe3a0_0063);
        assert_eq!(bus.fetch32(0x0200_0000), 0xe3a0_0007);
        assert_eq!(cpu.step(&mut bus).trap, None);
        assert_eq!(cpu.r[0], 7);
    }

    #[test]
    fn tcm_load_mode_reads_external_memory_and_writes_internal_memory() {
        let mut hw = hardware();
        hw.main[0] = 0x12;
        let tcm = Tcm {
            control: (1 << 16) | (1 << 17),
            dtcm: 0x0200_000a,
            itcm: 0,
        };
        let mut bus = BusView {
            hw: &mut hw,
            core: 0,
            tcm,
        };
        bus.write8(0x0200_0000, 0x34);
        assert_eq!(bus.read8(0x0200_0000), 0x12);
        assert_eq!(bus.hw.dtcm[0], 0x34);
        bus.tcm.control &= !(1 << 17);
        assert_eq!(bus.read8(0x0200_0000), 0x34);
        assert_eq!(bus.hw.main[0], 0x12);

        bus.tcm = Tcm {
            control: (1 << 18) | (1 << 19),
            dtcm: 0,
            itcm: 0x20,
        };
        bus.write32(0, 0x1234_5678);
        assert_eq!(bus.read32(0), 0);
        bus.tcm.control &= !(1 << 19);
        assert_eq!(bus.fetch32(0), 0x1234_5678);
        assert_eq!(bus.read32(0x0100_0000), 0x1234_5678); // physical 32 KiB ITCM mirrors.
    }

    #[test]
    fn dma_bypasses_tcm_overlay_and_restores_the_cpu_memory_view() {
        let mut hw = hardware();
        hw.main[..4].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        hw.dtcm[..4].copy_from_slice(&0xdead_beefu32.to_le_bytes());
        hw.dtcm[0x100..0x104].copy_from_slice(&0xaaaa_aaaau32.to_le_bytes());
        let tcm = Tcm {
            control: 1 << 16,
            dtcm: 0x0200_000a,
            itcm: 0,
        };
        let mut bus = BusView {
            hw: &mut hw,
            core: 0,
            tcm,
        };
        bus.write32(0x0400_00b0, 0x0200_0000);
        bus.write32(0x0400_00b4, 0x0200_0100);
        bus.write32(0x0400_00b8, 0xc400_0001); // immediate 32-bit transfer, completion IRQ.
        assert_eq!(bus.dma(), 2);
        assert_eq!(&bus.hw.main[0x100..0x104], &0x1234_5678u32.to_le_bytes());
        assert_eq!(bus.read32(0x0200_0100), 0xaaaa_aaaa);
        assert_eq!(bus.hw.ports[0].word(0xb8) & (1 << 31), 0);
        assert_ne!(bus.hw.ports[0].requested & (1 << 8), 0);
    }

    #[test]
    fn repeated_hblank_dma_reloads_destination_and_continues_source() {
        let mut hw = hardware();
        let mut bus = view(&mut hw, 0);
        for (i, value) in [11, 22, 33, 44].into_iter().enumerate() {
            bus.write32(0x0200_1000 + i as u32 * 4, value);
        }
        bus.write32(0x0400_00b0, 0x0200_1000);
        bus.write32(0x0400_00b4, 0x0200_2000);
        let control = 0x8000_0002 | (1 << 26) | (1 << 25) | (3 << 21) | (2 << 27);
        bus.write32(0x0400_00b8, control);
        assert_eq!(bus.dma(), 0);
        bus.hw.trigger_dma(2);
        assert_eq!(bus.dma(), 4);
        assert_eq!(bus.read32(0x0200_2000), 11);
        assert_eq!(bus.read32(0x0200_2004), 22);
        bus.hw.trigger_dma(2);
        assert_eq!(bus.dma(), 4);
        assert_eq!(bus.read32(0x0200_2000), 33);
        assert_eq!(bus.read32(0x0200_2004), 44);
        assert_ne!(bus.hw.ports[0].word(0xb8) & (1 << 31), 0);
    }

    #[test]
    fn dma_into_the_geometry_fifo_leaves_the_machine_as_word_writes_do() {
        use savestate::State;
        // Packed commands and their parameters (colour, vertices, begin and end, identity), the
        // way a display list has them, and enough of them to cross the chunk the DMA copies by.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 20) as u32
        };
        let mut list = Vec::new();
        while list.len() < 700 {
            let mut packed = 0;
            let mut params = Vec::new();
            for slot in 0..4 {
                let command = [0x15u32, 0x20, 0x23, 0x24, 0x40, 0x41, 0x21][next() as usize % 7];
                packed |= command << (8 * slot);
                match command {
                    0x20 | 0x24 | 0x21 => params.push(next() & 0x3fff_ffff),
                    0x23 => params.extend([next() & 0x7fff_7fff, next() & 0x7fff]),
                    0x40 => params.push(next() & 3),
                    _ => {}
                }
            }
            list.push(packed);
            list.extend(params);
        }
        for mode in 0..3u32 {
            // (Words written first leave the FIFO empty, part full, or full and draining.)
            // (Words written first, cycles after them, whether the FIFO is brought up to date and
            // its interrupt request cleared before the transfer, so that the transfer starts with
            // no request raised.)
            let cases = [(0usize, 0u64, false), (0, 0, true), (3, 40, false), (3, 4000, true), (40, 100, false), (150, 500, false), (150, 5, false)]
                .into_iter()
                // (All of the FIFO goes with the first word, a part of an entry's time over.)
                .chain((38..48).map(|lead| (lead, 12 * 400 + 5 + lead as u64 % 2, false)));
            for (lead, wait, settled) in cases {
                let run = |dma: bool| {
                    let mut hw = hardware();
                    let mut bus = view(&mut hw, 0);
                    bus.write32(0x0400_0600, mode << 30);
                    for &word in &list[..lead] {
                        bus.write32(0x0400_0400, word);
                    }
                    // Time goes by, unnoticed until the next word: the FIFO drains then.
                    bus.hw.now += wait;
                    if settled {
                        bus.hw.sync();
                        bus.hw.ports[0].requested &= !(1 << 21);
                    }
                    let rest = &list[lead..lead + 400];
                    if dma {
                        for (i, &word) in rest.iter().enumerate() {
                            bus.hw.main[0x1000 + i * 4..0x1004 + i * 4].copy_from_slice(&word.to_le_bytes());
                        }
                        bus.write32(0x0400_00b0, 0x0200_1000);
                        bus.write32(0x0400_00b4, 0x0400_0400);
                        bus.write32(0x0400_00b8, 0x8000_0000 | rest.len() as u32 | 1 << 26 | 2 << 21);
                        assert_eq!(bus.dma(), 2 * rest.len() as u64);
                    } else {
                        for &word in rest {
                            bus.write32(0x0400_0400, word);
                        }
                    }
                    let mut gpu = Vec::new();
                    bus.hw.gpu.save(&mut gpu);
                    (gpu, bus.hw.next_service, bus.hw.ports[0].requested, bus.hw.geometry_commands, bus.hw.impure)
                };
                let (a, b) = (run(true), run(false));
                let at = format!("mode {mode}, {lead} words first, {wait} cycles later, settled {settled}");
                assert!(a.0 == b.0, "the FIFO model differs: {at}");
                // (Three more register writes set the DMA up.)
                assert_eq!((a.1, a.2, a.3, a.4), (b.1, b.2, b.3, b.4 + 3), "next service, requests, writes, impure: {at}");
            }
        }
    }

    #[test]
    fn ipc_data_port_consumes_one_word_per_word_read() {
        let mut hw = hardware();
        view(&mut hw, 0).write16(0x0400_0184, 0x8000);
        view(&mut hw, 1).write16(0x0400_0184, 0x8400);
        view(&mut hw, 0).write32(0x0400_0188, 0x1234_5678);
        view(&mut hw, 0).write32(0x0400_0188, 0x90ab_cdef);
        assert_ne!(hw.ports[1].requested & (1 << 18), 0);
        assert_eq!(view(&mut hw, 1).read32(0x0410_0000), 0x1234_5678);
        assert_eq!(view(&mut hw, 1).read32(0x0410_0000), 0x90ab_cdef);
        assert_ne!(view(&mut hw, 1).read16(0x0400_0184) & (1 << 8), 0);
    }

    #[test]
    fn bios_irq_trampoline_calls_guest_and_restores_both_cpu_contexts() {
        for (index, core, stack) in [(0, Core::Arm9, 0x0080_3c00), (1, Core::Arm7, 0x0380_fc00)] {
            let mut hw = hardware();
            let mut cpu = Cpu::new(core, 0x0200_0003, stack);
            cpu.cpsr = SYSTEM | T | C;
            cpu.r[0] = 0x1234;
            cpu.r[1] = 0x5678;
            cpu.r[2] = 0x9abc;
            cpu.r[3] = 0xdef0;
            cpu.r[12] = 0xface;
            cpu.r[14] = 0xbeef;
            let original = cpu.r;
            let status = cpu.cpsr;
            let mut bus = BusView {
                hw: &mut hw,
                core: index,
                tcm: Tcm::from_cpu(&cpu),
            };
            let pointer = if index == 0 { 0x0080_3ffc } else { 0x0380_fffc };
            bus.write32(pointer, 0x0200_1000);
            for (i, opcode) in [0xe59f_000cu32, 0xe3a0_105a, 0xe580_1000, 0xe12f_ff1e]
                .into_iter()
                .enumerate()
            {
                bus.write32(0x0200_1000 + i as u32 * 4, opcode);
            }
            bus.write32(0x0200_1014, 0x0200_2000);
            cpu.irq();
            for _ in 0..12 {
                assert_eq!(cpu.step(&mut bus).trap, None);
            }
            assert_eq!(bus.read32(0x0200_2000), 0x5a, "{core:?}");
            assert_eq!(cpu.cpsr, status);
            assert_eq!(cpu.r, original, "{core:?}");
        }
    }

    #[test]
    fn display_status_raises_only_the_enabled_transition_interrupts() {
        let mut hw = hardware();
        view(&mut hw, 0).write16(0x0400_0004, (192 << 8) | 0x38);
        hw.set_display_status(191, false);
        assert_eq!(hw.ports[0].requested, 0);
        hw.set_display_status(192, false);
        assert_eq!(hw.ports[0].requested & 7, 5); // VBlank + VCount.
        hw.ports[0].requested = 0;
        hw.set_display_status(192, false);
        assert_eq!(hw.ports[0].requested & 7, 0);
        hw.set_display_status(192, true);
        assert_eq!(hw.ports[0].requested & 7, 2);
        assert_eq!(view(&mut hw, 0).read16(0x0400_0006), 192);
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn master_clock_drives_both_cpu_timers_at_half_rate_and_cascades_irqs() {
        let mut rom = vec![0; 0x208];
        for (offset, value) in [
            (0x20, 0x200u32),
            (0x24, 0x0200_0000),
            (0x28, 0x0200_0000),
            (0x2c, 4),
            (0x30, 0x204),
            (0x34, 0x0380_0000),
            (0x38, 0x0380_0000),
            (0x3c, 4),
        ] {
            rom[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut hw = Hardware::new(Cart::parse(&rom).unwrap());
        for core in 0..2 {
            let mut bus = BusView {
                hw: &mut hw,
                core,
                tcm: Tcm {
                    control: 0,
                    dtcm: 0,
                    itcm: 0,
                },
            };
            bus.write32(0x0400_0100, 0x00c0_fffe); // timer0: every two timer ticks.
            bus.write32(0x0400_0104, 0x00c4_ffff); // timer1: cascade, every overflow.
        }
        assert_eq!(hw.next_timer(), 4);
        hw.advance(3);
        for port in &hw.ports {
            assert_eq!(port.timers[0].counter, 0xffff);
            assert_eq!(port.timers[1].counter, 0xffff);
            assert_eq!(port.requested, 0);
        }
        assert_eq!(hw.next_timer(), 4);
        hw.advance(4);
        for port in &hw.ports {
            assert_eq!(port.timers[0].counter, 0xfffe);
            assert_eq!(port.timers[1].counter, 0xffff);
            assert_eq!(port.requested & 0x18, 0x18);
        }
        hw.advance(40); // nine more timer0 reloads while both CPUs may be halted.
        assert_eq!(hw.next_timer(), 44);
        for port in &hw.ports {
            assert_eq!(port.timers[0].counter, 0xfffe);
        }
    }
}
