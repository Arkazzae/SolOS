//! The BIOS, in Rust. There is no Sega ROM: the 512 KB BIOS region holds a small table of entry points, and a
//! program counter that lands on one is answered by Rust code (a *trap*), which does what the routine does and
//! returns to the caller (`rts`) or to the interrupted code (`rte`). The routines a game calls are reached the way
//! they are on the real console: through pointers the BIOS leaves in the system work area at the start of work RAM-H
//! (`0x06000300` is where the pointer to the routine that sets an SCU interrupt handler lives, and so on).
//!
//! What the BIOS does at power-on is done by [`Saturn::boot`]: the vector table and the work area are laid out,
//! the SCU and the SMPC are put in their start state, the disc's first sectors (the initial program, IP.BIN) are
//! read to `0x06002000`, and the master starts at the initial program's entry with the stack the header asks for.
use crate::disc;
use crate::machine::{Hw, Saturn};
use crate::sh2::Sh2;

/// Where the traps are in the BIOS region: trap `n` is at `TRAP_BASE + 4 * n`.
pub const TRAP_BASE: u32 = 0x1000;
pub const TRAP_END: u32 = 0x2000;

// The traps.
pub const T_RTE_DEFAULT: u32 = 1;
pub const T_INT_RETURN: u32 = 2;
pub const T_SLAVE_IDLE: u32 = 3;
pub const T_SLAVE_ENTER: u32 = 4;
pub const T_SET_SCU_INT: u32 = 5;
pub const T_GET_SCU_INT: u32 = 6;
pub const T_SET_SCU_MASK: u32 = 7;
pub const T_CHG_SCU_MASK: u32 = 8;
pub const T_SET_PRIORITY: u32 = 9;
pub const T_CLOCK_CHG: u32 = 10;
pub const T_CD_PLAYER: u32 = 11;
pub const T_EXECUTE: u32 = 12;
pub const T_RETURN_ZERO: u32 = 13;
pub const T_SET_CPU_INT: u32 = 14;
pub const T_GET_CPU_INT: u32 = 15;
/// Exception vector `v` (4 to 11) is trap `T_EXC_BASE + v`.
pub const T_EXC_BASE: u32 = 64;
/// An unanswered BIOS pointer, slot `v` of the vector table (0x80 to 0xFF), is trap `T_UNKNOWN_BASE + v - 0x80`: it
/// returns zero and is counted.
pub const T_UNKNOWN_BASE: u32 = 128;
/// SCU interrupt `n` (vector `0x40 + n`) is trap `T_INT_BASE + n`.
pub const T_INT_BASE: u32 = 32;
const SCU_VECTORS: u32 = 32;

/// The address of trap `n`.
pub const fn trap_addr(n: u32) -> u32 {
    TRAP_BASE + 4 * n
}

/// The address of the BIOS's idle routine for the slave CPU, and of `bios_execute` (which games call to leave).
pub const SLAVE_IDLE: u32 = trap_addr(T_SLAVE_IDLE);
pub const BIOS_EXECUTE: u32 = 0x0000_0420;

// The system work area.
/// The master's vector table (256 entries); the slave's follows it, 0x400 bytes on.
pub const VECTOR_TABLE: u32 = 0x0600_0000;
pub const SLAVE_VECTOR_TABLE: u32 = 0x0600_0400;
/// Vector 0x94 of the master's table is where the master leaves the entry the slave will run.
pub const SLAVE_ENTRY_PTR: u32 = 0x0600_0250;
pub const INT_TABLE: u32 = 0x0600_0a00;
pub const DEFAULT_HANDLER: u32 = 0x0600_083c;
pub const MASK_VALUE: u32 = 0x0600_0348;
pub const CLOCK_VALUE: u32 = 0x0600_0324;
pub const PRIORITY_TABLE: u32 = 0x0600_0a80;
/// The IP.BIN is read to here and starts here + 0xE00.
pub const IP_ADDRESS: u32 = 0x0600_2000;
pub const IP_ENTRY: u32 = 0x0600_2e00;

