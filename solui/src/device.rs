//! The machine solui runs on (docs/ui.md). A console for the TV, the Raspberry Pis: the picture on HDMI,
//! Bluetooth pads, the TV over HDMI-CEC. Or a handheld, the TrimUI Smart Pro: its own screen, pad,
//! speakers, battery, stick lights and motor, the pad always Player 1 (handheld.rs drives them).
//!
//! The board names itself in /etc/sol-board (BOARD=, and FORM=handheld on a handheld). SOLUI_DEVICE=tsp
//! makes a PC or a Pi run as the handheld, its hardware simulated (solsim --device tsp), to try its
//! screens and buttons without one.

use std::path::Path;

/// What kind of machine: one for the TV, or one held in the hands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Form {
    Tv,
    Handheld,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Device {
    /// The board's name (BOARD=): zero2w, rpi5, tsp.
    pub board: String,
    pub form: Form,
    /// The machine's name as the UI says it.
    pub model: &'static str,
    /// Run as this board on another machine: its hardware simulated.
    pub simulated: bool,
    /// The overclock the board offers (OC_MHZ=, sol-oc), its ARM's clock in MHz; 0 for none.
    pub oc_mhz: u32,
}

/// The boards Sol knows: their name, form and model.
const BOARDS: [(&str, Form, &str); 3] = [
    ("zero2w", Form::Tv, "Raspberry Pi Zero 2 W"),
    ("rpi5", Form::Tv, "Raspberry Pi 5"),
    ("tsp", Form::Handheld, "TrimUI Smart Pro"),
];

impl Device {
    /// A board by its name; one Sol does not know is a TV console.
    pub fn of_board(board: &str, simulated: bool) -> Device {
        let (form, model) = BOARDS.iter().find(|(b, ..)| *b == board).map_or((Form::Tv, "Sol"), |&(_, f, m)| (f, m));
        Device { board: board.to_owned(), form, model, simulated, oc_mhz: 0 }
    }

    /// The machine this is: the board SOLUI_DEVICE names, simulated, else the one /etc/sol-board
    /// names; a TV console when neither does (a PC with no such file).
    pub fn this() -> Device {
        Device::detect(std::env::var("SOLUI_DEVICE").ok().as_deref(), Path::new("/etc/sol-board"))
    }

    pub fn detect(env: Option<&str>, file: &Path) -> Device {
        if let Some(board) = env.map(str::trim).filter(|b| !b.is_empty()) {
            return Device::of_board(board, true);
        }
        let text = std::fs::read_to_string(file).unwrap_or_default();
        let value = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=').map(str::trim));
        let mut device = Device::of_board(value("BOARD").unwrap_or(""), false);
        match value("FORM") {
            Some("handheld") => device.form = Form::Handheld,
            Some("tv") => device.form = Form::Tv,
            _ => {}
        }
        device.oc_mhz = value("OC_MHZ").and_then(|v| v.parse().ok()).unwrap_or(0);
        device
    }

    pub fn handheld(&self) -> bool {
        self.form == Form::Handheld
    }

    /// The size the screens are laid out at (ui::view). The TV's 1920 x 1080 is drawn at two thirds
    /// on the handheld's 1280 x 720, which leaves its 24 px text 16 px high, 1.4 mm on a 5" screen;
    /// 1600 x 900 draws it at 19 px (a whole 0.8), near the stock firmware's 20-26. The screens'
    /// widths fit it; their heights are made to on the handheld's own (handheld.rs and the rest).
    pub fn view(&self) -> (f32, f32) {
        // SOLUI_VIEW=WxH: another, to try one.
        let asked = std::env::var("SOLUI_VIEW").ok().and_then(|v| {
            let (w, h) = v.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        });
        if let Some(view) = asked {
            return view;
        }
        match self.form {
            Form::Tv => (1920.0, 1080.0),
            Form::Handheld => (1600.0, 900.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boards_name_their_form() {
        let dir = std::env::temp_dir().join(format!("solui-device-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("sol-board");
        std::fs::write(&file, "# Sol OS board\nBOARD=zero2w\nSTC=0x3F003004\nOC_MHZ=1300\nOC_CONFIG=\"arm_freq=1300\"\n").unwrap();
        let zero = Device::detect(None, &file);
        assert_eq!((zero.form, zero.oc_mhz), (Form::Tv, 1300), "a TV console, with an overclock to offer");
        std::fs::write(&file, "BOARD=tsp\nFORM=handheld\n").unwrap();
        let tsp = Device::detect(None, &file);
        assert!(tsp.handheld() && !tsp.simulated && tsp.model == "TrimUI Smart Pro" && tsp.oc_mhz == 0);
        // A board of its own that says it is held in the hands.
        std::fs::write(&file, "BOARD=other\nFORM=handheld\n").unwrap();
        assert!(Device::detect(None, &file).handheld());
        // SOLUI_DEVICE: run as that board, simulated.
        let sim = Device::detect(Some("tsp"), &file);
        assert!(sim.handheld() && sim.simulated);
        // No file: a TV console (a PC).
        assert_eq!(Device::detect(None, &dir.join("none")).form, Form::Tv);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
