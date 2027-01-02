use crate::loader::{ENTRY, PAGE, Program};
use nds::cpu::Bus;
use savestate::{BadState, State, take};
use std::sync::Arc;

pub const STACK: u32 = 0x1000_0000;
pub const HEAP: u32 = 0x0800_0000;
pub const LINEAR: u32 = 0x1400_0000;
pub const TLS: u32 = 0x1ff8_2000;
pub const VRAM: u32 = 0x1f00_0000;
const MAX_DIRTY: usize = (72 << 20) / PAGE;

type Block = [u8; PAGE];
type Table = Box<[Option<Box<Block>>]>;
const ZERO: Block = [0; PAGE];

/// A two-level page table. Untouched program pages refer to the relocated
/// file, untouched RAM to a single zero page. A snapshot only needs overrides.
pub struct Memory {
    pub program: Arc<Program>,
    tables: Vec<Option<Table>>,
    dirty: usize,
    pub abort: Option<u32>,
}

impl Memory {
    pub fn new(program: Arc<Program>) -> Self {
        Self {
            program,
            tables: (0..512).map(|_| None).collect(),
            dirty: 0,
            abort: None,
        }
    }

    pub fn writable(&self, addr: u32) -> bool {
        (self.program.rw_start..self.program.end).contains(&addr)
            || (HEAP..LINEAR + 0x400_0000).contains(&addr)
            || (VRAM..VRAM + 0x60_0000).contains(&addr)
            || (0x1ff8_0000..0x1ff8_4000).contains(&addr)
    }

    fn initial(&self, a: u32) -> &[u8] {
        let start = (a & !0xfff).wrapping_sub(ENTRY) as usize;
        if start < self.program.data.len() {
            &self.program.data[start..start + PAGE]
        } else {
            &ZERO
        }
    }

    #[inline]
    fn page(&self, a: u32) -> &[u8] {
        if let Some(Some(table)) = self.tables.get((a >> 20) as usize)
            && let Some(data) = &table[(a >> 12 & 255) as usize]
        {
            return &data[..];
        }
        self.initial(a)
    }

    fn write_page(&mut self, a: u32) -> Option<&mut Block> {
        if !self.writable(a) {
            self.abort = Some(a);
            return None;
        }
        let table =
            self.tables[(a >> 20) as usize].get_or_insert_with(|| (0..256).map(|_| None).collect());
        let page = &mut table[(a >> 12 & 255) as usize];
        if page.is_none() {
            if self.dirty >= MAX_DIRTY {
                self.abort = Some(a);
                return None;
            }
            let start = (a & !0xfff).wrapping_sub(ENTRY) as usize;
            let mut data = Box::new(ZERO);
            if start < self.program.data.len() {
                data.copy_from_slice(&self.program.data[start..start + PAGE]);
            }
            *page = Some(data);
            self.dirty += 1;
        }
        page.as_deref_mut()
    }

    pub fn release(&mut self, addr: u32, size: u32) {
        for a in (addr..addr.saturating_add(size)).step_by(PAGE) {
            if let Some(Some(table)) = self.tables.get_mut((a >> 20) as usize)
                && table[(a >> 12 & 255) as usize].take().is_some()
            {
                self.dirty -= 1;
            }
        }
    }

    #[inline]
    pub fn byte(&self, a: u32) -> u8 {
        self.page(a)[a as usize & 4095]
    }

    #[inline]
    pub fn read<const N: usize>(&self, a: u32) -> [u8; N] {
        let i = a as usize & 4095;
        if i + N <= PAGE {
            return self.page(a)[i..i + N].try_into().unwrap();
        }
        std::array::from_fn(|i| self.byte(a.wrapping_add(i as u32)))
    }

    #[inline]
    pub fn word(&self, a: u32) -> u32 {
        u32::from_le_bytes(self.read(a))
    }

    pub fn write(&mut self, mut a: u32, mut data: &[u8]) {
        while !data.is_empty() {
            let Some(page) = self.write_page(a) else {
                break;
            };
            let i = a as usize & 4095;
            let n = (PAGE - i).min(data.len());
            page[i..i + n].copy_from_slice(&data[..n]);
            data = &data[n..];
            a = a.wrapping_add(n as u32);
        }
    }

    pub fn dma(&mut self, mut src: u32, mut dst: u32, mut len: usize) {
        let mut buf = [0; PAGE];
        while len != 0 && self.abort.is_none() {
            let i = src as usize & 4095;
            let n = (PAGE - i).min(len);
            buf[..n].copy_from_slice(&self.page(src)[i..i + n]);
            self.write(dst, &buf[..n]);
            len -= n;
            src = src.wrapping_add(n as u32);
            dst = dst.wrapping_add(n as u32);
        }
    }
}

impl Bus for Memory {
    fn read8(&mut self, a: u32) -> u8 {
        self.byte(a)
    }
    fn read16(&mut self, a: u32) -> u16 {
        u16::from_le_bytes(self.read(a))
    }
    fn read32(&mut self, a: u32) -> u32 {
        self.word(a)
    }
    fn write8(&mut self, a: u32, v: u8) {
        self.write(a, &[v])
    }
    fn write16(&mut self, a: u32, v: u16) {
        self.write(a, &v.to_le_bytes())
    }
    fn write32(&mut self, a: u32, v: u32) {
        self.write(a, &v.to_le_bytes())
    }
}

impl State for Memory {
    fn save(&self, out: &mut Vec<u8>) {
        self.dirty.save(out);
        for (i, t) in self.tables.iter().enumerate() {
            let Some(table) = t else { continue };
            for (j, p) in table.iter().enumerate() {
                if let Some(bytes) = p {
                    (((i << 20) | (j << 12)) as u32).save(out);
                    out.extend_from_slice(&bytes[..]);
                }
            }
        }
        self.abort.save(out);
    }

    // Always invoked on a fresh table. Entries must be strictly ordered.
    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut n = 0usize;
        n.load(input)?;
        if n > MAX_DIRTY {
            return Err(BadState);
        }
        let mut prev = 0;
        for _ in 0..n {
            let mut a = 0u32;
            a.load(input)?;
            if a <= prev || a & 4095 != 0 {
                return Err(BadState);
            }
            prev = a;
            self.write_page(a)
                .ok_or(BadState)?
                .copy_from_slice(take(input, PAGE)?);
        }
        self.abort.load(input)
    }
}