/// Pointers a game follows to reach a routine: the slot's address and the trap it holds.
const FUNCTION_SLOTS: &[(u32, u32)] = &[
    (0x0600_0300, T_SET_SCU_INT),
    (0x0600_0304, T_GET_SCU_INT),
    (0x0600_0310, T_SET_CPU_INT),
    (0x0600_0314, T_GET_CPU_INT),
    (0x0600_0340, T_SET_SCU_MASK),
    (0x0600_0344, T_CHG_SCU_MASK),
    (0x0600_0280, T_SET_PRIORITY),
    (0x0600_0320, T_CLOCK_CHG),
    (0x0600_026c, T_CD_PLAYER),
    // BUP_Init; the other backup routines are in the table the pointer at 0x06000354 gives
    (0x0600_0358, crate::bup::T_INIT),
];

/// The backup library's routines in the order a program indexes them (Init, SelPart, Format, Stat, Write, Read,
/// Delete, Dir, Verify, GetDate, SetDate), in the BIOS region after the traps; `0x06000354` points to it.
pub const BUP_TABLE: u32 = 0x0000_2000;
pub const BUP_POINTER: u32 = 0x0600_0354;

/// The disc's initial-program header fields.
#[derive(Clone, Copy, Debug, Default)]
pub struct IpHeader {
    pub ip_size: u32,
    pub stack_master: u32,
    pub stack_slave: u32,
    pub first_read_address: u32,
    pub first_read_size: u32,
}

impl IpHeader {
    pub fn parse(ip: &[u8]) -> Option<IpHeader> {
        if ip.len() < 0x100 || &ip[..16] != b"SEGA SEGASATURN " {
            return None;
        }
        let long = |at: usize| u32::from_be_bytes([ip[at], ip[at + 1], ip[at + 2], ip[at + 3]]);
        Some(IpHeader {
            ip_size: long(0xe0),
            stack_master: long(0xe4),
            stack_slave: long(0xec),
            first_read_address: long(0xf0),
            first_read_size: long(0xf4),
        })
    }
}

/// The SMPC area code for the first of a disc's area symbols the console can be.
pub fn area_code(symbols: &[u8]) -> u8 {
    for &s in symbols {
        match s {
            b'J' => return 1,
            b'T' => return 2,
            b'U' => return 4,
            b'B' => return 5,
            b'K' => return 6,
            b'A' => return 0xa,
            b'E' => return 0xc,
            b'L' => return 0xd,
            _ => {}
        }
    }
    4
}

impl Hw {
    fn put32(&mut self, addr: u32, v: u32) {
        self.write(0, addr, 4, v);
    }

    fn get32(&mut self, addr: u32) -> u32 {
        self.read(0, addr, 4)
    }

    /// Lays out the BIOS region and the system work area as the BIOS leaves them; it costs the CPUs no time.
    pub fn bios_init(&mut self) {
        let waits = self.waits;
        self.bios_layout();
        self.waits = waits;
    }

