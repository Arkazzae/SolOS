//! AX, the audio microcode most GameCube games load into the DSP, done at a
//! high level: the game sends a command list every 5 ms (160 samples at
//! 32 kHz), its voices are read from ARAM through the DSP's accelerator,
//! resampled, mixed into nine buffers (main, aux A and aux B, each left,
//! right and surround) and written back to main RAM for the audio DMA.
//!
//! Behaviour follows Dolphin's DSPHLE (UCodes/AX.cpp, AXVoice.h, AXStructs.h
//! and DSP/DSPAccelerator.cpp); no microcode bytes are included. Without the
//! DSP ROM's coefficient table, polyphase resampling falls back to linear,
//! as Dolphin does when the table is missing.

use savestate::{BadState, State};

/// Samples per buffer: 5 ms at 32 kHz.
pub const FRAME: usize = 160;
const PER_MS: usize = 32;

pub const DSP_INIT: u32 = 0xdcd1_0000;
pub const DSP_RESUME: u32 = 0xdcd1_0001;
pub const DSP_YIELD: u32 = 0xdcd1_0002;
pub const DSP_DONE: u32 = 0xdcd1_0003;
const TASK_TO_DSP: u32 = 0xcdd1_0000;
const MAIL_RESUME: u32 = 0xcdd1_0000;
const MAIL_NEW_UCODE: u32 = 0xcdd1_0001;
const MAIL_RESET: u32 = 0xcdd1_0002;
const MAIL_CONTINUE: u32 = 0xcdd1_0003;
const MAIL_CMDLIST: u32 = 0xbabe_0000;
/// CPU clocks before a command list is reported done. Dolphin's figure for
/// an empty list; some games hang when the answer comes sooner.
pub const LIST_CLOCKS: u64 = 2500;
/// The oldest AX, which lays out its voices without the low-pass filter and
/// has its own mixer control bits.
const OLD_AX: u32 = 0x4e8a_8b21;

/// HashEctor values of the AX microcodes (Dolphin's UCodes.cpp).
pub fn is_ax(hash: u32) -> bool {
    matches!(hash, 0x3ad3_b7ac | 0x3daf_59b9 | OLD_AX | 0x07f8_8145 | 0xe213_6399)
}

/// What the microcode asks of the DSP around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// A mail to the CPU with a DSP interrupt, after `delay` CPU clocks.
    Mail { mail: u32, delay: u64 },
    /// Back to the ROM's loader.
    Rom,
    /// Another microcode is to run; its code is `iram_size` bytes at
    /// `iram_address` in main RAM, entry vector `entry`.
    Boot { iram_address: u32, iram_size: u16, entry: u16 },
    Problem(Problem),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    UnexpectedMail(u32),
    UnknownCommand(u16),
    ListTooLong(u16),
    BadAddress(u32),
    TooManyVoices,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ax {
    hash: u32,
    /// 0 waiting for a list's size, 1 for its address, 2 for the next task.
    state: u8,
    list_size: u16,
    /// Mails describing the next microcode, while they arrive (0..10).
    upload_steps: u8,
    upload: [u32; 10],
    /// main L R S, aux A L R S, aux B L R S.
    buffers: Box<[[i32; FRAME]; 9]>,
    compressor: u16,
}

const MAIN_L: usize = 0;
const MAIN_R: usize = 1;
const MAIN_S: usize = 2;
const AUXA_L: usize = 3;
const AUXB_L: usize = 6;
const AUXB_R: usize = 7;
const AUXB_S: usize = 8;

impl Ax {
    pub fn new(hash: u32) -> Ax {
        Ax {
            hash,
            state: 0,
            list_size: 0,
            upload_steps: 0,
            upload: [0; 10],
            buffers: Box::new([[0; FRAME]; 9]),
            compressor: 0,
        }
    }

    pub fn hash(&self) -> u32 {
        self.hash
    }

    /// The mail AX sends once it starts.
    pub fn start() -> Action {
        Action::Mail { mail: DSP_INIT, delay: 0 }
    }

