//! The CD block: the drive's controller between the disc and the SCU, with its own command set (the real one is an SH-1
//! running Sega's firmware). Emulated at the register level: a command is four 16-bit registers (`CR1`-`CR4`), the
//! answer comes back in the same four, and `HIRQ` flags what has happened.
//!
//! Sectors read from the disc go through the selectors (filters on file, channel, submode, coding and position) into
//! buffer partitions of up to 200 sectors; the host then asks for a partition's sectors through the data transfer
//! register. The block also knows ISO 9660: change directory, file information and read file are commands, which
//! is how the BIOS and Sega's file library (GFS) read files.
//!
//! The registers are at `0x05890000` (`HIRQ` at 8, the mask at 0xC, `CR1`-`CR4` at 0x18-0x24); the transfer
//! register is at `0x05818000` for 32-bit reads and at `0x05890000` for 16-bit ones.
use crate::disc::{self, Disc, FileEntry, SECTOR};
use savestate::{BadState, State, state};

// HIRQ bits.
pub const CMOK: u16 = 0x0001;
pub const DRDY: u16 = 0x0002;
pub const CSCT: u16 = 0x0004;
pub const BFUL: u16 = 0x0008;
pub const PEND: u16 = 0x0010;
pub const DCHG: u16 = 0x0020;
pub const ESEL: u16 = 0x0040;
pub const EHST: u16 = 0x0080;
pub const ECPY: u16 = 0x0100;
pub const EFLS: u16 = 0x0200;
pub const SCDQ: u16 = 0x0400;

// Drive states, the high byte of CR1.
pub const ST_BUSY: u8 = 0x00;
pub const ST_PAUSE: u8 = 0x01;
pub const ST_STANDBY: u8 = 0x02;
pub const ST_PLAY: u8 = 0x03;
pub const ST_SEEK: u8 = 0x04;
pub const ST_OPEN: u8 = 0x06;
pub const ST_NODISC: u8 = 0x07;
pub const ST_ERROR: u8 = 0x09;
pub const ST_REJECT: u8 = 0xff;

/// Sectors the buffers hold, and the selectors and partitions there are.
pub const BUFFER_SECTORS: usize = 200;
pub const SELECTORS: usize = 24;
const NONE: u8 = 0xff;

/// CPU cycles a command takes before the answer is there, and a seek before the first sector.
const COMMAND_CYCLES: u32 = 3_000;
const SEEK_CYCLES: u32 = 150_000;
const CLOCK: u32 = 28_636_360;
/// The status byte's flag that marks a periodic report (as opposed to a command's answer).
const PERIODIC: u16 = 0x2000;

#[derive(Clone)]
struct Sector {
    fad: u32,
    fnum: u8,
    chan: u8,
    sm: u8,
    ci: u8,
    raw: Box<[u8; SECTOR]>,
}

#[derive(Clone, Copy)]
struct Filter {
    fad: u32,
    range: u32,
    mode: u8,
    fnum: u8,
    chan: u8,
    sm_mask: u8,
    sm_val: u8,
    ci_mask: u8,
    ci_val: u8,
    /// Where a sector that passes goes (a partition) and where one that does not goes (another filter).
    true_out: u8,
    false_out: u8,
}

state!(Filter { fad, range, mode, fnum, chan, sm_mask, sm_val, ci_mask, ci_val, true_out, false_out });

impl Filter {
    fn new(index: usize) -> Self {
        // After a reset every filter passes everything into the partition of its own number.
        Self {
            fad: 0,
            range: 0,
            mode: 0,
            fnum: 0,
            chan: 0,
            sm_mask: 0,
            sm_val: 0,
            ci_mask: 0,
            ci_val: 0,
            true_out: index as u8,
            false_out: NONE,
        }
    }

    fn passes(&self, s: &Sector) -> bool {
        if self.mode & 0x40 != 0 && (s.fad < self.fad || s.fad >= self.fad + self.range) {
            return false;
        }
        let mut sub = true;
        if self.mode & 0x01 != 0 {
            sub &= s.fnum == self.fnum;
        }
        if self.mode & 0x02 != 0 {
            sub &= s.chan == self.chan;
        }
        if self.mode & 0x04 != 0 {
            sub &= s.sm & self.sm_mask == self.sm_val;
        }
        if self.mode & 0x08 != 0 {
            sub &= s.ci & self.ci_mask == self.ci_val;
        }
        if self.mode & 0x10 != 0 && self.mode & 0x0f != 0 {
            sub = !sub;
        }
        sub
    }
}

/// A transfer through the data register.
#[derive(Default)]
struct Transfer {
    data: Vec<u8>,
    pos: usize,
    active: bool,
    /// Sectors to delete when it ends: partition, first, count.
    delete: Option<(usize, usize, usize)>,
}

pub struct CdBlock {
    pub disc: Option<Box<dyn Disc>>,
    pub hirq: u16,
    pub mask: u16,
    cr: [u16; 4],
    resp: [u16; 4],
    /// The answer to a command, delivered when its time is up, with the HIRQ bits it sets.
    pending: Option<([u16; 4], u16, u32)>,
    status: u8,
    fad: u32,
    play_start: u32,
    play_end: u32,
    repeat: u8,
    repeats_left: u8,
    /// A file read ends with EFLS besides PEND.
    file_read: bool,
    seek_left: u32,
    sector_left: u32,
    /// Cycles until the next 1/75 s subcode-Q update, which sets SCDQ.
    scdq_left: u32,
    /// How many of those updates a command's answer has waited, unread, in CR1-CR4 (0: it was read or there is none).
    unread: u8,
    speed: u32,
    filters: [Filter; SELECTORS],
    /// The filter the drive feeds, or `NONE`.
    dev_conn: u8,
    parts: Vec<Vec<Sector>>,
    stored: usize,
    get_len: u8,
    put_len: u8,
    last_part: u8,
    xfer: Transfer,
    dir: Vec<FileEntry>,
    auth: u16,
    actual_size: u32,
    /// The line to the SCU (HIRQ and the mask) was low and is now high.
    irq_edge: bool,
    irq_line: bool,
    /// Samples of a playing audio track, 44.1 kHz stereo, for the sound chip to mix.
    pub cdda: Vec<[i16; 2]>,
    /// Every command and its answer, when the host wants them (for bringing a game up).
    pub log: Option<Vec<String>>,
    /// CPU cycles seen by `tick`, for the log.
    pub cycles: u64,
}

