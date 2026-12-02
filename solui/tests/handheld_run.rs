//! The host and frontend take turns owning the same settings and hardware.

use std::fs;
use std::path::{Path, PathBuf};

use solui::device::Device;
use solui::handheld::{Effect, Hardware, Lights};
use solui::handheld_run::Session;
use solui::input::Action::*;
use solui::model::{OSD_SHOWN, Screen, State};
use solui::screens::App;

struct Data(PathBuf);
impl Data {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("solui-handheld-{name}-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Data {
    fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
}

#[test]
fn settings_follow_the_display_owner_in_both_directions() {
    let data = Data::new("owners");
    fs::write(data.0.join("settings"), "video.edges=90\nsound.volume=40\nvideo.brightness=60\n").unwrap();
    let device = Device::of_board("tsp", true);
    solui::ui::set_view(device.view());
    let mut app = App::new(Path::new("/nonexistent"), State::daily());
    app.use_device(&device);
    app.keep_settings(&data.0);
    let mut host = Session::open(&device, &data.0, "nes").unwrap();
    assert_eq!(host.state.cal, 100.0, "TV calibration cannot shrink the handheld");
    host.input(VolumeUp);
    host.input(BrightnessUp);
    assert_eq!(host.hardware().simulated().unwrap().volume, 9);
    assert_eq!(host.hardware().simulated().unwrap().brightness, 7);
    app.reload_handheld();
    app.input(VolumeUp);
    app.input(BrightnessUp);
    assert_eq!(app.state.setting("sound.volume"), Some(10), "increment from the game's value");
    assert_eq!(app.state.setting("video.brightness"), Some(7));
    host.reload();
    assert_eq!(host.hardware().simulated().unwrap().volume, 10);
    assert_eq!(host.hardware().simulated().unwrap().brightness, 8);
    let text = fs::read_to_string(data.0.join("settings")).unwrap();
    assert!(text.lines().any(|l| l == "sound.volume=50"));
    assert!(text.lines().any(|l| l == "video.brightness=80"));
    assert!(!text.contains("video.edges="));
}

#[test]
fn game_notifications_wait_for_the_keys_and_sleep_stops_the_motor() {
    let data = Data::new("hardware");
    let mut host = Session::with_hardware(Hardware::sim(), &data.0, "psp");
    host.hardware().simulated().unwrap().battery.percent = 14;
    host.input(VolumeDown);
    host.tick(30.0);
    assert!(host.state.toast.is_some(), "battery warning while a game owns the display");
    assert_eq!(host.hardware().simulated().unwrap().lights.effect, Effect::Breath(2000));
    host.input(BrightnessDown);
    host.tick(0.5);
    assert_eq!(host.state.toast_clock, 0.0, "the warning waits for brightness OSD");
    host.tick(OSD_SHOWN);
    assert!(host.state.osd.is_none());
    host.tick(0.5);
    assert_eq!(host.state.toast_clock, 0.5);

    host.rumble(Some(2), [true, false, false, false], true);
    assert!(!host.hardware().simulated().unwrap().motor, "Player 1's pad is external");
    host.rumble(Some(2), [false, false, true, false], true);
    assert!(host.hardware().simulated().unwrap().motor);
    host.rumble(Some(2), [true; 4], false);
    assert!(!host.hardware().simulated().unwrap().motor);
    host.rumble(Some(2), [true; 4], true);
    host.sleep();
    assert_eq!(host.state.screen, Screen::Asleep);
    assert!(!host.input(VolumeUp));
    assert!(!host.suspend(), "simulated suspend waits for a simulated wake button");
    {
        let hw = host.hardware().simulated().unwrap();
        assert_eq!(hw.suspended, 1);
        assert!(!hw.motor && !hw.screen_on);
        assert_eq!(hw.lights, Lights::OFF);
    }
    host.wake();
    let hw = host.hardware().simulated().unwrap();
    assert!(hw.screen_on);
    assert_eq!((hw.brightness, hw.volume), (5, 7));
    assert_eq!(hw.lights.effect, Effect::Breath(2000));
}