    /// One mail from the CPU.
    pub fn mail(&mut self, mail: u32, ram: &mut [u8], aram: &mut [u8], out: &mut Vec<Action>) {
        if self.upload_steps != 0 {
            self.upload[self.upload_steps as usize - 1] = mail;
            self.upload_steps += 1;
            if self.upload_steps == 11 {
                self.upload_steps = 0;
                self.state = 2;
                out.push(Action::Boot {
                    iram_address: self.upload[3],
                    iram_size: self.upload[4] as u16,
                    entry: self.upload[9] as u16,
                });
            }
            return;
        }
        match self.state {
            0 => {
                if mail & 0xffff_0000 == MAIL_CMDLIST {
                    self.list_size = mail as u16;
                    self.state = 1;
                } else {
                    match TASK_TO_DSP | (mail & 0xffff) {
                        MAIL_RESUME => {
                            out.push(Action::Mail { mail: DSP_RESUME, delay: 0 });
                            self.state = 0;
                        }
                        MAIL_NEW_UCODE => {
                            self.upload_steps = 1;
                            self.state = 2;
                        }
                        MAIL_RESET => out.push(Action::Rom),
                        _ => out.push(Action::Problem(Problem::UnexpectedMail(mail))),
                    }
                }
            }
            1 => {
                self.run_list(mail, ram, aram, out);
                self.list_size = 0;
                self.state = 2;
                out.push(Action::Mail { mail: DSP_YIELD, delay: LIST_CLOCKS });
            }
            _ => {
                if mail & 0xffff_0000 == MAIL_CMDLIST {
                    self.list_size = mail as u16;
                    self.state = 1;
                    return;
                }
                // The microcode itself does not check the CDD1 prefix.
                match TASK_TO_DSP | (mail & 0xffff) {
                    MAIL_RESUME => {
                        out.push(Action::Mail { mail: DSP_RESUME, delay: 0 });
                        self.state = 0;
                    }
                    MAIL_NEW_UCODE => {
                        self.upload_steps = 1;
                        self.state = 2;
                    }
                    MAIL_RESET => out.push(Action::Rom),
                    MAIL_CONTINUE => self.state = 0,
                    _ => out.push(Action::Problem(Problem::UnexpectedMail(mail))),
                }
            }
        }
    }

    fn run_list(&mut self, address: u32, ram: &mut [u8], aram: &mut [u8], out: &mut Vec<Action>) {
        let mut list = match read_list(ram, address, self.list_size) {
            Ok(list) => list,
            Err(problem) => return out.push(Action::Problem(problem)),
        };
        if let Err(problem) = self.commands(&mut list, ram, aram) {
            out.push(Action::Problem(problem));
        }
    }

    fn commands(&mut self, list: &mut Vec<u16>, ram: &mut [u8], aram: &mut [u8]) -> Result<(), Problem> {
        let mut at = 0;
        let mut pb = 0;
        // A list that runs out without its end command ends there.
        macro_rules! next {
            () => {{
                let word = list.get(at).copied().ok_or(Problem::UnknownCommand(0xffff))?;
                at += 1;
                word
            }};
        }
        macro_rules! address {
            () => {{
                let high = next!();
                (u32::from(high) << 16) | u32::from(next!())
            }};
        }
        loop {
            let command = next!();
            match command {
                0x00 => {
                    let init = address!();
                    self.setup(ram, init)?;
                }
                0x01 => {
                    let source = address!();
                    let volumes = [next!(), next!(), next!()];
                    self.download_and_mix(ram, source, volumes)?;
                }
                0x02 => pb = address!(),
                0x03 => self.voices(pb, ram, aram)?,
                0x04 | 0x05 => {
                    let (write, read) = (address!(), address!());
                    self.mix_aux(usize::from(command - 4), write, read, ram)?;
                }
                0x06 => {
                    let target = address!();
                    for (i, b) in [MAIN_L, MAIN_R, MAIN_S].into_iter().enumerate() {
                        write_i32s(ram, target + (i * FRAME * 4) as u32, &self.buffers[b])?;
                    }
                }
                0x07 => {
                    let source = read_i32s(ram, address!())?;
                    self.buffers[MAIN_L] = source;
                    self.buffers[MAIN_R] = source;
                    self.buffers[MAIN_S] = [0; FRAME];
                }
                0x08 => {
                    for _ in 0..10 {
                        next!();
                    }
                }
                0x09 => {
                    let read = address!();
                    self.mix_aux(1, 0, read, ram)?;
                }
                0x0a..=0x0c => {}
                0x0d => {
                    let source = address!();
                    // The list goes on in another one, from its start.
                    let size = list.get(at).copied().ok_or(Problem::UnknownCommand(0xffff))?;
                    *list = read_list(ram, source, size)?;
                    at = 0;
                }
                0x0e => {
                    let (surround, lr) = (address!(), address!());
                    self.output(ram, lr, surround)?;
                }
                0x0f => return Ok(()),
                0x10 => {
                    let (upload, download) = (address!(), address!());
                    write_i32s(ram, upload, &self.buffers[AUXB_L])?;
                    write_i32s(ram, upload + (FRAME * 4) as u32, &self.buffers[AUXB_R])?;
                    let left = read_i32s(ram, download)?;
                    let right = read_i32s(ram, download + (FRAME * 4) as u32)?;
                    for i in 0..FRAME {
                        self.buffers[AUXB_L][i] = left[i];
                        self.buffers[MAIN_L][i] = self.buffers[MAIN_L][i].wrapping_add(left[i]);
                        self.buffers[AUXB_R][i] = right[i];
                        self.buffers[MAIN_R][i] = self.buffers[MAIN_R][i].wrapping_add(right[i]);
                    }
                }
                0x11 => {
                    let source = read_i32s(ram, address!())?;
                    for i in 0..FRAME {
                        self.buffers[MAIN_L][i] = source[i].wrapping_neg();
                        self.buffers[MAIN_R][i] = source[i];
                    }
                    self.buffers[MAIN_S] = [0; FRAME];
                }
                0x12 if self.hash != OLD_AX => {
                    let (threshold, frames) = (next!(), next!());
                    let table = address!();
                    self.compress(threshold, frames, table, ram)?;
                }
                0x13 => {
                    let auxa_up = address!();
                    let auxb_s_up = address!();
                    let downloads = [address!(), address!(), address!(), address!()];
                    for (i, b) in [AUXA_L, AUXA_L + 1, AUXA_L + 2].into_iter().enumerate() {
                        write_i32s(ram, auxa_up + (i * FRAME * 4) as u32, &self.buffers[b])?;
                    }
                    write_i32s(ram, auxb_s_up, &self.buffers[AUXB_S])?;
                    for (b, source) in [MAIN_L, MAIN_R, AUXB_L, AUXB_R].into_iter().zip(downloads) {
                        let samples = read_i32s(ram, source)?;
                        for (out, sample) in self.buffers[b].iter_mut().zip(samples) {
                            *out = out.wrapping_add(sample);
                        }
                    }
                }
                _ => return Err(Problem::UnknownCommand(command)),
            }
        }
    }

