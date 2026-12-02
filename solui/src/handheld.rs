//! The handheld's own hardware (docs/ui.md): its battery, the screen's backlight, the volume of its
//! speakers and jack, the lights around its sticks, its motor and its sleep. solui and the game host
//! both drive it.
//!
//! Where each one is comes from /etc/sol-handheld, which the board's image carries (key = value, the
//! TrimUI Smart Pro's when the file or a key is missing): what the stock firmware's tools write is
//! known, but not yet checked on a unit, and a path or a scale found wrong there is fixed in the file
//! without a new build. Every path lies under a root, / on the handheld and a fake tree in tests.
//! Hardware::sim keeps it all in memory, for solsim --device tsp and a Pi run as the handheld.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The battery: how full, and whether it charges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

/// At this charge or less, with no charger, the battery is empty: a game's host leaves the game
/// (Quick Resume on the card) and the frontend powers the handheld off, rather than the PMIC
/// cutting the power with the game unsaved. Some minutes of play are left at 3 %.
pub const EMPTY: u8 = 3;

impl Battery {
    /// Empty, and not charging (EMPTY).
    pub fn empty(self) -> bool {
        self.percent <= EMPTY && !self.charging
    }
}

/// What the stick lights do (the TrimUI's led_anim effects).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    Off,
    /// One colour, still.
    Steady,
    /// Fading in and out, a cycle in this many milliseconds.
    Breath(u32),
    /// Blinking this many times (1 to 3), then off.
    Blink(u8),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lights {
    pub rgb: [u8; 3],
    /// 0–100.
    pub brightness: u8,
    pub effect: Effect,
}

impl Lights {
    pub const OFF: Lights = Lights { rgb: [0; 3], brightness: 0, effect: Effect::Off };
}

/// The brightness levels the UI offers, 1 to BRIGHTNESS_LEVELS; the volume's, 0 to VOLUME_LEVELS.
pub const BRIGHTNESS_LEVELS: u8 = 10;
pub const VOLUME_LEVELS: u8 = 20;

/// Where the hardware is (/etc/sol-handheld).
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// A part of the built-in pad's input device name, any case.
    pub pad: String,
    /// The built-in pad's codes swapped so they follow its letters: A and B, X and Y. The stock
    /// trimui_inputd gives the bottom button (B on the handheld) as BTN_SOUTH, the Xbox pad's A.
    pub pad_swap_ab: bool,
    pub pad_swap_xy: bool,
    /// The battery's power supply directory, and the charger's `online` file.
    pub battery: PathBuf,
    pub charger: PathBuf,
    /// The backlight: the display driver's ioctl on this device, or a sysfs brightness file.
    pub backlight: Backlight,
    /// Its raw level for each of the UI's ten levels.
    pub backlight_levels: Vec<u32>,
    /// led_anim's directory, its zones (lr: both sticks, m: the logo) and its full scale.
    pub lights: PathBuf,
    pub light_zones: Vec<String>,
    pub light_scale: u32,
    /// The motor's GPIO.
    pub motor_gpio: u32,
    /// The sound card's id, its volume control (reversed: its least is the loudest), the control
    /// that mutes it with the value it has when not muted, and the speaker amplifier's mute file.
    pub card: String,
    pub volume: String,
    pub volume_reversed: bool,
    pub mute: Option<(String, i64)>,
    pub speaker_mute: PathBuf,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Backlight {
    /// Allwinner's display driver: DISP_LCD_SET_BRIGHTNESS on /dev/disp.
    Disp(PathBuf),
    /// /sys/class/backlight/…/brightness.
    Sysfs(PathBuf),
}

