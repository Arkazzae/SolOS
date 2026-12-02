//! The handheld's own (docs/ui.md): its volume and brightness keys and the bar that shows them for a
//! moment, its power button (pressed: sleep, or wake; held: the system menu), its battery's warnings,
//! and what its stick lights show. The hardware itself is handheld::Hardware, which App drives from
//! the state (App::hardware).

use crate::batch::Rgba;
use crate::handheld::{BRIGHTNESS_LEVELS, Battery, EMPTY, Effect, Lights, VOLUME_LEVELS};
use crate::input::Action;
use crate::model::{Art, OSD_SHOWN, Osd, Power, Screen, State, TOAST_CLOSING, TOAST_SHOWN, Tone, tr, trf};
use crate::ui::*;

/// Shared by the frontend and the game's overlay. A notification's display time waits for OSD.
pub fn messages(s: &mut State, secs: f32) -> bool {
    let mut changed = false;
    if s.toast.is_some() && s.osd.is_none() {
        let before = s.toast_clock;
        s.toast_clock += secs;
        changed |= before < TOAST_SHOWN && s.toast_clock >= TOAST_SHOWN;
        if s.toast_clock >= TOAST_SHOWN + TOAST_CLOSING {
            s.next_toast();
            changed = true;
        }
    }
    if let Some((what, left)) = s.osd {
        let now = left - secs;
        s.osd = (now > 0.0).then_some((what, now));
        changed |= s.osd.is_none() || (left > TOAST_CLOSING && now <= TOAST_CLOSING);
    }
    changed
}

/// The volume setting of the output that plays now: the headphones' while they are in the jack,
/// else the speakers' (NextUI keeps the two apart the same way).
pub fn volume_id(s: &State) -> &'static str {
    if s.jack { "sound.headphones" } else { "sound.volume" }
}

/// The volume that plays now, 0 to VOLUME_LEVELS.
pub fn volume(s: &State) -> u8 {
    s.setting(volume_id(s)).unwrap_or(8) as u8
}

/// The handheld's keys, before the screen's: Some(changed) when it was one of them.
pub fn keys(s: &mut State, a: Action) -> Option<bool> {
    let step = |s: &mut State, id: &str, d: isize, top: u8, osd: Osd| {
        let now = s.setting(id).unwrap_or(0) as isize;
        let max = isize::from(top);
        s.set_setting(id, (now + d).clamp(0, max) as usize);
        s.osd = Some((osd, OSD_SHOWN));
    };
    match a {
        // The screen is dark asleep: the keys wait for it.
        Action::VolumeUp | Action::VolumeDown | Action::BrightnessUp | Action::BrightnessDown if s.screen == Screen::Asleep => {
            return Some(false);
        }
        Action::VolumeUp => step(s, volume_id(s), 1, VOLUME_LEVELS, Osd::Volume),
        Action::VolumeDown => step(s, volume_id(s), -1, VOLUME_LEVELS, Osd::Volume),
        // Headphones in or out: their own volume, or the speakers', shown as it changes over (not
        // at the start, when it is only how they are; nor asleep, with the screen dark).
        Action::JackIn | Action::JackOut => {
            let jack = a == Action::JackIn;
            if jack == s.jack {
                return Some(false);
            }
            s.jack = jack;
            if s.screen != Screen::Asleep {
                s.osd = Some((Osd::Volume, OSD_SHOWN));
            }
        }
        Action::BrightnessUp => step(s, "video.brightness", 1, BRIGHTNESS_LEVELS - 1, Osd::Brightness),
        Action::BrightnessDown => step(s, "video.brightness", -1, BRIGHTNESS_LEVELS - 1, Osd::Brightness),
        Action::Power | Action::PowerHold if s.screen == Screen::Asleep => {
            crate::screens::wake(s);
            return Some(true);
        }
        Action::Power if sleeps_now(s) => {
            crate::screens::sleep_now(s);
            return Some(true);
        }
        // The card is with a computer: it is ejected there first, as the TV's Xbox button is told on the
        // cable's screens (setup.rs). The system menu's sleep, restart and power off would leave the
        // screen, which takes /games back while the computer may still be writing.
        Action::PowerHold if matches!(s.screen, Screen::GamesUsb | Screen::GamesUsbWait) => {
            s.toast(Art::Icon("drive"), tr("Najpierw wysuń dysk"), tr("W komputerze: Wysuń SOL"), Tone::Accent);
            return Some(true);
        }
        // Held: the system menu, with sleep, restart and power off.
        Action::PowerHold if !matches!(s.screen, Screen::Boot | Screen::PowerOff | Screen::Off | Screen::GamesSdOff) => {
            (s.modal, s.sys_menu) = (None, Some(0));
            return Some(true);
        }
        Action::Power | Action::PowerHold => return Some(false),
        // The Menu button held is no sleep here: the power button is.
        Action::GuideHold => return Some(false),
        _ => return None,
    }
    s.dimmed = false;
    Some(true)
}

