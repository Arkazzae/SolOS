//! The PSP's system dialogs as a host shows them over the game: a message (OK, Yes / No, or none), the
//! save and load list, and the on-screen keyboard. On the PSP the firmware draws them over the game's
//! picture while the game runs on beneath; here the host answers between frames with the buttons held
//! (`Dialogs::update`, the PSP's button bits) and draws the waiting dialog over the frame it shows
//! (`Dialogs::composite`). For that, `Psp::run` must run on while a dialog waits:
//! `Psp::set_pause_for_dialogs(false)`.
//!
//! The choices follow the PSP's: the game says whether Cross or Circle accepts (`confirm_cross`, the other
//! goes back), Yes / No starts where the game asks, a load list skips empty slots, and saving over an
//! existing save asks again. The keyboard is not shown: it is answered with the text the field starts
//! with, or "Sol" if that is empty.
//!
//! The look is Sol's TV UI (solui's tokens): the game's picture dimmed under a graphite panel, white text,
//! focus as a white fill, and the accent only for overwriting a save.

use crate::msgdialog::{MessageButtons, MessageChoice, MessageRequest, MessageState};
use crate::savedata::{SavedataChoice, SavedataRequest, SavedataState};
use crate::{Frame, Psp, buttons as b, font};

const SURFACE: [u8; 3] = [0x15, 0x15, 0x17];
const SURFACE_2: [u8; 3] = [0x20, 0x20, 0x24];
const TEXT: [u8; 3] = [0xfa, 0xfa, 0xf8];
const TEXT_3: [u8; 3] = [0x80, 0x80, 0x87];
const ON_FOCUS: [u8; 3] = [0x0a, 0x0a, 0x0c];
const ACCENT: [u8; 3] = [0xff, 0x7a, 0x45];
/// How much of the game's picture shows under a dialog, in 256ths.
const SCRIM: u32 = 90;
/// The name a keyboard gets when its field starts empty.
const DEFAULT_NAME: &str = "Sol";

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Dialogs {
    message: Option<MessageView>,
    save: Option<SaveView>,
    /// The last keyboard answered.
    keyboard: Option<u64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct MessageView {
    request: MessageRequest,
    /// No is chosen rather than Yes.
    no: bool,
    answered: bool,
    visible: bool,
    previous: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SaveView {
    request: SavedataRequest,
    selected: usize,
    /// Asking whether to save over the selected slot.
    overwrite: bool,
    answered: bool,
    visible: bool,
    previous: u32,
}

/// Cross and Circle as the request has them: the one that accepts, then the one that goes back.
fn accept_back(confirm_cross: bool) -> (u32, u32) {
    if confirm_cross { (b::CROSS, b::CIRCLE) } else { (b::CIRCLE, b::CROSS) }
}

fn is_load(request: &SavedataRequest) -> bool {
    matches!(request.mode, 2 | 4)
}

impl MessageView {
    /// The choice the buttons pressed since the last frame make, if any. Buttons held when the dialog
    /// appears do not count.
    fn press(&mut self, buttons: u32, waiting: bool) -> Option<MessageChoice> {
        let pressed = buttons & !self.previous;
        self.previous = buttons;
        if self.answered || !waiting {
            return None;
        }
        let r = &self.request;
        let (accept, back) = accept_back(r.confirm_cross);
        if pressed & back != 0 && r.can_cancel {
            return Some(MessageChoice::Back);
        }
        if r.buttons == MessageButtons::YesNo && pressed & (b::LEFT | b::RIGHT) != 0 {
            self.no = pressed & b::RIGHT != 0;
        }
        if pressed & accept == 0 {
            return None;
        }
        match r.buttons {
            MessageButtons::None => None,
            MessageButtons::Ok => Some(MessageChoice::Ok),
            MessageButtons::YesNo => Some(if self.no { MessageChoice::No } else { MessageChoice::Yes }),
        }
    }
}

impl SaveView {
    fn new(request: SavedataRequest, buttons: u32) -> SaveView {
        let selected = request.slots.iter().position(|s| !is_load(&request) || s.exists).unwrap_or(0);
        SaveView { request, selected, overwrite: false, answered: false, visible: false, previous: buttons }
    }

    fn press(&mut self, buttons: u32, waiting: bool) -> Option<SavedataChoice> {
        let pressed = buttons & !self.previous;
        self.previous = buttons;
        if self.answered || !waiting {
            return None;
        }
        let request = &self.request;
        let (accept, back) = accept_back(request.confirm_cross);
        if pressed & back != 0 {
            if self.overwrite {
                self.overwrite = false;
                return None;
            }
            return Some(SavedataChoice::Cancel);
        }
        let n = request.slots.len();
        if !self.overwrite && n != 0 && pressed & (b::UP | b::DOWN) != 0 {
            for _ in 0..n {
                self.selected = if pressed & b::UP != 0 { (self.selected + n - 1) % n } else { (self.selected + 1) % n };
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
        Some(SavedataChoice::Select { slot: slot.name.clone(), overwrite_confirmed: self.overwrite })
    }
}

impl Dialogs {
    /// Answers the dialog that waits, with the buttons held now; called once a frame, before the frame runs.
    pub fn update(&mut self, psp: &mut Psp, buttons: u32) -> Result<(), String> {
        let message = psp.pending_message().cloned();
        let message_state = psp.kernel().map(|k| k.msgdialog.state());
        let message_waits = psp.kernel().is_some_and(|k| k.msgdialog.awaiting_response().is_some());
        match message {
            None => self.message = None,
            Some(request) if self.message.as_ref().is_none_or(|v| v.request.token != request.token) => {
                let no = request.default_no;
                self.message = Some(MessageView { request, no, answered: false, visible: false, previous: buttons });
            }
            Some(_) => {}
        }
        if let Some(view) = &mut self.message {
            view.visible = message_state == Some(MessageState::Visible) && !view.answered;
            if let Some(choice) = view.press(buttons, message_waits) {
                psp.respond_message(view.request.token, choice).map_err(|e| e.to_string())?;
                view.answered = true;
                view.visible = false;
            }
        }

        let save = psp.kernel().and_then(|k| k.savedata.pending_request()).cloned();
        let save_state = psp.kernel().map(|k| k.savedata.state());
        let save_waits = psp.kernel().is_some_and(|k| k.savedata.awaiting_response().is_some());
        match save {
            None => self.save = None,
            Some(request) if self.save.as_ref().is_none_or(|v| v.request.token != request.token) => {
                self.save = Some(SaveView::new(request, buttons));
            }
            Some(_) => {}
        }
        if let Some(view) = &mut self.save {
            view.visible = save_state == Some(SavedataState::Visible) && !view.answered;
            if let Some(choice) = view.press(buttons, save_waits) {
                psp.respond_savedata(view.request.token, choice).map_err(|e| e.to_string())?;
                view.answered = true;
                view.visible = false;
            }
        }

        if let Some(request) = psp.pending_keyboard()
            && self.keyboard != Some(request.token)
        {
            let token = request.token;
            let text = if request.initial.is_empty() { DEFAULT_NAME.to_string() } else { request.initial.clone() };
            self.keyboard = Some(token);
            psp.respond_keyboard(token, Some(text)).map_err(|e| format!("{e:?}"))?;
        }
        Ok(())
    }

    /// Whether a dialog is on the screen.
    pub fn showing(&self) -> bool {
        self.message.as_ref().is_some_and(|v| v.visible) || self.save.as_ref().is_some_and(|v| v.visible)
    }

    /// Draws the dialog on the screen over the game's frame (480 x 272, RGBA).
    pub fn composite(&self, frame: &mut Frame) {
        let (width, height) = (frame.width as usize, frame.height as usize);
        if width < 320 || height < 200 || frame.rgba.len() != width * height * 4 {
            return;
        }
        let mut canvas = Canvas { rgba: &mut frame.rgba, width, height };
        if let Some(view) = self.message.as_ref().filter(|v| v.visible) {
            canvas.scrim();
            draw_message(&mut canvas, view);
        } else if let Some(view) = self.save.as_ref().filter(|v| v.visible) {
            canvas.scrim();
            draw_save(&mut canvas, view);
        }
    }
}

struct Canvas<'a> {
    rgba: &'a mut [u8],
    width: usize,
    height: usize,
}

impl Canvas<'_> {
    fn scrim(&mut self) {
        for pixel in self.rgba.chunks_exact_mut(4) {
            for channel in &mut pixel[..3] {
                *channel = (u32::from(*channel) * SCRIM / 256) as u8;
            }
            pixel[3] = 255;
        }
    }

    /// A rectangle with rounded corners, their edges smoothed.
    fn fill(&mut self, (x, y, w, h): (i32, i32, i32, i32), radius: i32, color: [u8; 3]) {
        let r = radius.min(w / 2).min(h / 2) as f32;
        for py in y.max(0)..(y + h).min(self.height as i32) {
            for px in x.max(0)..(x + w).min(self.width as i32) {
                // Coverage from the distance to the nearest corner's centre, where there is a corner.
                let (cx, cy) = (px as f32 + 0.5, py as f32 + 0.5);
                let dx = (x as f32 + r - cx).max(cx - (x + w) as f32 + r).max(0.0);
                let dy = (y as f32 + r - cy).max(cy - (y + h) as f32 + r).max(0.0);
                let coverage = (r + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let at = (py as usize * self.width + px as usize) * 4;
                for (channel, &value) in self.rgba[at..at + 3].iter_mut().zip(&color) {
                    *channel = (f32::from(value) * coverage + f32::from(*channel) * (1.0 - coverage)).round() as u8;
                }
            }
        }
    }

    fn text(&mut self, (x, baseline): (i32, i32), text: &str, (large, bold): (bool, bool), color: [u8; 3]) -> i32 {
        font::draw_text(self.rgba, self.width, (x, baseline), text, (large, bold), color)
    }

    /// A pad button's symbol, 10 pixels across, with its top left at (x, y).
    fn symbol(&mut self, (x, y): (i32, i32), button: u32, color: [u8; 3]) {
        for py in 0..10 {
            for px in 0..10 {
                let (u, v) = (px as f32 - 4.5, py as f32 - 4.5);
                let on = match button {
                    b::CROSS => (u - v).abs() < 1.2 || (u + v).abs() < 1.2,
                    b::CIRCLE => ((u * u + v * v).sqrt() - 3.8).abs() < 1.0,
                    // Up and down: two small triangles.
                    _ => v.abs() > 1.0 && u.abs() < (4.6 - v.abs()) * 0.9,
                };
                let (x, y) = (x + px, y + py);
                if on && x >= 0 && y >= 0 && (x as usize) < self.width && (y as usize) < self.height {
                    let at = (y as usize * self.width + x as usize) * 4;
                    self.rgba[at..at + 3].copy_from_slice(&color);
                }
            }
        }
    }

    /// Hints for the buttons, right-aligned to `right`, with their baseline at `baseline`.
    fn hints(&mut self, right: i32, baseline: i32, hints: &[(u32, &str)]) {
        let width: i32 = hints.iter().map(|(_, label)| 14 + font::text_width(label, false, false) + 14).sum::<i32>() - 14;
        let mut x = right - width;
        for &(button, label) in hints {
            self.symbol((x, baseline - 9), button, TEXT_3);
            x += 14;
            x += self.text((x, baseline), label, (false, false), TEXT_3) + 14;
        }
    }

    /// A pill holding a label: white with dark text when focused, else a lighter graphite.
    fn pill(&mut self, (x, y, w): (i32, i32, i32), label: &str, focused: bool, fill: Option<[u8; 3]>) {
        let (background, ink) = match (focused, fill) {
            (true, Some(fill)) => (fill, ON_FOCUS),
            (true, None) => (TEXT, ON_FOCUS),
            (false, _) => (SURFACE_2, TEXT),
        };
        self.fill((x, y, w, 26), 13, background);
        let text_width = font::text_width(label, false, true);
        self.text((x + (w - text_width) / 2, y + 17), label, (false, true), ink);
    }
}

/// Splits text into lines no wider than `width` pixels, keeping the game's line breaks.
fn wrap(text: &str, width: i32, large: bool) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if !line.is_empty() && font::text_width(&candidate, large, false) > width {
                lines.push(std::mem::replace(&mut line, word.to_string()));
            } else {
                line = candidate;
            }
        }
        lines.push(line);
    }
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    lines
}