    /// Each buffer starts from a value and a per-sample step (or silence).
    fn setup(&mut self, ram: &[u8], address: u32) -> Result<(), Problem> {
        let words = read_u16s(ram, address, 27)?;
        for (buffer, init) in self.buffers.iter_mut().zip(words.chunks_exact(3)) {
            let value = ((u32::from(init[0]) << 16) | u32::from(init[1])) as i32;
            let delta = init[2] as i16 as i32;
            for (j, sample) in buffer.iter_mut().enumerate() {
                *sample = if value == 0 { 0 } else { value.wrapping_add(j as i32 * delta) };
            }
        }
        Ok(())
    }

    /// Adds samples from RAM at a volume to main, aux A and aux B. All three
    /// read the same 480 words, as Dolphin's AX does.
    fn download_and_mix(&mut self, ram: &[u8], address: u32, volumes: [u16; 3]) -> Result<(), Problem> {
        for (group, volume) in volumes.into_iter().enumerate() {
            for channel in 0..3 {
                let samples = read_i32s(ram, address + (channel * FRAME * 4) as u32)?;
                for (out, sample) in self.buffers[group * 3 + channel].iter_mut().zip(samples) {
                    *out = out.wrapping_add(((i64::from(sample) * i64::from(volume)) >> 15) as i32);
                }
            }
        }
        Ok(())
    }

    /// Sends an aux bus's samples to the CPU (when `write` is not 0) and adds
    /// what the CPU made of them (its effects) to main.
    fn mix_aux(&mut self, aux: usize, write: u32, read: u32, ram: &mut [u8]) -> Result<(), Problem> {
        let first = AUXA_L + aux * 3;
        if write != 0 {
            for i in 0..3 {
                write_i32s(ram, write + (i * FRAME * 4) as u32, &self.buffers[first + i])?;
            }
        }
        for (i, b) in [MAIN_L, MAIN_R, MAIN_S].into_iter().enumerate() {
            let samples = read_i32s(ram, read + (i * FRAME * 4) as u32)?;
            for (out, sample) in self.buffers[b].iter_mut().zip(samples) {
                *out = out.wrapping_add(sample);
            }
        }
        Ok(())
    }

