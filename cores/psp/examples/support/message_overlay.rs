//! Host-only message presentation and explicit controller/console choices.
//! No guest framebuffer, parameter or input bytes are changed by drawing.
use super::dialog_font::{rect, text};
use psp::{
    Frame,
    msgdialog::{MessageButtons, MessageChoice, MessageRequest},
};
use std::io::{self, BufRead, Read, Write};
#[derive(Default)]
pub struct Overlay {
    request: Option<MessageRequest>,
    selected_no: bool,
    submitted: bool,
    previous: u32,
}
impl Overlay {
    pub fn mark_submitted(&mut self) {
        self.submitted = true;
    }
    pub fn update(
        &mut self,
        request: Option<&MessageRequest>,
        buttons: u32,
    ) -> Option<MessageChoice> {
        if self.request.as_ref() != request {
            self.request = request.cloned();
            self.selected_no = request.is_some_and(|r| r.default_no);
            self.submitted = false;
            self.previous = buttons;
            return None;
        }
        let pressed = buttons & !self.previous;
        self.previous = buttons;
        let r = self.request.as_ref()?;
        if self.submitted {
            return None;
        }
        let (accept, cancel) = if r.confirm_cross {
            (0x4000, 0x2000)
        } else {
            (0x2000, 0x4000)
        };
        if pressed & cancel != 0 && r.can_cancel {
            self.submitted = true;
            return Some(MessageChoice::Back);
        }
        if r.buttons == MessageButtons::YesNo {
            if pressed & 0x80 != 0 {
                self.selected_no = false;
            }
            if pressed & 0x20 != 0 {
                self.selected_no = true;
            }
        }
        if pressed & accept == 0 {
            return None;
        }
        let choice = match r.buttons {
            MessageButtons::None => return None,
            MessageButtons::Ok => MessageChoice::Ok,
            MessageButtons::YesNo => {
                if self.selected_no {
                    MessageChoice::No
                } else {
                    MessageChoice::Yes
                }
            }
        };
        self.submitted = true;
        Some(choice)
    }
    pub fn composite(&self, frame: Option<Frame>) -> Option<Frame> {
        let Some(r) = &self.request else {
            return frame;
        };
        let mut f = frame.unwrap_or_else(|| Frame {
            width: 480,
            height: 272,
            rgba: vec![0; 480 * 272 * 4],
        });
        if f.width < 240
            || f.height < 160
            || f.rgba.len() != f.width as usize * f.height as usize * 4
        {
            return Some(f);
        }
        for p in f.rgba.chunks_exact_mut(4) {
            for c in &mut p[..3] {
                *c /= 3;
            }
            p[3] = 255;
        }
        let width = f.width as usize;
        let height = f.height as usize;
        rect(&mut f, 18, 16, width - 36, height - 32, [24, 29, 34]);
        text(
            &mut f,
            30,
            26,
            if r.error_code.is_some() {
                "PSP ERROR"
            } else {
                "MESSAGE"
            },
            [238, 242, 241],
        );
        let columns = (width - 60) / 6;
        let max_lines = (height - 108) / 11;
        let mut lines = Vec::<String>::new();
        for paragraph in r.text.split('\n') {
            let mut row = String::new();
            for word in paragraph.split_whitespace() {
                if !row.is_empty() && row.chars().count() + word.chars().count() + 1 > columns {
                    lines.push(std::mem::take(&mut row));
                }
                for c in word.chars() {
                    if row.chars().count() >= columns {
                        lines.push(std::mem::take(&mut row));
                    }
                    row.push(c);
                }
                if row.chars().count() < columns {
                    row.push(' ');
                }
            }
            lines.push(row);
        }
        for (n, line) in lines.iter().take(max_lines).enumerate() {
            text(&mut f, 30, 46 + n * 11, line, [238, 242, 241]);
        }
        if r.buttons == MessageButtons::YesNo {
            text(
                &mut f,
                160,
                height - 68,
                if self.selected_no {
                    "YES    [NO]"
                } else {
                    "[YES]    NO"
                },
                [114, 202, 169],
            );
        }
        let (accept, cancel) = if r.confirm_cross {
            ("X", "O")
        } else {
            ("O", "X")
        };
        let mut help = Vec::new();
        if r.buttons != MessageButtons::None {
            help.push(format!(
                "{accept} {}",
                if r.confirm_label.is_empty() {
                    "CONFIRM"
                } else {
                    &r.confirm_label
                }
            ));
        }
        if r.can_cancel {
            help.push(format!(
                "{cancel} {}",
                if r.back_label.is_empty() {
                    "BACK"
                } else {
                    &r.back_label
                }
            ));
        }
        let footer = if self.submitted || !r.interactive() {
            "WAITING FOR GAME...".into()
        } else {
            help.join("    ")
        };
        text(&mut f, 30, height - 34, &footer, [180, 190, 190]);
        Some(f)
    }
}
pub fn console_choice(
    r: &MessageRequest,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> io::Result<MessageChoice> {
    writeln!(output, "Message dialog #{}", r.token)?;
    for c in r
        .text
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
    {
        write!(output, "{c}")?;
    }
    writeln!(output)?;
    let valid = match (r.buttons, r.can_cancel) {
        (MessageButtons::YesNo, true) => "yes / no / back",
        (MessageButtons::YesNo, false) => "yes / no",
        (MessageButtons::Ok, true) => "ok / back",
        (MessageButtons::Ok, false) => "ok",
        (MessageButtons::None, true) => "back",
        (MessageButtons::None, false) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "message has no host controls",
            ));
        }
    };
    loop {
        write!(output, "Choose {valid}: ")?;
        output.flush()?;
        let mut line = String::new();
        let read = Read::take(&mut *input, 1025).read_line(&mut line)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "message choice input ended",
            ));
        }
        if line.len() > 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "message choice exceeds 1024 bytes",
            ));
        }
        let choice = match line.trim().to_ascii_lowercase().as_str() {
            "yes" if r.buttons == MessageButtons::YesNo => Some(MessageChoice::Yes),
            "no" if r.buttons == MessageButtons::YesNo => Some(MessageChoice::No),
            "ok" if r.buttons == MessageButtons::Ok => Some(MessageChoice::Ok),
            "back" | "cancel" if r.can_cancel => Some(MessageChoice::Back),
            _ => None,
        };
        if let Some(c) = choice {
            return Ok(c);
        }
        writeln!(output, "Please enter one of: {valid}.")?;
    }
}
