//! DSP interface, ARAM and audio DMA, with the ROM bootstrap mail protocol.
//!
//! Register definitions and bootstrap protocol are checked against Dolphin's
//! DSP.cpp, DSPHLE.cpp and UCodes/{ROM,INIT}.cpp and libogc's dsp.c.
//! There is no DSP instruction core: an uploaded task is identified by its
//! HashEctor hash and, when it is AX, run at a high level (`ax`). Any other
//! task is reported, never acknowledged as completed.

pub mod ax;
pub mod zelda;

use crate::memory::MemoryError;
use savestate::{BadState, State};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
};

pub const ARAM_SIZE: usize = 16 * 1024 * 1024;
pub const SAMPLE_HZ: u32 = 32_000;
const BLOCK_CLOCKS: u64 = 486_000_000 / 4_000;
const DSP_IRQ: u16 = 0x80;
const ARAM_IRQ: u16 = 0x20;
const AUDIO_IRQ: u16 = 8;
const IRQS: u16 = DSP_IRQ | ARAM_IRQ | AUDIO_IRQ;
const HALT: u16 = 4;
const INIT: u16 = 0x800;
const INIT_BUSY: u16 = 0x400;
const ARAM_BUSY: u16 = 0x200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Diagnostic {
    UnsupportedTask {
        address: u32,
        length: u32,
        entry: u16,
        hash: u32,
    },
    UnsupportedMail {
        mail: u32,
    },
    InvalidBootstrap {
        command: u32,
    },
    InvalidAudioBuffer {
        address: u32,
    },
    MailboxOverflow,
    Ax(ax::Problem),
    Zelda(zelda::Error),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dsp {
    aram: Vec<u8>,
    control: u16,
    to_dsp: u32,
    to_dsp_pending: bool,
    last_mail: Cell<u32>,
    /// Mails to the CPU; a flagged one raises the DSP interrupt once read.
    mails: RefCell<VecDeque<(u32, bool)>>,
    /// Set by reading a flagged mail, applied by the next tick.
    mail_irq: Cell<bool>,
    /// Mails the microcode sends later: CPU clocks left, mail.
    delayed: VecDeque<(u64, u32)>,
    /// 0 ROM, 1 startup initialization, 2 unsupported uploaded task, 3 AX,
    /// 4 Zelda (light protocol).
    protocol: u8,
    ax: Option<Box<ax::Ax>>,
    zelda: Option<Box<zelda::ZeldaLight>>,
    next_parameter: u32,
    task_address: u32,
    task_length: u32,
    task_destination: u16,
    task_dmem_length: u16,
    task_entry: u16,
    task_fields: u8,
    init_clocks: u64,
    aram_info: u16,
    aram_refresh: u16,
    aram_main_address: u32,
    aram_address: u32,
    aram_count: u32,
    aram_clocks: u64,
    audio_address: u32,
    audio_control: u16,
    audio_current: u32,
    audio_left: u16,
    audio_phase: u64,
    audio_irq_clocks: u64,
    // Host output and diagnostics are not guest state.
    audio: Vec<i16>,
    diagnostics: Vec<Diagnostic>,
}

impl Default for Dsp {
    fn default() -> Self {
        Self {
            aram: vec![0; ARAM_SIZE],
            control: HALT | INIT,
            to_dsp: 0,
            to_dsp_pending: false,
            last_mail: Cell::new(0),
            mails: RefCell::new(VecDeque::from([(0x8071_feed, false)])),
            mail_irq: Cell::new(false),
            delayed: VecDeque::new(),
            protocol: 0,
            ax: None,
            zelda: None,
            next_parameter: 0,
            task_address: 0,
            task_length: 0,
            task_destination: 0,
            task_dmem_length: 0,
            task_entry: 0,
            task_fields: 0,
            init_clocks: 0,
            aram_info: 0,
            aram_refresh: 156,
            aram_main_address: 0,
            aram_address: 0,
            aram_count: 0,
            aram_clocks: 0,
            audio_address: 0,
            audio_control: 0,
            audio_current: 0,
            audio_left: 0,
            audio_phase: 0,
            audio_irq_clocks: 0,
            audio: Vec::new(),
            diagnostics: Vec::new(),
        }
    }
}

impl Dsp {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn aram(&self) -> &[u8] {
        &self.aram
    }
    pub fn aram_mut(&mut self) -> &mut [u8] {
        &mut self.aram
    }
    pub fn audio(&self) -> &[i16] {
        &self.audio
    }
    pub fn take_audio(&mut self) -> Vec<i16> {
        std::mem::take(&mut self.audio)
    }
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }
    pub fn take_diagnostics(&mut self) -> Vec<Diagnostic> {
        std::mem::take(&mut self.diagnostics)
    }
    pub fn interrupt_pending(&self) -> bool {
        (self.control >> 1) & self.control & IRQS != 0
    }

    pub fn read(&self, offset: u32, size: usize) -> Result<u64, MemoryError> {
        validate_access(offset, size)?;
        if size == 1 {
            let half = self.read_half(offset & !1, offset & 1 != 0);
            return Ok(u64::from(if offset & 1 == 0 {
                half >> 8
            } else {
                half & 255
            }));
        }
        let mut result = 0;
        for half in 0..size / 2 {
            result = (result << 16) | u64::from(self.read_half(offset + half as u32 * 2, true));
        }
        Ok(result)
    }

    fn read_half(&self, offset: u32, acknowledge: bool) -> u16 {
        match offset {
            0x5000 => {
                ((self.to_dsp >> 16) as u16 & 0x7fff) | if self.to_dsp_pending { 0x8000 } else { 0 }
            }
            0x5002 => self.to_dsp as u16,
            0x5004 | 0x5006 => {
                let active = self.control & HALT == 0;
                let mail = if active {
                    self.mails
                        .borrow()
                        .front()
                        .map_or(self.last_mail.get(), |&(mail, _)| mail)
                } else {
                    self.last_mail.get()
                };
                self.last_mail.set(mail);
                if offset == 0x5006 && acknowledge {
                    if active && self.mails.borrow_mut().pop_front().is_some_and(|(_, irq)| irq) {
                        self.mail_irq.set(true);
                    }
                    self.last_mail.set(mail & 0x7fff_ffff);
                }
                if offset == 0x5004 {
                    (mail >> 16) as u16
                } else {
                    mail as u16
                }
            }
            0x500a => self.control,
            0x5012 => self.aram_info,
            0x5016 => 1,
            0x501a => self.aram_refresh,
            0x5020 => (self.aram_main_address >> 16) as u16,
            0x5022 => self.aram_main_address as u16,
            0x5024 => (self.aram_address >> 16) as u16,
            0x5026 => self.aram_address as u16,
            0x5028 => (self.aram_count >> 16) as u16,
            0x502a => self.aram_count as u16,
            0x5030 => (self.audio_address >> 16) as u16,
            0x5032 => self.audio_address as u16,
            0x5036 => self.audio_control,
            0x503a => self.audio_left.saturating_sub(1),
            _ => 0,
        }
    }

    pub fn write(
        &mut self,
        offset: u32,
        size: usize,
        value: u64,
        ram: &mut [u8],
    ) -> Result<(), MemoryError> {
        validate_access(offset, size)?;
        if size == 1 {
            let old = self.read_half(offset & !1, false);
            let half = if offset & 1 == 0 {
                (old & 255) | ((value as u16 & 255) << 8)
            } else {
                (old & 0xff00) | (value as u16 & 255)
            };
            return self.write_half(offset & !1, half, ram);
        }
        for half in 0..size / 2 {
            let shift = (size / 2 - half - 1) * 16;
            self.write_half(offset + half as u32 * 2, (value >> shift) as u16, ram)?;
        }
        Ok(())
    }

    fn write_half(&mut self, offset: u32, value: u16, ram: &mut [u8]) -> Result<(), MemoryError> {
        match offset {
            0x5000 => self.to_dsp = (self.to_dsp & 0xffff) | (u32::from(value) << 16),
            0x5002 => {
                self.to_dsp = (self.to_dsp & 0xffff_0000) | u32::from(value);
                self.to_dsp_pending = true;
                if self.control & HALT == 0 {
                    self.receive_mail(self.to_dsp, ram)?;
                    self.to_dsp &= 0x7fff_ffff;
                    self.to_dsp_pending = false;
                }
            }
            0x500a => self.write_control(value),
            0x5012 => self.aram_info = value & 0x7f,
            0x501a => self.aram_refresh = value & 0x7ff,
            0x5020 => {
                self.aram_main_address =
                    (self.aram_main_address & 0xffff) | (u32::from(value & 0x3ff) << 16)
            }
            0x5022 => {
                self.aram_main_address =
                    (self.aram_main_address & 0xffff_0000) | u32::from(value & 0xffe0)
            }
            0x5024 => {
                self.aram_address = (self.aram_address & 0xffff) | (u32::from(value & 0x3ff) << 16)
            }
            0x5026 => {
                self.aram_address = (self.aram_address & 0xffff_0000) | u32::from(value & 0xffe0)
            }
            0x5028 => {
                self.aram_count = (self.aram_count & 0xffff) | (u32::from(value & 0x83ff) << 16)
            }
            0x502a => {
                self.aram_count = (self.aram_count & 0xffff_0000) | u32::from(value & 0xffe0);
                self.transfer_aram(ram)?;
            }
            0x5030 => {
                self.audio_address =
                    (self.audio_address & 0xffff) | (u32::from(value & 0x3ff) << 16)
            }
            0x5032 => {
                self.audio_address = (self.audio_address & 0xffff_0000) | u32::from(value & 0xffe0)
            }
            0x5036 => {
                let start = self.audio_control & 0x8000 == 0 && value & 0x8000 != 0;
                self.audio_control = value;
                if start {
                    self.audio_current = self.audio_address;
                    self.audio_left = value & 0x7fff;
                    self.audio_irq_clocks = 200;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn write_control(&mut self, value: u16) {
        let old = self.control;
        let pending = (old & IRQS) & !(value & IRQS);
        self.control = (old & ARAM_BUSY) | pending | (value & (HALT | INIT | 0x150 | 2));
        if value & 1 != 0 {
            self.protocol = 0;
            self.ax = None;
            self.zelda = None;
            self.delayed.clear();
            self.mail_irq.set(false);
            self.next_parameter = 0;
            self.task_fields = 0;
            self.to_dsp = 0;
            self.to_dsp_pending = false;
            self.last_mail.set(0);
            self.mails.borrow_mut().clear();
            self.push_mail(0x8071_feed);
            self.audio_control = 0;
        }
        if old & INIT != 0 && value & INIT == 0 {
            // The hardware startup loader runs the initialization routine;
            // its sole mailbox result is "TCH". This is a control transition,
            // not a completion reply to arbitrary uploaded microcode.
            self.protocol = 1;
            self.control |= INIT_BUSY;
            self.init_clocks = 130 * 12;
            self.mails.borrow_mut().clear();
            self.push_mail(0x8054_4348);
        }
    }

    fn push_mail(&mut self, mail: u32) {
        if self.mails.borrow().len() >= 32 {
            self.diagnostics.push(Diagnostic::MailboxOverflow);
        } else {
            self.mails.borrow_mut().push_back((mail, false));
        }
    }

    /// A mail with the DSP interrupt: raised now when no mail is waiting,
    /// else once the waiting one is read (Dolphin's MailHandler).
    fn push_mail_irq(&mut self, mail: u32) {
        let mut mails = self.mails.borrow_mut();
        if mails.len() >= 32 {
            drop(mails);
            self.diagnostics.push(Diagnostic::MailboxOverflow);
            return;
        }
        match mails.front_mut() {
            Some(front) => front.1 = true,
            None => self.control |= DSP_IRQ,
        }
        mails.push_back((mail, false));
    }

    /// Starts an uploaded microcode, if it is one we run.
    fn boot(&mut self, hash: u32) -> bool {
        if hash == zelda::LUIGI_HASH {
            self.mails.borrow_mut().clear();
            self.delayed.clear();
            self.protocol = 4;
            self.ax = None;
            self.zelda = Some(Box::default());
            // The light protocol's start: a handshake mail, no interrupt.
            self.push_mail(zelda::HANDSHAKE);
            return true;
        }
        if !ax::is_ax(hash) {
            return false;
        }
        self.mails.borrow_mut().clear();
        self.delayed.clear();
        self.protocol = 3;
        self.zelda = None;
        self.ax = Some(Box::new(ax::Ax::new(hash)));
        let mut actions = vec![ax::Ax::start()];
        self.apply(&mut actions, &[]);
        true
    }

    fn apply(&mut self, actions: &mut Vec<ax::Action>, ram: &[u8]) {
        for action in actions.drain(..) {
            match action {
                ax::Action::Mail { mail, delay: 0 } => self.push_mail_irq(mail),
                ax::Action::Mail { mail, delay } => {
                    if self.delayed.len() >= 32 {
                        self.diagnostics.push(Diagnostic::MailboxOverflow);
                    } else {
                        self.delayed.push_back((delay, mail));
                    }
                }
                ax::Action::Rom => {
                    self.protocol = 0;
                    self.ax = None;
                    self.delayed.clear();
                    self.mails.borrow_mut().clear();
                    self.push_mail(0x8071_feed);
                }
                ax::Action::Boot { iram_address, iram_size, entry } => {
                    let hash = match main_range(iram_address, usize::from(iram_size), ram.len()) {
                        Ok(range) => ram[range]
                            .iter()
                            .fold(0u32, |hash, byte| (hash ^ u32::from(*byte)).rotate_left(3)),
                        Err(_) => 0,
                    };
                    if self.boot(hash) {
                        return;
                    }
                    self.diagnostics.push(Diagnostic::UnsupportedTask {
                        address: iram_address,
                        length: u32::from(iram_size),
                        entry,
                        hash,
                    });
                    self.push_mail_irq(ax::DSP_DONE);
                }
                ax::Action::Problem(problem) => self.diagnostics.push(Diagnostic::Ax(problem)),
            }
        }
    }

    fn receive_mail(&mut self, mail: u32, ram: &mut [u8]) -> Result<(), MemoryError> {
        if self.protocol == 1 {
            return Ok(());
        }
        if self.protocol == 2 {
            self.diagnostics.push(Diagnostic::UnsupportedMail { mail });
            return Ok(());
        }
        if let Some(zelda) = self.zelda.as_mut() {
            match zelda.handle_mail(mail, ram, &self.aram) {
                Ok(reply) => {
                    if let Some(mail) = reply.mail {
                        self.push_mail(mail);
                    }
                    if reply.interrupt {
                        self.control |= DSP_IRQ;
                    }
                }
                Err(error) => self.diagnostics.push(Diagnostic::Zelda(error)),
            }
            return Ok(());
        }
        if let Some(ax) = self.ax.as_mut() {
            let mut actions = Vec::new();
            ax.mail(mail, ram, &mut self.aram, &mut actions);
            self.apply(&mut actions, ram);
            return Ok(());
        }
        if self.next_parameter == 0 {
            if mail & 0xffff_0000 == 0x80f3_0000 {
                self.next_parameter = mail;
            } else {
                self.push_mail(0xfeee_0000 | (mail & 0xffff));
            }
            return Ok(());
        }
        let command = std::mem::take(&mut self.next_parameter);
        match command {
            0x80f3_a001 => {
                self.task_address = mail;
                self.task_fields |= 1;
            }
            0x80f3_a002 => {
                self.task_length = mail & 0xffff;
                self.task_fields |= 2;
            }
            0x80f3_b002 => self.task_dmem_length = mail as u16,
            0x80f3_c002 => self.task_destination = mail as u16,
            0x80f3_d001 => {
                self.task_entry = mail as u16;
                if self.task_fields & 3 != 3 || self.task_length == 0 {
                    self.diagnostics
                        .push(Diagnostic::InvalidBootstrap { command });
                    return Ok(());
                }
                let range = main_range(self.task_address, self.task_length as usize, ram.len())?;
                let hash = ram[range]
                    .iter()
                    .fold(0u32, |hash, byte| (hash ^ u32::from(*byte)).rotate_left(3));
                if self.boot(hash) {
                    return Ok(());
                }
                self.protocol = 2;
                self.diagnostics.push(Diagnostic::UnsupportedTask {
                    address: self.task_address,
                    length: self.task_length,
                    entry: self.task_entry,
                    hash,
                });
            }
            _ => self
                .diagnostics
                .push(Diagnostic::InvalidBootstrap { command }),
        }
        Ok(())
    }

    fn transfer_aram(&mut self, ram: &mut [u8]) -> Result<(), MemoryError> {
        let count = (self.aram_count & 0x7fff_ffff) as usize;
        let range = main_range(self.aram_main_address, count, ram.len())?;
        let aram_start = self.aram_address & 0x03ff_ffff;
        if (aram_start as usize) < ARAM_SIZE {
            for (index, main) in ram[range].iter_mut().enumerate() {
                let bus_address = aram_start as usize + index;
                let address = bus_address & (ARAM_SIZE - 1);
                if self.aram_count & 0x8000_0000 != 0 {
                    *main = self.aram[address];
                } else {
                    self.aram[address] = *main;
                    if self.aram_info & 15 == 4 && bus_address < 0x400000 {
                        self.aram[address + 0x400000] = *main;
                    }
                }
            }
        }
        // Starts beyond installed ARAM select the high-speed expansion port.
        // With no device attached, reads leave main RAM unchanged and writes
        // are discarded. The bus transaction still retires and interrupts.
        // This differs from a transfer starting inside ARAM and wrapping its
        // memory index. See Dolphin DSP.cpp and HSP_DeviceNull.cpp.
        self.aram_main_address = (self.aram_main_address & 0x03ff_ffff).wrapping_add(count as u32);
        self.aram_address = aram_start.wrapping_add(count as u32);
        self.aram_count &= 0x8000_0000;
        self.control |= ARAM_BUSY;
        self.aram_clocks = (count as u64 / 32 * 246).max(1);
        Ok(())
    }

    /// Clocks during which `tick` would only count time.
    #[cfg_attr(not(any(target_arch = "arm", target_arch = "aarch64")), allow(dead_code))]
    pub(crate) fn quiet_clocks(&self) -> u64 {
        if self.mail_irq.get() || self.to_dsp_pending {
            return 0;
        }
        let mut quiet = BLOCK_CLOCKS - self.audio_phase;
        for clocks in [self.init_clocks, self.aram_clocks, self.audio_irq_clocks].map(u64::from) {
            if clocks != 0 {
                quiet = quiet.min(clocks);
            }
        }
        for &(clocks, _) in &self.delayed {
            quiet = quiet.min(u64::from(clocks));
        }
        quiet
    }

    /// CPU clocks at 486 MHz. Audio is fetched from live main RAM in 32-byte
    /// bursts, eight stereo frames per 4 kHz DMA event.
    pub fn tick(&mut self, cycles: u64, ram: &mut [u8]) {
        if self.mail_irq.replace(false) {
            self.control |= DSP_IRQ;
        }
        if !self.delayed.is_empty() {
            let mut due = Vec::new();
            for (clocks, mail) in self.delayed.iter_mut() {
                *clocks = clocks.saturating_sub(cycles);
                if *clocks == 0 {
                    due.push(*mail);
                }
            }
            self.delayed.retain(|&(clocks, _)| clocks != 0);
            for mail in due {
                self.push_mail_irq(mail);
            }
        }
        if self.to_dsp_pending && self.control & HALT == 0 {
            let mail = self.to_dsp;
            if self.receive_mail(mail, ram).is_err() {
                self.diagnostics
                    .push(Diagnostic::InvalidBootstrap { command: mail });
            }
            self.to_dsp_pending = false;
            self.to_dsp &= 0x7fff_ffff;
        }
        if self.init_clocks != 0 {
            self.init_clocks = self.init_clocks.saturating_sub(cycles);
            if self.init_clocks == 0 {
                self.control &= !INIT_BUSY;
            }
        }
        if self.aram_clocks != 0 {
            self.aram_clocks = self.aram_clocks.saturating_sub(cycles);
            if self.aram_clocks == 0 {
                self.control = (self.control & !ARAM_BUSY) | ARAM_IRQ;
            }
        }
        if self.audio_irq_clocks != 0 {
            self.audio_irq_clocks = self.audio_irq_clocks.saturating_sub(cycles);
            if self.audio_irq_clocks == 0 {
                self.control |= AUDIO_IRQ;
            }
        }
        // Called every instruction: count down instead of dividing.
        self.audio_phase += cycles;
        if self.audio_phase < BLOCK_CLOCKS {
            return;
        }
        let blocks = if cycles < BLOCK_CLOCKS { 1 } else { self.audio_phase / BLOCK_CLOCKS };
        self.audio_phase -= blocks * BLOCK_CLOCKS;
        if self.audio_control & 0x8000 == 0 {
            return;
        }
        for _ in 0..blocks {
            match main_range(self.audio_current, 32, ram.len()) {
                Ok(range) => {
                    for pair in ram[range].chunks_exact(2) {
                        self.audio.push(i16::from_be_bytes([pair[0], pair[1]]));
                    }
                }
                Err(_) => {
                    self.diagnostics.push(Diagnostic::InvalidAudioBuffer {
                        address: self.audio_current,
                    });
                    self.audio.extend_from_slice(&[0; 16]);
                }
            }
            if self.audio_left != 0 {
                self.audio_left -= 1;
                self.audio_current = self.audio_current.wrapping_add(32);
            }
            if self.audio_left == 0 {
                self.audio_left = self.audio_control & 0x7fff;
                self.audio_current = self.audio_address;
                self.control |= AUDIO_IRQ;
            }
        }
    }
}

fn validate_access(offset: u32, size: usize) -> Result<(), MemoryError> {
    if !matches!(size, 1 | 2 | 4 | 8)
        || offset < 0x5000
        || offset
            .checked_add(size as u32)
            .is_none_or(|end| end > 0x503c)
    {
        return Err(MemoryError::Unmapped {
            address: 0xcc00_0000 | offset,
            size,
        });
    }
    if size > 1 && offset & 1 != 0 {
        return Err(MemoryError::Unaligned {
            address: 0xcc00_0000 | offset,
            alignment: 2,
        });
    }
    Ok(())
}

fn main_range(
    address: u32,
    count: usize,
    size: usize,
) -> Result<std::ops::Range<usize>, MemoryError> {
    let start = (address & 0x03ff_ffff) as usize;
    let end = start
        .checked_add(count)
        .filter(|&end| end <= size)
        .ok_or(MemoryError::Unmapped {
            address,
            size: count,
        })?;
    Ok(start..end)
}

impl State for Dsp {
    fn save(&self, out: &mut Vec<u8>) {
        self.aram.save(out);
        self.control.save(out);
        self.to_dsp.save(out);
        self.to_dsp_pending.save(out);
        self.last_mail.get().save(out);
        let mails = self.mails.borrow();
        (mails.len() as u8).save(out);
        for &(mail, irq) in mails.iter() {
            mail.save(out);
            irq.save(out);
        }
        self.mail_irq.get().save(out);
        (self.delayed.len() as u8).save(out);
        for &(clocks, mail) in &self.delayed {
            clocks.save(out);
            mail.save(out);
        }
        self.protocol.save(out);
        self.ax.is_some().save(out);
        if let Some(ax) = &self.ax {
            ax.save(out);
        }
        self.zelda.is_some().save(out);
        if let Some(zelda) = &self.zelda {
            zelda.save(out);
        }
        self.next_parameter.save(out);
        self.task_address.save(out);
        self.task_length.save(out);
        self.task_destination.save(out);
        self.task_dmem_length.save(out);
        self.task_entry.save(out);
        self.task_fields.save(out);
        self.init_clocks.save(out);
        self.aram_info.save(out);
        self.aram_refresh.save(out);
        self.aram_main_address.save(out);
        self.aram_address.save(out);
        self.aram_count.save(out);
        self.aram_clocks.save(out);
        self.audio_address.save(out);
        self.audio_control.save(out);
        self.audio_current.save(out);
        self.audio_left.save(out);
        self.audio_phase.save(out);
        self.audio_irq_clocks.save(out);
    }
    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut next = Self::default();
        next.aram.load(input)?;
        next.control.load(input)?;
        next.to_dsp.load(input)?;
        next.to_dsp_pending.load(input)?;
        let mut last = 0u32;
        last.load(input)?;
        next.last_mail.set(last);
        let mut count = 0u8;
        count.load(input)?;
        if count > 32 {
            return Err(BadState);
        }
        next.mails.borrow_mut().clear();
        for _ in 0..count {
            let (mut mail, mut irq) = (0u32, false);
            mail.load(input)?;
            irq.load(input)?;
            next.mails.borrow_mut().push_back((mail, irq));
        }
        let mut mail_irq = false;
        mail_irq.load(input)?;
        next.mail_irq.set(mail_irq);
        count.load(input)?;
        if count > 32 {
            return Err(BadState);
        }
        for _ in 0..count {
            let (mut clocks, mut mail) = (0u64, 0u32);
            clocks.load(input)?;
            mail.load(input)?;
            if clocks == 0 {
                return Err(BadState);
            }
            next.delayed.push_back((clocks, mail));
        }
        next.protocol.load(input)?;
        let mut has_ax = false;
        has_ax.load(input)?;
        if has_ax {
            let mut ax = Box::new(ax::Ax::new(0));
            ax.load(input)?;
            next.ax = Some(ax);
        }
        let mut has_zelda = false;
        has_zelda.load(input)?;
        if has_zelda {
            let mut zelda = Box::<zelda::ZeldaLight>::default();
            zelda.load(input)?;
            next.zelda = Some(zelda);
        }
        next.next_parameter.load(input)?;
        next.task_address.load(input)?;
        next.task_length.load(input)?;
        next.task_destination.load(input)?;
        next.task_dmem_length.load(input)?;
        next.task_entry.load(input)?;
        next.task_fields.load(input)?;
        next.init_clocks.load(input)?;
        next.aram_info.load(input)?;
        next.aram_refresh.load(input)?;
        next.aram_main_address.load(input)?;
        next.aram_address.load(input)?;
        next.aram_count.load(input)?;
        next.aram_clocks.load(input)?;
        next.audio_address.load(input)?;
        next.audio_control.load(input)?;
        next.audio_current.load(input)?;
        next.audio_left.load(input)?;
        next.audio_phase.load(input)?;
        next.audio_irq_clocks.load(input)?;
        if next.protocol > 4
            || (next.protocol == 3) != next.ax.is_some()
            || (next.protocol == 4) != next.zelda.is_some()
            || next.audio_phase >= BLOCK_CLOCKS
            || next.control & 0xf000 != 0
        {
            return Err(BadState);
        }
        *self = next;
        Ok(())
    }
}