    /// Writes surround as words, and left and right clamped to 16 bits and
    /// interleaved right first, as the audio DMA reads them.
    fn output(&self, ram: &mut [u8], lr: u32, surround: u32) -> Result<(), Problem> {
        write_i32s(ram, surround, &self.buffers[MAIN_S])?;
        let range = range(ram, lr, FRAME * 4)?;
        for (i, pair) in ram[range].chunks_exact_mut(4).enumerate() {
            pair[..2].copy_from_slice(&clamp(i64::from(self.buffers[MAIN_R][i])).to_be_bytes());
            pair[2..].copy_from_slice(&clamp(i64::from(self.buffers[MAIN_L][i])).to_be_bytes());
        }
        Ok(())
    }

    fn compress(&mut self, threshold: u16, release: u16, table: u32, ram: &[u8]) -> Result<(), Problem> {
        let loud = (0..FRAME).any(|i| {
            self.buffers[MAIN_L][i].unsigned_abs() > u32::from(threshold)
                || self.buffers[MAIN_R][i].unsigned_abs() > u32::from(threshold)
        });
        let frame_bytes = (FRAME * 2) as u32;
        let offset = if loud {
            let offset = u32::from(self.compressor) * frame_bytes;
            self.compressor = release;
            offset
        } else if self.compressor != 0 {
            self.compressor -= 1;
            // The release ramps follow the 11 attack ramps.
            (11 + u32::from(self.compressor)) * frame_bytes
        } else {
            return Ok(());
        };
        let ramp = read_u16s(ram, table + offset, FRAME)?;
        for (i, &coef) in ramp.iter().enumerate() {
            for b in [MAIN_L, MAIN_R] {
                self.buffers[b][i] = ((i64::from(self.buffers[b][i]) * i64::from(coef)) >> 15) as i32;
            }
        }
        Ok(())
    }

    /// Runs the linked list of voices (parameter blocks) for 5 ms.
    fn voices(&mut self, mut address: u32, ram: &mut [u8], aram: &[u8]) -> Result<(), Problem> {
        let lpf = self.hash != OLD_AX;
        let words = if lpf { PB_WORDS } else { PB_WORDS - 4 };
        let mut count = 0;
        while address != 0 {
            count += 1;
            if count > 1024 {
                return Err(Problem::TooManyVoices);
            }
            let mut pb = Pb { w: [0; PB_WORDS], lpf };
            pb.w[..words].copy_from_slice(&read_u16s(ram, address, words)?);
            let numbers = &pb.w[UPDATES..UPDATES + 5];
            let updates = if numbers.iter().any(|&n| n != 0) {
                let at = (u32::from(pb.w[UPDATES + 5]) << 16) | u32::from(pb.w[UPDATES + 6]);
                read_u16s(ram, at, 64)?
            } else {
                Vec::new()
            };
            for ms in 0..5 {
                pb.apply_updates(ms, &updates, words);
                if pb.w[RUNNING] == 1 {
                    self.voice(&mut pb, ms * PER_MS, aram);
                }
            }
            let range = range(ram, address, words * 2)?;
            for (bytes, word) in ram[range].chunks_exact_mut(2).zip(&pb.w[..words]) {
                bytes.copy_from_slice(&word.to_be_bytes());
            }
            address = (u32::from(pb.w[NEXT]) << 16) | u32::from(pb.w[NEXT + 1]);
        }
        Ok(())
    }