/// Whether the power button sleeps the console from this screen: not while it starts, powers off or
/// the card is out to a computer.
fn sleeps_now(s: &State) -> bool {
    !matches!(
        s.screen,
        Screen::Boot | Screen::PowerOff | Screen::Off | Screen::GamesSdOff | Screen::GamesUsb | Screen::GamesUsbWait
    )
}

/// The volume or brightness just set, as a notification is: a capsule growing out of the status
/// pill at the top right, its icon, what it is with its value, and a bar; for OSD_SHOWN seconds,
/// closing as a notification does. A notification waits under it meanwhile.
pub fn osd(t: &mut Tree, s: &State) {
    let Some((what, left)) = s.osd else { return };
    let (level, of, icon, name, value) = match what {
        Osd::Volume => {
            let v = volume(s);
            let icon = match v {
                0 => "speakerOff",
                _ if s.jack => "headphones",
                1..=8 => "speakerLow",
                _ => "speaker",
            };
            let value = if v == 0 { tr("Wyciszone").to_owned() } else { format!("{} %", u32::from(v) * 5) };
            (v, VOLUME_LEVELS, icon, tr(if s.jack { "Słuchawki" } else { "Głośność" }), value)
        }
        Osd::Brightness => {
            let v = s.setting("video.brightness").unwrap_or(0) as u8 + 1;
            (v, BRIGHTNESS_LEVELS, "sun", tr("Jasność"), format!("{} %", u32::from(v) * 10))
        }
    };
    let open = left > TOAST_CLOSING;
    t.el("toasts", css().abs().right(SAFE_X).top(SAFE_Y).z(3), |t| {
        let capsule = css().flex().center().gap(S4).w(480.0).min_h(96.0).pad4(S4, S6, S4, S4).r(48.0);
        let capsule = capsule.bg(Rgba::hex(0x1d1d21)).motion(Motion::Reveal("osd".into(), open));
        t.el(if open { "toast osd in" } else { "toast osd" }, capsule, |t| {
            t.icon("", css().ml(S3).color(TEXT), icon, I_L);
            t.el("", css().col().grow(1.0).gap(S2), |t| {
                t.el("", css().flex().justify(JustifyContent::SPACE_BETWEEN).fs(T_S).fw(600.0).lh(1.2), |t| {
                    t.text("", css(), name);
                    t.text("", css().color(TEXT_2).tnum(), &value);
                });
                let share = f32::from(level) / f32::from(of);
                t.el("osd-bar", css().h(8.0).r(4.0).bg(LINE).clip(), |t| {
                    t.leaf("osd-fill", css().h(8.0).w(share * 330.0).r(4.0).bg(TEXT));
                });
            });
        });
    });
}

/// The battery as read now: low at 15 and 5 %, said once each as it drops there, and the charger's
/// coming said too. Empty (EMPTY), the handheld powers off: empty_off.
pub fn battery(s: &mut State, now: Battery) {
    let was = s.cell.replace(now);
    let Some(was) = was else { return };
    if now.charging && !was.charging {
        s.toast(Art::Icon("bolt"), tr("Ładowanie"), &format!("{} %", now.percent), Tone::Plain);
    } else if !now.charging {
        let dropped = |to: u8| now.percent <= to && was.percent > to;
        if dropped(5) {
            let left = trf(
                "Zostało {0} %. Podłącz ładowarkę: przy {1} % konsola zapisze grę i się wyłączy.",
                &[&now.percent.to_string(), &EMPTY.to_string()],
            );
            s.toast(Art::Icon("bat0"), tr("Bateria prawie pusta"), &left, Tone::Accent);
        } else if dropped(15) {
            let left = trf("Zostało {0} %. Podłącz ładowarkę.", &[&now.percent.to_string()]);
            s.toast(Art::Icon("bat0"), tr("Słaba bateria"), &left, Tone::Accent);
        }
    }
}