const PANEL_X: i32 = 44;
const PADDING: i32 = 20;
const LINE: i32 = 22;
const SMALL_LINE: i32 = 16;

fn draw_message(canvas: &mut Canvas, view: &MessageView) {
    let r = &view.request;
    let panel_w = canvas.width as i32 - 2 * PANEL_X;
    let inner = panel_w - 2 * PADDING;
    let title = r.error_code.map(|code| format!("Error {code:08X}"));
    let buttons = r.buttons != MessageButtons::None;
    let chrome = PADDING + if title.is_some() { 20 } else { 0 } + if buttons { 16 + 26 } else { 0 } + 28 + PADDING;
    // The large face while the text fits, else the small one.
    let room = canvas.height as i32 - 24 - chrome;
    let mut large = true;
    let mut lines = wrap(&r.text, inner, true);
    if lines.len() as i32 * LINE > room {
        large = false;
        lines = wrap(&r.text, inner, false);
    }
    let line = if large { LINE } else { SMALL_LINE };
    lines.truncate((room / line).max(1) as usize);
    let height = chrome + lines.len() as i32 * line;
    let top = (canvas.height as i32 - height) / 2;
    canvas.fill((PANEL_X, top, panel_w, height), 12, SURFACE);
    let mut y = top + PADDING;
    if let Some(title) = &title {
        canvas.text((PANEL_X + PADDING, y + 10), title, (false, true), TEXT_3);
        y += 20;
    }
    for text in &lines {
        canvas.text((PANEL_X + PADDING, y + if large { 16 } else { 12 }), text, (large, false), TEXT);
        y += line;
    }
    let (accept, back) = accept_back(r.confirm_cross);
    let label = |text: &str, default: &'static str| if text.is_empty() { default.to_string() } else { text.to_string() };
    if buttons {
        y += 16;
        let centre = canvas.width as i32 / 2;
        match r.buttons {
            MessageButtons::YesNo => {
                canvas.pill((centre - 6 - 88, y, 88), "Yes", !view.no, None);
                canvas.pill((centre + 6, y, 88), "No", view.no, None);
            }
            _ => canvas.pill((centre - 44, y, 88), "OK", true, None),
        }
        y += 26;
    }
    let mut hints = Vec::new();
    if buttons {
        hints.push((accept, label(&r.confirm_label, "Enter")));
    }
    if r.can_cancel {
        hints.push((back, label(&r.back_label, "Back")));
    }
    let hints: Vec<(u32, &str)> = hints.iter().map(|(button, text)| (*button, text.as_str())).collect();
    canvas.hints(PANEL_X + panel_w - PADDING, y + 14 + 12, &hints);
}