    fn bios_layout(&mut self) {
        // Every trap's address holds `rts; nop`, so a fall-through is harmless.
        for n in 0..(TRAP_END - TRAP_BASE) / 4 {
            let at = (trap_addr(n)) as usize;
            self.bios[at..at + 4].copy_from_slice(&[0x00, 0x0b, 0x00, 0x09]);
        }
        // The power-on and manual reset vectors point at the entry that boots.
        for (i, v) in [BIOS_EXECUTE, 0x0600_4000, BIOS_EXECUTE, 0x0600_4000].iter().enumerate() {
            self.bios[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        self.bios[BIOS_EXECUTE as usize..BIOS_EXECUTE as usize + 4].copy_from_slice(&[0x00, 0x0b, 0x00, 0x09]);

        // The vector table: exceptions to the error trap, the SCU's vectors to their dispatch traps, the rest to a
        // plain return.
        for (table, slave) in [(VECTOR_TABLE, false), (SLAVE_VECTOR_TABLE, true)] {
            for v in 0..0x100u32 {
                let target = match v {
                    4..=11 => trap_addr(T_EXC_BASE + v),
                    0x40..=0x5f if !slave => trap_addr(T_INT_BASE + v - 0x40),
                    0x64 if slave => trap_addr(T_SLAVE_ENTER),
                    // Past the CPU's own vectors the table is the BIOS's pointers to its routines: one nobody
                    // answers must return to its caller (rts), not unwind an interrupt.
                    0x80.. if !slave => trap_addr(T_UNKNOWN_BASE + v - 0x80),
                    _ => trap_addr(T_RTE_DEFAULT),
                };
                self.put32(table + 4 * v, target);
            }
            self.put32(table, BIOS_EXECUTE);
            self.put32(table + 8, BIOS_EXECUTE);
        }
        // A default interrupt handler a game can install or compare against: `rts; nop`.
        self.write(0, DEFAULT_HANDLER, 4, 0x000b_0009);
        for i in 0..SCU_VECTORS {
            self.put32(INT_TABLE + 4 * i, DEFAULT_HANDLER);
        }
        for &(slot, trap) in FUNCTION_SLOTS {
            self.put32(slot, trap_addr(trap));
        }
        for (i, t) in (crate::bup::T_INIT..=crate::bup::T_SETDATE).enumerate() {
            let at = BUP_TABLE as usize + 4 * i;
            self.bios[at..at + 4].copy_from_slice(&trap_addr(t).to_be_bytes());
        }
        self.put32(BUP_POINTER, BUP_TABLE);
        self.put32(MASK_VALUE, 0xffff_ffff);
        self.put32(CLOCK_VALUE, 0);
        self.put32(SLAVE_ENTRY_PTR, 0);
        self.put32(0x0600_0210, 0);

        // The SCU starts with everything masked; each CPU's own vectors and the timer's priority are set so the
        // slave's input capture reaches its entry.
        self.scu.ims = 0xffff_ffff;
        self.scu.ist = 0;
        self.bios_chip_init(0);
        self.bios_chip_init(1);
    }

    /// A CPU's on-chip vectors as the BIOS sets them; the slave takes its input capture (the master's MINIT) at vector 0x64.
    pub fn bios_chip_init(&mut self, id: usize) {
        let c = &mut self.chip[id];
        c.vcrdiv = 0x6f;
        c.vcrdma = [0x6e, 0x6d];
        c.vcrwdt = 0x7071;
        c.vcrc = if id == 1 { 0x6465 } else { 0x6a6b };
        c.vcrd = 0x6c00;
        c.iprb = 0x0100; // the timer at level 1
        c.tier = 0x01 | if id == 1 { 0x80 } else { 0 };
        self.irq_dirty[id] = true;
    }
}

/// What happened in a trap, for tracing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    Handled,
    /// An exception reached the default handler: the vector.
    Fault(u32),
    /// The game asked to go back to the BIOS (the CD player or the boot).
    Exit,
}

impl Saturn {
    /// Powers the machine on with the disc in the drive: the BIOS' start-up, ending at the initial program.
    pub fn boot(&mut self) -> Result<IpHeader, String> {
        self.hw.bios_init();
        // The BIOS has seen the disc and cleared the disc-changed flag; a game that finds it set thinks the tray was opened.
        self.hw.cd.hirq &= !crate::cdblock::DCHG;
        let Some(disc) = self.hw.cd.disc.as_mut() else { return Err("no disc".into()) };
        let mut ip = Vec::with_capacity(0x8000);
        for lba in 0..16 {
            match disc::user_data(disc.as_mut(), lba) {
                Some(s) => ip.extend_from_slice(&s),
                None => break,
            }
        }
        let header = IpHeader::parse(&ip).ok_or("not a Saturn disc: no SEGA SEGASATURN header")?;
        self.hw.smpc.area = area_code(&ip[0x40..0x4a]);
        // The European and Asian PAL areas are 50 Hz: the video runs 313 lines and TVSTAT says PAL.
        self.hw.vdp2.pal = matches!(self.hw.smpc.area, 0xa | 0xc | 0xd);
        // The initial program is read to 0x06002000 for the length it says (at least a sector).
        let len = (header.ip_size as usize).clamp(0x800, ip.len());
        self.poke(IP_ADDRESS, &ip[..len]);
        self.load_first_read(&header);
        self.slave_stack = if header.stack_slave != 0 { header.stack_slave } else { 0x0600_1e00 };
        let cpu = &mut self.cpu[0];
        *cpu = Sh2::new();
        cpu.vbr = VECTOR_TABLE;
        // The BIOS hands over with interrupts open: games that wait for a VBlank count on it.
        cpu.sr = 0;
        cpu.pc = IP_ENTRY;
        cpu.r[15] = if header.stack_master != 0 { header.stack_master } else { 0x0600_2000 };
        self.hw.slave_on = false;
        Ok(header)
    }