impl Default for Config {
    /// The TrimUI Smart Pro's, as NextUI and Knulli drive it.
    fn default() -> Config {
        Config {
            pad: "trimui".into(),
            pad_swap_ab: true,
            pad_swap_xy: true,
            battery: "/sys/class/power_supply/axp2202-battery".into(),
            charger: "/sys/class/power_supply/axp2202-usb/online".into(),
            backlight: Backlight::Disp("/dev/disp".into()),
            backlight_levels: vec![6, 10, 16, 32, 48, 64, 96, 128, 192, 255],
            lights: "/sys/class/led_anim".into(),
            light_zones: vec!["lr".into(), "m".into()],
            light_scale: 60,
            motor_gpio: 227,
            card: "audiocodec".into(),
            volume: "digital volume".into(),
            volume_reversed: true,
            mute: Some(("DAC volume".into(), 160)),
            speaker_mute: "/sys/class/speaker/mute".into(),
        }
    }
}

impl Config {
    /// /etc/sol-handheld, over the defaults.
    pub fn read(file: &Path) -> Config {
        let mut c = Config::default();
        let Ok(text) = std::fs::read_to_string(file) else { return c };
        for line in text.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty()) {
            let Some((key, value)) = line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) else { continue };
            let yes = matches!(value, "1" | "yes" | "true");
            let numbers = || value.split([' ', ',']).filter_map(|n| n.parse().ok()).collect::<Vec<u32>>();
            match key {
                "pad" => c.pad = value.to_lowercase(),
                "pad.swap-ab" => c.pad_swap_ab = yes,
                "pad.swap-xy" => c.pad_swap_xy = yes,
                "battery" => c.battery = value.into(),
                "charger" => c.charger = value.into(),
                "backlight" => match value.split_once(':') {
                    Some(("disp", path)) => c.backlight = Backlight::Disp(path.into()),
                    Some(("sysfs", path)) => c.backlight = Backlight::Sysfs(path.into()),
                    _ => eprintln!("solui: sol-handheld: backlight {value}?"),
                },
                "backlight.levels" if numbers().len() == usize::from(BRIGHTNESS_LEVELS) => c.backlight_levels = numbers(),
                "lights" => c.lights = value.into(),
                "lights.zones" => c.light_zones = value.split_whitespace().map(String::from).collect(),
                "lights.scale" => c.light_scale = value.parse().unwrap_or(c.light_scale),
                "motor" => c.motor_gpio = value.trim_start_matches("gpio:").parse().unwrap_or(c.motor_gpio),
                "sound.card" => c.card = value.into(),
                "sound.volume" => {
                    let (name, how) = value.split_once(',').map_or((value, ""), |(n, h)| (n.trim(), h.trim()));
                    (c.volume, c.volume_reversed) = (name.into(), how == "reversed");
                }
                "sound.mute" => {
                    c.mute = value.rsplit_once(' ').and_then(|(name, on)| Some((name.trim().into(), on.parse().ok()?)));
                }
                "speaker.mute" => c.speaker_mute = value.into(),
                _ => eprintln!("solui: sol-handheld: {key}?"),
            }
        }
        c
    }
}

/// The simulated hardware's state: what was last set, and the battery to show.
#[derive(Clone, Debug, PartialEq)]
pub struct Sim {
    pub battery: Battery,
    pub brightness: u8,
    pub screen_on: bool,
    pub volume: u8,
    pub lights: Lights,
    pub motor: bool,
    pub suspended: u32,
}

pub struct Hardware {
    root: PathBuf,
    pub config: Config,
    sim: Option<Mutex<Sim>>,
}

/// DISP_LCD_SET_BRIGHTNESS, Allwinner's display driver's ioctl (not an _IOW number).
const DISP_LCD_SET_BRIGHTNESS: rustix::ioctl::Opcode = 0x102;

impl Hardware {
    /// The handheld's, as /etc/sol-handheld says.
    pub fn open() -> Hardware {
        Hardware::at(Path::new("/"), Config::read(Path::new("/etc/sol-handheld")))
    }

    /// Under another root: a fake tree in tests.
    pub fn at(root: &Path, config: Config) -> Hardware {
        Hardware { root: root.to_owned(), config, sim: None }
    }

    /// In memory: run as the handheld where there is none.
    pub fn sim() -> Hardware {
        let lights = Lights::OFF;
        let battery = Battery { percent: 76, charging: false };
        let sim = Sim { battery, brightness: 6, screen_on: true, volume: 8, lights, motor: false, suspended: 0 };
        Hardware { root: PathBuf::from("/"), config: Config::default(), sim: Some(Mutex::new(sim)) }
    }