fn draw_save(canvas: &mut Canvas, view: &SaveView) {
    let request = &view.request;
    let panel_w = canvas.width as i32 - 2 * PANEL_X;
    let inner = panel_w - 2 * PADDING;
    // As tall as the list (or the question) needs, within the screen.
    let rows_wanted = if view.overwrite { 2 } else { request.slots.len().max(1) as i32 };
    let height = (PADDING + 34 + rows_wanted * 30 + 8 + 22 + PADDING).min(canvas.height as i32 - 32);
    let top = (canvas.height as i32 - height) / 2;
    canvas.fill((PANEL_X, top, panel_w, height), 12, SURFACE);
    let x = PANEL_X + PADDING;
    let mut y = top + PADDING;
    canvas.text((x, y + 16), if is_load(request) { "Load" } else { "Save" }, (true, true), TEXT);
    let name = if request.title.is_empty() { &request.game_name } else { &request.title };
    let shown: String = wrap(name, inner - 70, false).into_iter().next().unwrap_or_default();
    canvas.text((x + 70, y + 16), &shown, (false, false), TEXT_3);
    y += 34;
    let (accept, back) = accept_back(request.confirm_cross);
    if view.overwrite {
        canvas.text((x, y + 16), "Save over this save?", (true, false), TEXT);
        y += LINE + 4;
        if let Some(slot) = request.slots.get(view.selected) {
            canvas.text((x, y + 12), &slot.name, (false, false), TEXT_3);
        }
        y += 30;
        let centre = canvas.width as i32 / 2;
        canvas.pill((centre - 50, y, 100), "Save over", true, Some(ACCENT));
        canvas.hints(PANEL_X + panel_w - PADDING, top + height - PADDING, &[(accept, "Save over"), (back, "Back")]);
        return;
    }
    let rows = ((top + height - PADDING - 22 - y) / 30).max(1) as usize;
    let start = view.selected.saturating_sub(rows - 1);
    for (i, slot) in request.slots.iter().enumerate().skip(start).take(rows) {
        let focused = i == view.selected;
        let usable = !is_load(request) || slot.exists;
        let (background, ink, quiet) =
            if focused { (TEXT, ON_FOCUS, ON_FOCUS) } else { (SURFACE_2, if usable { TEXT } else { TEXT_3 }, TEXT_3) };
        canvas.fill((x, y, inner, 26), 13, background);
        let label = if slot.name.is_empty() { "Save" } else { &slot.name };
        canvas.text((x + 14, y + 17), label, (false, true), ink);
        let state = if slot.exists { "Saved" } else { "Empty" };
        let state_width = font::text_width(state, false, false);
        canvas.text((x + inner - 14 - state_width, y + 17), state, (false, false), quiet);
        y += 30;
    }
    canvas.hints(
        PANEL_X + panel_w - PADDING,
        top + height - PADDING,
        &[(b::UP, "Select"), (accept, "OK"), (back, "Cancel")],
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msgdialog::MessageButtons;
    use crate::savedata::SavedataSlot;

    fn message(buttons: MessageButtons, confirm_cross: bool) -> MessageRequest {
        MessageRequest {
            token: 1,
            text: "Save data will be created.".into(),
            error_code: None,
            buttons,
            can_cancel: true,
            default_no: false,
            confirm_cross,
            confirm_label: String::new(),
            back_label: String::new(),
            silent: false,
        }
    }

    fn view(request: MessageRequest, held: u32) -> MessageView {
        let no = request.default_no;
        MessageView { request, no, answered: false, visible: true, previous: held }
    }

    #[test]
    fn messages_take_presses_not_held_buttons_and_follow_the_games_accept_button() {
        let mut v = view(message(MessageButtons::Ok, true), b::CROSS);
        assert_eq!(v.press(b::CROSS, true), None, "a button held when the dialog came is no press");
        assert_eq!(v.press(0, true), None);
        assert_eq!(v.press(b::CROSS, true), Some(MessageChoice::Ok));
        let mut v = view(message(MessageButtons::Ok, false), 0);
        assert_eq!(v.press(b::CROSS, true), Some(MessageChoice::Back), "Circle accepts, so Cross goes back");
        let mut v = view(message(MessageButtons::Ok, true), 0);
        assert_eq!(v.press(b::CROSS, false), None, "nothing is answered before the dialog waits");
    }

    #[test]
    fn yes_or_no_moves_with_left_and_right() {
        let mut v = view(message(MessageButtons::YesNo, true), 0);
        assert_eq!(v.press(b::RIGHT, true), None);
        assert_eq!(v.press(0, true), None);
        assert_eq!(v.press(b::CROSS, true), Some(MessageChoice::No));
        let mut request = message(MessageButtons::YesNo, true);
        request.default_no = true;
        let mut v = view(request, 0);
        assert_eq!(v.press(b::LEFT, true), None);
        assert_eq!(v.press(b::CROSS | b::LEFT, true), Some(MessageChoice::Yes));
    }

    fn save(mode: u32, slots: &[(&str, bool)]) -> SaveView {
        let request = SavedataRequest {
            token: 7,
            mode,
            game_name: "ULUS00000".into(),
            title: "Game".into(),
            slots: slots.iter().map(|&(name, exists)| SavedataSlot { name: name.into(), exists }).collect(),
            confirm_cross: true,
        };
        SaveView::new(request, 0)
    }

    #[test]
    fn loading_skips_empty_slots_and_saving_over_asks_again() {
        let mut v = save(2, &[("0000", false), ("0001", true), ("0002", false), ("0003", true)]);
        assert_eq!(v.selected, 1);
        v.press(b::DOWN, true);
        assert_eq!(v.selected, 3);
        v.press(0, true);
        assert_eq!(v.press(b::CROSS, true), Some(SavedataChoice::Select { slot: "0003".into(), overwrite_confirmed: false }));

        let mut v = save(3, &[("0000", true)]);
        assert_eq!(v.press(b::CROSS, true), None, "an existing save asks first");
        assert!(v.overwrite);
        v.press(0, true);
        assert_eq!(v.press(b::CIRCLE, true), None, "back from the question");
        assert!(!v.overwrite);
        v.press(0, true);
        v.press(b::CROSS, true);
        v.press(0, true);
        assert_eq!(v.press(b::CROSS, true), Some(SavedataChoice::Select { slot: "0000".into(), overwrite_confirmed: true }));
        v.press(0, true);
        let mut v = save(3, &[("0000", false)]);
        assert_eq!(v.press(b::CIRCLE, true), Some(SavedataChoice::Cancel));
    }

    #[test]
    fn a_dialog_draws_over_a_dimmed_picture() {
        let mut dialogs = Dialogs::default();
        let mut v = view(message(MessageButtons::YesNo, true), 0);
        v.visible = true;
        dialogs.message = Some(v);
        let mut frame = Frame { width: 480, height: 272, rgba: vec![200; 480 * 272 * 4] };
        dialogs.composite(&mut frame);
        let pixel = |x: usize, y: usize| frame.rgba[(y * 480 + x) * 4];
        assert_eq!(pixel(2, 2), (200 * SCRIM / 256) as u8, "the game's picture is dimmed outside the panel");
        assert_eq!(pixel(PANEL_X as usize + 6, 136), SURFACE[0], "the panel is graphite");
        assert!(frame.rgba.chunks_exact(4).any(|p| p[..3] == TEXT), "the text and the focused button are white");
        assert!(dialogs.showing());
    }
}