    /// One millisecond of one voice, mixed into the buffers at `at`.
    fn voice(&mut self, pb: &mut Pb, at: usize, aram: &[u8]) {
        let mut samples = [0i16; PER_MS];
        let mut accel = Accel::from(pb);
        let mut last = [0i16; 4];
        for (i, word) in last.iter_mut().enumerate() {
            *word = pb.w[SRC + 3 + i] as i16;
        }
        let ratio = (u32::from(pb.w[SRC]) << 16) | u32::from(pb.w[SRC + 1]);
        let (fraction, kind) = (u32::from(pb.w[SRC + 2]), pb.w[SRC_TYPE]);
        let position = resample(|| accel.sample(pb, aram), &mut samples, &mut last, fraction, ratio, kind);
        pb.w[SRC + 2] = position as u16;
        for (i, word) in last.iter().enumerate() {
            pb.w[SRC + 3 + i] = *word as u16;
        }
        let current = accel.current;
        pb.w[CUR_ADDR] = (current >> 16) as u16;
        pb.w[CUR_ADDR + 1] = current as u16;
        pb.w[YN1] = accel.yn1 as u16;
        pb.w[YN2] = accel.yn2 as u16;
        pb.w[PRED_SCALE] = accel.pred_scale;

        // The envelope's volume is signed on the GameCube.
        for sample in &mut samples {
            let volume = i32::from(pb.w[VOL] as i16);
            *sample = clamp(i64::from((i32::from(*sample) * volume) >> 15));
            pb.w[VOL] = pb.w[VOL].wrapping_add(pb.w[VOL + 1]);
        }
        if pb.lpf && pb.w[LPF] != 0 {
            let (a0, b0) = (i32::from(pb.w[LPF + 2]), i32::from(pb.w[LPF + 3] as i16));
            let mut yn1 = i32::from(pb.w[LPF + 1] as i16);
            for sample in &mut samples {
                let filtered = clamp(i64::from((a0 * i32::from(*sample) + b0 * yn1) >> 15));
                *sample = filtered;
                yn1 = i32::from(filtered);
            }
            pb.w[LPF + 1] = yn1 as u16;
        }
        let control = mixer_control(self.hash, pb.w[MIXER_CONTROL]);
        for (b, &(volume, dpop)) in MIXES.iter().enumerate() {
            if control & (1 << (2 * b)) == 0 {
                continue;
            }
            let ramp = control & (2 << (2 * b)) != 0;
            let delta = if ramp { pb.w[volume + 1] } else { 0 };
            let mut level = pb.w[volume];
            let mut last = 0i16;
            for (out, &sample) in self.buffers[b][at..at + PER_MS].iter_mut().zip(&samples) {
                last = clamp((i64::from(sample) * i64::from(level)) >> 15);
                *out = out.wrapping_add(i32::from(last));
                level = level.wrapping_add(delta);
            }
            pb.w[volume] = level;
            pb.w[dpop] = last as u16;
        }
    }
}

/// The voice's parameter block, word by word as it is in main RAM.
struct Pb {
    w: [u16; PB_WORDS],
    lpf: bool,
}

const PB_WORDS: usize = 122;
const NEXT: usize = 0;
const SRC_TYPE: usize = 4;
const MIXER_CONTROL: usize = 6;
const RUNNING: usize = 7;
const IS_STREAM: usize = 8;
const UPDATES: usize = 34;
const VOL: usize = 50;
const LOOPING: usize = 55;
const FORMAT: usize = 56;
const LOOP_ADDR: usize = 57;
const END_ADDR: usize = 59;
const CUR_ADDR: usize = 61;
const COEFS: usize = 63;
const GAIN: usize = 79;
const PRED_SCALE: usize = 80;
const YN1: usize = 81;
const YN2: usize = 82;
const SRC: usize = 83;
const LOOP_PRED_SCALE: usize = 90;
const LOOP_YN1: usize = 91;
const LOOP_YN2: usize = 92;
const LPF: usize = 93;

/// For each buffer, the word of its volume (then its ramp step) and of its
/// last sample ("dpop") in the parameter block.
const MIXES: [(usize, usize); 9] =
    [(9, 41), (11, 44), (23, 47), (13, 42), (15, 45), (25, 48), (17, 43), (19, 46), (21, 49)];

impl Pb {
    fn loop_counter(&mut self) -> &mut u16 {
        &mut self.w[if self.lpf { 97 } else { 93 }]
    }

    /// The updates the game queued for millisecond `ms`: word offset, value.
    fn apply_updates(&mut self, ms: usize, updates: &[u16], words: usize) {
        let start: usize = self.w[UPDATES..UPDATES + ms].iter().map(|&n| usize::from(n)).sum();
        let count = usize::from(self.w[UPDATES + ms]);
        if start >= 32 || count > 32 - start {
            return;
        }
        for update in updates.chunks_exact(2).skip(start).take(count) {
            let offset = usize::from(update[0]);
            if offset < words {
                self.w[offset] = update[1];
            }
        }
    }
}

/// The DSP's accelerator: reads a voice's samples from ARAM and decodes them.
/// Addresses count samples: nibbles for ADPCM, bytes for 8-bit PCM, words for
/// 16-bit PCM.
struct Accel {
    start: u32,
    end: u32,
    current: u32,
    format: u16,
    gain: i16,
    yn1: i16,
    yn2: i16,
    pred_scale: u16,
    stopped: bool,
    coefs: [i16; 16],
}

impl Accel {
    fn from(pb: &Pb) -> Accel {
        let word = |at: usize| (u32::from(pb.w[at]) << 16) | u32::from(pb.w[at + 1]);
        let mut coefs = [0; 16];
        for (i, coef) in coefs.iter_mut().enumerate() {
            *coef = pb.w[COEFS + i] as i16;
        }
        Accel {
            start: word(LOOP_ADDR) & 0x3fff_ffff,
            end: word(END_ADDR) & 0x3fff_ffff,
            current: word(CUR_ADDR) & 0xbfff_ffff,
            format: pb.w[FORMAT],
            gain: pb.w[GAIN] as i16,
            yn1: pb.w[YN1] as i16,
            yn2: pb.w[YN2] as i16,
            pred_scale: pb.w[PRED_SCALE] & 0x7f,
            stopped: false,
            coefs,
        }
    }

