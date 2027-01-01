//! The BIOS's backup library: what a game reaches through the pointers at `0x06000354` (a table of the library's
//! routines) and `0x06000358` (`BUP_Init`) to keep saves in the console's 32 KB of backup RAM.
//!
//! The memory is 512 blocks of 64 bytes. Block 0 holds the text `BackUpRam Format` four times, block 1 is not
//! used, and a save takes a header block and as many more blocks as it needs:
//!
//! ```text
//! header block   00  80 00 00 00        tag
//!                04  file name, 11 bytes (the 12th is zero)
//!                10  comment, 10 bytes
//!                1A  language
//!                1B  date, 3 bytes, minutes since 1980-01-01
//!                1E  data size in bytes, 4 bytes
//!                22  the stream
//! other blocks   00  00 00 00 00        tag
//!                04  the stream goes on
//! ```
//!
//! The stream is the numbers of the save's other blocks (16 bits each, in the order the stream passes through
//! them), a zero, and then the data. A block no save names is free. Everything is big-endian.
use crate::machine::Hw;
use crate::sh2::Sh2;

pub const BLOCK: usize = 64;
pub const BLOCKS: usize = 512;
/// Blocks 0 and 1 hold the format text and nothing else.
const FIRST_FREE: usize = 2;
const MAGIC: &[u8; 16] = b"BackUpRam Format";
/// Where the stream starts in the header block, and in the others; and how many bytes of it each holds.
const HEAD_AT: usize = 0x22;
const HEAD_ROOM: usize = BLOCK - HEAD_AT;
const CONT_AT: usize = 4;
const CONT_ROOM: usize = BLOCK - CONT_AT;

// The library's answers.
pub const OK: u32 = 0;
pub const NON: u32 = 1;
pub const UNFORMAT: u32 = 2;
pub const WRITE_PROTECT: u32 = 3;
pub const NOT_ENOUGH_MEMORY: u32 = 4;
pub const NOT_FOUND: u32 = 5;
pub const FOUND: u32 = 6;
pub const NO_MATCH: u32 = 7;
pub const BROKEN: u32 = 8;

/// The blocks a save of `size` bytes takes: the header, and the others until the list of them, its zero and the data
/// fit in what the blocks hold.
pub fn blocks_for(size: usize) -> usize {
    // HEAD_ROOM + CONT_ROOM * k >= 2 * (k + 1) + size
    1 + size.saturating_sub(HEAD_ROOM - 2).div_ceil(CONT_ROOM - 2)
}

/// A save's directory entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Info {
    pub name: [u8; 11],
    pub comment: [u8; 10],
    pub language: u8,
    /// Minutes since 1980-01-01, 24 bits.
    pub date: u32,
    pub size: u32,
}

/// A name as the library compares it: whatever follows the first zero byte does not count.
pub fn name_of(bytes: &[u8]) -> [u8; 11] {
    let mut out = [0u8; 11];
    for (o, &b) in out.iter_mut().zip(bytes) {
        if b == 0 {
            break;
        }
        *o = b;
    }
    out
}

#[derive(Clone, Debug)]
pub struct Save {
    pub head: usize,
    pub info: Info,
    /// The other blocks, in stream order.
    pub rest: Vec<usize>,
    /// Whether the stream could be followed to the end of the data.
    pub sound: bool,
}

impl Save {
    pub fn blocks(&self) -> usize {
        1 + self.rest.len()
    }
}

/// The save memory, borrowed.
pub struct Bup<'a> {
    mem: &'a mut [u8],
}

fn stream_at(mem: &[u8], head: usize, rest: &[usize], p: usize) -> Option<usize> {
    if p < HEAD_ROOM {
        return Some(head * BLOCK + HEAD_AT + p);
    }
    let q = p - HEAD_ROOM;
    let b = *rest.get(q / CONT_ROOM)?;
    let at = b * BLOCK + CONT_AT + q % CONT_ROOM;
    (at < mem.len()).then_some(at)
}

