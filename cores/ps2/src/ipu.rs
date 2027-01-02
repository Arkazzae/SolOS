//! PS2 Image Processing Unit (IPU) hardware registers, FIFO queues and commands.
//!
//! References: ps2tek's IPU register and command specifications, ps2dev's
//! `ps2sdk/common/include/ee_regs.h`, and PCSX2's `pcsx2/IPU/` subsystem.
//! <https://psi-rockin.github.io/ps2tek/#ipu>
//! <https://github.com/ps2dev/ps2sdk/blob/master/common/include/ee_regs.h>
//! <https://github.com/PCSX2/pcsx2/tree/master/pcsx2/IPU>

pub const DEFAULT_INTRA_MATRIX: [u8; 64] = [
    8, 16, 19, 22, 26, 27, 29, 34,
    16, 16, 22, 24, 27, 29, 34, 37,
    19, 22, 26, 27, 29, 34, 34, 38,
    22, 22, 26, 27, 29, 34, 37, 40,
    22, 26, 27, 29, 32, 35, 40, 48,
    26, 27, 29, 32, 35, 40, 48, 58,
    26, 27, 29, 34, 38, 46, 56, 69,
    27, 29, 35, 38, 46, 56, 69, 83,
];

pub const DEFAULT_NON_INTRA_MATRIX: [u8; 64] = [16; 64];

pub const FIFO_CAPACITY: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Fifo<const N: usize> {
    #[serde(with = "serde_big_array::BigArray")]
    data: [u128; N],
    head: usize,
    tail: usize,
    count: usize,
}