    fn raw(&self, aram: &[u8]) -> u16 {
        let byte = |at: u32| u16::from(aram[at as usize & (aram.len() - 1)]);
        match self.format & 3 {
            0 => {
                let pair = byte(self.current >> 1);
                if self.current & 1 != 0 { pair & 15 } else { pair >> 4 }
            }
            1 => byte(self.current),
            2 => (byte(self.current.wrapping_mul(2)) << 8) | byte(self.current.wrapping_mul(2).wrapping_add(1)),
            _ => 0,
        }
    }

    fn sample(&mut self, pb: &mut Pb, aram: &[u8]) -> i16 {
        if self.stopped {
            return 0;
        }
        let decode = (self.format >> 2) & 3;
        // Formats 1 and 3 read the accelerator's input register, which AX
        // leaves at zero.
        let raw = if decode & 1 == 1 { 0 } else { self.raw(aram) as i16 };
        let index = usize::from((self.pred_scale >> 4) & 7);
        let (c1, c2) = (i32::from(self.coefs[index * 2]), i32::from(self.coefs[index * 2 + 1]));
        let (yn1, yn2) = (i32::from(self.yn1), i32::from(self.yn2));
        let value;
        let mut step = 2;
        if decode == 0 {
            let nibble = i32::from(raw & 15);
            let nibble = if nibble >= 8 { nibble - 16 } else { nibble };
            let scale = 1i32 << (self.pred_scale & 15);
            let predicted = 0x400i32.wrapping_add(c1.wrapping_mul(yn1)).wrapping_add(c2.wrapping_mul(yn2)) >> 11;
            value = clamp(i64::from(scale.wrapping_mul(nibble).wrapping_add(predicted)));
            self.current = self.current.wrapping_add(1);
            if self.end & 15 == 0 && self.current == self.end {
                self.current = self.start.wrapping_add(1);
            } else if self.end & 15 == 1 && self.current == self.end.wrapping_sub(1) {
                self.current = self.start;
            } else if self.current & 15 == 0 {
                self.pred_scale = u16::from(aram[((self.current & !15) >> 1) as usize & (aram.len() - 1)]);
                self.current = self.current.wrapping_add(2);
                step += 2;
            }
        } else {
            let shift = match (self.format >> 4) & 3 {
                0 => 11,
                2 => 16,
                _ => 0,
            };
            let gained = (i32::from(self.gain).wrapping_mul(i32::from(raw))) >> shift;
            value = gained.wrapping_add(c1.wrapping_mul(yn1) >> shift).wrapping_add(c2.wrapping_mul(yn2) >> shift)
                as i16;
            if decode != 1 {
                self.current = self.current.wrapping_add(1);
            }
        }
        self.yn2 = self.yn1;
        self.yn1 = value;
        if self.current == self.end.wrapping_add(step).wrapping_sub(1) {
            self.current = self.start;
            self.stopped = true;
            if pb.w[LOOPING] != 0 {
                self.pred_scale = pb.w[LOOP_PRED_SCALE] & 0x7f;
                if pb.w[IS_STREAM] != 1 {
                    self.yn1 = pb.w[LOOP_YN1] as i16;
                    self.yn2 = pb.w[LOOP_YN2] as i16;
                } else {
                    let counter = pb.loop_counter();
                    *counter = counter.wrapping_add(1);
                }
                self.stopped = false;
            } else {
                pb.w[RUNNING] = 0;
            }
        }
        self.current &= 0xbfff_ffff;
        value
    }
}

/// Reads input samples at `ratio` (16.16) from `position`'s fraction into
/// `out`, keeping the last four input samples between calls. Returns the
/// new fraction.
fn resample(
    mut input: impl FnMut() -> i16,
    out: &mut [i16; PER_MS],
    last: &mut [i16; 4],
    mut position: u32,
    ratio: u32,
    kind: u16,
) -> u32 {
    if kind > 1 {
        // No conversion: one input sample per output sample.
        for sample in out.iter_mut() {
            *sample = input();
        }
        last.copy_from_slice(&out[PER_MS - 4..]);
        return position;
    }
    // Polyphase without the ROM's table is linear, as in Dolphin. The
    // interpolation runs between the oldest two of the last four samples.
    let mut ring = *last;
    let mut index = 0usize;
    for sample in out.iter_mut() {
        position = position.wrapping_add(ratio);
        while position >= 0x10000 {
            ring[index & 3] = input();
            index += 1;
            position -= 0x10000;
        }
        let fraction = position & 0xffff;
        *sample = if fraction != 0 {
            let s0 = i64::from(ring[index & 3]);
            let s1 = i64::from(ring[(index + 1) & 3]);
            ((s0 * i64::from(0x10000 - fraction) + s1 * i64::from(fraction)) >> 16) as i16
        } else {
            ring[index & 3]
        };
    }
    for (i, word) in last.iter_mut().enumerate() {
        *word = ring[(index + i) & 3];
    }
    position
}

