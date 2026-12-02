//! What a press takes to rebuild the screen, by its parts, on the daily
//! state: each walk of presses runs N times (200 unless given). On the Pi:
//! cross-built as tools/pi-build.sh builds solui, with --example presses.
//!
//!   cargo run --release --example presses [N]

use std::path::Path;
use std::time::Duration;

use solui::input::Action::{self, *};
use solui::model::State;
use solui::screens::App;

fn main() {
    let n: usize = std::env::args().nth(1).and_then(|n| n.parse().ok()).unwrap_or(200);
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let walks: [(&str, &[Action]); 4] = [
        ("Start, games", &[Right, Left]),
        ("Start, rows", &[Up, Down]),
        ("tabs", &[NextTab, PrevTab]),
        ("Settings", &[NextTab, NextTab, Down, Down, Up, Up, PrevTab, PrevTab]),
    ];
    for (name, walk) in walks {
        let mut app = App::new(&assets, State::daily());
        app.timers = false;
        let (mut sum, mut worst, mut count) = ([Duration::ZERO; 4], Duration::ZERO, 0);
        for _ in 0..n {
            for &a in walk {
                if app.input(a) {
                    worst = worst.max(app.rebuilt.iter().sum());
                    for (s, d) in sum.iter_mut().zip(app.rebuilt) {
                        *s += d;
                    }
                    count += 1;
                }
            }
        }
        let [store, build, layout, rest] = sum.map(|d| d.as_secs_f64() * 1e3 / count as f64);
        let worst = worst.as_secs_f64() * 1e3;
        println!(
            "{name:<13} {count:>5} presses: build {build:.2} ms, layout {layout:.2}, rest {rest:.2}, store {store:.2}; worst {worst:.2}"
        );
    }
}
