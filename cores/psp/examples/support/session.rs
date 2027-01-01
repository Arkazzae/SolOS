//! Headless playbacks with virtual-time input, LCD snapshots and stereo WAV.

use psp::{CpuError, HostRequestKind, Psp, RunResult, StepOutcome, StopReason};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[path = "dialog_font.rs"]
pub(crate) mod dialog_font;
#[path = "message_overlay.rs"]
pub mod message_overlay;

#[path = "savedata_overlay.rs"]
pub mod savedata_overlay;

#[derive(Default)]
pub struct Dialogs {
    overlay: savedata_overlay::Overlay,
    pub console: bool,
    pub message_console: bool,
    message: message_overlay::Overlay,
    seen: Option<(HostRequestKind, u64)>,
    /// The game host's dialogs instead (`--host-dialogs`): answered once a frame while the game runs on.
    pub host: Option<psp::host::dialogs::Dialogs>,
    /// The PSP time of the next frame the host's dialogs are updated at.
    host_frame: f64,
}
impl Dialogs {
    /// With the host's dialogs: answers them at each frame the PSP's clock has passed, as the game host does.
    fn host_tick(&mut self, psp: &mut Psp) -> io::Result<()> {
        let Some(host) = &mut self.host else {
            return Ok(());
        };
        let now = psp.kernel().map_or(0, |k| k.clock_us) as f64;
        if now >= self.host_frame {
            let buttons = psp.controller_input().map_or(0, |state| state.0);
            host.update(psp, buttons).map_err(invalid)?;
            while self.host_frame <= now {
                self.host_frame += 1_001_000.0 / 60.0;
            }
        }
        Ok(())
    }