/// Which buffers a voice is mixed into, and with volume ramps: bit 2n for
/// buffer n, bit 2n + 1 for its ramp, in the order of `Ax::buffers`.
fn mixer_control(hash: u32, control: u16) -> u32 {
    const MAIN_LR: u32 = 0x1 | 0x4;
    const AUXA_LR: u32 = 0x40 | 0x100;
    const AUXB_LR: u32 = 0x1000 | 0x4000;
    let control = u32::from(control);
    let mut mix = 0;
    if hash == OLD_AX {
        mix |= MAIN_LR;
        if control & 0x10 != 0 {
            // Dolby Pro Logic II.
            if control & 6 == 0 {
                mix |= AUXB_LR;
            }
            if control & 7 == 1 {
                mix |= AUXA_LR | 0x400;
            }
        } else {
            if control & 1 != 0 {
                mix |= AUXA_LR;
            }
            if control & 2 != 0 {
                mix |= AUXB_LR;
            }
            if control & 4 != 0 {
                mix |= 0x10;
                if mix & 0x40 != 0 {
                    mix |= 0x400;
                }
                if mix & 0x1000 != 0 {
                    mix |= 0x10000;
                }
            }
        }
        if control & 8 != 0 {
            mix |= 0xaa_aaaa;
        }
    } else {
        for (bit, flags) in [
            (0x1, 0x1),
            (0x2, 0x4),
            (0x4, 0x10),
            (0x8, 0x2 | 0x8 | 0x20),
            (0x10, 0x40),
            (0x20, 0x100),
            (0x40, 0x80 | 0x200),
            (0x80, 0x400),
            (0x100, 0x800),
            (0x200, 0x1000),
            (0x400, 0x4000),
            (0x800, 0x2000 | 0x8000),
            (0x1000, 0x10000),
            (0x2000, 0x20000),
        ] {
            if control & bit != 0 {
                mix |= flags;
            }
        }
    }
    mix
}

fn clamp(value: i64) -> i16 {
    value.clamp(-0x8000, 0x7fff) as i16
}

fn range(ram: &[u8], address: u32, bytes: usize) -> Result<std::ops::Range<usize>, Problem> {
    let start = (address & 0x03ff_ffff) as usize;
    start
        .checked_add(bytes)
        .filter(|&end| end <= ram.len())
        .map(|end| start..end)
        .ok_or(Problem::BadAddress(address))
}

fn read_u16s(ram: &[u8], address: u32, count: usize) -> Result<Vec<u16>, Problem> {
    let range = range(ram, address, count * 2)?;
    Ok(ram[range].chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect())
}

fn read_list(ram: &[u8], address: u32, size: u16) -> Result<Vec<u16>, Problem> {
    if size >= 512 {
        return Err(Problem::ListTooLong(size));
    }
    read_u16s(ram, address, usize::from(size))
}

fn read_i32s(ram: &[u8], address: u32) -> Result<[i32; FRAME], Problem> {
    let range = range(ram, address, FRAME * 4)?;
    let mut out = [0; FRAME];
    for (word, bytes) in out.iter_mut().zip(ram[range].chunks_exact(4)) {
        *word = i32::from_be_bytes(bytes.try_into().unwrap());
    }
    Ok(out)
}

fn write_i32s(ram: &mut [u8], address: u32, samples: &[i32; FRAME]) -> Result<(), Problem> {
    let range = range(ram, address, FRAME * 4)?;
    for (bytes, word) in ram[range].chunks_exact_mut(4).zip(samples) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
    Ok(())
}