impl Default for CdBlock {
    fn default() -> Self {
        Self::new()
    }
}

fn sector_bytes(code: u8) -> (usize, usize) {
    // (offset in the raw sector, length) for 2048, 2336, 2340 and 2352 bytes
    match code {
        0 => (16, 2048),
        1 => (16, 2336),
        2 => (12, 2340),
        _ => (0, 2352),
    }
}

impl CdBlock {
    pub fn new() -> Self {
        Self {
            disc: None,
            hirq: CMOK | ESEL | EHST | ECPY | EFLS | SCDQ,
            mask: 0,
            cr: [0; 4],
            resp: [0; 4],
            pending: None,
            status: ST_NODISC,
            fad: 150,
            play_start: 150,
            play_end: 150,
            repeat: 0,
            repeats_left: 0,
            file_read: false,
            seek_left: 0,
            sector_left: 0,
            scdq_left: CLOCK / 75,
            unread: 0,
            speed: 2,
            filters: std::array::from_fn(Filter::new),
            dev_conn: NONE,
            parts: vec![Vec::new(); SELECTORS],
            stored: 0,
            get_len: 0,
            put_len: 0,
            last_part: NONE,
            xfer: Transfer::default(),
            dir: Vec::new(),
            auth: 0,
            actual_size: 0,
            cycles: 0,
            irq_edge: false,
            irq_line: false,
            cdda: Vec::new(),
            log: None,
        }
    }

    /// The host puts a disc in, or takes it out.
    pub fn insert(&mut self, disc: Option<Box<dyn Disc>>) {
        self.status = if disc.is_some() { ST_PAUSE } else { ST_NODISC };
        self.disc = disc;
        self.fad = 150;
        self.play_end = 150;
        self.hirq |= DCHG;
        self.dir.clear();
        self.reset_buffers();
        self.irq_update();
    }

    fn reset_buffers(&mut self) {
        for p in &mut self.parts {
            p.clear();
        }
        self.stored = 0;
        self.xfer = Transfer::default();
    }

    // ---- registers ------------------------------------------------------------------------------------------

    fn irq_update(&mut self) {
        let line = self.hirq & self.mask != 0;
        if line && !self.irq_line {
            self.irq_edge = true;
        }
        self.irq_line = line;
    }

    /// Whether the CD block's interrupt line to the SCU has just gone high.
    pub fn take_irq(&mut self) -> bool {
        std::mem::take(&mut self.irq_edge)
    }

    /// A 16-bit read at the register block (`off` is the address's low 16 bits).
    pub fn read16(&mut self, off: u32) -> u16 {
        match off & 0xfffc {
            0x0000 | 0x8000 => self.read_dtr16(),
            0x0008 => self.hirq,
            0x000c => self.mask,
            0x0018 => self.read_resp(0),
            0x001c => self.read_resp(1),
            0x0020 => self.read_resp(2),
            0x0024 => self.read_resp(3),
            _ => 0,
        }
    }

    fn read_resp(&mut self, i: usize) -> u16 {
        self.unread = 0;
        self.resp[i]
    }

    pub fn write16(&mut self, off: u32, v: u16) {
        match off & 0xfffc {
            0x0008 => {
                self.hirq &= v;
                self.irq_update();
            }
            0x000c => {
                self.mask = v;
                self.irq_update();
            }
            0x0018 => self.cr[0] = v,
            0x001c => self.cr[1] = v,
            0x0020 => self.cr[2] = v,
            0x0024 => {
                self.cr[3] = v;
                self.command();
            }
            _ => {}
        }
    }

    fn read_dtr16(&mut self) -> u16 {
        let x = &mut self.xfer;
        if !x.active || x.pos >= x.data.len() {
            return 0;
        }
        let hi = x.data.get(x.pos).copied().unwrap_or(0);
        let lo = x.data.get(x.pos + 1).copied().unwrap_or(0);
        x.pos += 2;
        u16::from(hi) << 8 | u16::from(lo)
    }

    /// A 32-bit read of the transfer register.
    pub fn read_dtr32(&mut self) -> u32 {
        let hi = u32::from(self.read_dtr16());
        let lo = u32::from(self.read_dtr16());
        hi << 16 | lo
    }

    // ---- status ---------------------------------------------------------------------------------------------

    /// The track the current FAD lies in, as (number, audio).
    fn track_at(&self, fad: u32) -> (u8, bool) {
        let lba = fad.saturating_sub(150);
        if let Some(d) = &self.disc {
            for t in d.tracks() {
                if lba >= t.start && lba < t.end {
                    return (t.number, t.audio);
                }
            }
        }
        (1, false)
    }

    fn status_regs(&self) -> [u16; 4] {
        if self.disc.is_none() {
            return [u16::from(ST_NODISC) << 8, 0xffff, 0xffff, 0xffff];
        }
        let (track, audio) = self.track_at(self.fad);
        let ctrl: u8 = if audio { 0x01 } else { 0x41 };
        [
            u16::from(self.status) << 8 | u16::from(self.repeats_left & 0xf),
            u16::from(ctrl) << 8 | u16::from(track),
            0x0100 | ((self.fad >> 16) as u16 & 0xff),
            self.fad as u16,
        ]
    }

    // ---- commands -------------------------------------------------------------------------------------------

    /// CR4 was written: the command begins and CMOK drops until it is done.
    fn command(&mut self) {
        self.hirq &= !CMOK;
        let cr = self.cr;
        let (answer, set) = self.execute();
        if let Some(log) = self.log.as_mut() {
            log.push(format!("[{}] {:04x} {:04x} {:04x} {:04x} -> {:04x} {:04x} {:04x} {:04x} (+hirq {set:04x})", self.cycles, cr[0], cr[1], cr[2], cr[3], answer[0], answer[1], answer[2], answer[3]));
        }
        self.pending = Some((answer, set | CMOK, COMMAND_CYCLES));
        self.irq_update();
    }