impl<const N: usize> Default for Fifo<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Fifo<N> {
    pub const fn new() -> Self {
        Self {
            data: [0; N],
            head: 0,
            tail: 0,
            count: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn is_full(&self) -> bool {
        self.count >= N
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn push(&mut self, val: u128) -> bool {
        if self.count >= N {
            return false;
        }
        self.data[self.tail] = val;
        self.tail = (self.tail + 1) % N;
        self.count += 1;
        true
    }

    pub fn pop(&mut self) -> Option<u128> {
        if self.count == 0 {
            return None;
        }
        let val = self.data[self.head];
        self.head = (self.head + 1) % N;
        self.count -= 1;
        Some(val)
    }

    pub fn peek(&self) -> Option<u128> {
        if self.count == 0 {
            None
        } else {
            Some(self.data[self.head])
        }
    }

    /// Byte offset from the oldest quadword, in EE memory order.
    fn byte(&self, index: usize) -> u8 {
        debug_assert!(index / 16 < self.count);
        let word = self.data[(self.head + index / 16) % N];
        (word >> (8 * (index % 16))) as u8
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.tail = 0;
        self.count = 0;
    }
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Ipu {
    pub in_fifo: Fifo<FIFO_CAPACITY>,
    pub out_fifo: Fifo<FIFO_CAPACITY>,
    #[serde(with = "serde_big_array::BigArray")]
    pub intra_matrix: [u8; 64],
    #[serde(with = "serde_big_array::BigArray")]
    pub non_intra_matrix: [u8; 64],
    pub th0: u16,
    pub th1: u16,
    pub bp: u8,
    pub cbp: u8,
    pub ecd: bool,
    pub scd: bool,
    pub idp: u8,
    pub as_scan: bool,
    pub ivf: bool,
    pub qst: bool,
    pub mp1: bool,
    pub pct: u8,
    pub busy: bool,
    pub interrupt: bool,
    pub cmd_result: u32,
    pub last_cmd: u32,
}

impl Default for Ipu {
    fn default() -> Self {
        Self::new()
    }
}

impl Ipu {
    pub fn new() -> Self {
        Self {
            in_fifo: Fifo::new(),
            out_fifo: Fifo::new(),
            intra_matrix: DEFAULT_INTRA_MATRIX,
            non_intra_matrix: DEFAULT_NON_INTRA_MATRIX,
            th0: 0,
            th1: 0,
            bp: 0,
            cbp: 0,
            ecd: false,
            scd: false,
            idp: 0,
            as_scan: false,
            ivf: false,
            qst: false,
            mp1: false,
            pct: 0,
            busy: false,
            interrupt: false,
            cmd_result: 0,
            last_cmd: 0,
        }
    }

    pub fn reset(&mut self) {
        self.in_fifo.clear();
        self.out_fifo.clear();
        self.bp = 0;
        self.busy = false;
        self.ecd = false;
        self.scd = false;
    }

    pub fn read_ctrl(&self) -> u32 {
        let ifc = self.in_fifo.len().min(8) as u32;
        let ofc = self.out_fifo.len().min(8) as u32;
        (ifc & 0xf)
            | ((ofc & 0xf) << 4)
            | ((self.cbp as u32 & 0x3f) << 8)
            | (u32::from(self.ecd) << 14)
            | (u32::from(self.scd) << 15)
            | ((self.idp as u32 & 3) << 16)
            | (u32::from(self.as_scan) << 20)
            | (u32::from(self.ivf) << 21)
            | (u32::from(self.qst) << 22)
            | (u32::from(self.mp1) << 23)
            | ((self.pct as u32 & 7) << 24)
            | (u32::from(self.busy) << 31)
    }

    pub fn write_ctrl(&mut self, val: u32) {
        if val & (1 << 30) != 0 {
            let was_busy = self.busy;
            self.reset();
            if was_busy {
                self.interrupt = true;
            }
        }
        let idp = ((val >> 16) & 3) as u8;
        self.idp = if idp == 3 { 1 } else { idp };
        self.as_scan = (val >> 20) & 1 != 0;
        self.ivf = (val >> 21) & 1 != 0;
        self.qst = (val >> 22) & 1 != 0;
        self.mp1 = (val >> 23) & 1 != 0;
        self.pct = ((val >> 24) & 7) as u8;
    }

    pub fn read_bp(&self) -> u32 {
        let ifc = self.in_fifo.len().min(8) as u32;
        (self.bp as u32 & 0x7f) | ((ifc & 0xf) << 8)
    }

    /// MPEG consumes the most significant bit first within each byte.
    /// FDEC and SETIQ both have a six-bit forward skip. Keep the skip
    /// pending until the entire read fits, so a retry after DMA (or a
    /// snapshot restore) cannot consume it twice.
    fn bitstream<const LEN: usize>(&self) -> Option<[u8; LEN]> {
        let skip = if self.busy {
            (self.last_cmd & 63) as usize
        } else {
            0
        };
        let start = usize::from(self.bp) + skip;
        if start + LEN * 8 > self.in_fifo.len() * 128 {
            return None;
        }
        let shift = start % 8;
        Some(std::array::from_fn(|i| {
            let at = start / 8 + i;
            let byte = self.in_fifo.byte(at);
            if shift == 0 {
                byte
            } else {
                (byte << shift) | (self.in_fifo.byte(at + 1) >> (8 - shift))
            }
        }))
    }

    pub fn read_top(&self) -> u64 {
        self.bitstream()
            .map_or(1 << 63, |bytes| u64::from(u32::from_be_bytes(bytes)))
    }

    pub fn read_cmd(&self) -> u64 {
        let result = if self.last_cmd == 0 && !self.in_fifo.is_empty() {
            self.read_top() as u32
        } else {
            self.cmd_result
        };
        let mut val = u64::from(result);
        if self.busy {
            val |= 1u64 << 63;
        }
        val
    }

    pub fn write_cmd(&mut self, val: u32) {
        self.last_cmd = val;
        let code = (val >> 28) & 0xf;
        self.ecd = false;
        self.scd = false;
        match code {
            0x0 => {
                // BCLR (Bitstream Clear)
                self.in_fifo.clear();
                self.bp = (val & 0x7f) as u8;
                self.busy = false;
                self.interrupt = true;
            }
            0x1 => {
                // IDEC (Image / Slice Decode)
                self.busy = false;
                self.interrupt = true;
            }
            0x2 => {
                // BDEC (Macroblock Decode)
                self.busy = false;
                self.interrupt = true;
            }
            0x3 => {
                // VDEC (VLC Decode)
                self.cmd_result = 0;
                self.busy = false;
                self.interrupt = true;
            }
            0x4 | 0x5 => {
                self.busy = true;
                self.resume_bitstream_command();
            }
            0x6 => {
                // SETIQ (Set Default Intra Matrix)
                self.intra_matrix = DEFAULT_INTRA_MATRIX;
                self.busy = false;
                self.interrupt = true;
            }
            0x7 => {
                // CSC (Color Space Conversion)
                self.busy = false;
                self.interrupt = true;
            }
            0x8 => {
                // PACK (Format Conversion)
                self.busy = false;
                self.interrupt = true;
            }
            0x9 => {
                // SETTH (Set Alpha Thresholds)
                self.th0 = (val & 0x1ff) as u16;
                self.th1 = ((val >> 16) & 0x1ff) as u16;
                self.busy = false;
                self.interrupt = true;
            }
            _ => {
                self.busy = false;
                self.interrupt = true;
            }
        }
    }

    fn resume_bitstream_command(&mut self) {
        let skip = (self.last_cmd & 63) as usize;
        match self.last_cmd >> 28 {
            4 => {
                // FDEC only peeks at the next 32 bits after the skip.
                let Some(bytes) = self.bitstream() else {
                    return;
                };
                self.cmd_result = u32::from_be_bytes(bytes);
                self.advance_bp(skip);
            }
            5 => {
                // SETIQ consumes the matrix, including when it straddles
                // five quadwords because of an unaligned start.
                let Some(matrix) = self.bitstream() else {
                    return;
                };
                if self.last_cmd & (1 << 27) != 0 {
                    self.non_intra_matrix = matrix;
                } else {
                    self.intra_matrix = matrix;
                }
                self.advance_bp(skip + matrix.len() * 8);
            }
            _ => return,
        }
        self.busy = false;
        self.interrupt = true;
    }

    pub fn advance_bp(&mut self, nbits: usize) {
        let total = self.bp as usize + nbits;
        for _ in 0..(total / 128).min(self.in_fifo.len()) {
            self.in_fifo.pop();
        }
        self.bp = (total % 128) as u8;
    }

    pub fn push_in_fifo(&mut self, _width: usize, val: u128) -> bool {
        let accepted = self.in_fifo.push(val);
        if accepted && self.busy {
            self.resume_bitstream_command();
        }
        accepted
    }

    pub fn pop_out_fifo(&mut self, _width: usize) -> u128 {
        self.out_fifo.pop().unwrap_or(0)
    }

    pub fn can_push_in_fifo(&self) -> bool {
        !self.in_fifo.is_full()
    }

    pub fn can_pop_out_fifo(&self) -> bool {
        !self.out_fifo.is_empty()
    }

    pub fn read_register(&self, physical: u32, width: usize) -> Option<u128> {
        match physical {
            0x1000_2000 => {
                let cmd = self.read_cmd();
                Some(if width == 4 {
                    u128::from(cmd as u32)
                } else {
                    u128::from(cmd)
                })
            }
            0x1000_2010 => Some(u128::from(self.read_ctrl())),
            0x1000_2020 => Some(u128::from(self.read_bp())),
            0x1000_2030 => {
                let top = self.read_top();
                Some(if width == 4 {
                    u128::from(top as u32)
                } else {
                    u128::from(top)
                })
            }
            _ => None,
        }
    }

    pub fn write_register(&mut self, physical: u32, _width: usize, value: u128) -> Option<()> {
        match physical {
            0x1000_2000 => {
                self.write_cmd(value as u32);
                Some(())
            }
            0x1000_2010 => {
                self.write_ctrl(value as u32);
                Some(())
            }
            0x1000_2020 | 0x1000_2030 => {
                // Read-only registers, ignore writes.
                Some(())
            }
            _ => None,
        }
    }
}
