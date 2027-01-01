//! Untimed, little-endian R3000A interpreter for the PS2 I/O processor.
//!
//! Instruction semantics are implemented independently, with our PSX core as
//! prior experience. References: the IDT R30xx software reference manual,
//! <https://psx-spx.consoledev.net/cpuspecifications/>, and the IOP reset state
//! in <https://github.com/PCSX2/pcsx2/blob/master/pcsx2/R3000A.cpp>.
//! There is no TLB, GTE, firmware HLE, or instruction/cache timing model here.
//! Cache arrays live on the bus; buses without them reject isolated accesses.

/// A little-endian IOP bus. Addresses are physical for KSEG0/KSEG1; KUSEG
/// addresses and kernel KSEG2 addresses are passed through unchanged.
/// Each individual write must either succeed completely or leave its target
/// unchanged on error. Bus errors become CPU IBE/DBE exceptions.
pub trait Bus {
    type Error;
    fn read8(&mut self, address: u32) -> Result<u8, Self::Error>;
    fn read16(&mut self, address: u32) -> Result<u16, Self::Error>;
    fn read32(&mut self, address: u32) -> Result<u32, Self::Error>;
    fn write8(&mut self, address: u32, value: u8) -> Result<(), Self::Error>;
    fn write16(&mut self, address: u32, value: u16) -> Result<(), Self::Error>;
    fn write32(&mut self, address: u32, value: u32) -> Result<(), Self::Error>;
    /// Instruction access, preserving the virtual segment's cacheability.
    fn fetch32(&mut self, address: u32, _cacheable: bool) -> Result<u32, Self::Error> {
        self.read32(address)
    }
    /// Cache preflight runs before pipeline mutation and after address checks.
    /// `operation` is the primary opcode, or zero for an instruction fetch.
    fn cache_unsupported(
        &self,
        _address: u32,
        isolated: bool,
        _operation: u8,
    ) -> Option<Unsupported> {
        isolated.then_some(Unsupported::CacheIsolation)
    }
    /// Physical data read of 1, 2 or 4 bytes, after cache/address preflight.
    fn data_read(&mut self, address: u32, width: u8, _isolated: bool) -> Result<u32, Self::Error> {
        match width {
            1 => self.read8(address).map(u32::from),
            2 => self.read16(address).map(u32::from),
            _ => self.read32(address),
        }
    }
    /// Aligned word plus byte enables, after cache/address preflight. `width`
    /// is 1/2/4 for SB/SH/SW or 0 for SWL/SWR's masked word transaction.
    /// Isolation must never leak a transaction to RAM or a device; buses
    /// accepting IsC override this hook.
    fn data_write(
        &mut self,
        address: u32,
        value: u32,
        byte_enable: u8,
        _isolated: bool,
        width: u8,
    ) -> Result<(), Self::Error> {
        match width {
            1 => {
                let lane = byte_enable.trailing_zeros();
                self.write8(address + lane, (value >> (lane * 8)) as u8)
            }
            2 => {
                let lane = byte_enable.trailing_zeros();
                self.write16(address + lane, (value >> (lane * 8)) as u16)
            }
            4 => self.write32(address, value),
            _ => self.write_masked32(address, value, byte_enable),
        }
    }
    /// The external interrupt controller's asserted output, wired to IP2.
    fn irq_pending(&self) -> bool {
        false
    }