    fn st(&self) -> [u16; 4] {
        self.status_regs()
    }

    /// Runs the command in CR1-CR4: its answer and the HIRQ bits it sets when done.
    fn execute(&mut self) -> ([u16; 4], u16) {
        let [c1, c2, c3, c4] = self.cr;
        let code = (c1 >> 8) as u8;
        let mut set = 0u16;
        let mut answer = self.st();
        match code {
            0x00 => {}
            0x01 => {
                answer = [u16::from(self.status) << 8, 0x0201, 0x0000, 0x0400];
            }
            0x02 => {
                let toc = self.toc();
                answer[1] = (toc.len() / 2) as u16;
                answer[2] = 0;
                answer[3] = 0;
                self.begin_transfer(toc, None);
                set |= DRDY;
            }
            0x03 => {
                answer = self.session_info(c1 as u8);
            }
            0x04 => {
                // Initialize CD system: a software reset when asked for, the speed from the flags.
                if c1 & 0x80 != 0 || c1 & 1 != 0 {
                    self.reset_selectors();
                    self.reset_buffers();
                }
                self.speed = if c1 & 0x10 != 0 { 1 } else { 2 };
                if self.disc.is_some() {
                    self.status = ST_PAUSE;
                }
                self.fad = 150;
                self.file_read = false;
                answer = self.st();
                set |= ESEL;
            }
            0x05 => {
                self.status = ST_OPEN;
                set |= DCHG;
                answer = self.st();
            }
            0x06 => {
                let words = self.xfer.pos / 2;
                if let Some((p, first, n)) = self.xfer.delete.take() {
                    self.delete_sectors(p, first, n);
                }
                self.xfer = Transfer::default();
                self.hirq &= !DRDY;
                answer[1] = words as u16;
                // the end of the host's transfer: libraries that clear EHST before a transfer wait for it to come back
                // before they delete the sectors
                set |= EHST;
            }
            0x10 => {
                answer = self.cmd_play(c1, c2, c3, c4);
            }
            0x11 => {
                answer = self.cmd_seek(c1, c2);
            }
            0x12 => {} // scan: not provided
            0x20 => {
                answer[1] = 0;
            }
            0x30 => {
                self.dev_conn = (c3 >> 8) as u8;
                set |= ESEL;
            }
            0x31 => answer[2] = u16::from(self.dev_conn) << 8,
            0x32 => answer[2] = u16::from(self.last_part) << 8,
            0x40 => {
                let f = (c3 >> 8) as usize;
                if f < SELECTORS {
                    self.filters[f].fad = u32::from(c1 & 0xff) << 16 | u32::from(c2);
                    self.filters[f].range = u32::from(c3 & 0xff) << 16 | u32::from(c4);
                }
                set |= ESEL;
            }
            0x41 => {
                let f = ((c3 >> 8) as usize).min(SELECTORS - 1);
                let fl = self.filters[f];
                answer[0] = u16::from(self.status) << 8 | (fl.fad >> 16) as u16;
                answer[1] = fl.fad as u16;
                answer[2] = (fl.range >> 16) as u16;
                answer[3] = fl.range as u16;
            }
            0x42 => {
                let f = (c3 >> 8) as usize;
                if f < SELECTORS {
                    let fl = &mut self.filters[f];
                    fl.chan = c1 as u8;
                    fl.sm_mask = (c2 >> 8) as u8;
                    fl.ci_mask = c2 as u8;
                    fl.fnum = c3 as u8;
                    fl.sm_val = (c4 >> 8) as u8;
                    fl.ci_val = c4 as u8;
                }
                set |= ESEL;
            }
            0x43 => {
                let f = ((c3 >> 8) as usize).min(SELECTORS - 1);
                let fl = self.filters[f];
                answer[0] = u16::from(self.status) << 8 | u16::from(fl.chan);
                answer[1] = u16::from(fl.sm_mask) << 8 | u16::from(fl.ci_mask);
                answer[2] = u16::from(fl.fnum);
                answer[3] = u16::from(fl.sm_val) << 8 | u16::from(fl.ci_val);
            }
            0x44 => {
                let f = (c3 >> 8) as usize;
                if f < SELECTORS {
                    if c1 & 0x80 != 0 {
                        self.filters[f] = Filter { true_out: self.filters[f].true_out, false_out: self.filters[f].false_out, ..Filter::new(f) };
                    }
                    self.filters[f].mode = c1 as u8 & 0x7f;
                }
                set |= ESEL;
            }
            0x45 => {
                let f = ((c3 >> 8) as usize).min(SELECTORS - 1);
                answer[0] = u16::from(self.status) << 8 | u16::from(self.filters[f].mode);
            }
            0x46 => {
                let f = (c3 >> 8) as usize;
                if f < SELECTORS {
                    if c1 & 1 != 0 {
                        self.filters[f].true_out = (c2 >> 8) as u8;
                    }
                    if c1 & 2 != 0 {
                        self.filters[f].false_out = c2 as u8;
                    }
                }
                set |= ESEL;
            }
            0x47 => {
                let f = ((c3 >> 8) as usize).min(SELECTORS - 1);
                answer[1] = u16::from(self.filters[f].true_out) << 8 | u16::from(self.filters[f].false_out);
            }
            0x48 => {
                self.reset_selector_flags(c1 as u8, (c3 >> 8) as usize);
                set |= ESEL | EFLS;
            }
            0x50 => {
                answer[1] = (BUFFER_SECTORS - self.stored) as u16;
                answer[2] = (SELECTORS as u16) << 8;
                answer[3] = BUFFER_SECTORS as u16;
            }
            0x51 => {
                let p = (c3 >> 8) as usize;
                answer[3] = if p < SELECTORS { self.parts[p].len() as u16 } else { 0 };
            }
            0x52 => {
                // calculate actual size: the bytes of sectors `c2..c2+c4` of partition c3>>8, in words
                let p = (c3 >> 8) as usize;
                let (first, n) = (usize::from(c2), usize::from(c4));
                self.actual_size = self.words_of(p, first, n);
                set |= ESEL;
            }
            0x53 => {
                // the size in words: its high byte in the low byte of CR1, the rest in CR2
                answer[0] |= (self.actual_size >> 16 & 0xff) as u16;
                answer[1] = self.actual_size as u16;
                answer[2] = 0;
                answer[3] = 0;
            }
            0x54 => {
                let p = (c3 >> 8) as usize;
                let pos = usize::from(c2);
                match self.parts.get(p).and_then(|v| v.get(pos)) {
                    Some(s) => {
                        answer[1] = (s.fad >> 16) as u16;
                        answer[2] = s.fad as u16;
                        answer[3] = u16::from(s.fnum) << 8 | u16::from(s.chan);
                    }
                    None => answer = [u16::from(ST_REJECT) << 8, 0, 0, 0],
                }
            }
            0x55 => {} // flow control: nothing is ever held back
            0x60 => {
                self.get_len = c1 as u8;
                self.put_len = (c2 >> 8) as u8;
                if self.get_len == NONE {
                    self.get_len = 0;
                }
                set |= ESEL;
            }
            0x61 | 0x63 => {
                let (p, first, n) = ((c3 >> 8) as usize, usize::from(c2), usize::from(c4));
                match self.sector_data(p, first, n) {
                    Some((data, count)) => {
                        let del = (code == 0x63).then_some((p, first, count));
                        answer[1] = (data.len() / 2) as u16;
                        self.begin_transfer(data, del);
                        set |= DRDY;
                    }
                    None => answer = [u16::from(ST_REJECT) << 8, 0, 0, 0],
                }
            }
            0x62 => {
                let (p, first, n) = ((c3 >> 8) as usize, usize::from(c2), usize::from(c4));
                if p < SELECTORS {
                    let n = if n == 0xffff { self.parts[p].len() } else { n };
                    self.delete_sectors(p, first, n);
                }
                set |= EHST;
            }
            0x64 => {
                set |= EHST | DRDY;
                self.begin_transfer(Vec::new(), None);
            }
            0x65 | 0x66 => {
                let (dst, first, p, n) = (c1 as u8, usize::from(c2), (c3 >> 8) as usize, usize::from(c4));
                self.copy_sectors(dst as usize, first, p, n, code == 0x66);
                set |= ECPY;
            }
            0x67 => answer[2] = 0,
            0x70 | 0x71 => {
                let fid = u32::from(c3 & 0xff) << 16 | u32::from(c4);
                let ok = self.change_directory(fid);
                if !ok {
                    answer = [u16::from(ST_REJECT) << 8, 0, 0, 0];
                }
                set |= EFLS;
            }
            0x72 => {
                answer[1] = self.dir.len() as u16;
                answer[2] = 0x0100;
                answer[3] = 0x0002;
            }
            0x73 => {
                let fid = u32::from(c3 & 0xff) << 16 | u32::from(c4);
                let data = self.file_info(fid);
                answer[1] = (data.len() / 2) as u16;
                self.begin_transfer(data, None);
                set |= DRDY;
            }
            0x74 => {
                answer = self.cmd_read_file(c1, c2, c3, c4); // EFLS comes at the end of the read
            }
            0x75 => {
                self.status = ST_PAUSE;
                self.file_read = false;
                set |= EFLS;
            }
            0xe0 => {
                self.auth = if self.is_saturn_disc() { 2 } else if self.disc.is_some() { 1 } else { 0 };
                set |= EFLS;
            }
            0xe1 => {
                answer[1] = self.auth;
            }
            0x90..=0x9f => {
                // MPEG decoder: not fitted
            }
            _ => answer = [u16::from(ST_REJECT) << 8, 0, 0, 0],
        }
        (answer, set)
    }

