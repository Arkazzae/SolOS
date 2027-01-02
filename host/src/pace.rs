//! How fast the game runs (Przyspieszenie in the game's menu) and what Licznik wydajności shows of
//! it. A refresh runs as many of the core's frames as the speed asks: one at the game's own speed
//! (none on a 50 Hz console's sixth refresh), up to two or four times as many fast, or as many as
//! fit with no limit. All frames contribute audio at normal speed. Fast, a frame runs only while it still ends
//! before the refresh has to be drawn, so the display keeps every refresh and a core too slow for
//! more runs as it did.

use std::time::{Duration, Instant};

/// A refresh of the display, at 60 Hz.
pub const REFRESH: Duration = Duration::from_micros(16_667);
/// Left free before a refresh's deadline, for the scheduler and the display's driver.
const MARGIN: Duration = Duration::from_millis(2);
/// The most frames a refresh runs with no limit: a light core on the Pi 5 makes hundreds a second,
/// and the pads are read once a refresh.
const MOST: u32 = 16;

/// The game's speed: its console's, or faster.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Speed {
    Normal,
    Times(u32),
    Unlimited,
}

impl Speed {
    /// As SOLHOST_SPEED and the menu's speed line name it: 1, 2, 4 or max.
    pub fn named(word: &str) -> Speed {
        match word {
            "2" => Speed::Times(2),
            "4" => Speed::Times(4),
            "max" => Speed::Unlimited,
            _ => Speed::Normal,
        }
    }

    pub fn fast(self) -> bool {
        self != Speed::Normal
    }

    /// As SOLHOST_SPEED and the menu name it.
    pub fn word(self) -> &'static str {
        match self {
            Speed::Normal => "1",
            Speed::Times(2) => "2",
            Speed::Times(_) => "4",
            Speed::Unlimited => "max",
        }
    }

    /// The badge over the game while it runs fast, as solui's menu names the speed (model::SPEEDS).
    pub fn label(self) -> &'static str {
        solui::model::SPEEDS.iter().find(|&&(word, _)| word == self.word()).map_or("", |&(_, badge)| badge)
    }

    fn times(self) -> u32 {
        match self {
            Speed::Normal => 1,
            Speed::Times(n) => n.clamp(1, MOST),
            Speed::Unlimited => MOST,
        }
    }
}

/// At normal speed the PAL option affects only machines running at about 50 Hz.
pub fn playback_rate(native: f64, pal_60: bool, one_per_refresh: bool) -> f64 {
    if one_per_refresh || (pal_60 && native.round() == 50.0) { 60.0 } else { native }
}

/// Which refreshes run frames, and how many: a console at `hz` frames a second on a 60 Hz display.
pub struct Pace {
    milli_hz: u32,
    phase: u32,
}

impl Pace {
    /// Its first refresh runs a frame.
    pub fn new(hz: impl Into<f64>) -> Pace {
        // WonderSwan's 12,000/159 Hz can require two complete frames
        // per refresh. Keep the fractional part without accumulating
        // floating point error, including on long sessions.
        let milli_hz = (hz.into() * 1000.0).round().clamp(1000.0, 120_000.0) as u32;
        Pace { milli_hz, phase: 60_000u32.saturating_sub(milli_hz) }
    }

    /// The frames due this refresh at `speed`. Those a refresh had no time for are not owed.
    pub fn due(&mut self, speed: Speed) -> u32 {
        self.phase += self.milli_hz * speed.times();
        let n = self.phase / 60_000;
        self.phase %= 60_000;
        n.min(MOST)
    }
}

/// When a fast refresh's frames have to be done: a refresh after the last one went to the screen
/// (`shown`, as the display let go of its flip), less what its picture took after the core
/// (`after`: sound and the frame turned into RGB565) and a margin.
pub fn deadline(shown: Instant, after: Duration) -> Instant {
    shown + REFRESH.saturating_sub(after + MARGIN)
}

/// Whether one more frame, as long as the last (`one`), still ends by `deadline`.
pub fn fits(now: Instant, one: Duration, deadline: Instant) -> bool {
    now + one <= deadline
}

/// What Licznik wydajności shows, over the last second: the refreshes shown a second, the game's
/// speed against its console's in percent, and the core's time a frame in milliseconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reading {
    pub fps: f64,
    pub speed: f64,
    pub core_ms: f64,
}

impl Reading {
    /// As the counter writes it: 60 fps · 100 % · 6,1 ms (solui's model::fmt).
    pub fn line(&self) -> String {
        let ms = solui::model::fmt(self.core_ms as f32);
        format!("{:.0} fps · {:.0} % · {ms} ms", self.fps, self.speed)
    }
}

/// Counts what Reading shows, and reads it once a second.
pub struct Meter {
    hz: f64,
    since: Instant,
    shown: u32,
    ran: u32,
    core: Duration,
    pub reading: Option<Reading>,
}

impl Meter {
    /// For a console of `hz` frames a second: its own, not the 60 a PAL game may be made to run at.
    pub fn new(hz: f64) -> Meter {
        Meter { hz: hz.max(1.0), since: Instant::now(), shown: 0, ran: 0, core: Duration::ZERO, reading: None }
    }

    /// A refresh shown, with the core's frames it ran and their time; true when the reading changed.
    pub fn count(&mut self, ran: u32, core: Duration) -> bool {
        self.count_at(Instant::now(), ran, core)
    }

