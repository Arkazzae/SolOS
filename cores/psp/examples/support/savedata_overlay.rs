//! Host save dialog: controller navigation, explicit overwrite and terminal input.
//! Rendering touches an owned host frame, never the guest framebuffer or RAM.

use super::dialog_font::{rect, text};

use psp::{
    Frame,
    savedata::{SavedataChoice, SavedataRequest},
};
use std::io::{self, BufRead, Read, Write};

const UP: u32 = 0x10;
const DOWN: u32 = 0x40;
const CIRCLE: u32 = 0x2000;
const CROSS: u32 = 0x4000;

#[derive(Default)]
pub struct Overlay {
    request: Option<SavedataRequest>,
    selected: usize,
    overwrite: bool,
    submitted: bool,
    previous: u32,
}

impl Overlay {
    pub fn mark_submitted(&mut self) {
        self.submitted = true;
    }
    /// Synchronizes the current token. Held buttons cannot accept a new dialog.
    pub fn update(
        &mut self,
        request: Option<&SavedataRequest>,
        buttons: u32,
    ) -> Option<SavedataChoice> {
        if self.request.as_ref() != request {
            self.request = request.cloned();
            self.selected = request
                .and_then(|r| r.slots.iter().position(|s| !is_load(r) || s.exists))
                .unwrap_or(0);
            self.overwrite = false;
            self.submitted = false;
            self.previous = buttons;
            return None;
        }
        let pressed = buttons & !self.previous;
        self.previous = buttons;
        let request = self.request.as_ref()?;
        let (accept, cancel) = if request.confirm_cross {
            (CROSS, CIRCLE)
        } else {
            (CIRCLE, CROSS)
        };
        if self.submitted {
            return None;
        }
        if pressed & cancel != 0 {
            if self.overwrite {
                self.overwrite = false;
                return None;
            }
            self.submitted = true;
            return Some(SavedataChoice::Cancel);
        }
        if !self.overwrite && pressed & (UP | DOWN) != 0 {
            let n = request.slots.len();
            for _ in 0..n {
                self.selected = if pressed & UP != 0 {
                    (self.selected + n - 1) % n
                } else {
                    (self.selected + 1) % n
                };
                if !is_load(request) || request.slots[self.selected].exists {
                    break;
                }
            }
            return None;
        }
        if pressed & accept == 0 {
            return None;
        }
        let slot = request.slots.get(self.selected)?;
        if is_load(request) && !slot.exists {
            return None;
        }
        if !is_load(request) && slot.exists && !self.overwrite {
            self.overwrite = true;
            return None;
        }
        self.submitted = true;
        Some(SavedataChoice::Select {
            slot: slot.name.clone(),
            overwrite_confirmed: self.overwrite,
        })
    }

    /// A 480x272 host view is also available before the game sets an LCD buffer.
    pub fn composite(&self, frame: Option<Frame>) -> Option<Frame> {
        let Some(request) = &self.request else {
            return frame;
        };
        let mut frame = frame.unwrap_or_else(|| Frame {
            width: 480,
            height: 272,
            rgba: vec![0; 480 * 272 * 4],
        });
        if frame.width < 240
            || frame.height < 160
            || frame.rgba.len() != frame.width as usize * frame.height as usize * 4
        {
            return Some(frame);
        }
        for p in frame.rgba.chunks_exact_mut(4) {
            for c in &mut p[..3] {
                *c /= 3;
            }
            p[3] = 255;
        }
        let x = 18;
        let y = 16;
        let w = frame.width as usize - 36;
        let h = frame.height as usize - 32;
        rect(&mut frame, x, y, w, h, [24, 29, 34]);
        rect(&mut frame, x, y, 3, h, [114, 202, 169]);
        text(
            &mut frame,
            30,
            26,
            if is_load(request) {
                "LOAD GAME"
            } else {
                "SAVE GAME"
            },
            [238, 242, 241],
        );
        text(&mut frame, 30, 42, &request.title, [180, 190, 190]);
        text(&mut frame, 30, 54, &request.game_name, [180, 190, 190]);
        if self.submitted {
            text(&mut frame, 30, 90, "WAITING FOR GAME...", [238, 242, 241]);
        } else if self.overwrite {
            text(
                &mut frame,
                30,
                90,
                "REPLACE THE EXISTING SAVE?",
                [238, 242, 241],
            );
            if let Some(slot) = request.slots.get(self.selected) {
                text(&mut frame, 30, 108, &slot.name, [114, 202, 169]);
            }
        } else {
            let visible = h.saturating_sub(96) / 16;
            let start = self.selected.saturating_sub(visible.saturating_sub(1));
            for (i, slot) in request.slots.iter().enumerate().skip(start).take(visible) {
                let line_y = 78 + (i - start) * 16;
                if i == self.selected {
                    rect(&mut frame, 27, line_y - 3, w - 18, 14, [48, 67, 66]);
                }
                let label = if slot.name.is_empty() {
                    "DEFAULT"
                } else {
                    &slot.name
                };
                let label = format!("{}  {}", label, if slot.exists { "SAVED" } else { "EMPTY" });
                text(&mut frame, 32, line_y, &label, [238, 242, 241]);
            }
        }
        let help = match (self.overwrite, request.confirm_cross) {
            (true, true) => "X REPLACE    O BACK",
            (true, false) => "O REPLACE    X BACK",
            (false, true) => "UP/DOWN SELECT    X CONFIRM    O CANCEL",
            (false, false) => "UP/DOWN SELECT    O CONFIRM    X CANCEL",
        };
        let help_y = frame.height as usize - 34;
        text(&mut frame, 30, help_y, help, [180, 190, 190]);
        Some(frame)
    }
}

fn is_load(request: &SavedataRequest) -> bool {
    matches!(request.mode, 2 | 4)
}

/// Explicit console choice; EOF is cancellation, and invalid input never writes.
pub fn console_choice(
    request: &SavedataRequest,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<SavedataChoice> {
    writeln!(
        output,
        "\n{}: {} ({})",
        if is_load(request) {
            "Load game"
        } else {
            "Save game"
        },
        request.title.escape_default(),
        request.game_name.escape_default()
    )?;
    for (i, slot) in request.slots.iter().enumerate() {
        writeln!(
            output,
            "  {}. {} [{}]",
            i + 1,
            slot.name.escape_default(),
            if slot.exists { "saved" } else { "empty" }
        )?;
    }
    loop {
        write!(output, "Slot number, or Enter to cancel: ")?;
        output.flush()?;
        let line = read_line(input)?;
        let value = line.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("cancel") {
            return Ok(SavedataChoice::Cancel);
        }
        let Some(slot) = value
            .parse::<usize>()
            .ok()
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| request.slots.get(i))
        else {
            writeln!(output, "Choose a listed slot.")?;
            continue;
        };
        if is_load(request) && !slot.exists {
            writeln!(output, "This slot has no save.")?;
            continue;
        }
        let overwrite = !is_load(request) && slot.exists;
        if overwrite {
            write!(
                output,
                "Replace {}? Type yes to confirm: ",
                slot.name.escape_default()
            )?;
            output.flush()?;
            if read_line(input)?.trim() != "yes" {
                return Ok(SavedataChoice::Cancel);
            }
        }
        return Ok(SavedataChoice::Select {
            slot: slot.name.clone(),
            overwrite_confirmed: overwrite,
        });
    }
}

fn read_line(input: &mut impl BufRead) -> io::Result<String> {
    let mut line = String::new();
    Read::take(&mut *input, 1025).read_line(&mut line)?;
    if line.len() > 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "save dialog response exceeds 1024 bytes",
        ));
    }
    Ok(line)
}