/// An empty battery with no charger (Battery::empty): the handheld powers off as Wyłącz całkowicie
/// does, synced first, before the battery cuts it. The frontend runs only while no game does, or
/// over a game's menu, which its host opened with Quick Resume already on the card; a game running
/// is left by its host (handheld_run::Session::empty). Not asleep: woken, the battery is read
/// first. True when it starts to.
pub fn empty_off(s: &mut State) -> bool {
    let off = matches!(s.screen, Screen::PowerOff | Screen::Off | Screen::GamesSdOff | Screen::Asleep);
    if !s.handheld || off || !s.cell.is_some_and(Battery::empty) {
        return false;
    }
    // Its screen says it all: no window, menu or notification over it.
    (s.modal, s.sys_menu, s.toast) = (None, None, None);
    s.toasts.clear();
    crate::screens::go(s, Screen::PowerOff);
    s.power = s.console.then_some(Power::Off);
    true
}

/// The colour a wave (Tree::wave) was mixed from: screens mix the console's colour into the dark
/// ground at 46 % (0x071a1e), which this undoes.
pub fn hue_of_wave(wave: Rgba) -> [u8; 3] {
    let ground = Rgba::hex(0x071a1e);
    let un = |w: f32, g: f32| ((w - g * 0.54) / 0.46).clamp(0.0, 1.0);
    [un(wave.0, ground.0), un(wave.1, ground.1), un(wave.2, ground.2)].map(|v| (v * 255.0).round() as u8)
}

/// What the stick lights show: as Settings › Światło say, in the colour of the console in view
/// (hue), pulsing orange on a low battery (unless switched off), dark asleep or with the screen.
pub fn lights(s: &State, hue: [u8; 3]) -> Lights {
    const SOL: [u8; 3] = [0xff, 0x7a, 0x45];
    let brightness = [25, 50, 75, 100][s.setting("lights.brightness").unwrap_or(1).min(3)];
    let low = s.cell.is_some_and(|b| b.percent <= 15 && !b.charging) && s.setting("lights.battery") != Some(0);
    if s.screen == Screen::Asleep || s.screen == Screen::Off {
        return Lights::OFF;
    }
    if low {
        return Lights { rgb: SOL, brightness: brightness.max(50), effect: Effect::Breath(2000) };
    }
    let rgb = match s.setting("lights.color").unwrap_or(0) {
        0 => hue,
        1 => SOL,
        2 => [0xff; 3],
        _ => return Lights::OFF,
    };
    Lights { rgb, brightness, effect: Effect::Steady }
}

/// The brightness the screen has now, 1 to BRIGHTNESS_LEVELS: as set, or the least while dimmed.
pub fn brightness(s: &State) -> u8 {
    if s.dimmed { 1 } else { s.setting("video.brightness").unwrap_or(5) as u8 + 1 }
}