impl State for Ax {
    fn save(&self, out: &mut Vec<u8>) {
        self.hash.save(out);
        self.state.save(out);
        self.list_size.save(out);
        self.upload_steps.save(out);
        self.upload.save(out);
        for buffer in self.buffers.iter() {
            for sample in buffer {
                sample.save(out);
            }
        }
        self.compressor.save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        self.hash.load(input)?;
        self.state.load(input)?;
        self.list_size.load(input)?;
        self.upload_steps.load(input)?;
        self.upload.load(input)?;
        for buffer in self.buffers.iter_mut() {
            for sample in buffer.iter_mut() {
                sample.load(input)?;
            }
        }
        self.compressor.load(input)?;
        if self.state > 2 || self.upload_steps > 10 {
            return Err(BadState);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_resampling_at_unit_ratio_lags_three_samples() {
        let mut next = 0i16;
        let mut out = [0; PER_MS];
        let mut last = [0; 4];
        let position = resample(
            || {
                next += 100;
                next
            },
            &mut out,
            &mut last,
            0,
            0x10000,
            1,
        );
        assert_eq!(position, 0);
        // Each step pushes one sample and reads the oldest of the ring.
        assert_eq!(&out[..6], &[0, 0, 0, 100, 200, 300]);
        assert_eq!(last, [2900, 3000, 3100, 3200]);
    }

    #[test]
    fn adpcm_decodes_a_frame_and_stops_a_one_shot_voice_at_its_end() {
        let mut aram = vec![0u8; 0x100];
        // One 8-byte frame: header (scale 2^0, coefficients 0), then 14
        // nibbles of +1.
        aram[0] = 0x00;
        aram[1..8].fill(0x11);
        let mut pb = Pb { w: [0; PB_WORDS], lpf: true };
        pb.w[RUNNING] = 1;
        pb.w[FORMAT] = 0;
        pb.w[CUR_ADDR + 1] = 2;
        pb.w[END_ADDR + 1] = 15;
        let mut accel = Accel::from(&pb);
        let samples: Vec<i16> = (0..14).map(|_| accel.sample(&mut pb, &aram)).collect();
        assert_eq!(samples, vec![1; 14]);
        assert_eq!(pb.w[RUNNING], 0);
        assert_eq!(accel.sample(&mut pb, &aram), 0);
    }

    #[test]
    fn a_command_list_mixes_a_pcm_voice_and_outputs_it() {
        let mut ram = vec![0u8; 0x10000];
        let mut aram = vec![0u8; 0x1000];
        for i in 0..0x400 {
            aram[i * 2..i * 2 + 2].copy_from_slice(&0x1000i16.to_be_bytes());
        }
        // A 16-bit PCM voice at unit ratio and full volume, mixed to main L.
        let pb = 0x2000;
        let mut words = [0u16; PB_WORDS];
        words[RUNNING] = 1;
        words[SRC_TYPE] = 2;
        words[MIXER_CONTROL] = 1;
        words[9] = 0x7fff;
        words[VOL] = 0x7fff;
        words[LOOPING] = 1;
        words[FORMAT] = 0x0a;
        words[GAIN] = 0x0800;
        words[END_ADDR + 1] = 0x3ff;
        words[SRC] = 1;
        for (i, word) in words[..PB_WORDS - 4].iter().enumerate() {
            ram[pb + i * 2..pb + i * 2 + 2].copy_from_slice(&word.to_be_bytes());
        }
        let list = [0x02u16, 0, pb as u16, 0x03, 0x0e, 0, 0x3000, 0, 0x4000, 0x0f];
        for (i, word) in list.iter().enumerate() {
            ram[0x1000 + i * 2..0x1000 + i * 2 + 2].copy_from_slice(&word.to_be_bytes());
        }
        let mut ax = Ax::new(OLD_AX);
        let mut out = Vec::new();
        ax.mail(MAIL_CMDLIST | list.len() as u32, &mut ram, &mut aram, &mut out);
        ax.mail(0x1000, &mut ram, &mut aram, &mut out);
        assert_eq!(out, vec![Action::Mail { mail: DSP_YIELD, delay: LIST_CLOCKS }]);
        // 0x1000 at volume 0x7fff twice: (0x1000 * 0x7fff >> 15) * 0x7fff >> 15.
        let left = i16::from_be_bytes([ram[0x4002], ram[0x4003]]);
        let right = i16::from_be_bytes([ram[0x4000], ram[0x4001]]);
        assert_eq!((left, right), (0xffe, 0));
        let cur = u16::from_be_bytes([ram[pb + CUR_ADDR * 2 + 2], ram[pb + CUR_ADDR * 2 + 3]]);
        assert_eq!(cur, 160);
        ax.mail(MAIL_CONTINUE, &mut ram, &mut aram, &mut out);
        assert_eq!(ax.state, 0);
    }
}