impl<'a> Bup<'a> {
    pub fn new(mem: &'a mut [u8]) -> Self {
        assert!(mem.len() >= BLOCK * BLOCKS);
        Self { mem }
    }

    pub fn formatted(&self) -> bool {
        &self.mem[..16] == MAGIC
    }

    pub fn format(&mut self) {
        self.mem[..BLOCK * BLOCKS].fill(0);
        for i in 0..4 {
            self.mem[i * 16..i * 16 + 16].copy_from_slice(MAGIC);
        }
    }

    fn parse(&self, head: usize) -> Save {
        let b = &self.mem[head * BLOCK..(head + 1) * BLOCK];
        let mut name = [0u8; 11];
        name.copy_from_slice(&b[4..15]);
        let mut comment = [0u8; 10];
        comment.copy_from_slice(&b[0x10..0x1a]);
        let info = Info {
            name,
            comment,
            language: b[0x1a],
            date: u32::from(b[0x1b]) << 16 | u32::from(b[0x1c]) << 8 | u32::from(b[0x1d]),
            size: u32::from_be_bytes([b[0x1e], b[0x1f], b[0x20], b[0x21]]),
        };
        let mut rest = Vec::new();
        let mut sound = false;
        let mut used = [false; BLOCKS];
        used[head] = true;
        let mut i = 0;
        while i <= BLOCKS {
            let (Some(hi), Some(lo)) = (stream_at(self.mem, head, &rest, 2 * i), stream_at(self.mem, head, &rest, 2 * i + 1)) else { break };
            let n = usize::from(self.mem[hi]) << 8 | usize::from(self.mem[lo]);
            if n == 0 {
                sound = 2 * (i + 1) + info.size as usize <= HEAD_ROOM + CONT_ROOM * rest.len();
                break;
            }
            if !(FIRST_FREE..BLOCKS).contains(&n) || used[n] {
                break;
            }
            used[n] = true;
            rest.push(n);
            i += 1;
        }
        Save { head, info, rest, sound }
    }

    /// Every save, by the block of its header.
    pub fn saves(&self) -> Vec<Save> {
        (FIRST_FREE..BLOCKS).filter(|&b| self.mem[b * BLOCK..b * BLOCK + 4] == [0x80, 0, 0, 0]).map(|b| self.parse(b)).collect()
    }

    fn used(&self) -> [bool; BLOCKS] {
        let mut used = [false; BLOCKS];
        used[0] = true;
        used[1] = true;
        for s in self.saves() {
            used[s.head] = true;
            for &b in &s.rest {
                used[b] = true;
            }
        }
        used
    }

    pub fn free_blocks(&self) -> usize {
        self.used().iter().filter(|u| !**u).count()
    }

    pub fn find(&self, name: &[u8; 11]) -> Option<Save> {
        self.saves().into_iter().find(|s| &s.info.name == name)
    }

    /// Total bytes, blocks, bytes a block holds, the most bytes one new save could have, free blocks and how many
    /// saves of `size` bytes would still fit.
    pub fn stat(&self, size: usize) -> [u32; 6] {
        let free = self.free_blocks();
        let one = if free == 0 { 0 } else { HEAD_ROOM - 2 + (CONT_ROOM - 2) * (free - 1) };
        [(BLOCK * BLOCKS) as u32, BLOCKS as u32, BLOCK as u32, one as u32, free as u32, (free / blocks_for(size)) as u32]
    }

    /// The saves whose names start with `prefix`.
    pub fn dir(&self, prefix: &[u8]) -> Vec<Save> {
        self.saves().into_iter().filter(|s| s.info.name.starts_with(prefix)).collect()
    }

    pub fn read(&self, name: &[u8; 11]) -> Result<Vec<u8>, u32> {
        let s = self.find(name).ok_or(NOT_FOUND)?;
        if !s.sound {
            return Err(BROKEN);
        }
        let first = 2 * (s.rest.len() + 1);
        Ok((0..s.info.size as usize).map(|i| self.mem[stream_at(self.mem, s.head, &s.rest, first + i).unwrap_or(0)]).collect())
    }