/// Seconds without a press in the menus before the screen dims (Przygaszaj ekran), if it does.
pub fn dim_after(s: &State) -> Option<f32> {
    match s.setting("screen.dim")? {
        0 => Some(30.0),
        1 => Some(60.0),
        2 => Some(300.0),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handheld() -> State {
        let mut s = State::daily();
        s.use_handheld();
        s
    }

    #[test]
    fn the_keys_step_the_volume_and_brightness_and_show_them() {
        let mut s = handheld();
        assert_eq!(s.setting("sound.volume"), Some(8));
        assert_eq!(keys(&mut s, Action::VolumeUp), Some(true));
        assert_eq!((s.setting("sound.volume"), s.osd.map(|o| o.0)), (Some(9), Some(Osd::Volume)));
        for _ in 0..30 {
            keys(&mut s, Action::VolumeDown);
        }
        assert_eq!(s.setting("sound.volume"), Some(0), "not below silent");
        for _ in 0..30 {
            keys(&mut s, Action::BrightnessUp);
        }
        assert_eq!((brightness(&s), s.osd.map(|o| o.0)), (BRIGHTNESS_LEVELS, Some(Osd::Brightness)));
        assert_eq!(keys(&mut s, Action::Accept), None, "not the handheld's own");
    }

    /// Headphones in: the keys step their own volume and the bar says it is theirs; out, the
    /// speakers' again, as they were.
    #[test]
    fn headphones_have_their_own_volume() {
        let mut s = handheld();
        assert_eq!((volume_id(&s), volume(&s)), ("sound.volume", 8));
        assert_eq!(keys(&mut s, Action::JackOut), Some(false), "already out: nothing to say");
        assert_eq!(keys(&mut s, Action::JackIn), Some(true));
        assert_eq!((s.jack, volume(&s), s.osd.map(|o| o.0)), (true, 6, Some(Osd::Volume)));
        keys(&mut s, Action::VolumeUp);
        keys(&mut s, Action::VolumeUp);
        assert_eq!((s.setting("sound.headphones"), s.setting("sound.volume")), (Some(8), Some(8)));
        keys(&mut s, Action::VolumeDown);
        assert_eq!(volume(&s), 7);
        keys(&mut s, Action::JackOut);
        assert_eq!((s.jack, volume(&s)), (false, 8), "the speakers' as they were");
    }

    #[test]
    fn the_power_button_sleeps_wakes_and_holds_for_the_menu() {
        let mut s = handheld();
        keys(&mut s, Action::Power);
        assert_eq!(s.screen, Screen::Asleep);
        keys(&mut s, Action::VolumeUp);
        assert_eq!(s.setting("sound.volume"), Some(8), "asleep, the keys wait");
        keys(&mut s, Action::Power);
        assert_eq!(s.screen, Screen::Home);
        keys(&mut s, Action::PowerHold);
        assert_eq!(s.sys_menu, Some(0));
        assert_eq!(keys(&mut s, Action::GuideHold), Some(false), "the Menu button held is no sleep");
    }

    /// Held while the card is with a computer (the cable's screens), the power button opens no menu
    /// whose sleep, restart or power off would take the card from it: it says to eject the disk first.
    #[test]
    fn the_power_button_held_while_a_computer_has_the_card_says_to_eject_it_first() {
        for screen in [Screen::GamesUsb, Screen::GamesUsbWait] {
            let mut s = handheld();
            s.screen = screen;
            assert_eq!(keys(&mut s, Action::PowerHold), Some(true));
            assert_eq!((s.sys_menu, s.screen, s.toast.is_some()), (None, screen, true));
            assert_eq!(keys(&mut s, Action::Power), Some(false), "pressed it does nothing, as before");
            assert_eq!(s.screen, screen);
        }
        let mut s = handheld();
        s.screen = Screen::GamesSd;
        assert_eq!(keys(&mut s, Action::PowerHold), Some(true));
        assert_eq!((s.sys_menu, s.toast.is_some()), (Some(0), false), "elsewhere the menu opens");
    }

    #[test]
    fn a_falling_battery_says_so_once() {
        let mut s = handheld();
        battery(&mut s, Battery { percent: 40, charging: false });
        battery(&mut s, Battery { percent: 15, charging: false });
        battery(&mut s, Battery { percent: 14, charging: false });
        battery(&mut s, Battery { percent: 5, charging: false });
        battery(&mut s, Battery { percent: 6, charging: true });
        let said: Vec<String> = std::iter::once(s.toast.as_ref().map(|t| t.title.clone()))
            .chain(s.toasts.iter().map(|t| Some(t.title.clone())))
            .flatten()
            .collect();
        assert_eq!(said, ["Słaba bateria", "Bateria prawie pusta", "Ładowanie"]);
    }

    #[test]
    fn the_lights_follow_the_console_in_view() {
        let mut s = handheld();
        let nes = crate::model::system_by_id("nes").hue;
        let wave = Rgba::hex(0x071a1e).mix(Rgba::hex(nes), 0.46);
        let rgb = hue_of_wave(wave);
        let want = [(nes >> 16) as u8, (nes >> 8) as u8, nes as u8];
        assert!(rgb.iter().zip(want).all(|(&a, b)| a.abs_diff(b) <= 1), "{rgb:?} {want:?}");
        assert_eq!(lights(&s, rgb), Lights { rgb, brightness: 50, effect: Effect::Steady });
        s.cell = Some(Battery { percent: 9, charging: false });
        assert_eq!(lights(&s, rgb).effect, Effect::Breath(2000), "a low battery pulses orange");
        s.set_setting("lights.battery", 0);
        s.set_setting("lights.color", 3);
        assert_eq!(lights(&s, rgb), Lights::OFF);
        s.screen = Screen::Asleep;
        assert_eq!(lights(&s, rgb), Lights::OFF);
    }
}