    /// One word transaction with byte enables, used by SWL/SWR. The default
    /// suits ordinary RAM. A bus with read-sensitive MMIO should override this
    /// to avoid a read/modify/write and apply the byte enables directly.
    fn write_masked32(
        &mut self,
        address: u32,
        value: u32,
        byte_enable: u8,
    ) -> Result<(), Self::Error> {
        let mask = (0..4).fold(0u32, |mask, i| {
            mask | if byte_enable & (1 << i) != 0 {
                0xff << (i * 8)
            } else {
                0
            }
        });
        if mask == u32::MAX {
            self.write32(address, value)
        } else {
            let previous = self.read32(address)?;
            self.write32(address, previous & !mask | value & mask)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Exception {
    Interrupt = 0,
    AddressLoad = 4,
    AddressStore = 5,
    InstructionBus = 6,
    DataBus = 7,
    Syscall = 8,
    Break = 9,
    ReservedInstruction = 10,
    CoprocessorUnusable = 11,
    Overflow = 12,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsupported {
    CacheIsolation,
    CacheControl {
        control: u32,
        operation: u8,
    },
    /// Reads of implementation-dependent CP0 garbage registers are not
    /// assigned invented values.
    Cop0Register(u8),
    /// Debug register storage is available, but an enabled hardware
    /// breakpoint facility is not silently treated as inactive.
    HardwareBreakpoints,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepOutcome {
    /// Virtual address of the instruction, including one interrupted before
    /// fetch. This is independent of the exception-handler PC after the step.
    pub pc: u32,
    pub instruction: Option<u32>,
    pub exception: Option<Exception>,
    /// Virtual address of an instruction/data access that faulted.
    /// Unlike BadVAddr, this diagnostic also records bus errors.
    pub fault_address: Option<u32>,
    /// An unsupported feature leaves the instruction pending at the same PC.
    pub unsupported: Option<Unsupported>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Iop {
    pub r: [u32; 32],
    pub hi: u32,
    pub lo: u32,
    pub pc: u32,
    pub next_pc: u32,
    pub status: u32,
    pub cause: u32,
    pub epc: u32,
    pub bad_vaddr: u32,
    pub target_address: u32,
    /// Completed steps, including architecturally delivered exceptions;
    /// this is not a hardware cycle count.
    pub steps: u64,
    branch_delay: bool,
    branch_taken: bool,
    pending_load: Option<(usize, u32)>,
    // BPC, BDA, DCIC, BDAM, BPCM. These are not TLB registers.
    debug: [u32; 5],
}

#[derive(Clone, Copy)]
struct Fault {
    exception: Exception,
    address: Option<u32>,
    coprocessor: Option<u8>,
}

impl Fault {
    fn new(exception: Exception) -> Self {
        Self {
            exception,
            address: None,
            coprocessor: None,
        }
    }

    fn address(exception: Exception, address: u32) -> Self {
        Self {
            exception,
            address: Some(address),
            coprocessor: None,
        }
    }

    fn coprocessor(coprocessor: u8) -> Self {
        Self {
            exception: Exception::CoprocessorUnusable,
            address: None,
            coprocessor: Some(coprocessor),
        }
    }
}

enum ExecuteError {
    Fault(Fault),
    Unsupported(Unsupported),
}

impl From<Fault> for ExecuteError {
    fn from(fault: Fault) -> Self {
        Self::Fault(fault)
    }
}

impl Default for Iop {
    fn default() -> Self {
        Self::new(0xbfc0_0000)
    }
}

impl Iop {
    pub fn new(entry: u32) -> Self {
        Self {
            r: [0; 32],
            hi: 0,
            lo: 0,
            pc: entry,
            next_pc: entry.wrapping_add(4),
            status: 0x0040_0000,
            cause: 0,
            epc: 0,
            bad_vaddr: 0,
            target_address: 0,
            steps: 0,
            branch_delay: false,
            branch_taken: false,
            pending_load: None,
            debug: [0; 5],
        }
    }

    /// External debugger/loader repositioning, with pipeline state discarded.
    pub fn jump(&mut self, entry: u32) {
        self.pc = entry;
        self.next_pc = entry.wrapping_add(4);
        self.branch_delay = false;
        self.branch_taken = false;
        self.pending_load = None;
        self.r[0] = 0;
    }

    pub fn in_delay_slot(&self) -> bool {
        self.branch_delay
    }
    pub fn pending_load(&self) -> Option<(usize, u32)> {
        self.pending_load
    }

    /// Commit the load that a real exception entry retires. A firmware owner
    /// retaining a resumable pipeline uses this after executing that entry on
    /// its exception context; it does not reposition PC or discard a branch.
    pub fn retire_pending_load(&mut self) {
        self.finish_pending(None);
    }

    /// Defined IOP CP0 registers. None denotes an absent/reserved register.
    /// Registers 16..31 have implementation-dependent bus/garbage values;
    /// executing a read of those reports Unsupported instead of inventing one.
    pub fn read_cop0(&self, index: u8) -> Option<u32> {
        Some(match index {
            3 => self.debug[0],
            5 => self.debug[1],
            6 => self.target_address,
            7 => self.debug[2],
            8 => self.bad_vaddr,
            9 => self.debug[3],
            11 => self.debug[4],
            12 => self.status,
            13 => self.cause,
            14 => self.epc,
            // The PS2 IOP has revision 0x1f, distinct from the PSX's 0x02.
            15 => 0x1f,
            _ => return None,
        })
    }

    /// CP0 writes: only the software interrupt bits of Cause are writable;
    /// BadVAddr, TAR, EPC and PRID are read-only on the R3000A.
    pub fn write_cop0(&mut self, index: u8, value: u32) {
        match index {
            3 => self.debug[0] = value,
            5 => self.debug[1] = value,
            7 => self.debug[2] = value,
            9 => self.debug[3] = value,
            11 => self.debug[4] = value,
            12 => self.status = value,
            13 => self.cause = self.cause & !0x300 | value & 0x300,
            _ => {}
        }
    }

    pub fn step<B: Bus>(&mut self, bus: &mut B) -> StepOutcome {
        self.step_inner(bus, true)
    }

    /// Native BIOS only: its interrupt owner has already routed pending lines.
    /// Sample real Cause.IP2 and execute the same pipeline/fault semantics, but
    /// delegate interrupt entry to that owner. In particular, a transport-owned
    /// SIF line must not send a native module to an uninstalled raw ROM vector.
    /// Ordinary/raw execution always uses `step`, including hardware IRQ entry.
    pub fn step_delegated_interrupts<B: Bus>(&mut self, bus: &mut B) -> StepOutcome {
        self.step_inner(bus, false)
    }

    fn step_inner<B: Bus>(&mut self, bus: &mut B, deliver_interrupt: bool) -> StepOutcome {
        self.r[0] = 0;
        self.cause = self.cause & !0x400 | if bus.irq_pending() { 0x400 } else { 0 };
        let pc = self.pc;
        let mut outcome = StepOutcome {
            pc,
            instruction: None,
            exception: None,
            fault_address: None,
            unsupported: None,
        };
        if deliver_interrupt && self.status & 1 != 0 && self.status & self.cause & 0xff00 != 0 {
            self.take_exception(
                Fault::new(Exception::Interrupt),
                pc,
                self.branch_delay,
                self.branch_taken,
                self.next_pc,
            );
            self.finish_pending(None);
            self.steps = self.steps.wrapping_add(1);
            outcome.exception = Some(Exception::Interrupt);
            return outcome;
        }
        // DCIC's master debug enable bits. Debug matching is deliberately not
        // claimed until its pipeline and breakpoint exceptions are implemented.
        if self.debug[2] & 0x0080_3000 != 0 {
            outcome.unsupported = Some(Unsupported::HardwareBreakpoints);
            return outcome;
        }
        if self.address(pc, 4, false).is_ok()
            && let Some(feature) = bus.cache_unsupported(pc, false, 0)
        {
            outcome.unsupported = Some(feature);
            return outcome;
        }
        let fetched = self.address(pc, 4, false).and_then(|physical| {
            bus.fetch32(physical, pc < 0xa000_0000)
                .map_err(|_| Fault::address(Exception::InstructionBus, pc))
        });
        let instruction = match fetched {
            Ok(value) => value,
            Err(fault) => {
                self.take_exception(
                    fault,
                    pc,
                    self.branch_delay,
                    self.branch_taken,
                    self.next_pc,
                );
                self.finish_pending(None);
                self.steps = self.steps.wrapping_add(1);
                outcome.exception = Some(fault.exception);
                outcome.fault_address = fault.address;
                return outcome;
            }
        };
        outcome.instruction = Some(instruction);
        // The decoder does not mutate state before these unsupported cases.
        let code = instruction >> 26;
        let data_address = self.r[((instruction >> 21) & 31) as usize]
            .wrapping_add(instruction as i16 as i32 as u32);
        let alignment = match code {
            0x21 | 0x25 | 0x29 => 2,
            0x23 | 0x2b => 4,
            _ => 1,
        };
        if is_data_access(instruction)
            && self
                .address(data_address, alignment, matches!(code, 0x28..=0x2b | 0x2e))
                .is_ok()
            && let Some(feature) =
                bus.cache_unsupported(data_address, self.status & (1 << 16) != 0, code as u8)
        {
            outcome.unsupported = Some(feature);
            return outcome;
        }
        if instruction >> 26 == 0x10 && instruction >> 21 & 31 == 0 && instruction >> 11 & 31 >= 16
        {
            outcome.unsupported = Some(Unsupported::Cop0Register((instruction >> 11 & 31) as u8));
            return outcome;
        }

        let delay = self.branch_delay;
        let taken = self.branch_taken;
        let arriving = self.pending_load.take();
        let following = self.next_pc;
        self.pc = following;
        self.next_pc = following.wrapping_add(4);
        self.branch_delay = false;
        self.branch_taken = false;
        let mut written = None;
        match self.execute(instruction, pc, arriving, &mut written, bus) {
            Ok(()) => {}
            Err(ExecuteError::Fault(fault)) => {
                self.take_exception(fault, pc, delay, taken, following);
                outcome.exception = Some(fault.exception);
                outcome.fault_address = fault.address;
            }
            Err(ExecuteError::Unsupported(feature)) => {
                // Currently unreachable: unsupported cases are preflighted
                // above. Keeping the return type explicit prevents a future
                // unsupported instruction being mapped to a hardware fault.
                self.pc = pc;
                self.next_pc = following;
                self.branch_delay = delay;
                self.branch_taken = taken;
                self.pending_load = arriving;
                outcome.unsupported = Some(feature);
                return outcome;
            }
        }
        if let Some((register, value)) = arriving
            && Some(register) != written
            && self.pending_load.map(|load| load.0) != Some(register)
        {
            self.r[register] = value;
        }
        self.r[0] = 0;
        self.steps = self.steps.wrapping_add(1);
        outcome
    }

    fn finish_pending(&mut self, written: Option<usize>) {
        if let Some((register, value)) = self.pending_load.take()
            && Some(register) != written
        {
            self.r[register] = value;
        }
        self.r[0] = 0;
    }

    fn take_exception(
        &mut self,
        fault: Fault,
        pc: u32,
        delay: bool,
        taken: bool,
        continuation: u32,
    ) {
        self.epc = if delay { pc.wrapping_sub(4) } else { pc };
        self.cause = self.cause & !0xf000_007c
            | (fault.exception as u32) << 2
            | u32::from(delay) << 31
            | u32::from(delay && taken) << 30
            | u32::from(fault.coprocessor.unwrap_or(0)) << 28;
        if delay && taken {
            self.target_address = continuation;
        }
        if matches!(
            fault.exception,
            Exception::AddressLoad | Exception::AddressStore
        ) && let Some(address) = fault.address
        {
            self.bad_vaddr = address;
        }
        self.status = self.status & !0x3f | (self.status & 0x0f) << 2;
        self.pc = if self.status & (1 << 22) != 0 {
            0xbfc0_0180
        } else {
            0x8000_0080
        };
        self.next_pc = self.pc.wrapping_add(4);
        self.branch_delay = false;
        self.branch_taken = false;
    }

    fn address(&self, address: u32, alignment: u32, store: bool) -> Result<u32, Fault> {
        if address & (alignment - 1) != 0 || self.status & 2 != 0 && address & 0x8000_0000 != 0 {
            return Err(Fault::address(
                if store {
                    Exception::AddressStore
                } else {
                    Exception::AddressLoad
                },
                address,
            ));
        }
        Ok(if (0x8000_0000..0xc000_0000).contains(&address) {
            address & 0x1fff_ffff
        } else {
            address
        })
    }

    fn set(&mut self, register: usize, value: u32, written: &mut Option<usize>) {
        if register != 0 {
            self.r[register] = value;
            *written = Some(register);
        }
    }

    fn load(&mut self, register: usize, value: u32) {
        if register != 0 {
            self.pending_load = Some((register, value));
        }
    }

    fn branch(&mut self, target: u32, taken: bool) {
        self.branch_delay = true;
        self.branch_taken = taken;
        if taken {
            self.next_pc = target;
        }
    }

    fn execute<B: Bus>(
        &mut self,
        op: u32,
        current: u32,
        arriving: Option<(usize, u32)>,
        written: &mut Option<usize>,
        bus: &mut B,
    ) -> Result<(), ExecuteError> {
        let (rs, rt, rd) = (
            ((op >> 21) & 31) as usize,
            ((op >> 16) & 31) as usize,
            ((op >> 11) & 31) as usize,
        );
        let (a, b) = (self.r[rs], self.r[rt]);
        let imm = op & 0xffff;
        let signed = op as i16 as i32 as u32;
        let branch_target = current.wrapping_add(4).wrapping_add(signed << 2);
        let address = a.wrapping_add(signed);
        let code = op >> 26;
        let isolated = self.status & (1 << 16) != 0;
        match code {
            0 => self.special(op, current, a, b, rd, written)?,
            1 => {
                if !matches!(rt, 0 | 1 | 16 | 17) {
                    return Err(Fault::new(Exception::ReservedInstruction).into());
                }
                let taken = ((a as i32) < 0) ^ (rt & 1 != 0);
                if rt & 16 != 0 {
                    self.set(31, current.wrapping_add(8), written);
                }
                self.branch(branch_target, taken);
            }
            2 | 3 => {
                if code == 3 {
                    self.set(31, current.wrapping_add(8), written);
                }
                self.branch(
                    current.wrapping_add(4) & 0xf000_0000 | (op & 0x03ff_ffff) << 2,
                    true,
                );
            }
            4 => self.branch(branch_target, a == b),
            5 => self.branch(branch_target, a != b),
            6 => self.branch(branch_target, a as i32 <= 0),
            7 => self.branch(branch_target, a as i32 > 0),
            8 => {
                let value = (a as i32)
                    .checked_add(signed as i32)
                    .ok_or_else(|| Fault::new(Exception::Overflow))?;
                self.set(rt, value as u32, written);
            }
            9 => self.set(rt, a.wrapping_add(signed), written),
            10 => self.set(rt, u32::from((a as i32) < signed as i32), written),
            11 => self.set(rt, u32::from(a < signed), written),
            12 => self.set(rt, a & imm, written),
            13 => self.set(rt, a | imm, written),
            14 => self.set(rt, a ^ imm, written),
            15 => self.set(rt, imm << 16, written),
            16 => {
                if self.status & 2 != 0 && self.status & (1 << 28) == 0 {
                    return Err(Fault::coprocessor(0).into());
                }
                match rs {
                    0 => {
                        if rd >= 16 {
                            return Err(ExecuteError::Unsupported(Unsupported::Cop0Register(
                                rd as u8,
                            )));
                        }
                        let value = self
                            .read_cop0(rd as u8)
                            .ok_or_else(|| Fault::new(Exception::ReservedInstruction))?;
                        self.load(rt, value);
                    }
                    4 => self.write_cop0(rd as u8, b),
                    16..=31 if op & 0x3f == 0x10 => {
                        self.status = self.status & !0x0f | self.status >> 2 & 0x0f
                    }
                    _ => return Err(Fault::new(Exception::ReservedInstruction).into()),
                }
            }
            17..=19 => return Err(self.absent_coprocessor((code & 3) as u8).into()),
            0x20 | 0x24 => {
                let physical = self.address(address, 1, false)?;
                let value = bus
                    .data_read(physical, 1, isolated)
                    .map_err(|_| Fault::address(Exception::DataBus, address))?;
                self.load(
                    rt,
                    if code == 0x20 {
                        value as u8 as i8 as i32 as u32
                    } else {
                        value
                    },
                );
            }
            0x21 | 0x25 => {
                let physical = self.address(address, 2, false)?;
                let value = bus
                    .data_read(physical, 2, isolated)
                    .map_err(|_| Fault::address(Exception::DataBus, address))?;
                self.load(
                    rt,
                    if code == 0x21 {
                        value as u16 as i16 as i32 as u32
                    } else {
                        value
                    },
                );
            }
            0x22 | 0x26 => {
                // LWL/LWR bypass only the matching arriving load, so pairs
                // may be adjacent while ordinary users still see old GPRs.
                self.address(address, 1, false)?;
                let physical = self.address(address & !3, 4, false)?;
                let word = bus
                    .data_read(physical, 4, isolated)
                    .map_err(|_| Fault::address(Exception::DataBus, address))?;
                let previous = arriving
                    .filter(|(register, _)| *register == rt)
                    .map_or(b, |(_, value)| value);
                let shift = (address & 3) * 8;
                let value = if code == 0x22 {
                    previous & (0x00ff_ffff >> shift) | word << (24 - shift)
                } else {
                    previous & !(u32::MAX >> shift) | word >> shift
                };
                self.load(rt, value);
            }
            0x23 => {
                let physical = self.address(address, 4, false)?;
                let value = bus
                    .data_read(physical, 4, isolated)
                    .map_err(|_| Fault::address(Exception::DataBus, address))?;
                self.load(rt, value);
            }
            0x28 => {
                let physical = self.address(address, 1, true)?;
                let shift = (physical & 3) * 8;
                bus.data_write(
                    physical & !3,
                    (b & 255) << shift,
                    1 << (physical & 3),
                    isolated,
                    1,
                )
                .map_err(|_| Fault::address(Exception::DataBus, address))?;
            }
            0x29 => {
                let physical = self.address(address, 2, true)?;
                let shift = (physical & 3) * 8;
                bus.data_write(
                    physical & !3,
                    (b & 0xffff) << shift,
                    3 << (physical & 3),
                    isolated,
                    2,
                )
                .map_err(|_| Fault::address(Exception::DataBus, address))?;
            }
            0x2a | 0x2e => {
                self.address(address, 1, true)?;
                let physical = self.address(address & !3, 4, true)?;
                let shift = (address & 3) * 8;
                let (value, mask) = if code == 0x2a {
                    (b >> (24 - shift), (0x0fu8 >> (3 - (address & 3))))
                } else {
                    (b << shift, (0x0fu8 << (address & 3)) & 0x0f)
                };
                bus.data_write(physical, value, mask, isolated, 0)
                    .map_err(|_| Fault::address(Exception::DataBus, address))?;
            }
            0x2b => {
                let physical = self.address(address, 4, true)?;
                bus.data_write(physical, b, 15, isolated, 4)
                    .map_err(|_| Fault::address(Exception::DataBus, address))?;
            }
            // LWC0/SWC0 have no register/bus interface on this processor.
            0x30 | 0x38 => return Err(Fault::coprocessor(0).into()),
            0x31..=0x33 | 0x39..=0x3b => {
                return Err(self.absent_coprocessor((code & 3) as u8).into());
            }
            _ => return Err(Fault::new(Exception::ReservedInstruction).into()),
        }
        Ok(())
    }

    fn absent_coprocessor(&self, index: u8) -> Fault {
        if self.status & (1 << (28 + index)) == 0 {
            Fault::coprocessor(index)
        } else {
            Fault::new(Exception::ReservedInstruction)
        }
    }

    fn special(
        &mut self,
        op: u32,
        pc: u32,
        a: u32,
        b: u32,
        rd: usize,
        written: &mut Option<usize>,
    ) -> Result<(), Fault> {
        let shift = op >> 6 & 31;
        match op & 63 {
            0 => self.set(rd, b << shift, written),
            2 => self.set(rd, b >> shift, written),
            3 => self.set(rd, ((b as i32) >> shift) as u32, written),
            4 => self.set(rd, b << (a & 31), written),
            6 => self.set(rd, b >> (a & 31), written),
            7 => self.set(rd, ((b as i32) >> (a & 31)) as u32, written),
            8 => self.branch(a, true),
            9 => {
                self.set(rd, pc.wrapping_add(8), written);
                self.branch(a, true);
            }
            12 => return Err(Fault::new(Exception::Syscall)),
            13 => return Err(Fault::new(Exception::Break)),
            16 => self.set(rd, self.hi, written),
            17 => self.hi = a,
            18 => self.set(rd, self.lo, written),
            19 => self.lo = a,
            24 => {
                let product = i64::from(a as i32) * i64::from(b as i32);
                (self.hi, self.lo) = ((product >> 32) as u32, product as u32);
            }
            25 => {
                let product = u64::from(a) * u64::from(b);
                (self.hi, self.lo) = ((product >> 32) as u32, product as u32);
            }
            26 => {
                (self.lo, self.hi) = match (a as i32, b as i32) {
                    (n, 0) => (if n < 0 { 1 } else { u32::MAX }, a),
                    (i32::MIN, -1) => (0x8000_0000, 0),
                    (n, d) => ((n / d) as u32, (n % d) as u32),
                };
            }
            27 => {
                (self.lo, self.hi) = match a.checked_div(b) {
                    Some(quotient) => (quotient, a % b),
                    None => (u32::MAX, a),
                }
            }
            32 => self.set(
                rd,
                (a as i32)
                    .checked_add(b as i32)
                    .ok_or_else(|| Fault::new(Exception::Overflow))? as u32,
                written,
            ),
            33 => self.set(rd, a.wrapping_add(b), written),
            34 => self.set(
                rd,
                (a as i32)
                    .checked_sub(b as i32)
                    .ok_or_else(|| Fault::new(Exception::Overflow))? as u32,
                written,
            ),
            35 => self.set(rd, a.wrapping_sub(b), written),
            36 => self.set(rd, a & b, written),
            37 => self.set(rd, a | b, written),
            38 => self.set(rd, a ^ b, written),
            39 => self.set(rd, !(a | b), written),
            42 => self.set(rd, u32::from((a as i32) < b as i32), written),
            43 => self.set(rd, u32::from(a < b), written),
            _ => return Err(Fault::new(Exception::ReservedInstruction)),
        }
        Ok(())
    }
}

fn is_data_access(instruction: u32) -> bool {
    matches!(instruction >> 26, 0x20..=0x26 | 0x28..=0x2b | 0x2e)
}