    /// The simulated state, to read or to change (the battery); None on real hardware.
    pub fn simulated(&self) -> Option<std::sync::MutexGuard<'_, Sim>> {
        self.sim.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
    }

    fn path(&self, p: &Path) -> PathBuf {
        self.root.join(p.strip_prefix("/").unwrap_or(p))
    }

    fn write(&self, p: &Path, text: &str) {
        let path = self.path(p);
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("solui: {}: {e}", path.display());
        }
    }

    fn read(&self, p: &Path) -> Option<String> {
        std::fs::read_to_string(self.path(p)).ok().map(|s| s.trim().to_owned())
    }

    pub fn battery(&self) -> Option<Battery> {
        if let Some(sim) = self.simulated() {
            return Some(sim.battery);
        }
        let c = &self.config;
        let percent: u8 = self.read(&c.battery.join("capacity"))?.parse::<u32>().ok()?.min(100) as u8;
        // Charging: the supply's status where it tells it, else (as NextUI) a charger with time left to full.
        let charging = match self.read(&c.battery.join("status")).as_deref() {
            Some("Charging") => true,
            Some("Discharging" | "Not charging" | "Full") => false,
            _ => {
                let to_full = self.read(&c.battery.join("time_to_full_now")).and_then(|t| t.parse::<i64>().ok());
                self.read(&c.charger).as_deref() == Some("1") && to_full.is_some_and(|t| t > 0)
            }
        };
        Some(Battery { percent, charging })
    }

    /// The backlight at one of the UI's levels, 1 to BRIGHTNESS_LEVELS.
    pub fn set_brightness(&self, level: u8) {
        let level = level.clamp(1, BRIGHTNESS_LEVELS);
        if let Some(mut sim) = self.simulated() {
            sim.brightness = level;
            return;
        }
        let raw = self.config.backlight_levels.get(usize::from(level - 1)).copied().unwrap_or(64);
        self.backlight(raw);
    }

    /// The screen dark (asleep) or lit again at a level.
    pub fn screen(&self, on: bool, level: u8) {
        if let Some(mut sim) = self.simulated() {
            sim.screen_on = on;
            if on {
                sim.brightness = level.clamp(1, BRIGHTNESS_LEVELS);
            }
            return;
        }
        if on { self.set_brightness(level) } else { self.backlight(0) }
    }

    fn backlight(&self, raw: u32) {
        match &self.config.backlight {
            Backlight::Sysfs(file) => self.write(file, &raw.to_string()),
            Backlight::Disp(dev) => {
                let path = self.path(dev);
                let fd = rustix::fs::open(&path, rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC, rustix::fs::Mode::empty());
                let mut args: [std::ffi::c_ulong; 4] = [0, raw.into(), 0, 0];
                // SAFETY: the driver reads four unsigned longs: the screen and the level.
                let done = fd.and_then(|fd| unsafe {
                    rustix::ioctl::ioctl(&fd, rustix::ioctl::Updater::<DISP_LCD_SET_BRIGHTNESS, _>::new(&mut args))
                });
                if let Err(e) = done {
                    eprintln!("solui: backlight on {}: {e}", path.display());
                }
            }
        }
    }

    /// The volume at one of the UI's levels, 0 (silent) to VOLUME_LEVELS: the codec's volume, its
    /// mute, and the speaker amplifier off at 0 so it does not hiss.
    pub fn set_volume(&self, level: u8) {
        let level = level.min(VOLUME_LEVELS);
        if let Some(mut sim) = self.simulated() {
            sim.volume = level;
            return;
        }
        let c = &self.config;
        let percent = (u32::from(level) * 100 / u32::from(VOLUME_LEVELS)) as u8;
        match crate::mixer::Mixer::open_card(&c.card) {
            Ok(mixer) => {
                let mut done = mixer.set_percent(&c.volume, percent, c.volume_reversed);
                if let Some((mute, on)) = &c.mute {
                    done = done.and(mixer.set(mute, if level == 0 { 0 } else { *on }));
                }
                if let Err(e) = done {
                    eprintln!("solui: volume: {e}");
                }
            }
            Err(e) => eprintln!("solui: sound card {}: {e}", c.card),
        }
        self.write(&c.speaker_mute, if level == 0 { "1" } else { "0" });
    }

    /// The stick lights.
    pub fn set_lights(&self, lights: Lights) {
        if let Some(mut sim) = self.simulated() {
            sim.lights = lights;
            return;
        }
        let c = &self.config;
        let scale = |v: u32, of: u32| (v * c.light_scale + of / 2) / of;
        let hex = lights.rgb.map(|v| scale(u32::from(v), 255).min(255));
        let (effect, ms, cycles) = match lights.effect {
            Effect::Off => (0, 1000, -1),
            Effect::Steady => (4, 1000, -1),
            Effect::Breath(ms) => (2, ms, -1),
            Effect::Blink(n) => (4 + u32::from(n.clamp(1, 3)), 1000, 1),
        };
        for zone in &c.light_zones {
            let file = |what: &str| c.lights.join(format!("{what}_{zone}"));
            self.write(&file("effect_rgb_hex"), &format!("{:02X}{:02X}{:02X}", hex[0], hex[1], hex[2]));
            self.write(&file("effect_duration"), &ms.to_string());
            self.write(&file("effect_cycles"), &cycles.to_string());
        }
        self.write(&c.lights.join("max_scale"), &scale(u32::from(lights.brightness.min(100)), 100).to_string());
        // The effect last: writing it starts the effect with the colour and timing above.
        for zone in &c.light_zones {
            self.write(&c.lights.join(format!("effect_{zone}")), &effect.to_string());
        }
    }

    /// The motor on or off (the Smart Pro's has no strength).
    pub fn motor(&self, on: bool) {
        if let Some(mut sim) = self.simulated() {
            sim.motor = on;
            return;
        }
        let gpio = PathBuf::from(format!("/sys/class/gpio/gpio{}", self.config.motor_gpio));
        if !self.path(&gpio).exists() {
            self.write(Path::new("/sys/class/gpio/export"), &self.config.motor_gpio.to_string());
            self.write(&gpio.join("direction"), "out");
        }
        self.write(&gpio.join("value"), if on { "1" } else { "0" });
    }

    /// Suspends to RAM: returns once the power button wakes it.
    pub fn suspend(&self) -> std::io::Result<()> {
        if let Some(mut sim) = self.simulated() {
            sim.suspended += 1;
            return Ok(());
        }
        std::fs::write(self.path(Path::new("/sys/power/state")), "mem")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> (PathBuf, Hardware) {
        let root = std::env::temp_dir().join(format!("solui-handheld-{}-{:?}", std::process::id(), std::thread::current().id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["sys/class/power_supply/axp2202-battery", "sys/class/power_supply/axp2202-usb", "sys/class/led_anim",
            "sys/class/gpio", "sys/class/speaker", "sys/power", "sys/class/backlight/bl"]
        {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let hw = Hardware::at(&root, Config::default());
        (root, hw)
    }

    #[test]
    fn the_battery_and_its_charging() {
        let (root, hw) = tree();
        let bat = root.join("sys/class/power_supply/axp2202-battery");
        assert_eq!(hw.battery(), None, "no supply, no battery");
        std::fs::write(bat.join("capacity"), "84\n").unwrap();
        assert_eq!(hw.battery(), Some(Battery { percent: 84, charging: false }));
        // No status file: a charger with time left to full, as NextUI reads it.
        std::fs::write(root.join("sys/class/power_supply/axp2202-usb/online"), "1\n").unwrap();
        std::fs::write(bat.join("time_to_full_now"), "3600\n").unwrap();
        assert!(hw.battery().unwrap().charging);
        std::fs::write(bat.join("time_to_full_now"), "0\n").unwrap();
        assert!(!hw.battery().unwrap().charging, "plugged in and full");
        std::fs::write(bat.join("status"), "Charging\n").unwrap();
        assert!(hw.battery().unwrap().charging, "the status, where the supply tells it");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn lights_motor_and_mute_write_the_stock_files() {
        let (root, mut hw) = tree();
        hw.set_lights(Lights { rgb: [0xff, 0x7a, 0x45], brightness: 50, effect: Effect::Breath(2000) });
        let led = |f: &str| std::fs::read_to_string(root.join("sys/class/led_anim").join(f)).unwrap();
        // Each colour and the brightness on led_anim's 0–60 scale.
        assert_eq!(led("effect_rgb_hex_lr"), "3C1D10");
        assert_eq!(led("effect_rgb_hex_m"), "3C1D10");
        assert_eq!((led("effect_lr"), led("effect_duration_lr"), led("effect_cycles_lr")), ("2".into(), "2000".into(), "-1".into()));
        assert_eq!(led("max_scale"), "30");
        hw.config.light_scale = 255;
        hw.set_lights(Lights { rgb: [0xff, 0x7a, 0x45], brightness: 100, effect: Effect::Blink(3) });
        assert_eq!((led("effect_rgb_hex_lr"), led("effect_m"), led("effect_cycles_m")), ("FF7A45".into(), "7".into(), "1".into()));
        // The motor's GPIO exported and set out the first time (the fake export makes no directory).
        hw.motor(true);
        assert_eq!(std::fs::read_to_string(root.join("sys/class/gpio/export")).unwrap(), "227");
        std::fs::create_dir_all(root.join("sys/class/gpio/gpio227")).unwrap();
        hw.motor(false);
        assert_eq!(std::fs::read_to_string(root.join("sys/class/gpio/gpio227/value")).unwrap(), "0");
        // Silent: the speaker amplifier off too (no sound card here, which is said and left).
        hw.set_volume(0);
        assert_eq!(std::fs::read_to_string(root.join("sys/class/speaker/mute")).unwrap(), "1");
        hw.set_volume(8);
        assert_eq!(std::fs::read_to_string(root.join("sys/class/speaker/mute")).unwrap(), "0");
        hw.config.backlight = Backlight::Sysfs("/sys/class/backlight/bl/brightness".into());
        hw.set_brightness(10);
        assert_eq!(std::fs::read_to_string(root.join("sys/class/backlight/bl/brightness")).unwrap(), "255");
        hw.screen(false, 10);
        assert_eq!(std::fs::read_to_string(root.join("sys/class/backlight/bl/brightness")).unwrap(), "0");
        hw.suspend().unwrap();
        assert_eq!(std::fs::read_to_string(root.join("sys/power/state")).unwrap(), "mem");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_board_file_overrides_the_defaults() {
        let (root, _) = tree();
        let file = root.join("sol-handheld");
        std::fs::write(
            &file,
            "# checked on a unit\npad = TRIMUI Player1\npad.swap-xy = 0\nlights.scale = 255\nlights.zones = l r\n\
             backlight = sysfs:/sys/class/backlight/bl/brightness\nsound.volume = Master\nsound.mute = DAC volume 200\n",
        )
        .unwrap();
        let c = Config::read(&file);
        assert_eq!((c.pad.as_str(), c.pad_swap_ab, c.pad_swap_xy), ("trimui player1", true, false));
        assert_eq!((c.light_scale, c.light_zones.clone()), (255, vec!["l".to_owned(), "r".to_owned()]));
        assert_eq!(c.backlight, Backlight::Sysfs("/sys/class/backlight/bl/brightness".into()));
        assert_eq!((c.volume.as_str(), c.volume_reversed, c.mute.clone()), ("Master", false, Some(("DAC volume".into(), 200))));
        assert_eq!(c.backlight_levels, Config::default().backlight_levels, "kept");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_simulated_handheld_keeps_what_is_set() {
        let hw = Hardware::sim();
        hw.set_brightness(3);
        hw.set_volume(25);
        hw.motor(true);
        hw.suspend().unwrap();
        let sim = hw.simulated().unwrap();
        assert_eq!((sim.brightness, sim.volume, sim.motor, sim.suspended), (3, VOLUME_LEVELS, true, 1));
    }
}