    fn update(&mut self, psp: &mut Psp) -> io::Result<()> {
        if self.host.is_some() {
            return Ok(());
        }
        let request = psp
            .kernel()
            .and_then(|k| k.savedata.pending_request())
            .cloned();
        let transitions = psp.drain_controller_changes();
        let buttons = psp.controller_input().map_or(0, |state| state.0);
        if let Some(r) = psp.pending_message().cloned() {
            self.overlay.update(None, buttons);
            let key = Some((HostRequestKind::Message, r.token));
            let new = self.seen != key;
            if r.interactive()
                && psp
                    .kernel()
                    .and_then(|k| k.msgdialog.awaiting_response())
                    .is_none()
            {
                // A host API response can precede this frontend. Suppress input
                // on an existing overlay; syncing a fresh token resets that
                // flag, so mark it again after initialization.
                self.message.mark_submitted();
                self.message.update(Some(&r), buttons);
                self.message.mark_submitted();
                self.seen = key;
                return Ok(());
            }
            let mut choice = None;
            if !new {
                for (_, buttons, _, _) in &transitions {
                    if let Some(c) = self.message.update(Some(&r), *buttons) {
                        choice = Some(c);
                        break;
                    }
                }
            }
            if choice.is_none() {
                choice = self.message.update(Some(&r), buttons);
            }
            if new {
                self.seen = key;
                if self.message_console && r.interactive() {
                    choice = Some(message_overlay::console_choice(
                        &r,
                        &mut io::stdin().lock(),
                        &mut io::stderr().lock(),
                    )?);
                } else {
                    eprintln!(
                        "Message dialog: {} ({} confirms; {} backs)",
                        r.text.escape_default(),
                        if r.confirm_cross { "CROSS" } else { "CIRCLE" },
                        if r.confirm_cross { "CIRCLE" } else { "CROSS" }
                    );
                }
            }
            if let Some(c) = choice {
                psp.respond_message(r.token, c)
                    .map_err(|e| invalid(e.to_string()))?;
                self.message.mark_submitted();
            }
            return Ok(());
        }
        self.message.update(None, buttons);
        let new_request = self.seen
            != request
                .as_ref()
                .map(|r| (HostRequestKind::Savedata, r.token));
        if let Some(request) = &request
            && psp
                .kernel()
                .and_then(|k| k.savedata.awaiting_response())
                .is_none()
        {
            self.overlay.mark_submitted();
            self.overlay.update(Some(request), buttons);
            self.overlay.mark_submitted();
            self.seen = Some((HostRequestKind::Savedata, request.token));
            return Ok(());
        }
        let mut choice = None;
        if !new_request {
            for (_, buttons, _, _) in transitions {
                if let Some(response) = self.overlay.update(request.as_ref(), buttons) {
                    choice = Some(response);
                    break;
                }
            }
        }
        if choice.is_none() {
            choice = self.overlay.update(request.as_ref(), buttons);
        }
        if let Some(request) = &request {
            if self.seen != Some((HostRequestKind::Savedata, request.token)) {
                self.seen = Some((HostRequestKind::Savedata, request.token));
                if self.console {
                    choice = Some(savedata_overlay::console_choice(
                        request,
                        &mut io::stdin().lock(),
                        &mut io::stderr().lock(),
                    )?);
                } else {
                    eprintln!(
                        "Save dialog: {} — UP/DOWN selects, {} confirms, {} cancels (or --savedata-console)",
                        request.title.escape_default(),
                        if request.confirm_cross {
                            "CROSS"
                        } else {
                            "CIRCLE"
                        },
                        if request.confirm_cross {
                            "CIRCLE"
                        } else {
                            "CROSS"
                        }
                    );
                }
            }
            if let Some(choice) = choice {
                psp.respond_savedata(request.token, choice)
                    .map_err(|e| invalid(e.to_string()))?;
                self.overlay.mark_submitted();
            }
        }
        Ok(())
    }
    pub fn frame(&self, psp: &mut Psp) -> io::Result<Option<psp::Frame>> {
        let frame = psp.frame().map_err(|e| invalid(e.to_string()))?;
        if let Some(host) = &self.host {
            return Ok(frame.map(|mut frame| {
                host.composite(&mut frame);
                frame
            }));
        }
        Ok(if psp.pending_message().is_some() {
            self.message.composite(frame)
        } else {
            self.overlay.composite(frame)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputEvent {
    pub time_us: u64,
    pub buttons: u32,
    pub lx: u8,
    pub ly: u8,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

/// Each line: milliseconds buttons [analog-x analog-y]. Buttons are hex or
/// SDK names joined with '+'. A line replaces the complete controller state.
/// https://github.com/pspdev/pspsdk/blob/master/src/ctrl/pspctrl.h
pub fn parse_input(source: &str) -> io::Result<Vec<InputEvent>> {
    let mut events = Vec::<InputEvent>::new();
    for (line, text) in source.lines().enumerate() {
        let columns: Vec<_> = text.split('#').next().unwrap().split_whitespace().collect();
        if columns.is_empty() {
            continue;
        }
        let parse = || -> Option<InputEvent> {
            if columns.len() != 2 && columns.len() != 4 {
                return None;
            }
            let time_us = columns[0].parse::<u64>().ok()?.checked_mul(1000)?;
            let mut buttons = 0;
            for name in columns[1].split('+') {
                buttons |= match name.to_ascii_uppercase().as_str() {
                    "-" | "NONE" => 0,
                    "SELECT" => 1,
                    "START" => 8,
                    "UP" => 0x10,
                    "RIGHT" => 0x20,
                    "DOWN" => 0x40,
                    "LEFT" => 0x80,
                    "L" => 0x100,
                    "R" => 0x200,
                    "TRIANGLE" => 0x1000,
                    "CIRCLE" => 0x2000,
                    "CROSS" => 0x4000,
                    "SQUARE" => 0x8000,
                    "HOME" => 0x10000,
                    "HOLD" => 0x20000,
                    _ if name.starts_with("0x") => u32::from_str_radix(&name[2..], 16).ok()?,
                    _ => return None,
                };
            }
            if buttons & !0x3ffff != 0 {
                return None;
            }
            Some(InputEvent {
                time_us,
                buttons,
                lx: if columns.len() == 4 {
                    columns[2].parse().ok()?
                } else {
                    128
                },
                ly: if columns.len() == 4 {
                    columns[3].parse().ok()?
                } else {
                    128
                },
            })
        };
        let event = parse()
            .ok_or_else(|| invalid(format!("invalid controller script line {}", line + 1)))?;
        if events
            .last()
            .is_some_and(|previous| previous.time_us > event.time_us)
        {
            return Err(invalid("controller timestamps must be sorted"));
        }
        if events.len() == 4096 {
            return Err(invalid("controller script exceeds 4096 events"));
        }
        events.push(event);
    }
    Ok(events)
}

pub fn load_input(psp: &mut Psp, path: &Path) -> io::Result<()> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 1024 * 1024 {
        return Err(invalid("controller script exceeds 1 MiB"));
    }
    let text =
        std::str::from_utf8(&bytes).map_err(|_| invalid("controller script is not UTF-8"))?;
    for event in parse_input(text)? {
        if !psp.queue_input(event.time_us, event.buttons, event.lx, event.ly) {
            return Err(invalid(
                "cannot queue controller event (needs HLE and future timestamps)",
            ));
        }
    }
    Ok(())
}

pub struct Wav {
    file: File,
    bytes: u32,
}
impl Wav {
    pub fn create(path: &Path) -> io::Result<Self> {
        let mut result = Self {
            file: File::create_new(path)?,
            bytes: 0,
        };
        result.header()?;
        Ok(result)
    }
    fn header(&mut self) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(b"RIFF")?;
        self.file.write_all(&(self.bytes + 36).to_le_bytes())?;
        self.file.write_all(b"WAVEfmt \x10\0\0\0\x01\0\x02\0")?;
        self.file.write_all(&48000u32.to_le_bytes())?;
        self.file.write_all(&192000u32.to_le_bytes())?;
        self.file.write_all(b"\x04\0\x10\0data")?;
        self.file.write_all(&self.bytes.to_le_bytes())
    }
    pub fn push(&mut self, samples: &[[i16; 2]]) -> io::Result<()> {
        let count = samples
            .len()
            .checked_mul(4)
            .and_then(|n| u32::try_from(n).ok())
            .and_then(|n| self.bytes.checked_add(n))
            .filter(|n| *n <= u32::MAX - 36)
            .ok_or_else(|| invalid("WAV capture exceeds RIFF size limit"))?;
        let bytes: Vec<_> = samples
            .iter()
            .flat_map(|sample| sample.iter().flat_map(|s| s.to_le_bytes()))
            .collect();
        self.file.write_all(&bytes)?;
        self.bytes = count;
        Ok(())
    }
    pub fn finish(mut self) -> io::Result<()> {
        self.header()?;
        self.file.flush()
    }
}
impl Drop for Wav {
    fn drop(&mut self) {
        // Keep an interrupted capture readable even if a later host write or
        // guest operation fails. Explicit finish still reports I/O errors.
        let _ = self.header();
        let _ = self.file.flush();
    }
}

#[derive(Debug)]
pub enum SessionError {
    Cpu(CpuError),
    Io(io::Error),
}
impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cpu(error) => error.fmt(f),
            Self::Io(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for SessionError {}
impl From<io::Error> for SessionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Default)]
pub struct CaptureOptions {
    pub frames: Option<PathBuf>,
    pub audio: Option<PathBuf>,
    pub interval_us: u64,
    pub max_frames: u32,
}

/// A hash (FNV-1a over 64-bit words) of all 2 MB of VRAM, for frames.tsv: speed work that must leave the
/// picture as it was compares it too, as it also covers what is drawn but not shown.
fn vram_hash(psp: &Psp) -> u64 {
    let vram = psp.memory().read(psp::memory::VRAM_BASE, psp::memory::VRAM_SIZE).unwrap_or_default();
    vram.chunks_exact(8).fold(0xcbf2_9ce4_8422_2325, |hash, word| {
        (hash ^ u64::from_le_bytes(word.try_into().unwrap())).wrapping_mul(0x0100_0000_01b3)
    })
}

#[allow(dead_code)] // Convenience entry point for hosts without a persistent dialog view.
pub fn run(psp: &mut Psp, budget: u64, options: CaptureOptions) -> Result<RunResult, SessionError> {
    run_with_dialogs(psp, budget, options, &mut Dialogs::default())
}

pub fn run_with_dialogs(
    psp: &mut Psp,
    budget: u64,
    options: CaptureOptions,
    dialogs: &mut Dialogs,
) -> Result<RunResult, SessionError> {
    if psp.kernel().is_none() && options.frames.is_none() && options.audio.is_none() {
        return psp.run(budget).map_err(SessionError::Cpu);
    }
    if options.frames.is_some() && (options.interval_us == 0 || options.max_frames == 0) {
        return Err(invalid("capture interval and frame limit must be positive").into());
    }
    let mut wave = options.audio.as_deref().map(Wav::create).transpose()?;
    let mut index = if let Some(directory) = &options.frames {
        fs::create_dir_all(directory)?;
        let mut file = File::create_new(directory.join("frames.tsv"))?;
        writeln!(file, "time_us\tinstructions\tpc\tfile\tvram")?;
        Some(file)
    } else {
        None
    };
    let initial = psp.instructions();
    let mut work = 0;
    let mut next_frame = 0;
    let mut frame_number = 0;
    let mut outcome = Ok(RunResult {
        instructions: 0,
        reason: StopReason::BudgetExhausted,
    });
    dialogs.update(psp)?;
    while work < budget {
        let waiting_for_host = dialogs.host.is_none()
            && psp.kernel().is_some_and(|k| {
                k.savedata.awaiting_response().is_some() || k.msgdialog.awaiting_response().is_some()
            });
        let chunk = (budget - work).min(if waiting_for_host { 1 } else { 20_000 });
        let before = psp.instructions();
        let stopped = psp.kernel().and_then(|kernel| {
            kernel
                .exit_status
                .map(|status| StopReason::Exited { status })
                .or_else(|| (!kernel.running()).then_some(StopReason::Waiting))
        });
        let step = if let Some(reason) = stopped {
            Ok(RunResult {
                instructions: 0,
                reason,
            })
        } else if waiting_for_host {
            psp.step().map(|outcome| RunResult {
                instructions: psp.instructions().wrapping_sub(before),
                reason: match outcome {
                    StepOutcome::Executed => StopReason::BudgetExhausted,
                    StepOutcome::Syscall { code } => StopReason::Syscall { code },
                    StepOutcome::Break { code } => StopReason::Break { code },
                },
            })
        } else if dialogs.host.is_some() {
            let until = dialogs.host_frame.ceil() as u64;
            let result = psp.run_until(until, chunk);
            dialogs.host_tick(psp)?;
            result
        } else {
            psp.run(chunk)
        };
        work += psp.instructions().wrapping_sub(before).max(1);
        if step.is_ok() {
            dialogs.update(psp)?;
        }
        let now = psp.kernel().map_or(0, |kernel| kernel.clock_us);
        let final_chunk = !step.as_ref().is_ok_and(|result| {
            matches!(
                result.reason,
                StopReason::BudgetExhausted | StopReason::HostRequest { .. }
            )
        }) || work == budget;
        if now >= next_frame || final_chunk {
            if let Some(directory) = &options.frames {
                let name = if frame_number == options.max_frames {
                    "limit".into()
                } else if let Some(frame) = dialogs.frame(psp)? {
                    let name = format!("{frame_number:06}-{now:012}.ppm");
                    let mut file = File::create_new(directory.join(&name))?;
                    write!(file, "P6\n{} {}\n255\n", frame.width, frame.height)?;
                    let rgb: Vec<_> = frame
                        .rgba
                        .chunks_exact(4)
                        .flat_map(|pixel| pixel[..3].iter().copied())
                        .collect();
                    file.write_all(&rgb)?;
                    frame_number += 1;
                    name
                } else {
                    "off".into()
                };
                if let Some(index) = &mut index {
                    writeln!(
                        index,
                        "{now}\t{}\t{:08x}\t{name}\t{:016x}",
                        psp.instructions(),
                        psp.cpu().pc,
                        vram_hash(psp)
                    )?;
                }
            }
            next_frame = now.saturating_add(options.interval_us);
        }
        if let Some(wave) = &mut wave {
            wave.push(&psp.drain_audio(48000))?;
        }
        match step {
            Ok(mut result) => {
                result.instructions = psp.instructions().wrapping_sub(initial);
                let stop = !matches!(
                    result.reason,
                    StopReason::BudgetExhausted | StopReason::HostRequest { .. }
                );
                outcome = Ok(result);
                if stop {
                    break;
                }
            }
            Err(error) => {
                outcome = Err(SessionError::Cpu(error));
                break;
            }
        }
    }
    if let Some(wave) = wave {
        wave.finish()?;
    }
    if let Some(index) = &mut index {
        index.flush()?;
    }
    outcome
}