    fn count_at(&mut self, now: Instant, ran: u32, core: Duration) -> bool {
        self.shown += 1;
        self.ran += ran;
        self.core += core;
        let secs = now.duration_since(self.since).as_secs_f64();
        if secs < 1.0 {
            return false;
        }
        let core_ms = if self.ran == 0 { 0.0 } else { self.core.as_secs_f64() * 1e3 / f64::from(self.ran) };
        let speed = f64::from(self.ran) / secs / self.hz * 100.0;
        self.reading = Some(Reading { fps: f64::from(self.shown) / secs, speed, core_ms });
        (self.since, self.shown, self.ran, self.core) = (now, 0, 0, Duration::ZERO);
        true
    }

    /// After the game stood (its menu, asleep): counting from now, the last reading kept.
    pub fn restart(&mut self) {
        (self.since, self.shown, self.ran, self.core) = (Instant::now(), 0, 0, Duration::ZERO);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refreshes(pace: &mut Pace, speed: Speed, n: usize) -> Vec<u32> {
        (0..n).map(|_| pace.due(speed)).collect()
    }

    #[test]
    fn at_its_own_speed_a_60_hz_console_runs_a_frame_each_refresh_and_a_50_hz_one_five_in_six() {
        assert_eq!(refreshes(&mut Pace::new(60), Speed::Normal, 6), [1; 6]);
        assert_eq!(refreshes(&mut Pace::new(50), Speed::Normal, 6), [1, 0, 1, 1, 1, 1]);
    }

    #[test]
    fn only_a_fixed_length_probe_can_override_the_wonderswan_refresh_rate() {
        let rate = 12_000.0 / 159.0;
        assert_eq!(playback_rate(rate, true, false), rate);
        assert_eq!(playback_rate(rate, false, true), 60.0);
        assert_eq!(playback_rate(49.7, true, false), 60.0);
        assert_eq!(playback_rate(49.7, false, false), 49.7);
        assert_eq!(playback_rate(59.18, true, false), 59.18);
    }

    #[test]
    fn wonderswan_can_run_two_frames_in_one_refresh() {
        let rate = 12_000.0 / 159.0;
        let due = refreshes(&mut Pace::new(rate), Speed::Normal, 4770);
        assert!(due.iter().all(|n| (1..=2).contains(n)));
        assert_eq!(due.iter().sum::<u32>(), 6000);
        assert_eq!(refreshes(&mut Pace::new(rate), Speed::Unlimited, 3), [MOST; 3]);
    }

    #[test]
    fn fast_it_runs_as_many_times_as_many_frames_and_with_no_limit_up_to_the_most() {
        assert_eq!(refreshes(&mut Pace::new(60), Speed::Times(2), 3), [2; 3]);
        assert_eq!(refreshes(&mut Pace::new(60), Speed::Times(4), 3), [4; 3]);
        assert_eq!(refreshes(&mut Pace::new(60), Speed::Unlimited, 2), [MOST; 2]);
        // Twice 50 a second: 100 frames in 60 refreshes.
        assert_eq!(refreshes(&mut Pace::new(50), Speed::Times(2), 60).iter().sum::<u32>(), 100);
    }

    #[test]
    fn speeds_by_name() {
        assert_eq!(Speed::named("4"), Speed::Times(4));
        assert_eq!(Speed::named("max"), Speed::Unlimited);
        assert_eq!(Speed::named(""), Speed::Normal);
        assert_eq!(Speed::named("1"), Speed::Normal);
        assert!(!Speed::Normal.fast() && Speed::Times(2).fast());
        // Every speed solui's menu has, and its badge.
        for &(word, badge) in &solui::model::SPEEDS {
            assert_eq!((Speed::named(word).word(), Speed::named(word).label()), (word, badge));
        }
    }

    #[test]
    fn a_frame_runs_fast_only_if_it_ends_before_the_refresh_is_drawn() {
        let shown = Instant::now();
        let by = deadline(shown, Duration::from_millis(3));
        // 16.7 ms less 3 ms of picture and 2 of margin.
        assert_eq!(by - shown, Duration::from_micros(11_667));
        assert!(fits(shown + Duration::from_millis(5), Duration::from_millis(6), by));
        assert!(!fits(shown + Duration::from_millis(6), Duration::from_millis(6), by));
        // A picture longer than the refresh leaves no time for more.
        assert_eq!(deadline(shown, Duration::from_millis(40)), shown);
    }

    #[test]
    fn the_meter_reads_once_a_second_against_the_consoles_own_speed() {
        let mut meter = Meter::new(50.0);
        let start = meter.since;
        // A PAL game made to run at 60: 60 frames a second, 120 % of its console.
        for i in 1..60 {
            assert!(!meter.count_at(start + REFRESH * i, 1, Duration::from_millis(5)));
        }
        assert!(meter.count_at(start + Duration::from_secs(1), 1, Duration::from_millis(5)));
        let r = meter.reading.unwrap();
        assert_eq!((r.fps.round(), r.speed.round(), r.core_ms), (60.0, 120.0, 5.0));
        assert_eq!(Reading { fps: 59.6, speed: 400.0, core_ms: 3.2 }.line(), "60 fps · 400 % · 3,2 ms");
    }
}