    /// The BIOS reads the disc's first file (the first entry of the root directory) to the address the header
    /// gives, where the initial program finally jumps to it.
    fn load_first_read(&mut self, header: &IpHeader) {
        let at = if header.first_read_address != 0 { header.first_read_address } else { 0x0600_4000 };
        let Some(disc) = self.hw.cd.disc.as_mut() else { return };
        let Some(root) = disc::read_root(disc.as_mut()) else { return };
        let Some(file) = root.iter().skip(2).find(|e| !e.directory) else { return };
        let size = if header.first_read_size != 0 { file.size.min(header.first_read_size) } else { file.size };
        let mut data = Vec::with_capacity(size as usize);
        let mut lba = file.fad - 150;
        while (data.len() as u32) < size {
            let Some(sector) = disc::user_data(disc.as_mut(), lba) else { break };
            let take = (size as usize - data.len()).min(2048);
            data.extend_from_slice(&sector[..take]);
            lba += 1;
        }
        self.poke(at, &data);
    }

    /// A CPU's program counter is on a BIOS trap: run it. Returns the cycles it takes.
    pub fn trap(&mut self, id: usize, trap: u32) -> (u32, Trap) {
        let cpu = &mut self.cpu[id];
        let hw = &mut self.hw;
        let mut result = Trap::Handled;
        let ret = |cpu: &mut Sh2| cpu.pc = cpu.pr;
        match trap {
            T_RTE_DEFAULT => rte(cpu, hw),
            t if (T_EXC_BASE + 4..=T_EXC_BASE + 11).contains(&t) => {
                // An exception nobody handles: the BIOS shows its error; here the CPU stops and the host is told.
                result = Trap::Fault(t - T_EXC_BASE);
                cpu.sleeping = true;
            }
            t if (T_INT_BASE..T_INT_BASE + SCU_VECTORS).contains(&t) => {
                let n = t - T_INT_BASE;
                let handler = hw.get32(INT_TABLE + 4 * n);
                if handler == DEFAULT_HANDLER || handler == 0 {
                    rte(cpu, hw);
                } else {
                    // Save what a C function may clobber, call it, and come back to finish the interrupt.
                    for r in 0..8 {
                        push(cpu, hw, cpu.r[r]);
                    }
                    push(cpu, hw, cpu.pr);
                    push(cpu, hw, cpu.mach);
                    push(cpu, hw, cpu.macl);
                    cpu.pr = trap_addr(T_INT_RETURN);
                    cpu.pc = handler;
                }
            }
            T_INT_RETURN => {
                cpu.macl = pop(cpu, hw);
                cpu.mach = pop(cpu, hw);
                cpu.pr = pop(cpu, hw);
                for r in (0..8).rev() {
                    cpu.r[r] = pop(cpu, hw);
                }
                rte(cpu, hw);
            }
            T_SET_SCU_INT => {
                // (vector, handler)
                let (vector, handler) = (cpu.r[4], cpu.r[5]);
                if (0x40..0x40 + SCU_VECTORS).contains(&vector) {
                    let h = if handler == 0 { DEFAULT_HANDLER } else { handler };
                    hw.put32(INT_TABLE + 4 * (vector - 0x40), h);
                }
                ret(cpu);
            }
            T_GET_SCU_INT => {
                let vector = cpu.r[4];
                cpu.r[0] = if (0x40..0x40 + SCU_VECTORS).contains(&vector) {
                    hw.get32(INT_TABLE + 4 * (vector - 0x40))
                } else {
                    0
                };
                ret(cpu);
            }
            T_SET_SCU_MASK => {
                let mask = cpu.r[4];
                hw.put32(MASK_VALUE, mask);
                hw.put32(0x25fe_00a0, mask);
                ret(cpu);
            }
            T_CHG_SCU_MASK => {
                let mask = (hw.get32(MASK_VALUE) & cpu.r[4]) | cpu.r[5];
                hw.put32(MASK_VALUE, mask);
                hw.put32(0x25fe_00a0, mask);
                ret(cpu);
            }
            T_SET_CPU_INT => {
                // (vector, handler): a CPU vector, 0 to 0x1ff, the slave's from 0x100; the handler returns with rte.
                let (vector, handler) = (cpu.r[4], cpu.r[5]);
                if vector < 0x200 {
                    let h = if handler == 0 { trap_addr(T_RTE_DEFAULT) } else { handler };
                    hw.put32(VECTOR_TABLE + 4 * vector, h);
                }
                ret(cpu);
            }
            T_GET_CPU_INT => {
                let vector = cpu.r[4];
                cpu.r[0] = if vector < 0x200 { hw.get32(VECTOR_TABLE + 4 * vector) } else { 0 };
                ret(cpu);
            }
            t if (crate::bup::T_INIT..=crate::bup::T_SETDATE).contains(&t) => crate::bup::call(cpu, hw, t),
            t if (T_UNKNOWN_BASE..T_UNKNOWN_BASE + 128).contains(&t) => {
                hw.bios_unknown[(t - T_UNKNOWN_BASE) as usize] += 1;
                cpu.r[0] = 0;
                ret(cpu);
            }
            T_SET_PRIORITY | T_RETURN_ZERO => {
                cpu.r[0] = 0;
                ret(cpu);
            }
            T_CLOCK_CHG => {
                // 0: 26 MHz (320 pixels), 1: 28 MHz (352): the SMPC does it and the VDPs restart.
                let mode = cpu.r[4] & 1;
                hw.put32(CLOCK_VALUE, mode);
                hw.smpc.dot352 = mode == 1;
                hw.clock_changed();
                ret(cpu);
            }
            T_CD_PLAYER | T_EXECUTE => {
                result = Trap::Exit;
                cpu.sleeping = true;
            }
            T_SLAVE_IDLE => {
                // The slave waits for the master to poke MINIT, with its input capture enabled.
                cpu.sr &= !0xf0;
                cpu.sleeping = true;
                cpu.pc = trap_addr(T_SLAVE_IDLE);
            }
            T_SLAVE_ENTER => {
                // Woken by MINIT: clear the flag and run the entry the master left for it.
                hw.chip[id].ftcsr &= !0x80;
                let entry = hw.get32(SLAVE_ENTRY_PTR);
                // The interrupt frame is dropped: the slave does not come back.
                cpu.r[15] = self.slave_stack;
                cpu.sr = 0xf0;
                cpu.pc = if entry != 0 { entry } else { trap_addr(T_SLAVE_IDLE) };
                cpu.sleeping = false;
            }
            _ => ret(cpu),
        }
        (4, result)
    }