    fn is_saturn_disc(&mut self) -> bool {
        let Some(d) = self.disc.as_mut() else { return false };
        disc::user_data(d.as_mut(), 0).is_some_and(|s| &s[..16] == b"SEGA SEGASATURN ")
    }

    fn reset_selectors(&mut self) {
        self.filters = std::array::from_fn(Filter::new);
        self.dev_conn = NONE;
    }

    fn reset_selector_flags(&mut self, flags: u8, sel: usize) {
        if flags == 0 {
            if sel < SELECTORS {
                self.delete_sectors(sel, 0, self.parts[sel].len());
            }
            return;
        }
        if flags & 0x04 != 0 {
            for p in 0..SELECTORS {
                self.delete_sectors(p, 0, self.parts[p].len());
            }
        }
        if flags & 0x10 != 0 {
            for (i, f) in self.filters.iter_mut().enumerate() {
                let (t, fo) = (f.true_out, f.false_out);
                *f = Filter::new(i);
                f.true_out = t;
                f.false_out = fo;
            }
        }
        if flags & 0x20 != 0 {
            for (i, f) in self.filters.iter_mut().enumerate() {
                f.true_out = i as u8;
                f.false_out = NONE;
            }
            self.dev_conn = NONE;
        }
    }

    fn begin_transfer(&mut self, data: Vec<u8>, delete: Option<(usize, usize, usize)>) {
        self.xfer = Transfer { data, pos: 0, active: true, delete };
    }

    fn toc(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(408);
        let tracks = self.disc.as_ref().map(|d| d.tracks()).unwrap_or_default();
        let entry = |ctrl: u8, fad: u32| [ctrl << 4 | 1, (fad >> 16) as u8, (fad >> 8) as u8, fad as u8];
        for n in 0..99usize {
            match tracks.get(n) {
                Some(t) => out.extend_from_slice(&entry(if t.audio { 0 } else { 4 }, t.start + 150)),
                None => out.extend_from_slice(&[0xff; 4]),
            }
        }
        let (first, last) = (tracks.first(), tracks.last());
        let ctrl = |t: Option<&disc::TrackInfo>| if t.is_some_and(|t| t.audio) { 0 } else { 4 };
        out.extend_from_slice(&[ctrl(first) << 4 | 1, first.map_or(1, |t| t.number), 0, 0]);
        out.extend_from_slice(&[ctrl(last) << 4 | 1, last.map_or(1, |t| t.number), 0, 0]);
        let end = self.disc.as_ref().map_or(0, |d| d.end()) + 150;
        out.extend_from_slice(&entry(ctrl(last), end));
        out
    }