    pub fn delete(&mut self, name: &[u8; 11]) -> u32 {
        let Some(s) = self.find(name) else { return NOT_FOUND };
        self.erase(&s);
        OK
    }

    fn erase(&mut self, s: &Save) {
        for &b in std::iter::once(&s.head).chain(&s.rest) {
            self.mem[b * BLOCK..(b + 1) * BLOCK].fill(0);
        }
    }

    /// Writes a save. With `keep_old` a save of the same name stops it (`FOUND`); without, the old one goes first.
    pub fn write(&mut self, info: &Info, data: &[u8], keep_old: bool) -> Result<usize, u32> {
        let old = self.find(&info.name);
        if old.is_some() && keep_old {
            return Err(FOUND);
        }
        let need = blocks_for(data.len());
        let free = self.free_blocks() + old.as_ref().map_or(0, Save::blocks);
        if need > free {
            return Err(NOT_ENOUGH_MEMORY);
        }
        if let Some(old) = old {
            self.erase(&old);
        }
        let used = self.used();
        let mut blocks = (FIRST_FREE..BLOCKS).filter(|&b| !used[b]).take(need);
        let head = blocks.next().ok_or(NOT_ENOUGH_MEMORY)?;
        let rest: Vec<usize> = blocks.collect();
        let b = &mut self.mem[head * BLOCK..(head + 1) * BLOCK];
        b.fill(0);
        b[0] = 0x80;
        b[4..15].copy_from_slice(&info.name);
        b[0x10..0x1a].copy_from_slice(&info.comment);
        b[0x1a] = info.language;
        b[0x1b..0x1e].copy_from_slice(&info.date.to_be_bytes()[1..]);
        b[0x1e..0x22].copy_from_slice(&(data.len() as u32).to_be_bytes());
        for &r in &rest {
            self.mem[r * BLOCK..(r + 1) * BLOCK].fill(0);
        }
        let mut stream: Vec<u8> = rest.iter().flat_map(|&r| (r as u16).to_be_bytes()).collect();
        stream.extend_from_slice(&[0, 0]);
        stream.extend_from_slice(data);
        for (p, &byte) in stream.iter().enumerate() {
            let at = stream_at(self.mem, head, &rest, p).ok_or(NOT_ENOUGH_MEMORY)?;
            self.mem[at] = byte;
        }
        Ok(need)
    }
}

// ---- dates ------------------------------------------------------------------------------------------------------

/// Days from 1970-01-01 to a calendar date (proleptic Gregorian).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

const EPOCH_1980: i64 = 3652;

/// The date of a `BupDate` (years since 1980, month, day, hour, minute) as minutes since 1980-01-01.
pub fn minutes_of(year: u8, month: u8, day: u8, hour: u8, min: u8) -> u32 {
    let days = days_from_civil(1980 + i64::from(year), i64::from(month.clamp(1, 12)), i64::from(day.max(1))) - EPOCH_1980;
    ((days.max(0) * 24 + i64::from(hour)) * 60 + i64::from(min)) as u32 & 0xff_ffff
}

/// Minutes since 1980-01-01 as year (since 1980), month, day, hour, minute and weekday (Sunday is 0).
pub fn date_of(minutes: u32) -> [u8; 6] {
    let minutes = i64::from(minutes & 0xff_ffff);
    let days = minutes / 1440;
    let (y, m, d) = civil_from_days(days + EPOCH_1980);
    let rem = minutes % 1440;
    // 1980-01-01 was a Tuesday
    [(y - 1980) as u8, m as u8, d as u8, (rem / 60) as u8, (rem % 60) as u8, ((days + 2) % 7) as u8]
}

// ---- the routines, as the program counter reaches them ------------------------------------------------------------

pub const T_INIT: u32 = 16;
pub const T_SELPART: u32 = 17;
pub const T_FORMAT: u32 = 18;
pub const T_STAT: u32 = 19;
pub const T_WRITE: u32 = 20;
pub const T_READ: u32 = 21;
pub const T_DELETE: u32 = 22;
pub const T_DIR: u32 = 23;
pub const T_VERIFY: u32 = 24;
pub const T_GETDATE: u32 = 25;
pub const T_SETDATE: u32 = 26;

