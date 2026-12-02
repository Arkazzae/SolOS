//! Sol OS's frontend: the renderer (batch, text, images, motion), the UI as
//! the mockup builds it (ui, screens), what it shows (model, fixture, the
//! card's games, the Wi-Fi), the settings on the card (store), the people
//! who share the console (users: profiles, docs/ui.md), the buttons
//! (input), the display (kms, gl), and the machine (device; a handheld's own hardware, handheld and
//! mixer). The solui binary drives it on the console's
//! display, on KMS; solui/sim in a window on a PC; the game host (host/)
//! takes the display and the buttons from it while a game runs.

pub mod batch;
pub mod device;
pub mod display;
pub mod fixture;
pub mod games;
pub mod gl;
pub mod handheld;
pub mod handheld_run;
pub mod images;
pub mod input;
#[cfg(feature = "kms")]
pub mod kms;
pub mod lang;
pub mod mixer;
pub mod model;
pub mod motion;
pub mod net;
pub mod overclock;
pub mod pads;
pub mod scene;
pub mod screens;
pub mod store;
pub mod text;
pub mod ui;
pub mod users;