    fn session_info(&mut self, session: u8) -> [u16; 4] {
        let mut a = self.st();
        let end = self.disc.as_ref().map_or(0, |d| d.end()) + 150;
        if session == 0 {
            // the number of sessions and the lead-out of the last
            a[1] = 0;
            a[2] = 0x0100 | (end >> 16) as u16;
            a[3] = end as u16;
        } else {
            // The first session starts at FAD 0 (not 150): libraries add this to the sector numbers of the file system
            // (the volume descriptor is at 166 + the start of the last session).
            a[1] = 0;
            a[2] = 0x0100;
            a[3] = 0;
        }
        a
    }

    // ---- reading --------------------------------------------------------------------------------------------

    fn cmd_play(&mut self, c1: u16, c2: u16, c3: u16, c4: u16) -> [u16; 4] {
        if self.disc.is_none() {
            return self.st();
        }
        let mode = (c3 >> 8) as u8;
        let fad_mode = c1 & 0x80 != 0;
        let start_raw = u32::from(c1 & 0x7f) << 16 | u32::from(c2);
        let end_raw = u32::from(c3 & 0x7f) << 16 | u32::from(c4);
        if fad_mode {
            // All ones for the start means "from where it is"; all ones for the length, "to where it was set to".
            let resume = c1 & 0x7f == 0x7f && c2 == 0xffff;
            let keep_end = c3 & 0x7f == 0x7f && c4 == 0xffff;
            if !resume {
                self.fad = start_raw;
            }
            if !keep_end {
                self.play_end = self.fad + end_raw;
            }
            self.play_start = self.fad;
        } else {
            // by track: the high byte of CR2 is the track, the low byte the index
            let track = (c2 >> 8) as u8;
            let end_track = (c4 >> 8) as u8;
            let tracks = self.disc.as_ref().unwrap().tracks();
            if let Some(t) = tracks.iter().find(|t| t.number == track.max(1)) {
                self.fad = t.start + 150;
                self.play_start = self.fad;
                let e = tracks.iter().find(|t| t.number == end_track.max(track.max(1))).unwrap_or(t);
                self.play_end = e.end + 150;
            }
        }
        self.repeat = mode & 0xf;
        self.repeats_left = 0;
        self.speed = if c1 & 0x10 != 0 { 1 } else { self.speed };
        self.status = ST_PLAY;
        self.file_read = false;
        self.seek_left = SEEK_CYCLES;
        self.sector_left = 0;
        self.hirq &= !(PEND | CSCT);
        self.st()
    }

    fn cmd_seek(&mut self, c1: u16, c2: u16) -> [u16; 4] {
        if self.disc.is_none() {
            return self.st();
        }
        if c1 & 0x80 != 0 {
            let fad = u32::from(c1 & 0x7f) << 16 | u32::from(c2);
            if fad != 0x7f_ffff {
                self.fad = fad;
            }
            self.play_end = self.fad;
            self.status = ST_PAUSE;
        } else if (c1 & 0xff) == 0 && c2 == 0 {
            self.status = ST_STANDBY;
        } else {
            self.status = ST_PAUSE;
        }
        self.st()
    }

    /// One sector comes off the disc: through the selectors into a partition.
    fn read_sector(&mut self) {
        let fad = self.fad;
        let Some(disc) = self.disc.as_mut() else { return };
        let mut raw = Box::new([0u8; SECTOR]);
        if !disc.read(fad.saturating_sub(150), &mut raw) {
            self.status = ST_ERROR;
            return;
        }
        let (_, audio) = self.track_at(fad);
        self.fad += 1;
        if audio {
            // Audio goes to the sound chip, not the buffers.
            for s in raw.chunks_exact(4) {
                self.cdda.push([i16::from_le_bytes([s[0], s[1]]), i16::from_le_bytes([s[2], s[3]])]);
            }
        } else {
            let (fnum, chan, sm, ci) =
                if raw[15] == 2 { (raw[16], raw[17], raw[18], raw[19]) } else { (0, 0, 0, 0) };
            let sector = Sector { fad, fnum, chan, sm, ci, raw };
            self.route(sector);
        }
        self.hirq |= CSCT;
        if self.fad >= self.play_end {
            if self.repeat != 0 && (self.repeat == 0xf || self.repeats_left < self.repeat) {
                self.repeats_left += 1;
                self.fad = self.play_start;
            } else {
                self.status = ST_PAUSE;
                self.hirq |= PEND;
                if self.file_read {
                    self.hirq |= EFLS;
                    self.file_read = false;
                }
            }
        }
        self.irq_update();
    }

    /// Sends a sector down the chain of selectors from the drive's connection.
    fn route(&mut self, sector: Sector) {
        let mut at = self.dev_conn;
        let mut hops = 0;
        while (at as usize) < SELECTORS && hops < SELECTORS {
            let f = self.filters[at as usize];
            if f.passes(&sector) {
                let p = f.true_out;
                if (p as usize) < SELECTORS {
                    if self.stored >= BUFFER_SECTORS {
                        self.hirq |= BFUL;
                        self.fad -= 1; // the drive waits: the sector is read again once there is room
                        return;
                    }
                    self.last_part = p;
                    self.parts[p as usize].push(sector);
                    self.stored += 1;
                }
                return;
            }
            at = f.false_out;
            hops += 1;
        }
    }

    fn words_of(&self, p: usize, first: usize, n: usize) -> u32 {
        let Some(part) = self.parts.get(p) else { return 0 };
        let n = if n == 0xffff { part.len().saturating_sub(first) } else { n };
        let (_, len) = sector_bytes(self.get_len);
        (n.min(part.len().saturating_sub(first)) * len / 2) as u32
    }