    /// The slave, idle in the BIOS, runs the entry the master has left for it, once there is one: games that start it
    /// by writing the entry and switching it on (SSHON) need no MINIT.
    pub(crate) fn start_waiting_slave(&mut self) {
        if !self.cpu[1].sleeping || self.cpu[1].pc != SLAVE_IDLE {
            return;
        }
        let entry = self.hw.get32(SLAVE_ENTRY_PTR);
        if entry != 0 {
            self.hw.chip[1].ftcsr &= !0x80;
            let cpu = &mut self.cpu[1];
            cpu.r[15] = self.slave_stack;
            cpu.sr = 0xf0;
            cpu.pc = entry;
            cpu.sleeping = false;
        }
    }

    /// The reset of the slave CPU the SMPC causes: it starts in the BIOS's idle routine.
    pub fn reset_slave(&mut self) {
        let cpu = &mut self.cpu[1];
        *cpu = Sh2::new();
        cpu.vbr = SLAVE_VECTOR_TABLE;
        cpu.pc = SLAVE_IDLE;
        cpu.r[15] = self.slave_stack;
        self.hw.chip[1] = crate::sh7604::OnChip::new();
        self.hw.bios_chip_init(1);
    }
}

fn push(cpu: &mut Sh2, hw: &mut Hw, v: u32) {
    cpu.r[15] = cpu.r[15].wrapping_sub(4);
    hw.write(0, cpu.r[15], 4, v);
}

fn pop(cpu: &mut Sh2, hw: &mut Hw) -> u32 {
    let v = hw.read(0, cpu.r[15], 4);
    cpu.r[15] = cpu.r[15].wrapping_add(4);
    v
}

/// Return from an exception: the PC and SR the CPU stacked.
fn rte(cpu: &mut Sh2, hw: &mut Hw) {
    cpu.pc = pop(cpu, hw);
    cpu.sr = pop(cpu, hw) & crate::sh2::SR_MASK;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disc::{Disc, MemDisc};

    /// A disc with an IP header and a program at the IP's entry.
    fn disc_with_ip(program: &[u8]) -> Box<dyn Disc> {
        let mut img = vec![0u8; 2048 * 32];
        img[..16].copy_from_slice(b"SEGA SEGASATURN ");
        img[0x40..0x48].copy_from_slice(b"JTUBKAEL");
        img[0xe0..0xe4].copy_from_slice(&0x1000u32.to_be_bytes());
        img[0xe4..0xe8].copy_from_slice(&0x0600_4000u32.to_be_bytes());
        img[0xec..0xf0].copy_from_slice(&0x0600_1e00u32.to_be_bytes());
        img[0xe00..0xe00 + program.len()].copy_from_slice(program);
        Box::new(MemDisc::new(img))
    }

    fn words(ws: &[u16]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    #[test]
    fn boot_loads_the_initial_program_and_starts_it_with_the_masters_stack() {
        let mut s = Saturn::new();
        s.hw.cd.insert(Some(disc_with_ip(&words(&[0xe105, 0x001b, 0x0009]))));
        let h = s.boot().unwrap();
        assert_eq!(h.stack_master, 0x0600_4000);
        assert_eq!(s.cpu[0].pc, IP_ENTRY);
        assert_eq!(s.cpu[0].r[15], 0x0600_4000);
        assert_eq!(s.cpu[0].vbr, VECTOR_TABLE);
        assert_eq!(s.hw.smpc.area, 1, "the first area symbol, J");
        s.run(100);
        assert_eq!(s.cpu[0].r[1], 5);
        assert!(s.cpu[0].sleeping);
    }

    #[test]
    fn boot_refuses_a_disc_that_is_not_a_saturns() {
        let mut s = Saturn::new();
        s.hw.cd.insert(Some(Box::new(MemDisc::new(vec![0; 2048 * 20]))));
        assert!(s.boot().is_err());
    }

    #[test]
    fn the_work_area_holds_the_pointers_games_call_through() {
        let mut s = Saturn::new();
        s.hw.cd.insert(Some(disc_with_ip(&[])));
        s.boot().unwrap();
        assert_eq!(s.hw.get32(0x0600_0300), trap_addr(T_SET_SCU_INT));
        assert_eq!(s.hw.get32(0x0600_0348), 0xffff_ffff);
        assert_eq!(s.hw.get32(DEFAULT_HANDLER), 0x000b_0009);
        assert_eq!(s.hw.get32(VECTOR_TABLE + 4 * 0x40), trap_addr(T_INT_BASE));
    }

    /// Code in work RAM-H that installs a handler through the BIOS pointer, enables the VBlank-IN interrupt and
    /// waits; the handler counts.
    #[test]
    fn a_game_installs_an_scu_handler_through_the_bios_and_gets_interrupts() {
        let mut s = Saturn::new();
        s.hw.cd.insert(Some(disc_with_ip(&[])));
        s.boot().unwrap();
        // handler at 0x06005000: increments the longword at 0x06006000, returns
        let mut h = words(&[0xd103, 0x6212, 0x7201, 0x2122, 0x000b, 0x0009, 0x0000, 0x0000]);
        h.extend_from_slice(&0x0600_6000u32.to_be_bytes());
        s.poke(0x0600_5000, &h);
        // SetScuInterrupt(0x40, handler) through the BIOS trap, returning to a spin loop
        s.cpu[0].r[4] = 0x40;
        s.cpu[0].r[5] = 0x0600_5000;
        s.cpu[0].pr = 0x0600_5100;
        s.cpu[0].pc = trap_addr(T_SET_SCU_INT);
        s.cpu[0].r[15] = 0x0600_7000;
        s.poke(0x0600_5100, &words(&[0x0009, 0xa000 | 0xffe, 0x0009]));
        // unmask VBlank-IN through the other routine, then lower the CPU's mask
        s.run(48);
        assert_eq!(s.hw.get32(INT_TABLE), 0x0600_5000);
        s.cpu[0].r[4] = !1;
        s.cpu[0].r[5] = 0;
        s.cpu[0].pr = 0x0600_5100;
        s.cpu[0].pc = trap_addr(T_CHG_SCU_MASK);
        s.run(48);
        assert_eq!(s.hw.scu.ims & 1, 0);
        assert_eq!(s.hw.get32(MASK_VALUE) & 1, 0);
        s.cpu[0].sr = 0;
        s.hw.scu_raise(crate::scu::INT_VBLANK_IN);
        s.cpu[0].pc = 0x0600_5100;
        s.run(500);
        assert_eq!(s.hw.get32(0x0600_6000), 1, "the handler ran once");
        assert_eq!(s.hw.scu.ist & 1, 0);
        assert_eq!(s.cpu[0].r[15], 0x0600_7000, "the stack is balanced");
    }

    /// Calls a BIOS routine the way a program does: arguments in r4 to r7, the answer in r0.
    fn invoke(s: &mut Saturn, trap: u32, args: [u32; 4]) -> u32 {
        s.cpu[0].r[4..8].copy_from_slice(&args);
        s.cpu[0].pr = 0x0600_5f00;
        s.trap(0, trap);
        assert_eq!(s.cpu[0].pc, 0x0600_5f00, "back to the caller");
        s.cpu[0].r[0]
    }

    #[test]
    fn a_game_keeps_a_save_through_the_backup_library_pointers() {
        use crate::bup::*;
        let mut s = Saturn::new();
        s.hw.cd.insert(Some(disc_with_ip(&[])));
        s.boot().unwrap();
        // BUP_Init through its pointer; the table the other pointer gives holds the rest in order
        assert_eq!(s.hw.get32(0x0600_0358), trap_addr(T_INIT));
        let table = s.hw.get32(BUP_POINTER);
        for (i, t) in (T_INIT..=T_SETDATE).enumerate() {
            assert_eq!(s.hw.get32(table + 4 * i as u32), trap_addr(t));
        }
        invoke(&mut s, T_INIT, [0x0603_0000, 0x0604_0000, 0x0600_5000, 0]);
        assert_eq!([s.hw.read(0, 0x0600_5000, 2), s.hw.read(0, 0x0600_5002, 2), s.hw.read(0, 0x0600_5004, 2)], [1, 1, 0], "the built-in memory is there");
        assert_eq!(&s.hw.backup[..16], b"BackUpRam Format", "an unformatted memory was formatted");
        // Stat: 32 KB in 512 blocks of 64
        assert_eq!(invoke(&mut s, T_STAT, [0, 336, 0x0600_5100, 0]), OK);
        assert_eq!([s.hw.get32(0x0600_5100), s.hw.get32(0x0600_5104), s.hw.get32(0x0600_5108)], [32768, 512, 64]);
        assert_eq!(s.hw.get32(0x0600_5110), 510, "free blocks");
        // Write: a BupDir at 0x06005200, 100 bytes of data at 0x06005300
        let mut dir = [0u8; 36];
        dir[..11].copy_from_slice(b"TESTSAVE_01");
        dir[12..22].copy_from_slice(b"first save");
        dir[23] = 1;
        dir[28..32].copy_from_slice(&100u32.to_be_bytes());
        s.poke(0x0600_5200, &dir);
        let data: Vec<u8> = (0..100).collect();
        s.poke(0x0600_5300, &data);
        assert_eq!(invoke(&mut s, T_WRITE, [0, 0x0600_5200, 0x0600_5300, 1]), OK);
        assert_eq!(s.hw.read(0, 0x0600_5220, 2), 3, "BupDir.blocksize comes back");
        assert_eq!(invoke(&mut s, T_WRITE, [0, 0x0600_5200, 0x0600_5300, 1]), FOUND, "same name, overwrite check on");
        assert_eq!(invoke(&mut s, T_WRITE, [0, 0x0600_5200, 0x0600_5300, 0]), OK, "overwrite check off");
        // Dir with a name that is a prefix, then all
        s.poke(0x0600_5400, b"TEST\0");
        assert_eq!(invoke(&mut s, T_DIR, [0, 0x0600_5400, 4, 0x0600_5500]), 1);
        assert_eq!(s.hw.read(0, 0x0600_5500, 1), u32::from(b'T'));
        assert_eq!(s.hw.get32(0x0600_551c), 100, "datasize");
        assert_eq!(invoke(&mut s, T_DIR, [0, 0, 4, 0x0600_5500]), 1, "no name: all of them");
        // Read and Verify
        s.poke(0x0600_5400, b"TESTSAVE_01\0");
        assert_eq!(invoke(&mut s, T_READ, [0, 0x0600_5400, 0x0600_5600, 0]), OK);
        assert_eq!((0..100).map(|i| s.hw.read(0, 0x0600_5600 + i, 1) as u8).collect::<Vec<_>>(), data);
        assert_eq!(invoke(&mut s, T_VERIFY, [0, 0x0600_5400, 0x0600_5600, 0]), OK);
        s.poke(0x0600_5600, &[0xee]);
        assert_eq!(invoke(&mut s, T_VERIFY, [0, 0x0600_5400, 0x0600_5600, 0]), NO_MATCH);
        // Delete, and a device that is not there
        assert_eq!(invoke(&mut s, T_DELETE, [0, 0x0600_5400, 0, 0]), OK);
        assert_eq!(invoke(&mut s, T_READ, [0, 0x0600_5400, 0x0600_5600, 0]), NOT_FOUND);
        assert_eq!(invoke(&mut s, T_STAT, [1, 336, 0x0600_5100, 0]), NON);
        // the date routines
        s.poke(0x0600_5700, &[20, 1, 1, 0, 0, 0]);
        let minutes = invoke(&mut s, T_SETDATE, [0x0600_5700, 0, 0, 0]);
        assert_eq!(minutes, 7305 * 1440);
        invoke(&mut s, T_GETDATE, [minutes, 0x0600_5710, 0, 0]);
        assert_eq!((0..6).map(|i| s.hw.read(0, 0x0600_5710 + i, 1)).collect::<Vec<_>>(), [20, 1, 1, 0, 0, 6]);
    }

    #[test]
    fn the_slave_waits_for_sinit_then_runs_the_entry_the_master_left() {
        let mut s = Saturn::new();
        s.hw.cd.insert(Some(disc_with_ip(&[])));
        s.boot().unwrap();
        s.poke(0x0600_5200, &words(&[0xe123, 0x001b, 0x0009])); // mov #0x23,r1; sleep
        s.hw.put32(SLAVE_ENTRY_PTR, 0x0600_5200);
        s.hw.requests |= crate::machine::REQ_SLAVE_RESET;
        s.cpu[0].pc = 0x0600_5100;
        s.poke(0x0600_5100, &words(&[0xa000 | 0xffe, 0x0009]));
        s.cpu[0].sr = 0xf0;
        s.run(200);
        assert!(s.hw.slave_on);
        assert_eq!(s.cpu[1].r[1], 0x23, "it runs the entry the master left, no MINIT needed");
    }

    #[test]
    fn with_no_entry_the_slave_idles_until_sinit_and_then_runs_what_it_finds() {
        let mut s = Saturn::new();
        s.hw.cd.insert(Some(disc_with_ip(&[])));
        s.boot().unwrap();
        s.hw.requests |= crate::machine::REQ_SLAVE_RESET;
        s.cpu[0].pc = 0x0600_5100;
        s.poke(0x0600_5100, &words(&[0xa000 | 0xffe, 0x0009]));
        s.cpu[0].sr = 0xf0;
        s.run(200);
        assert!(s.hw.slave_on);
        assert!(s.cpu[1].sleeping, "idle: nothing to run");
        s.poke(0x0600_5200, &words(&[0xe123, 0x001b, 0x0009]));
        s.hw.put32(SLAVE_ENTRY_PTR, 0x0600_5200);
        s.run(200);
        assert_eq!(s.cpu[1].r[1], 0x23, "the entry appeared");
    }
}
