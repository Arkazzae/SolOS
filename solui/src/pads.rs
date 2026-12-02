//! Pairing a Bluetooth pad, through sold (sold/src/pad.rs): `sold pad pair`
//! runs while a pairing screen is open and says a line for each stage, which
//! comes back to the frame loop (App::passed) as Heard. Leaving the screen
//! stops it; BlueZ ends its search with it.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};

/// What `sold pad pair` said.
#[derive(Debug, PartialEq)]
pub enum Heard {
    /// Looking for a pad in pairing mode.
    Searching,
    /// A pad answered: its name.
    Found(String),
    /// Paired and trusted: its address. The pad connects by itself.
    Paired(String),
    /// Pairing it failed; sold looks again.
    Failed(String),
    /// sold stopped, or never started.
    Ended,
}

/// One line of sold's, as Heard; None for one it does not say.
pub fn heard(line: &str) -> Option<Heard> {
    let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
    Some(match word {
        "searching" => Heard::Searching,
        "found" => Heard::Found(rest.to_owned()),
        "paired" => Heard::Paired(rest.to_owned()),
        "failed" => Heard::Failed(rest.to_owned()),
        _ => return None,
    })
}

/// `sold pad pair` while it runs.
pub struct Pairing {
    child: Option<Child>,
    from: Receiver<Heard>,
}

impl Pairing {
    pub fn start(sold: &Path) -> Pairing {
        let (to, from) = channel();
        let child = Command::new(sold).args(["pad", "pair"]).stdout(Stdio::piped()).spawn();
        let child = match child {
            Ok(mut child) => {
                let out = child.stdout.take();
                std::thread::spawn(move || {
                    for line in out.into_iter().flat_map(|o| BufReader::new(o).lines().map_while(Result::ok)) {
                        if let Some(news) = heard(&line)
                            && to.send(news).is_err()
                        {
                            return;
                        }
                    }
                    let _ = to.send(Heard::Ended);
                });
                Some(child)
            }
            Err(e) => {
                eprintln!("solui: sold pad pair: {e}");
                let _ = to.send(Heard::Ended);
                None
            }
        };
        Pairing { child, from }
    }

    /// What it said since last asked.
    pub fn news(&self) -> Vec<Heard> {
        self.from.try_iter().collect()
    }
}

impl Drop for Pairing {
    /// Stopped: killed, and waited for off the frame loop.
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            std::thread::spawn(move || child.wait());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines() {
        assert_eq!(heard("searching"), Some(Heard::Searching));
        assert_eq!(heard("found Xbox Wireless Controller"), Some(Heard::Found("Xbox Wireless Controller".into())));
        assert_eq!(heard("paired 44:16:22:6B:3A:0E"), Some(Heard::Paired("44:16:22:6B:3A:0E".into())));
        assert_eq!(heard("failed org.bluez.Error.AuthenticationFailed"), Some(Heard::Failed("org.bluez.Error.AuthenticationFailed".into())));
        assert_eq!(heard("pairing"), None);
    }
}