    /// The bytes of `n` sectors of a partition from `first`, and how many that was.
    fn sector_data(&self, p: usize, first: usize, n: usize) -> Option<(Vec<u8>, usize)> {
        let part = self.parts.get(p)?;
        if first > part.len() {
            return None;
        }
        let n = if n == 0xffff { part.len() - first } else { n.min(part.len() - first) };
        let (off, len) = sector_bytes(self.get_len);
        let mut out = Vec::with_capacity(n * len);
        for s in &part[first..first + n] {
            if self.get_len == 0 && s.raw[15] == 2 {
                out.extend_from_slice(&s.raw[24..24 + 2048]);
            } else {
                out.extend_from_slice(&s.raw[off..off + len]);
            }
        }
        Some((out, n))
    }

    fn delete_sectors(&mut self, p: usize, first: usize, n: usize) {
        let Some(part) = self.parts.get_mut(p) else { return };
        if first >= part.len() {
            return;
        }
        let n = n.min(part.len() - first);
        part.drain(first..first + n);
        self.stored -= n;
        if self.stored < BUFFER_SECTORS {
            self.hirq &= !BFUL;
        }
    }

    fn copy_sectors(&mut self, dst_filter: usize, first: usize, p: usize, n: usize, remove: bool) {
        let Some(part) = self.parts.get(p) else { return };
        if first >= part.len() {
            return;
        }
        let n = if n == 0xffff { part.len() - first } else { n.min(part.len() - first) };
        let moved: Vec<Sector> = part[first..first + n].to_vec();
        if remove {
            self.delete_sectors(p, first, n);
        }
        for s in moved {
            let saved = self.dev_conn;
            self.dev_conn = dst_filter.min(NONE as usize) as u8;
            self.route(s);
            self.dev_conn = saved;
        }
    }

    // ---- the file system --------------------------------------------------------------------------------------

    fn change_directory(&mut self, fid: u32) -> bool {
        let Some(d) = self.disc.as_mut() else { return false };
        if fid == 0x00ff_ffff {
            return match disc::read_root(d.as_mut()) {
                Some(entries) => {
                    self.dir = entries;
                    self.number_files();
                    true
                }
                None => false,
            };
        }
        let Some(e) = self.dir.get(fid as usize).cloned() else { return false };
        if !e.directory {
            return false;
        }
        self.dir = disc::read_directory(d.as_mut(), e.fad - 150, e.size);
        self.number_files();
        true
    }

    fn number_files(&mut self) {
        for (i, e) in self.dir.iter_mut().enumerate() {
            e.number = i as u8;
        }
    }

    fn file_info(&self, fid: u32) -> Vec<u8> {
        let entry = |e: &FileEntry| {
            let mut v = Vec::with_capacity(12);
            v.extend_from_slice(&e.fad.to_be_bytes());
            v.extend_from_slice(&e.size.to_be_bytes());
            v.extend_from_slice(&[e.unit_size, e.gap_size, e.number, if e.directory { 2 } else { 0 }]);
            v
        };
        if fid == 0x00ff_ffff {
            self.dir.iter().skip(2).flat_map(entry).collect()
        } else {
            self.dir.get(fid as usize).map(entry).unwrap_or_else(|| vec![0; 12])
        }
    }

    fn cmd_read_file(&mut self, c1: u16, c2: u16, c3: u16, c4: u16) -> [u16; 4] {
        let fid = u32::from(c3 & 0xff) << 16 | u32::from(c4);
        let offset = u32::from(c1 & 0xff) << 16 | u32::from(c2);
        let selector = (c3 >> 8) as u8;
        let Some(e) = self.dir.get(fid as usize).cloned() else {
            return [u16::from(ST_REJECT) << 8, 0, 0, 0];
        };
        if selector != NONE {
            self.dev_conn = selector;
        }
        let sectors = e.size.div_ceil(2048);
        self.fad = e.fad + offset;
        self.play_start = self.fad;
        self.play_end = e.fad + sectors;
        self.status = ST_PLAY;
        self.file_read = true;
        self.repeat = 0;
        self.seek_left = SEEK_CYCLES;
        self.hirq &= !(PEND | CSCT | EFLS);
        self.st()
    }

    // ---- time -----------------------------------------------------------------------------------------------

    pub fn tick(&mut self, cycles: u32) {
        self.cycles += u64::from(cycles);
        // The drive reports its state 75 times a second (SCDQ): when no command is under way and the last answer has
        // been read (or has waited two periods), the report replaces CR1-CR4, with the periodic flag in the status.
        // Games read the registers without a command to follow the drive.
        if self.scdq_left > cycles {
            self.scdq_left -= cycles;
        } else {
            self.scdq_left = CLOCK / 75 - (cycles - self.scdq_left).min(CLOCK / 75 - 1);
            self.hirq |= SCDQ;
            if self.pending.is_none() {
                if self.unread == 0 || self.unread >= 3 {
                    self.resp = self.status_regs();
                    self.resp[0] |= PERIODIC;
                    self.unread = 0;
                } else {
                    self.unread += 1;
                }
            }
            self.irq_update();
        }
        if let Some((answer, set, left)) = self.pending {
            if left > cycles {
                self.pending = Some((answer, set, left - cycles));
            } else {
                self.pending = None;
                self.resp = answer;
                self.unread = 1;
                self.hirq |= set;
                self.irq_update();
            }
        }
        if self.status == ST_PLAY && self.disc.is_some() && self.pending.is_none() {
            let mut left = cycles;
            while left > 0 && self.status == ST_PLAY {
                if self.seek_left > 0 {
                    let d = self.seek_left.min(left);
                    self.seek_left -= d;
                    left -= d;
                    continue;
                }
                if self.sector_left == 0 {
                    self.sector_left = CLOCK / (75 * self.speed);
                }
                let d = self.sector_left.min(left);
                self.sector_left -= d;
                left -= d;
                if self.sector_left == 0 {
                    if self.hirq & BFUL != 0 {
                        // the buffers are full: the drive holds
                        self.sector_left = 1;
                        break;
                    }
                    self.read_sector();
                }
            }
        }
    }
}