/// The size of a `BupDir` in a program's memory: 12 + 11 bytes of names, the language, the date, the size in
/// bytes and in blocks, padded to a multiple of 4.
const DIR_SIZE: u32 = 36;

fn bytes(hw: &mut Hw, addr: u32, n: usize) -> Vec<u8> {
    (0..n as u32).map(|i| hw.read(0, addr.wrapping_add(i), 1) as u8).collect()
}

fn put_bytes(hw: &mut Hw, addr: u32, data: &[u8]) {
    for (i, &b) in data.iter().enumerate() {
        hw.write(0, addr.wrapping_add(i as u32), 1, u32::from(b));
    }
}

/// A zero-terminated name of at most 11 characters at `addr`.
fn text(hw: &mut Hw, addr: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for i in 0..11 {
        let b = hw.read(0, addr.wrapping_add(i), 1) as u8;
        if b == 0 {
            break;
        }
        out.push(b);
    }
    out
}

fn put_dir(hw: &mut Hw, at: u32, s: &Save) {
    let mut e = [0u8; DIR_SIZE as usize];
    e[..11].copy_from_slice(&s.info.name);
    e[12..22].copy_from_slice(&s.info.comment);
    e[23] = s.info.language;
    e[24..28].copy_from_slice(&s.info.date.to_be_bytes());
    e[28..32].copy_from_slice(&s.info.size.to_be_bytes());
    e[32..34].copy_from_slice(&(s.blocks() as u16).to_be_bytes());
    put_bytes(hw, at, &e);
}

/// Runs routine `trap` (`T_INIT` to `T_SETDATE`) for a program that called it: arguments in r4 to r7, the answer
/// in r0, and back to the caller.
pub fn call(cpu: &mut Sh2, hw: &mut Hw, trap: u32) {
    let [a, b, c, d] = [cpu.r[4], cpu.r[5], cpu.r[6], cpu.r[7]];
    // The routines read and write the program's memory through `hw`, so they work on a copy of the save memory.
    let mut backup = hw.backup.to_vec();
    let r = run(&mut Bup::new(&mut backup), hw, trap, [a, b, c, d]);
    hw.backup.copy_from_slice(&backup);
    cpu.r[0] = r;
    cpu.pc = cpu.pr;
}