/// The block's state: registers, the running command, the selectors and the sectors in the buffers, the transfer and
/// the directory. The disc itself is not part of it (the host puts the same disc back).
impl State for CdBlock {
    fn save(&self, out: &mut Vec<u8>) {
        self.hirq.save(out);
        self.mask.save(out);
        self.cr.save(out);
        self.resp.save(out);
        match &self.pending {
            Some((answer, set, left)) => {
                true.save(out);
                answer.save(out);
                set.save(out);
                left.save(out);
            }
            None => false.save(out),
        }
        for v in [self.status, self.repeat, self.repeats_left, self.speed as u8, self.dev_conn, self.get_len, self.put_len, self.last_part] {
            v.save(out);
        }
        for v in [self.fad, self.play_start, self.play_end, self.seek_left, self.sector_left, self.scdq_left, self.actual_size] {
            v.save(out);
        }
        self.file_read.save(out);
        self.auth.save(out);
        self.unread.save(out);
        self.filters.save(out);
        for part in &self.parts {
            (part.len() as u32).save(out);
            for s in part {
                s.fad.save(out);
                s.fnum.save(out);
                s.chan.save(out);
                s.sm.save(out);
                s.ci.save(out);
                out.extend_from_slice(&s.raw[..]);
            }
        }
        self.xfer.data.save(out);
        (self.xfer.pos as u32).save(out);
        self.xfer.active.save(out);
        match self.xfer.delete {
            Some((p, f, n)) => {
                true.save(out);
                for v in [p, f, n] {
                    (v as u32).save(out);
                }
            }
            None => false.save(out),
        }
        (self.dir.len() as u32).save(out);
        for e in &self.dir {
            (e.name.len() as u32).save(out);
            out.extend_from_slice(e.name.as_bytes());
            e.fad.save(out);
            e.size.save(out);
            e.unit_size.save(out);
            e.gap_size.save(out);
            e.number.save(out);
            e.directory.save(out);
        }
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        fn get<T: State + Default>(input: &mut &[u8]) -> Result<T, BadState> {
            let mut v = T::default();
            v.load(input)?;
            Ok(v)
        }
        self.hirq = get(input)?;
        self.mask = get(input)?;
        self.cr = get(input)?;
        self.resp = get(input)?;
        self.pending = if get::<bool>(input)? { Some((get(input)?, get(input)?, get(input)?)) } else { None };
        self.status = get(input)?;
        self.repeat = get(input)?;
        self.repeats_left = get(input)?;
        self.speed = u32::from(get::<u8>(input)?);
        self.dev_conn = get(input)?;
        self.get_len = get(input)?;
        self.put_len = get(input)?;
        self.last_part = get(input)?;
        self.fad = get(input)?;
        self.play_start = get(input)?;
        self.play_end = get(input)?;
        self.seek_left = get(input)?;
        self.sector_left = get(input)?;
        self.scdq_left = get(input)?;
        self.actual_size = get(input)?;
        self.file_read = get(input)?;
        self.auth = get(input)?;
        self.unread = get(input)?;
        self.filters.load(input)?;
        self.stored = 0;
        for p in 0..SELECTORS {
            let n: u32 = get(input)?;
            if n as usize > BUFFER_SECTORS {
                return Err(BadState);
            }
            self.parts[p].clear();
            for _ in 0..n {
                let (fad, fnum, chan, sm, ci) = (get(input)?, get(input)?, get(input)?, get(input)?, get(input)?);
                let raw: Box<[u8; SECTOR]> = savestate::take(input, SECTOR)?.to_vec().into_boxed_slice().try_into().map_err(|_| BadState)?;
                self.parts[p].push(Sector { fad, fnum, chan, sm, ci, raw });
                self.stored += 1;
            }
        }
        self.xfer.data = get(input)?;
        self.xfer.pos = get::<u32>(input)? as usize;
        self.xfer.active = get(input)?;
        self.xfer.delete = if get::<bool>(input)? {
            Some((get::<u32>(input)? as usize, get::<u32>(input)? as usize, get::<u32>(input)? as usize))
        } else {
            None
        };
        let n: u32 = get(input)?;
        self.dir.clear();
        for _ in 0..n.min(100_000) {
            let len = get::<u32>(input)? as usize;
            let name = String::from_utf8_lossy(savestate::take(input, len)?).into_owned();
            self.dir.push(FileEntry {
                name,
                fad: get(input)?,
                size: get(input)?,
                unit_size: get(input)?,
                gap_size: get(input)?,
                number: get(input)?,
                directory: get(input)?,
            });
        }
        self.irq_line = self.hirq & self.mask != 0;
        self.irq_edge = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::{MemDisc, tests::test_iso};

    fn cmd(cd: &mut CdBlock, c: [u16; 4]) -> [u16; 4] {
        cd.write16(0x08, !CMOK);
        for (i, v) in c.iter().enumerate() {
            cd.write16(0x18 + 4 * i as u32, *v);
        }
        assert_eq!(cd.read16(0x08) & CMOK, 0, "busy until the command is done");
        cd.tick(COMMAND_CYCLES);
        assert_eq!(cd.read16(0x08) & CMOK, CMOK);
        [cd.read16(0x18), cd.read16(0x1c), cd.read16(0x20), cd.read16(0x24)]
    }

    fn disc_with_files() -> CdBlock {
        let mut cd = CdBlock::new();
        cd.insert(Some(Box::new(MemDisc::new(test_iso()))));
        cd
    }

    fn play_ticks(cd: &mut CdBlock, sectors: u32) {
        cd.tick(SEEK_CYCLES + sectors * (CLOCK / 150) + 10);
    }

    #[test]
    fn get_status_answers_after_the_commands_time_and_a_missing_disc_says_so() {
        let mut cd = CdBlock::new();
        assert_eq!(cmd(&mut cd, [0, 0, 0, 0])[0] >> 8, u16::from(ST_NODISC));
        let mut cd = disc_with_files();
        let r = cmd(&mut cd, [0, 0, 0, 0]);
        assert_eq!(r[0] >> 8, u16::from(ST_PAUSE));
        assert_eq!(r[1] >> 8, 0x41, "a data track");
    }

    #[test]
    fn play_fills_a_partition_and_the_sectors_come_out_through_the_data_register() {
        let mut cd = disc_with_files();
        cmd(&mut cd, [0x3000, 0, 0, 0]); // CD device -> filter 0
        let r = cmd(&mut cd, [0x1080, 169, 0x0080, 3]); // FAD 169 for 3 sectors: the file
        assert_eq!(r[0] >> 8, u16::from(ST_PLAY));
        play_ticks(&mut cd, 3);
        assert_ne!(cd.hirq & CSCT, 0);
        assert_ne!(cd.hirq & PEND, 0);
        assert_eq!(cmd(&mut cd, [0x5100, 0, 0, 0])[3], 3, "three sectors in partition 0");
        assert_eq!(cmd(&mut cd, [0x3200, 0, 0, 0])[2] >> 8, 0, "the last one went to partition 0");
        // get all three, 2048 bytes each
        let r = cmd(&mut cd, [0x6100, 0, 0, 3]);
        assert_eq!(r[1], 3 * 1024, "words");
        assert_ne!(cd.hirq & DRDY, 0);
        assert_eq!(cd.read_dtr32() >> 24, 19, "the first byte of sector 19");
        for _ in 1..512 {
            cd.read_dtr32();
        }
        assert_eq!(cd.read_dtr32() >> 24, 20);
        let r = cmd(&mut cd, [0x0600, 0, 0, 0]);
        assert_eq!(r[1], 513 * 2, "words read so far");
        assert_eq!(cd.hirq & DRDY, 0);
        // delete two, one is left
        cmd(&mut cd, [0x6200, 0, 0, 2]);
        assert_eq!(cmd(&mut cd, [0x5100, 0, 0, 0])[3], 1);
    }

    #[test]
    fn a_filter_range_keeps_only_its_sectors_and_a_false_output_reroutes_the_rest() {
        let mut cd = disc_with_files();
        cmd(&mut cd, [0x3000, 0, 0, 0]);
        // filter 0: FAD 170..171 -> partition 0; the others go to filter 1 -> partition 1
        cmd(&mut cd, [0x4000, 170, 0x0000, 1]);
        cmd(&mut cd, [0x4400 | 0x40, 0, 0, 0]);
        cmd(&mut cd, [0x4600 | 3, 0x0001, 0x0000, 0]); // filter 0: true -> 0, false -> 1
        cmd(&mut cd, [0x4600 | 1, 0x0100, 0x0100, 0]); // filter 1: true -> partition 1
        cmd(&mut cd, [0x1080, 169, 0x0080, 3]);
        play_ticks(&mut cd, 3);
        assert_eq!(cmd(&mut cd, [0x5100, 0, 0, 0])[3], 1);
        assert_eq!(cmd(&mut cd, [0x5100, 0, 0x0100, 0])[3], 2);
    }

    #[test]
    fn the_file_system_commands_walk_the_iso_and_read_a_file() {
        let mut cd = disc_with_files();
        cd.write16(0x0c, EFLS);
        cmd(&mut cd, [0x7000, 0, 0x00ff, 0xffff]); // root
        assert_ne!(cd.hirq & EFLS, 0);
        assert!(cd.take_irq(), "the CD block's interrupt line rose");
        let r = cmd(&mut cd, [0x7200, 0, 0, 0]);
        assert_eq!(r[1], 3, "., .. and A.BIN");
        // file information of id 2
        let r = cmd(&mut cd, [0x7300, 0, 0, 2]);
        assert_eq!(r[1], 6);
        let (a, b) = (cd.read_dtr32(), cd.read_dtr32());
        assert_eq!((a, b), (169, 5000));
        let c = cd.read_dtr32();
        assert_eq!(c >> 24, 0, "unit size");
        cmd(&mut cd, [0x0600, 0, 0, 0]);
        // read the file into filter 0's partition
        cmd(&mut cd, [0x3000, 0, 0, 0]);
        cd.write16(0x08, !(EFLS | PEND));
        cmd(&mut cd, [0x7400, 0, 0x0000, 2]);
        play_ticks(&mut cd, 3);
        assert_ne!(cd.hirq & EFLS, 0, "the file is read");
        assert_eq!(cmd(&mut cd, [0x5100, 0, 0, 0])[3], 3);
    }

    #[test]
    fn toc_and_authentication_answer_for_a_data_disc() {
        let mut cd = disc_with_files();
        let r = cmd(&mut cd, [0x0200, 0, 0, 0]);
        assert_eq!(r[1], 204);
        assert_eq!(cd.read_dtr32(), 0x4100_0096, "track 1: data, FAD 150");
        cmd(&mut cd, [0x0600, 0, 0, 0]);
        cmd(&mut cd, [0xe000, 0, 0, 0]);
        assert_eq!(cmd(&mut cd, [0xe100, 0, 0, 0])[1], 1, "not a Saturn disc");
    }

    #[test]
    fn the_buffer_fills_and_stops_the_drive() {
        let mut data = vec![0u8; 2048 * 300];
        data[0] = 1;
        let mut cd = CdBlock::new();
        cd.insert(Some(Box::new(MemDisc::new(data))));
        cmd(&mut cd, [0x3000, 0, 0, 0]);
        cmd(&mut cd, [0x1080, 150, 0x0080, 300]);
        play_ticks(&mut cd, 260);
        assert_ne!(cd.hirq & BFUL, 0);
        assert_eq!(cmd(&mut cd, [0x5000, 0, 0, 0])[1], 0, "no free blocks");
        cmd(&mut cd, [0x6200, 0, 0, 0xffff]); // delete everything
        assert_eq!(cd.hirq & BFUL, 0);
    }
}