fn run(m: &mut Bup, hw: &mut Hw, trap: u32, [a, b, c, d]: [u32; 4]) -> u32 {
    // The date routines need no memory; the others only know the built-in one, device 0.
    match trap {
        T_INIT => {
            // The built-in memory is formatted when the console finds it is not, as at the BIOS's first start. The
            // connection table says what is there: the built-in memory, one partition, and nothing else.
            if !m.formatted() {
                m.format();
            }
            for (i, v) in [1u16, 1, 0, 0, 0, 0].iter().enumerate() {
                hw.write(0, c.wrapping_add(2 * i as u32), 2, u32::from(*v));
            }
            return 0;
        }
        T_GETDATE => {
            let date = date_of(a);
            put_bytes(hw, b, &date);
            return 0;
        }
        T_SETDATE => {
            let f = bytes(hw, a, 5);
            return minutes_of(f[0], f[1], f[2], f[3], f[4]);
        }
        _ => {}
    }
    if a != 0 {
        return NON;
    }
    match trap {
        T_SELPART => {
            if b & 0xffff == 0 {
                OK
            } else {
                NON
            }
        }
        T_FORMAT => {
            m.format();
            OK
        }
        _ if !m.formatted() => {
            if trap == T_DIR {
                0
            } else {
                UNFORMAT
            }
        }
        T_STAT => {
            let st = m.stat(b as usize);
            for (i, v) in st.iter().enumerate() {
                hw.write(0, c.wrapping_add(4 * i as u32), 4, *v);
            }
            OK
        }
        T_WRITE => {
            let e = bytes(hw, b, DIR_SIZE as usize);
            let size = u32::from_be_bytes([e[28], e[29], e[30], e[31]]);
            if size as usize > BLOCK * BLOCKS {
                return NOT_ENOUGH_MEMORY;
            }
            let mut comment = [0u8; 10];
            comment.copy_from_slice(&e[12..22]);
            let info = Info {
                name: name_of(&e[..11]),
                comment,
                language: e[23],
                date: u32::from_be_bytes([e[24], e[25], e[26], e[27]]) & 0xff_ffff,
                size,
            };
            let data = bytes(hw, c, size as usize);
            match m.write(&info, &data, d & 0xff != 0) {
                Ok(blocks) => {
                    hw.write(0, b.wrapping_add(32), 2, blocks as u32);
                    OK
                }
                Err(code) => code,
            }
        }
        T_READ | T_VERIFY => {
            let name = name_of(&text(hw, b));
            match m.read(&name) {
                Ok(data) if trap == T_READ => {
                    put_bytes(hw, c, &data);
                    OK
                }
                Ok(data) => {
                    if bytes(hw, c, data.len()) == data {
                        OK
                    } else {
                        NO_MATCH
                    }
                }
                Err(code) => code,
            }
        }
        T_DELETE => {
            let name = name_of(&text(hw, b));
            m.delete(&name)
        }
        T_DIR => {
            // the names that start with the given one (all of them for none); a table too small gets the count
            // negated, with the first entries in it
            let prefix = if b == 0 { Vec::new() } else { text(hw, b) };
            let found = m.dir(&prefix);
            let room = (c & 0xffff) as usize;
            for (i, s) in found.iter().take(room).enumerate() {
                put_dir(hw, d.wrapping_add(i as u32 * DIR_SIZE), s);
            }
            if found.len() > room { (found.len() as i32).wrapping_neg() as u32 } else { found.len() as u32 }
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh() -> Vec<u8> {
        let mut mem = vec![0xffu8; BLOCK * BLOCKS];
        Bup::new(&mut mem).format();
        mem
    }

    fn info(name: &str, size: usize) -> Info {
        Info { name: name_of(name.as_bytes()), comment: *b"a comment\0", language: 1, date: 0x1234, size: size as u32 }
    }

    #[test]
    fn unformatted_memory_says_so_and_format_writes_the_text_four_times() {
        let mut mem = vec![0xffu8; BLOCK * BLOCKS];
        assert!(!Bup::new(&mut mem).formatted());
        Bup::new(&mut mem).format();
        assert!(Bup::new(&mut mem).formatted());
        assert_eq!(&mem[48..64], b"BackUpRam Format");
        assert!(mem[64..].iter().all(|&b| b == 0));
    }

    #[test]
    fn a_save_of_4096_bytes_takes_72_blocks_as_the_manual_says() {
        assert_eq!(blocks_for(4096), 72);
        assert_eq!(blocks_for(0), 1);
        assert_eq!(blocks_for(28), 1);
        assert_eq!(blocks_for(29), 2);
    }

    #[test]
    fn a_save_comes_back_whole_across_blocks() {
        let mut mem = fresh();
        let mut m = Bup::new(&mut mem);
        let data: Vec<u8> = (0..1000u32).map(|i| (i * 7 + 3) as u8).collect();
        assert_eq!(m.write(&info("SONICR_0001", data.len()), &data, true), Ok(blocks_for(1000)));
        assert_eq!(m.read(&name_of(b"SONICR_0001")), Ok(data));
        assert_eq!(m.free_blocks(), BLOCKS - 2 - blocks_for(1000));
        assert_eq!(m.read(&name_of(b"OTHER")), Err(NOT_FOUND));
    }

    #[test]
    fn writing_a_name_that_exists_is_refused_or_replaces_it() {
        let mut mem = fresh();
        let mut m = Bup::new(&mut mem);
        m.write(&info("SAVE", 100), &[1; 100], true).unwrap();
        assert_eq!(m.write(&info("SAVE", 10), &[2; 10], true), Err(FOUND));
        m.write(&info("SAVE", 10), &[2; 10], false).unwrap();
        assert_eq!(m.read(&name_of(b"SAVE")), Ok(vec![2; 10]));
        assert_eq!(m.saves().len(), 1);
        assert_eq!(m.free_blocks(), BLOCKS - 2 - 1, "the old blocks are free again");
    }

    #[test]
    fn a_full_memory_refuses_and_delete_frees_the_blocks() {
        let mut mem = fresh();
        let mut m = Bup::new(&mut mem);
        let big = vec![9u8; 28 + 58 * (BLOCKS - 3)];
        assert_eq!(blocks_for(big.len()), BLOCKS - 2);
        m.write(&info("BIG", big.len()), &big, true).unwrap();
        assert_eq!(m.free_blocks(), 0);
        assert_eq!(m.write(&info("MORE", 1), &[0], true), Err(NOT_ENOUGH_MEMORY));
        assert_eq!(m.delete(&name_of(b"BIG")), OK);
        assert_eq!(m.delete(&name_of(b"BIG")), NOT_FOUND);
        assert_eq!(m.free_blocks(), BLOCKS - 2);
    }

    #[test]
    fn saves_fill_the_gaps_the_deleted_ones_leave() {
        let mut mem = fresh();
        let mut m = Bup::new(&mut mem);
        for n in ["A", "B", "C"] {
            m.write(&info(n, 200), &[1; 200], true).unwrap();
        }
        m.delete(&name_of(b"B"));
        m.write(&info("D", 200), &[4; 200], true).unwrap();
        assert_eq!(m.read(&name_of(b"A")), Ok(vec![1; 200]));
        assert_eq!(m.read(&name_of(b"C")), Ok(vec![1; 200]));
        assert_eq!(m.read(&name_of(b"D")), Ok(vec![4; 200]));
        let d = m.find(&name_of(b"D")).unwrap();
        assert!(d.head < m.find(&name_of(b"C")).unwrap().head, "D went into B's blocks");
    }

    #[test]
    fn dir_matches_by_prefix_and_stat_counts_what_fits() {
        let mut mem = fresh();
        let mut m = Bup::new(&mut mem);
        for n in ["SONIC_1", "SONIC_2", "OTHER"] {
            m.write(&info(n, 50), &[0; 50], true).unwrap();
        }
        assert_eq!(m.dir(b"SONIC").len(), 2);
        assert_eq!(m.dir(b"").len(), 3);
        let [total, blocks, bs, one, free, fits] = m.stat(336);
        assert_eq!((total, blocks, bs), (32768, 512, 64));
        assert_eq!(free as usize, BLOCKS - 2 - 3 * blocks_for(50));
        assert_eq!(fits, free / blocks_for(336) as u32);
        assert_eq!(one, 28 + 58 * (free - 1));
    }

    #[test]
    fn a_damaged_list_is_reported_broken() {
        let mut mem = fresh();
        let mut m = Bup::new(&mut mem);
        m.write(&info("X", 300), &[5; 300], true).unwrap();
        let head = m.find(&name_of(b"X")).unwrap().head;
        // the first list entry now names a block that does not exist
        m.mem[head * BLOCK + HEAD_AT] = 0xff;
        assert_eq!(m.read(&name_of(b"X")), Err(BROKEN));
    }

    #[test]
    fn dates_round_trip_and_know_the_weekday() {
        assert_eq!(minutes_of(0, 1, 1, 0, 0), 0);
        let m = minutes_of(20, 1, 1, 0, 0);
        assert_eq!(m, 7305 * 1440);
        assert_eq!(date_of(m), [20, 1, 1, 0, 0, 6], "2000-01-01 was a Saturday");
        let m = minutes_of(17, 11, 9, 23, 41);
        assert_eq!(date_of(m), [17, 11, 9, 23, 41, 0], "1997-11-09 was a Sunday");
    }
}
