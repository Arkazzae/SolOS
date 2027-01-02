//! The emulation cores the host runs, behind one interface: a frame run with
//! the pad's buttons, and its picture as RGB565 for the display. The
//! buttons go where they sit on the console's own pad, as the libretro
//! frontends put them: the Xbox pad's bottom button is the Nintendo pads'
//! bottom one (B), its right one their right one (A), and on the Super
//! Nintendo its left one Y and its top one X; on the PlayStation's pad its
//! bottom one is the cross, as the shapes sit.

use std::cell::RefCell;
use std::path::Path;

use solui::input::Action;

mod atari;
mod standard;
mod dc;
mod gamecube;
#[path = "../../cores/snes/msu_files.rs"]
mod msu_files;
mod p8;
mod ps2;
mod xbox;
mod psp;
mod saturn;
mod snes_gun;

pub trait Core {
    /// The picture's width and height, now: the Super Nintendo's changes
    /// with the game's mode.
    fn size(&self) -> (usize, usize);
    /// The shape of the console's pixels on the screen it was made for:
    /// their width over their height.
    fn aspect(&self) -> f64 {
        1.0
    }
    /// The same with each pixel as wide as tall (Settings › Obraz ›
    /// Proporcje: Kwadratowe piksele): 1 for the NES's and SNES's 8:7, but
    /// for the SNES's hires and interlaced pixels, half as wide or as tall;
    /// as aspect for the rest, whose pixels the TV did not leave square for
    /// the console's sake but for the picture's 4:3.
    fn square_aspect(&self) -> f64 {
        self.aspect()
    }
    /// The TV lines the picture fills, which the whole multiples of
    /// Skalowanie count: its rows, or half of them in a mode that has two
    /// rows to a line (interlaced, the N64's and PlayStation's 480), so
    /// that a game going there keeps its size.
    fn lines(&self) -> usize {
        self.size().1
    }
    /// Its frames a second: 50 for a European Mega Drive, which the host
    /// runs five frames in six of the display's 60 refreshes.
    fn frame_hz(&self) -> u32 {
        60
    }
    /// Preserve fractional rates when distributing frames across display refreshes.
    fn frame_rate(&self) -> f64 {
        f64::from(self.frame_hz())
    }
    /// Runs a frame with these buttons held (Input::pad's bits).
    fn run_frame(&mut self, pad: u32);
    /// Return false to poll input again before finishing an expensive field.
    fn run_slice(&mut self, pads: [u32; solui::input::PLAYERS]) -> bool {
        self.run_frame_players(pads);
        true
    }
    fn startup_note(&self) -> Option<String> { None }
    /// A guest can exit normally or fail. Either ends the session, even in fast forward.
    fn outcome(&self) -> Option<Result<(), String>> {
        None
    }
    /// A core that can draw on the GPU takes a context of the display's (its own glow bindings
    /// to it); the others draw in software.
    fn attach_gl(&mut self, _gl: &dyn Fn() -> glow::Context) {}
    /// A byte of the console's memory at a real address, as RetroAchievements' map of the console
    /// leads there (cheevos::consoles), without the side effects of a read; None where the core has
    /// none to give (ra.rs reads it as 0).
    fn peek(&self, _real: u32) -> Option<u8> {
        None
    }
    /// Runs a frame with each player's buttons held (Input::players): the
    /// first player's alone on a console with one pad.
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        self.run_frame(pads[0]);
    }
    /// Whether the pad's A and B can be the console's by their letters
    /// (Settings › Pady i gracze › Przyciski w grach): its pad has them.
    fn lettered(&self) -> bool {
        true
    }
    /// Trigger travel independent of the buttons, from released to fully pressed.
    fn triggers(&mut self, _at: [(u8, u8); solui::input::PLAYERS]) {}
    /// A console with an analog stick takes the pad's left stick, -1 to 1
    /// each way (right and down positive), before each frame; its d-pad is
    /// then the pad's own, not the stick's directions too.
    fn stick(&mut self, _at: (f32, f32)) {}
    fn takes_stick(&self) -> bool {
        false
    }
    /// Each player's left and right sticks, before each frame, for a core
    /// that takes them: the first player's alone unless it has more pads.
    fn sticks(&mut self, left: [(f32, f32); solui::input::PLAYERS], right: [(f32, f32); solui::input::PLAYERS]) {
        self.stick(left[0]);
        self.right_stick(right[0]);
    }
    /// Lets the game rumble the pads, or not (Settings › Pady i gracze ›
    /// Wibracje): a console whose rumble is in a pad puts it in (the N64's
    /// Rumble Pak).
    fn set_rumble(&mut self, _on: bool) {}
    /// Whose motors run now, by player.
    fn motors(&self) -> [bool; solui::input::PLAYERS] {
        [false; solui::input::PLAYERS]
    }
    /// How many players have a seat (Input::seated: up to the last pad's,
    /// with one waiting for its pad): a console that has its pads plugged
    /// in or not (the PlayStation's second, the N64's 2 to 4) plugs in as
    /// many.
    fn set_players(&mut self, _players: usize) {}
    /// How many players the game takes, as the console's tables say (0: not
    /// known), for a console whose extra pads a game must know of: the
    /// PlayStation's Multitap.
    fn set_game_players(&mut self, _players: usize) {}
    /// The pad's right stick, the same way, for a console with buttons
    /// there (the N64's C buttons).
    fn right_stick(&mut self, _at: (f32, f32)) {}
    /// The last frame, RGB565, row after row.
    fn picture(&self, out: &mut [u16]);
    /// The last frame's sound, at the core's own rate (48 kHz, the Super
    /// Nintendo's 32 kHz: a frame's is stretched to a refresh's), and whether
    /// it is stereo (left and right in turns) or one channel.
    fn audio(&self) -> (&[i16], bool);
    /// Both Quick Resume and manual states need a snapshot of the whole machine.
    fn supports_states(&self) -> bool {
        true
    }
    /// The whole machine, for Quick Resume, and back from it.
    fn save_state(&self) -> Vec<u8>;
    fn load_state(&mut self, data: &[u8]) -> Result<(), String>;
    /// The one-based disc in the drive and the total, for a multi-disc game.
    fn discs(&self) -> Option<(usize, usize)> {
        None
    }
    fn change_disc(&mut self, _n: usize) -> Result<(), String> {
        Err("no discs".into())
    }
    /// The cartridge's own save (battery RAM, EEPROM, flash), when it has
    /// one, and back from it.
    fn sram(&self) -> Option<Vec<u8>>;
    fn load_sram(&mut self, data: &[u8]);
    /// load_sram for a core that can refuse the bytes as its cartridge save (a size it does not
    /// expect): Err then, with its save memory as it was. Saves asks this one, and sets a file the
    /// core refuses aside before the empty save memory is written over it.
    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.load_sram(data);
        Ok(())
    }
    /// Whether save_state carries the cartridge's save memory: a state that does puts the RAM it was
    /// taken with back over the cartridge save when it is loaded, so Quick Resume (saves.rs) must not
    /// load one that is older than the save. The PlayStation's memory card is outside its state.
    fn state_has_sram(&self) -> bool {
        true
    }
    /// Moves the cartridge's clock on by elapsed real time (in seconds),
    /// e.g. after resuming from Quick Resume, sleep, or loading a state.
    fn pass_time(&mut self, _seconds: u64) {}
}

/// A frame's TV lines: a frame taller than PAL's 288 is interlaced (480,
/// 512), two of its rows to a line.
fn interlaced_lines(rows: usize) -> usize {
    if rows > 300 { rows / 2 } else { rows }
}

/// The time now, for a cartridge's clock (the Game Boy's MBC3).
fn unix_time() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The local time now, taking the system timezone into account,
/// for cores whose real-time clock operates in local civil time (GBA, NDS).
fn local_unix_time() -> u64 {
    let now = unix_time();
    unsafe {
        let t = now as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        // tm_gmtoff is a long: 32 bits on the console's ARM, 64 on the PC.
        (now as i64 + i64::from(tm.tm_gmtoff)).max(0) as u64
    }
}

/// The consoles the host runs, by their ids.
pub const CONSOLES: [&str; 32] =
    ["nes", "snes", "md", "sms", "gb", "gbc", "gba", "gg", "nds", "ps1", "ps2", "psp", "n64", "pce", "saturn", "gamecube", "xbox", "dc", "sg1000", "sgx", "a2600", "segacd", "mars", "pcecd", "neogeo", "a7800", "lynx", "ws", "vb", "n3ds", "wii", "pico8"];

/// A core for a console, by its id, with its game's file: a cartridge read
/// whole, a disc's image (hundreds of MB) as the game reads its sectors;
/// or why not.
pub fn open(sys: &str, path: &Path) -> Result<Box<dyn Core>, String> {
    if sys == "gamecube" {
        return Ok(Box::new(gamecube::GameCube::new(path)?));
    }
    if sys == "dc" {
        return Ok(Box::new(dc::Player::new(path)?));
    }
    if sys == "ps1" {
        return Ok(Box::new(Ps1::new(path)?));
    }
    if sys == "saturn" {
        return Ok(Box::new(saturn::Saturn::new(path)?));
    }
    if sys == "ps2" {
        return Ok(Box::new(ps2::PlayStation2::new(path)?));
    }
    if sys == "xbox" {
        return Ok(Box::new(xbox::Xbox::new(path)?));
    }
    if sys == "psp" {
        return Ok(Box::new(psp::Psp::new(path)?));
    }
    if sys == "nds" {
        return Ok(Box::new(Nds::open(path)?));
    }
    if matches!(sys, "segacd" | "pcecd") {
        return open_track(sys, path);
    }
    let (rom, game) = cartridge(sys, path)?;
    let rom = rom.as_slice();
    Ok(match sys {
        "nes" => Box::new(Nes::new(rom)?),
        "gb" | "gbc" => open_gb(rom, path, &game, std::env::var("SOLHOST_SGB").ok().as_deref())?,
        "gba" => {
            let mut gba = gba::Gba::new(rom).map_err(|e| format!("{e:?}"))?;
            gba.set_clock(local_unix_time());
            Box::new(Gba(gba))
        }
        "snes" => Box::new(Snes::new(open_snes(rom, path)?)),
        "n64" => Box::new(N64::new(rom)?),
        "md" => Box::new(Md(md::Md::new(rom).map_err(|e| e.to_string())?)),
        "mars" => Box::new(standard::Console(Box::new(mars::Mars::new(rom)?))),
        "neogeo" => Box::new(standard::Console(Box::new(neogeo::NeoGeo::new(rom)?))),
        "a7800" => Box::new(standard::Console(Box::new(a7800::A7800::new(rom)?))),
        "lynx" => Box::new(standard::Console(Box::new(lynx::Lynx::new(rom)?))),
        "ws" => Box::new(standard::Console(Box::new(ws::WonderSwan::new(rom)?))),
        "vb" => Box::new(standard::Console(Box::new(vb::VirtualBoy::new(rom)?))),
        "n3ds" => Box::new(standard::Console(Box::new(n3ds::ThreeDs::new(rom)?))),
        "wii" => Box::new(standard::Console(Box::new(wii::Wii::new(rom)?))),
        "a2600" => Box::new(atari::Atari::new(rom)?),
        "sg1000" => Box::new(Sms(sms::Sms::new(rom, sms::System::Sg1000).map_err(|e| e.to_string())?)),
        "sgx" => Box::new(Pce(pce::Pce::new_sgx(rom).map_err(|e| e.to_string())?)),
        "sms" | "gg" => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            Box::new(Sms::new(rom, sys == "gg", &[&name, &game])?)
        }
        "pce" => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            Box::new(Pce::new(rom, &name)?)
        }
        "pico8" => Box::new(p8::Pico8::new(rom)?),
        _ => return Err(format!("no core for {sys} yet")),
    })
}

/// A cartridge's bytes, from its file or the archive it is in, and the name of the game's own file (the archive's
/// member).
fn cartridge(sys: &str, path: &Path) -> Result<(Vec<u8>, String), String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if archive::is_archive(&name) {
        let members = archive::members(path)?;
        let game = archive::game_in(&members, sys).ok_or_else(|| format!("{}: no {sys} game in it", path.display()))?;
        return Ok((archive::read(path, game)?, game.file_name().to_owned()));
    }
    Ok((std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?, name))
}

/// Keep using DSP-3/4 dumps beside the game for existing save states.
/// The two shogi boards require their own images. ST010 has a fallback.
fn open_snes(rom: &[u8], path: &Path) -> Result<snes::Snes, String> {
    let mut machine = match snes::Snes::new(rom) {
        Ok(machine) => match machine.cartridge().firmware {
            Some(name @ ("dsp3" | "dsp4" | "st010")) => snes_firmware(rom, path, name, Some(machine))?,
            _ => machine,
        },
        Err(snes::Error::MissingFirmware(name)) => snes_firmware(rom, path, name, None)?,
        Err(e) => return Err(e.to_string()),
    };
    machine.set_msu1(msu_files::open(path).map_err(|e| e.to_string())?);
    machine.set_clock(local_unix_time());
    Ok(machine)
}

fn snes_firmware(rom: &[u8], path: &Path, name: &str, fallback: Option<snes::Snes>) -> Result<snes::Snes, String> {
    let file = path.with_file_name(format!("{name}.rom"));
    match std::fs::read(&file) {
        Ok(image) if name == "sufami" => {
            let other = path.with_extension("slot-b");
            let slot = optional_file(&other)?;
            snes::Snes::sufami_turbo(&image, rom, slot.as_deref()).map_err(|e| format!("{}: {e}", path.display()))
        }
        Ok(image) => snes::Snes::with_firmware(rom, Some(&image)).map_err(|e| format!("{}: {e}", file.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => fallback.ok_or_else(|| format!("{}: {e}", file.display())),
        Err(e) => Err(format!("{}: {e}", file.display())),
    }
}

/// The console's buttons held, from the pad's: each pair is a pad button
/// and the console's bit for it.
fn buttons<T: Copy + std::ops::BitOr<Output = T> + Default>(pad: u32, map: &[(Action, T)]) -> T {
    map.iter().filter(|(action, _)| pad & action.bit() != 0).fold(T::default(), |held, &(_, bit)| held | bit)
}

/// 5-bit red, green and blue (red in the low bits, as the Game Boys keep
/// them) to RGB565.
fn rgb555(p: u16) -> u16 {
    let (r, g, b) = (p & 31, (p >> 5) & 31, (p >> 10) & 31);
    (r << 11) | (g << 6) | (g >> 4) << 5 | b
}

struct Nes {
    nes: nes::Nes,
    /// Each palette entry with its emphasis bits, as RGB565.
    colours: Vec<u16>,
}

/// The pixels a TV's overscan hid at each edge of the NES's picture, and
/// the host leaves out: games keep there what was never meant to be seen,
/// as the tiles a scroll is about to bring in at the top and bottom, or the
/// column of wrong colours at the right edge of Super Mario Bros. 3.
const NES_OVERSCAN: usize = 8;

/// The part of an NES frame a TV showed, each pixel turned to RGB565.
fn nes_visible(frame: &[u16], out: &mut [u16], colour: impl Fn(u16) -> u16) {
    let lines = frame.chunks_exact(nes::WIDTH).skip(NES_OVERSCAN);
    for (row, line) in out.chunks_exact_mut(nes::WIDTH - 2 * NES_OVERSCAN).zip(lines) {
        for (o, &p) in row.iter_mut().zip(&line[NES_OVERSCAN..]) {
            *o = colour(p);
        }
    }
}

impl Nes {
    fn new(rom: &[u8]) -> Result<Nes, String> {
        let mut nes = nes::Nes::new(rom).map_err(|e| format!("{e:?}"))?;
        // All the sprites on a line: no flicker where a game has more than
        // the console's eight.
        nes.set_sprite_limit(false);
        let colours = (0..512u16)
            .map(|i| {
                let [r, g, b] = nes::palette::rgb(i);
                (u16::from(r) >> 3) << 11 | (u16::from(g) >> 2) << 5 | u16::from(b) >> 3
            })
            .collect();
        Ok(Nes { nes, colours })
    }
}

impl Core for Nes {
    fn size(&self) -> (usize, usize) {
        (nes::WIDTH - 2 * NES_OVERSCAN, nes::HEIGHT - 2 * NES_OVERSCAN)
    }

    /// An NTSC TV showed the NES's pixels 8:7, a little wider than tall.
    fn aspect(&self) -> f64 {
        8.0 / 7.0
    }

    fn square_aspect(&self) -> f64 {
        1.0
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// The players' pads: the first two, and with three seats or more the
    /// third and fourth through a Four Score (set_players).
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        let map = [
            (Back, nes::A),
            (Accept, nes::B),
            (View, nes::SELECT),
            (Menu, nes::START),
            (Up, nes::UP),
            (Down, nes::DOWN),
            (Left, nes::LEFT),
            (Right, nes::RIGHT),
        ];
        self.nes.run_frame_players(pads.map(|pad| buttons(pad, &map)));
    }

    /// A Four Score while three players or more have seats, for the games
    /// that take one (Gauntlet II, RC Pro-Am II); with two, the ports are
    /// two pads, as most games expect.
    fn set_players(&mut self, players: usize) {
        self.nes.set_four_score(players > 2);
    }

    fn picture(&self, out: &mut [u16]) {
        nes_visible(self.nes.frame(), out, |p| self.colours[usize::from(p & 0x1ff)]);
    }

    /// The CPU's bus: its 2 KB of RAM (mirrors lead there), the cartridge's RAM and ROM.
    fn peek(&self, real: u32) -> Option<u8> {
        u16::try_from(real).ok().filter(|&a| a < 0x2000 || a >= 0x4020).map(|a| self.nes.peek(a))
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.nes.audio(), false)
    }

    fn save_state(&self) -> Vec<u8> {
        self.nes.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.nes.load_state(data).map_err(|e| format!("{e:?}"))
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.nes.battery_ram().map(<[u8]>::to_vec)
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.nes.load_battery_ram(data);
    }
}

fn optional_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

// Use the archive member's extension so existing GB and CGB saves keep
// their original machine. A .sgb is a Game Boy game, even with an SGB BIOS.
fn open_gb(rom: &[u8], path: &Path, name: &str, mode: Option<&str>) -> Result<Box<dyn Core>, String> {
    let adapter = match mode {
        Some("1") => true,
        Some("0") => false,
        _ => Path::new(name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("sgb")),
    };
    if adapter {
        let file = path.with_file_name("sgb.rom");
        if let Some(bios) = optional_file(&file)? {
            let machine = snes::Snes::super_game_boy(&bios, rom).map_err(|e| format!("{}: {e}", file.display()))?;
            return Ok(Box::new(Snes::new(machine)));
        }
        let machine = snes::SuperGameBoy::new(rom).map_err(|e| e.to_string())?;
        return Ok(Box::new(Gb::Adapter(Box::new(machine))));
    }
    Ok(Box::new(Gb::Handheld(Box::new(gb::Gb::new(rom, gb::Model::detect(rom)).map_err(|e| e.to_string())?))))
}

enum Gb {
    Handheld(Box<gb::Gb>),
    Adapter(Box<snes::SuperGameBoy>),
}

impl Gb {
    fn game(&self) -> &gb::Gb {
        match self {
            Self::Handheld(gb) => gb,
            Self::Adapter(sgb) => sgb.game(),
        }
    }
}

fn gb_peek(gb: &gb::Gb, real: u32) -> Option<u8> {
    match real {
        0x0000..=0x7fff | 0xff80..=0xfffe => Some(gb.peek(real as u16)),
        _ => gb_memory(gb.work_ram(), gb.cart_ram(), real),
    }
}

/// A byte of the Game Boys' work RAM and cartridge RAM at a real address of RetroAchievements' map:
/// cartridge RAM bank 0 at $A000 and the rest of its banks from $16000, work RAM bank 0 at $C000, bank 1
/// at $D000 and the Color's banks 2-7 from $10000. Both are the memories whole (gb::Gb::work_ram,
/// cart_ram): bank n of either is at n times its size.
fn gb_memory(work: &[u8], cart: &[u8], real: u32) -> Option<u8> {
    let real = real as usize;
    match real {
        0xa000..=0xbfff => cart.get(real - 0xa000),
        0xc000..=0xdfff => work.get(real - 0xc000),
        0x10000..=0x15fff => work.get(real - 0x10000 + 0x2000),
        0x16000..=0x33fff => cart.get(real - 0x16000 + 0x2000),
        _ => None,
    }
    .copied()
}

/// The original Game Boy's four shades, lightest first: its green.
const SHADES: [u16; 4] = [0xe7da, 0x8e0e, 0x334a, 0x08c4];

impl Core for Gb {
    /// A rumble cartridge's motor, the one player's.
    fn motors(&self) -> [bool; solui::input::PLAYERS] {
        [self.game().rumbling(), false, false, false]
    }

    fn size(&self) -> (usize, usize) {
        match self {
            Self::Handheld(_) => (gb::WIDTH, gb::HEIGHT),
            Self::Adapter(_) => (snes::WIDTH, snes::HEIGHT),
        }
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        // Right, left, up, down, then A, B, Select, Start (P1's lines).
        let map = [(Right, 1u8), (Left, 2), (Up, 4), (Down, 8), (Back, 16), (Accept, 32), (View, 64), (Menu, 128)];
        match self {
            Self::Handheld(gb) => gb.run_frame(buttons(pads[0], &map)),
            Self::Adapter(sgb) => sgb.run_frame(pads.map(|p| buttons(p, &map))),
        }
    }

    /// The console's memory as RetroAchievements maps it (cheevos::consoles): ROM as banked now, high
    /// RAM, and work RAM and the cartridge's RAM whole, whatever bank the game has switched to and
    /// whether it has the RAM on, which the CPU's view of $A000-$DFFF is not.
    fn peek(&self, real: u32) -> Option<u8> {
        gb_peek(self.game(), real)
    }

    fn picture(&self, out: &mut [u16]) {
        if let Self::Adapter(sgb) = self {
            for (dst, &src) in out.iter_mut().zip(sgb.frame()) {
                *dst = rgb555(src);
            }
            return;
        }
        let color = self.game().color();
        for (o, &p) in out.iter_mut().zip(self.game().frame().iter()) {
            *o = if color { rgb555(p) } else { SHADES[usize::from(p & 3)] };
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.game().audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        match self {
            Self::Handheld(gb) => gb.save_state(),
            Self::Adapter(sgb) => sgb.save_state(),
        }
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Self::Handheld(gb) => gb.load_state(data),
            Self::Adapter(sgb) => sgb.load_state(data),
        }.map_err(|e| format!("{e:?}"))
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.game().save_data(unix_time())
    }

    fn load_sram(&mut self, data: &[u8]) {
        match self {
            Self::Handheld(gb) => gb.load_save_data(data, unix_time()),
            Self::Adapter(sgb) => sgb.load_save_data(data, unix_time()),
        };
    }

    fn pass_time(&mut self, seconds: u64) {
        match self {
            Self::Handheld(gb) => gb.pass_time(seconds),
            Self::Adapter(sgb) => sgb.pass_time(seconds),
        };
    }
}

struct Gba(gba::Gba);

impl Core for Gba {
    /// A rumble cartridge's motor, the one player's.
    fn motors(&self) -> [bool; solui::input::PLAYERS] {
        [self.0.rumbling(), false, false, false]
    }

    fn size(&self) -> (usize, usize) {
        (gba::WIDTH, gba::HEIGHT)
    }

    fn run_frame(&mut self, pad: u32) {
        use Action::*;
        let map = [
            (Back, gba::A),
            (Accept, gba::B),
            (View, gba::SELECT),
            (Menu, gba::START),
            (Up, gba::UP),
            (Down, gba::DOWN),
            (Left, gba::LEFT),
            (Right, gba::RIGHT),
            (PrevTab, gba::L),
            (NextTab, gba::R),
        ];
        self.0.run_frame(buttons(pad, &map));
    }

    /// Work RAM (on-chip at 0x03000000, on-board at 0x02000000) and the cartridge's save memory.
    fn peek(&self, real: u32) -> Option<u8> {
        Some(self.0.peek(real))
    }

    fn picture(&self, out: &mut [u16]) {
        for (o, &p) in out.iter_mut().zip(self.0.frame().iter()) {
            *o = rgb555(p);
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data).map_err(|e| format!("{e:?}"))
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.0.save_data()
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.0.load_save_data(data);
    }

    fn pass_time(&mut self, seconds: u64) {
        self.0.pass_time(seconds);
    }
}

/// The Super Nintendo. Its picture changes size with the game's mode: 512
/// across in hires, up to 478 down interlaced, the same shape on the TV.
struct Snes(snes::Snes, Option<snes_gun::Guns>);

impl Snes {
    fn new(machine: snes::Snes) -> Self {
        let mode = std::env::var("SOLHOST_SNES_GUN").ok();
        let guns = snes_gun::Guns::new(mode.as_deref(), machine.cartridge().mapper);
        Self(machine, guns)
    }
}

impl Core for Snes {
    fn frame_hz(&self) -> u32 {
        if self.0.cartridge().region == snes::Region::Pal { 50 } else { 60 }
    }

    fn size(&self) -> (usize, usize) {
        (self.0.width(), self.0.height())
    }

    /// 8:7 at 256 across and progressive, as the NES's; half as wide in
    /// hires, twice when the interlaced lines are half as tall.
    fn aspect(&self) -> f64 {
        8.0 / 7.0 * self.square_aspect()
    }

    fn square_aspect(&self) -> f64 {
        let (w, h) = self.size();
        256.0 / w as f64 * if h > 239 { 2.0 } else { 1.0 }
    }

    fn lines(&self) -> usize {
        let h = self.size().1;
        if h > 239 { h / 2 } else { h }
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// The players' pads: the first two, and with three seats or more the
    /// third and fourth on a Super Multitap in port 2 (set_players).
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        let map = [
            (Back, snes::A),
            (Accept, snes::B),
            (Y, snes::X),
            (X, snes::Y),
            (PrevTab, snes::L),
            (NextTab, snes::R),
            (View, snes::SELECT),
            (Menu, snes::START),
            (Up, snes::UP),
            (Down, snes::DOWN),
            (Left, snes::LEFT),
            (Right, snes::RIGHT),
        ];
        if let Some(guns) = &mut self.1 {
            let pad = guns.update(&mut self.0, pads);
            self.0.run_frame([buttons(pad, &map), 0]);
            return;
        }
        let [p1, p2, p3, p4] = pads.map(|pad| buttons(pad, &map));
        self.0.run_frame_players([p1, p2, p3, p4, 0]);
    }

    /// A Super Multitap in port 2 while three players or more have seats:
    /// a game that takes one finds it there (Super Bomberman, Secret of
    /// Mana); with two, port 2 is the second pad alone, as most games expect.
    fn set_players(&mut self, players: usize) {
        self.0.set_multitap(self.1.is_none() && players > 2);
    }

    fn lettered(&self) -> bool {
        self.1.is_none()
    }

    fn takes_stick(&self) -> bool {
        self.1.is_some()
    }

    fn sticks(&mut self, left: [(f32, f32); solui::input::PLAYERS], right: [(f32, f32); solui::input::PLAYERS]) {
        if let Some(guns) = &mut self.1 {
            guns.sticks(left, right);
        }
    }

    fn picture(&self, out: &mut [u16]) {
        for (o, &p) in out.iter_mut().zip(self.0.frame()) {
            *o = rgb555(p);
        }
        if let Some(guns) = &self.1 {
            guns.draw(out, self.size());
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data).map_err(|e| format!("{e:?}"))?;
        if let Some(guns) = &mut self.1 {
            guns.restore(self.0.gun_aims());
        } else {
            self.0.set_super_scope(None);
            self.0.set_justifiers(None);
        }
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.0.save_data_at(unix_time())
    }

    /// Work RAM at its bus address (0x7E0000-0x7FFFFF), and the cartridge's battery RAM where
    /// RetroAchievements places it, past the bus at 0x1000000.
    fn peek(&self, real: u32) -> Option<u8> {
        if let Some(gb) = self.0.handheld() {
            return gb_peek(gb, real);
        }
        match real {
            0x7e0000..=0x7fffff => Some(self.0.peek(real)),
            0x1000000.. => self.0.save_data()?.get((real - 0x1000000) as usize).copied(),
            _ => None,
        }
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: the cartridge's save: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_save_data_at(data, unix_time()).map_err(|e| format!("{e:?}"))
    }

    fn pass_time(&mut self, seconds: u64) {
        self.0.pass_time(seconds);
    }
}

/// The Nintendo DS: both screens, the top one over the bottom one, and the
/// cartridge's clock from the system's. Its buttons are where the Super
/// Nintendo's are. The stylus is a cursor on the bottom screen: the left
/// stick moves it, the right stick moves it finely, and RT touches the
/// screen where it is (held, to drag). LT turns the d-pad into a stylus
/// control for pads without sticks.
struct Nds {
    machine: nds::Nds,
    /// The stylus on the bottom screen, in its pixels, and the sticks that move it.
    stylus: (f32, f32),
    sticks: [(f32, f32); 2],
    touching: bool,
    /// Frames left to draw the cursor: it shows while it moves or touches, then fades away.
    shown: u32,
}

/// Frames the cursor stays on after it last moved or touched.
const CURSOR_FRAMES: u32 = 180;

/// A stick's reach through a dead zone and a squared curve, so the cursor
/// creeps with a light touch and crosses the screen with a full one.
fn reach(v: f32) -> f32 {
    let a = v.abs();
    if a < 0.12 { 0.0 } else { ((a - 0.12) / 0.88).powi(2).copysign(v) }
}

/// The stylus after a frame of the left stick (up to 5 pixels), right
/// stick (up to 1.5) and LT + d-pad (2), and the buttons left for the game.
fn stylus_step(at: (f32, f32), left: (f32, f32), right: (f32, f32), mut pad: u32) -> ((f32, f32), u32) {
    use Action::*;
    let mut x = at.0 + reach(left.0) * 5.0 + reach(right.0) * 1.5;
    let mut y = at.1 + reach(left.1) * 5.0 + reach(right.1) * 1.5;
    if pad & PrevPage.bit() != 0 {
        let held = |action: Action| i8::from(pad & action.bit() != 0);
        x += 2.0 * f32::from(held(Right) - held(Left));
        y += 2.0 * f32::from(held(Down) - held(Up));
        pad &= !(Up.bit() | Down.bit() | Left.bit() | Right.bit());
    }
    ((x.clamp(0.0, nds::WIDTH as f32 - 1.0), y.clamp(0.0, nds::HEIGHT as f32 - 1.0)), pad)
}

/// The two CD add-ons use a single data track. Fingerprinting touches all the
/// pages once, but the kernel can discard them as it goes on low-memory boards.
fn open_track(sys: &str, path: &Path) -> Result<Box<dyn Core>, String> {
    use std::io::Read;
    fn boot(sys: &str, image: impl std::ops::Deref<Target = [u8]> + Send + Sync + 'static) -> Result<Box<dyn Core>, String> {
        match sys {
            "segacd" => Ok(Box::new(standard::Console(Box::new(segacd::SegaCd::with_track(image)?)))),
            "pcecd" => Ok(Box::new(Pce(pce::Pce::with_cd_track(image)?))),
            _ => unreachable!(),
        }
    }
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(failed)?;
    let len = file.metadata().map_err(failed)?.len();
    let max = if sys == "segacd" { 450_000 * 2352 } else { 449_849 * 2048 };
    if len > max {
        return Err(format!("{}: too large for a {sys} data track", path.display()));
    }
    if len > MAP_ABOVE {
        boot(sys, MappedRom::map(&file, len).map_err(failed)?)
    } else {
        let mut image = Vec::with_capacity(len as usize);
        file.read_to_end(&mut image).map_err(failed)?;
        boot(sys, image)
    }
}

/// Large single-track CDs and DS images share this limit. The biggest DS cartridge
/// is 512 MiB, as much as the Zero 2 W's whole RAM. Smaller ones stay in memory, where a read
/// can never wait for the card or fault because a USB disk was pulled.
const MAP_ABOVE: u64 = 128 << 20;

/// A cartridge image mapped from its file: the kernel pages in what the game reads and can drop
/// it again under memory pressure.
struct MappedRom {
    pointer: *const u8,
    len: usize,
}

// Safety: a read-only mapping that lives as long as the value.
unsafe impl Send for MappedRom {}
unsafe impl Sync for MappedRom {}

impl MappedRom {
    fn map(file: &std::fs::File, size: u64) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        // A slice must fit in isize even on the 32-bit hosts.
        let len = isize::try_from(size).map_err(|_| std::io::Error::other("image too large to map"))? as usize;
        // Safety: a new private mapping of an open file; the result is checked. (The mapping
        // outlives the descriptor.)
        let pointer = unsafe {
            libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, file.as_raw_fd(), 0)
        };
        if pointer == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self { pointer: pointer.cast(), len })
    }
}

impl std::ops::Deref for MappedRom {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        nds::Rom::bytes(self)
    }
}

impl nds::Rom for MappedRom {
    fn bytes(&self) -> &[u8] {
        // Safety: `len` readable bytes for as long as `self` lives.
        unsafe { std::slice::from_raw_parts(self.pointer, self.len) }
    }
}

impl Drop for MappedRom {
    fn drop(&mut self) {
        // Safety: the mapping `open` made, unused from here on.
        unsafe { libc::munmap(self.pointer as *mut libc::c_void, self.len) };
    }
}

impl Nds {
    fn open(path: &Path) -> Result<Self, String> {
        use std::io::Read;
        let failed = |e: std::io::Error| format!("{}: {e}", path.display());
        let mut file = std::fs::File::open(path).map_err(failed)?;
        let size = file.metadata().map_err(failed)?.len();
        let rom: std::sync::Arc<dyn nds::Rom> = if size > MAP_ABOVE {
            // Falling back to a full read after a failed mapping can exhaust the board's RAM.
            std::sync::Arc::new(MappedRom::map(&file, size).map_err(failed)?)
        } else {
            let mut rom = Vec::with_capacity(size as usize);
            file.read_to_end(&mut rom).map_err(failed)?;
            std::sync::Arc::new(rom)
        };
        let mut machine = nds::Nds::with_rom(rom).map_err(|e| e.to_string())?;
        machine.set_clock(local_unix_time());
        machine.enable_jit(nds::Nds::jit_supported());
        Ok(Self {
            machine,
            stylus: (nds::WIDTH as f32 / 2.0, nds::HEIGHT as f32 / 2.0),
            sticks: [(0.0, 0.0); 2],
            touching: false,
            shown: 0,
        })
    }
}

impl Core for Nds {
    fn peek(&self, real: u32) -> Option<u8> {
        match real {
            0x0200_0000..=0x023f_ffff => self.machine.main_ram().get((real - 0x0200_0000) as usize).copied(),
            0x0e00_0000..=0x0e00_3fff => self.machine.data_tcm().get((real - 0x0e00_0000) as usize).copied(),
            _ => None,
        }
    }

    fn size(&self) -> (usize, usize) {
        (nds::WIDTH, nds::STACKED_HEIGHT)
    }

    fn run_frame(&mut self, pad: u32) {
        use Action::*;
        let map = [
            (Back, nds::A),
            (Accept, nds::B),
            (Y, nds::X),
            (X, nds::Y),
            (PrevTab, nds::L),
            (NextTab, nds::R),
            (View, nds::SELECT),
            (Menu, nds::START),
            (Up, nds::UP),
            (Down, nds::DOWN),
            (Left, nds::LEFT),
            (Right, nds::RIGHT),
        ];
        let (moved, pad) = stylus_step(self.stylus, self.sticks[0], self.sticks[1], pad);
        self.touching = pad & Action::NextPage.bit() != 0;
        if moved != self.stylus || self.touching || pad & PrevPage.bit() != 0 {
            self.shown = CURSOR_FRAMES;
        } else {
            self.shown = self.shown.saturating_sub(1);
        }
        self.stylus = moved;
        self.machine
            .set_touch(self.touching.then_some((self.stylus.0 as u16, self.stylus.1 as u16)));
        self.machine.run_frame(buttons(pad, &map));
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.machine.fault().map(|fault| Err(format!("nds: {fault}")))
    }

    fn takes_stick(&self) -> bool {
        true
    }

    fn stick(&mut self, at: (f32, f32)) {
        self.sticks[0] = at;
    }

    fn right_stick(&mut self, at: (f32, f32)) {
        self.sticks[1] = at;
    }

    fn picture(&self, out: &mut [u16]) {
        for (o, &p) in out.iter_mut().zip(self.machine.frame()) {
            *o = rgb555(p);
        }
        if self.shown > 0 {
            // A plus on the bottom screen: a black one a pixel wider behind,
            // white (orange while touching) on top.
            let (cx, cy) = (self.stylus.0 as i32, self.stylus.1 as i32 + nds::HEIGHT as i32);
            let mut dot = |x: i32, y: i32, color: u16| {
                if (0..nds::WIDTH as i32).contains(&x) && (nds::HEIGHT as i32..2 * nds::HEIGHT as i32).contains(&y) {
                    out[y as usize * nds::WIDTH + x as usize] = color;
                }
            };
            for d in -5..=5 {
                for w in -1..=1 {
                    dot(cx + d, cy + w, 0x0000);
                    dot(cx + w, cy + d, 0x0000);
                }
            }
            let ink = if self.touching { 0xfc40 } else { 0xffff };
            for d in -4..=4 {
                dot(cx + d, cy, ink);
                dot(cx, cy + d, ink);
            }
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.machine.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data).map_err(|e| e.to_string())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.machine.save_data().to_vec())
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: the cartridge's save: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_save_data(data).map_err(|e| e.to_string())
    }

    fn pass_time(&mut self, seconds: u64) {
        self.machine.pass_time(seconds);
    }
}

/// The Mega Drive. Its A, B and C are a row, the pad's X, A and B, and X, Y
/// and Z the row above (LB, Y, RB): by place, not by letter. A European
/// game runs at 50 frames a second.
struct Md(md::Md);

impl Core for Md {
    fn size(&self) -> (usize, usize) {
        (md::WIDTH, md::HEIGHT)
    }

    fn frame_hz(&self) -> u32 {
        if self.0.region().pal() { 50 } else { 60 }
    }

    fn lettered(&self) -> bool {
        false
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// Two pads, the first two players'.
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        let map = [
            (Up, md::UP),
            (Down, md::DOWN),
            (Left, md::LEFT),
            (Right, md::RIGHT),
            (X, md::A),
            (Accept, md::B),
            (Back, md::C),
            (Menu, md::START),
            (PrevTab, md::X),
            (Y, md::Y),
            (NextTab, md::Z),
            (View, md::MODE),
        ];
        self.0.run_frame([buttons(pads[0], &map), buttons(pads[1], &map)]);
    }

    fn picture(&self, out: &mut [u16]) {
        // The VDP switches between 256 and 320 across and 224 and 240 down
        // as the game runs: the texture stays 320 x 240, the picture centred.
        out.fill(0);
        let (w, h) = self.0.dimensions();
        let (left, top) = ((md::WIDTH - w) / 2, (md::HEIGHT - h) / 2);
        for (y, row) in self.0.frame().chunks_exact(w).take(h).enumerate() {
            let start = (top + y) * md::WIDTH + left;
            if let Some(target) = out.get_mut(start..start + w) {
                target.copy_from_slice(row);
            }
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data).map_err(|e| e.to_string())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.0.save_data().map(<[u8]>::to_vec)
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: the cartridge's save: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_save_data(data).map_err(|e| e.to_string())
    }
}

/// The Master System and the Game Gear, one core: the console's id says which a cartridge is for (a header
/// is only the core's guess, for its region). Button 1 is the pad's A and 2 its B, the Master System's
/// Pause and the Game Gear's Start the pad's Start. The Master System's picture is 192 lines, or 224 or 240
/// in the modes some games switch to, and the host takes the size as it changes; it shares the NES's
/// pixel clock, so its pixels are the NES's 8:7. The Game Gear's LCD has square pixels, except in its Master
/// System mode, whose whole picture is a Master System's. A European Master System runs at 50 frames a second.
struct Sms(sms::Sms);

impl Sms {
    /// A cartridge's region is what its files' names say (region_in_name; the archive's, then its member's) before
    /// what its header says, as the header cannot tell a European game from an American one. A Master System
    /// image tagged [BIOS] or (BIOS), as No-Intro names them, goes in the BIOS slot (the Master System II's
    /// Sonic, the core knows by its CRC too), and a .sms file in the Game Gear's folder puts the Game Gear in its
    /// Master System mode (No-Intro's Game Gear set names the cartridges of that mode .sms; the core knows them by
    /// their CRCs as well).
    fn new(rom: &[u8], game_gear: bool, names: &[&str]) -> Result<Sms, String> {
        let region = names.iter().find_map(|n| region_in_name(n)).unwrap_or_else(|| sms::detect(rom).1);
        let bios = names.iter().any(|n| {
            let n = n.to_ascii_lowercase();
            n.contains("[bios]") || n.contains("(bios)")
        });
        let sms_file = names.last().is_some_and(|n| n.to_ascii_lowercase().ends_with(".sms"));
        let sms = if game_gear && sms_file {
            sms::Sms::master_system_mode(rom, region)
        } else if !game_gear && bios {
            sms::Sms::bios(rom, region)
        } else {
            let system = if game_gear { sms::System::GameGear } else { sms::System::MasterSystem };
            sms::Sms::with_region(rom, system, region)
        };
        sms.map(Sms).map_err(|e| e.to_string())
    }
}

/// The region a game's file name gives in its No-Intro tags, which are in parentheses: "(Europe)" alone is a PAL
/// game (50 Hz), "(Japan)" alone a Japanese one, and a game that names the USA, the world or several regions
/// runs on an NTSC console. None when the tags say nothing, as in a homebrew game's name.
fn region_in_name(file: &str) -> Option<sms::Region> {
    let (mut pal, mut japan, mut ntsc) = (false, false, false);
    for group in file.split('(').skip(1) {
        for word in group.split(')').next().unwrap_or("").split(|c: char| !c.is_ascii_alphabetic()) {
            match word.to_ascii_lowercase().as_str() {
                "europe" | "australia" => pal = true,
                "japan" => japan = true,
                "usa" | "world" | "brazil" | "korea" | "canada" => ntsc = true,
                _ => {}
            }
        }
    }
    match (pal, japan, ntsc) {
        (true, false, false) => Some(sms::Region::Europe),
        (false, true, false) => Some(sms::Region::Japan),
        (false, false, false) => None,
        _ => Some(sms::Region::Usa),
    }
}

impl Core for Sms {
    fn size(&self) -> (usize, usize) {
        self.0.dimensions()
    }

    fn aspect(&self) -> f64 {
        if self.0.system() == sms::System::GameGear && !self.0.sms_mode() { 1.0 } else { 8.0 / 7.0 }
    }

    fn square_aspect(&self) -> f64 {
        1.0
    }

    fn frame_hz(&self) -> u32 {
        if self.0.pal() { 50 } else { 60 }
    }

    fn lettered(&self) -> bool {
        false
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// Two pads, the first two players'.
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        let map = [
            (Up, sms::UP),
            (Down, sms::DOWN),
            (Left, sms::LEFT),
            (Right, sms::RIGHT),
            (Accept, sms::BUTTON_1),
            (Back, sms::BUTTON_2),
            (Menu, sms::START),
        ];
        self.0.run_frame([buttons(pads[0], &map), buttons(pads[1], &map)]);
    }

    fn picture(&self, out: &mut [u16]) {
        let frame = self.0.frame();
        let n = frame.len().min(out.len());
        out[..n].copy_from_slice(&frame[..n]);
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data).map_err(|e| e.to_string())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.0.save_data().map(<[u8]>::to_vec)
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: the cartridge's save: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_save_data(data).map_err(|e| e.to_string())
    }
}

/// The PC Engine. Its picture is as wide as the game's dot clock and display registers make it (256 to 512), and its
/// pixels are that much narrower, for the same 4:3 on the TV.
struct Pce(pce::Pce);

impl Pce {
    /// A card's region is what its file's name says before what the dump can tell: a game of the USA or Europe was
    /// a TurboGrafx card and sees the console's country bit as one.
    fn new(rom: &[u8], file: &str) -> Result<Pce, String> {
        let console = match region_in_name(file) {
            Some(sms::Region::Japan) => Some(pce::Region::Japan),
            Some(_) => Some(pce::Region::Usa),
            None => None,
        };
        console.map_or_else(|| pce::Pce::new(rom), |region| pce::Pce::with_region(rom, region))
            .map(Pce)
            .map_err(|e| e.to_string())
    }
}

impl Core for Pce {
    fn size(&self) -> (usize, usize) {
        self.0.dimensions()
    }

    fn aspect(&self) -> f64 {
        self.0.pixel_aspect()
    }

    /// 1 at the narrowest pixels' dot clock (the same 8:7 as the NES), and narrower by as much as the faster clocks'.
    fn square_aspect(&self) -> f64 {
        self.0.pixel_aspect() * 7.0 / 8.0
    }

    fn lettered(&self) -> bool {
        false
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// The first four of the multitap's five ports. II is the left button of the pad and I the right one.
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        let map = [
            (Up, pce::UP),
            (Down, pce::DOWN),
            (Left, pce::LEFT),
            (Right, pce::RIGHT),
            (Accept, pce::II),
            (Back, pce::I),
            (View, pce::SELECT),
            (Menu, pce::RUN),
        ];
        let [a, b, c, d] = pads.map(|pad| buttons(pad, &map));
        self.0.run_frame([a, b, c, d, 0]);
    }

    fn picture(&self, out: &mut [u16]) {
        let frame = self.0.frame();
        let n = frame.len().min(out.len());
        out[..n].copy_from_slice(&frame[..n]);
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data).map_err(|e| e.to_string())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.0.save_data().map(<[u8]>::to_vec)
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: the card's save: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_save_data(data).map_err(|e| e.to_string())
    }
}

/// The Nintendo 64, at its fastest (the JIT on 32-bit ARM, the graphics and
/// sound microcode run high level, the RDP drawing on its own threads). Its
/// picture changes size with the game (320 x 240, 640 x 480 interlaced),
/// the same 4:3 on the TV; while the game has the video off it has none, and
/// the last one stays. The pad's left stick is its stick, the right one
/// its C buttons.
struct N64 {
    n64: n64::N64,
    size: (usize, usize),
    /// Each player's C buttons the right stick holds, and left stick.
    c: [u16; solui::input::PLAYERS],
    sticks: [(i8, i8); solui::input::PLAYERS],
}

/// The right stick past this, as a fraction of its travel, holds a C button.
const C_PRESS: f32 = 0.5;

/// How far a real N64 stick goes: about 80 of its 127.
const N64_REACH: f32 = 80.0;

impl N64 {
    fn new(rom: &[u8]) -> Result<N64, String> {
        let mut n64 = n64::N64::new(rom).map_err(|e| format!("{e:?}"))?;
        n64.set_jit(true);
        n64.set_rsp_acceleration(true);
        n64.set_rdp_acceleration(true);
        n64.set_gfx_hle(true);
        n64.set_audio_hle(true);
        Ok(N64 { n64, size: (320, 240), c: [0; solui::input::PLAYERS], sticks: [(0, 0); solui::input::PLAYERS] })
    }
}

/// Where a real address of RetroAchievements' N64 map (0x80000000 and on: RDRAM) is in the console's
/// RDRAM. RetroAchievements numbers it as a little-endian host sees it (Project64, mupen64plus), the
/// 32-bit words stored the other way round, so its byte a is the console's byte a ^ 3: a 16-bit read at
/// an even address is the console's halfword two bytes on, a 32-bit read at a multiple of 4 its word.
fn n64_rdram(real: u32) -> u32 {
    (real & 0x1fff_ffff) ^ 3
}

impl Core for N64 {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    /// RDRAM as RetroAchievements' map has it (n64_rdram), the Expansion Pak's 4 MB too: the console
    /// has them always, and a game that does not use them leaves them as they were.
    fn peek(&self, real: u32) -> Option<u8> {
        self.n64.peek_rdram(n64_rdram(real))
    }

    fn aspect(&self) -> f64 {
        let (w, h) = self.size;
        4.0 * h as f64 / (3.0 * w as f64)
    }

    fn lines(&self) -> usize {
        interlaced_lines(self.size.1)
    }

    /// A European cartridge runs 50 fields a second (the core times its video as the PAL console does), a
    /// Brazilian one 60 as the NTSC ones.
    fn frame_hz(&self) -> u32 {
        if self.n64.region() == n64::Region::Pal { 50 } else { 60 }
    }

    fn lettered(&self) -> bool {
        false
    }

    fn takes_stick(&self) -> bool {
        true
    }

    fn sticks(&mut self, left: [(f32, f32); solui::input::PLAYERS], right: [(f32, f32); solui::input::PLAYERS]) {
        let to = |v: f32| (v.clamp(-1.0, 1.0) * N64_REACH).round() as i8;
        // Up is positive on the N64's.
        self.sticks = left.map(|(x, y)| (to(x), to(-y)));
        self.c = right.map(|(x, y)| {
            let held = [(x < -C_PRESS, n64::C_LEFT), (x > C_PRESS, n64::C_RIGHT), (y < -C_PRESS, n64::C_UP), (y > C_PRESS, n64::C_DOWN)];
            held.iter().filter(|(on, _)| *on).fold(0, |c, &(_, bit)| c | bit)
        });
    }

    fn set_players(&mut self, players: usize) {
        self.n64.set_controllers(players.max(1));
    }

    fn set_rumble(&mut self, on: bool) {
        self.n64.set_rumble_paks(on);
    }

    fn motors(&self) -> [bool; solui::input::PLAYERS] {
        std::array::from_fn(|port| self.n64.motor(port))
    }

    /// A, B left of it (the Xbox's X), Z on either bumper or the left
    /// trigger (L is all but unused), R; the C buttons on the right stick,
    /// and on B, Y, View and the right trigger too.
    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// Each player's controller, the first's last as it runs the frame.
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        let map = [
            (Accept, n64::A),
            (X, n64::B),
            (PrevTab, n64::Z),
            (PrevPage, n64::Z),
            (NextTab, n64::R),
            (Back, n64::C_DOWN),
            (Y, n64::C_LEFT),
            (View, n64::C_UP),
            (NextPage, n64::C_RIGHT),
            (Menu, n64::START),
            (Up, n64::UP),
            (Down, n64::DOWN),
            (Left, n64::LEFT),
            (Right, n64::RIGHT),
        ];
        for port in 1..solui::input::PLAYERS {
            self.n64.set_controller(port, buttons(pads[port], &map) | self.c[port], self.sticks[port]);
        }
        let (x, y) = self.sticks[0];
        self.n64.set_stick(x, y);
        self.n64.run_frame(buttons(pads[0], &map) | self.c[0]);
        let (_, w, h) = self.n64.frame();
        if w > 0 && h > 0 {
            self.size = (w, h);
        }
    }

    fn picture(&self, out: &mut [u16]) {
        let (pixels, w, h) = self.n64.frame();
        if (w, h) != self.size {
            return;
        }
        for (o, &p) in out.iter_mut().zip(pixels) {
            *o = ((p >> 19 & 31) << 11 | (p >> 10 & 63) << 5 | (p >> 3 & 31)) as u16;
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.n64.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.n64.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.n64.load_state(data).map_err(|e| format!("{e:?}"))
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.n64.save_data()
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: the cartridge's save: {e}");
        }
    }

    /// A file of another size than the cartridge's save memory is not this game's save: the core
    /// would cut it or pad it with blanks, and the next write would make that the save. The memory
    /// is the size of its kind (EEPROM 512 B or 2 KB, SRAM 32 KB, banked SRAM 96 KB, Flash 128 KB)
    /// whatever wrote the file, and nothing here saves in another size on purpose, so none is
    /// taken: a save by another emulator, or by this one when its game table said another kind.
    /// A game with no save memory takes none as well.
    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        let memory = self.n64.save_data().map_or(0, |memory| memory.len());
        if data.len() != memory {
            return Err(format!("{} bytes, where the save memory has {memory}", data.len()));
        }
        self.n64.load_save_data(data);
        Ok(())
    }
}

/// A disc's image in CHD, as the PlayStation reads its sectors.
struct Chd(disc::ChdDisc);

impl psx::Disc for Chd {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool {
        self.0.read(lba, sector)
    }

    fn tracks(&self) -> Vec<psx::Track> {
        self.0.tracks().iter().map(|t| psx::Track { start: t.start, audio: t.audio }).collect()
    }

    fn end(&self) -> u32 {
        self.0.end()
    }
}

/// The PlayStation, from a disc's image with its own BIOS (no file of
/// Sony's). Its picture changes size with the game's video mode, the same
/// 4:3 on the TV; the memory card in its first slot is the game's own save.
/// Its picture and state are read through a RefCell (the core takes them
/// mutably), its sound kept after each frame.
struct Ps1 {
    psx: RefCell<psx::Psx>,
    playlist: crate::cue::Playlist,
    disc: usize,
    size: (usize, usize),
    sound: Vec<i16>,
    /// How many players the game takes (Core::set_game_players).
    game_players: usize,
}

/// A disc in a plain image or an EBOOT.PBP, for the core.
struct Plain(Box<dyn disc::Image>);

impl psx::Disc for Plain {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool {
        self.0.read(lba, sector)
    }

    fn tracks(&self) -> Vec<psx::Track> {
        self.0.tracks().iter().map(|t| psx::Track { start: t.start, audio: t.audio }).collect()
    }

    fn end(&self) -> u32 {
        self.0.end()
    }
}

impl Ps1 {
    /// A state without this prefix is from the first disc, as before
    /// playlists could change discs. The core checks the image's own hash.
    const DISC_STATE: &[u8] = b"SOLM3U\x01";

    fn new(path: &Path) -> Result<Ps1, String> {
        let playlist = crate::cue::Playlist::open(path)?;
        let first = playlist.disc(1)?;
        let psx = psx::Psx::with_disc(Self::open(&first)?).map_err(|e| format!("{}: {e:?}", first.display()))?;
        Ok(Ps1 { psx: RefCell::new(psx), playlist, disc: 1, size: (320, 240), sound: Vec::new(), game_players: 0 })
    }

    fn open(path: &Path) -> Result<Box<dyn psx::Disc>, String> {
        let fail = |e: &dyn std::fmt::Debug| format!("{}: {e:?}", path.display());
        let extension = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        Ok(match extension.as_str() {
            "cue" => Box::new(crate::cue::CueDisc::open(path)?),
            "iso" | "img" | "mdf" | "bin" | "pbp" => Box::new(Plain(disc::image(path).map_err(|e| fail(&e))?)),
            _ => Box::new(Chd(disc::ChdDisc::open(path).map_err(|e| fail(&e))?)),
        })
    }
}

impl Core for Ps1 {
    fn discs(&self) -> Option<(usize, usize)> {
        let count = self.playlist.count();
        (count > 1).then_some((self.disc, count))
    }

    fn change_disc(&mut self, n: usize) -> Result<(), String> {
        let image = Self::open(&self.playlist.disc(n)?)?;
        self.psx.get_mut().change_disc(image).map_err(|e| e.to_string())?;
        self.disc = n;
        Ok(())
    }

    fn size(&self) -> (usize, usize) {
        self.size
    }

    /// 4:3 on the TV whatever the mode's width, interlaced lines half as tall.
    fn aspect(&self) -> f64 {
        let (w, h) = self.size;
        4.0 * h as f64 / (3.0 * w as f64)
    }

    fn lines(&self) -> usize {
        interlaced_lines(self.size.1)
    }

    /// RAM and the scratchpad, as RetroAchievements' map has them (a little-endian bus, as it is).
    fn peek(&self, real: u32) -> Option<u8> {
        self.psx.borrow().peek_byte(real)
    }

    fn lettered(&self) -> bool {
        false
    }

    /// A pad in the second port while two players have seats; with three
    /// or more, in a game the tables say takes more than two, a Multitap in
    /// port 1 with a pad for each (players 1 to 4 in its slots A to D). A
    /// game made for two never sees the Multitap, which would leave its
    /// second player no pad in port 2.
    fn set_players(&mut self, players: usize) {
        let psx = self.psx.get_mut();
        if self.game_players > 2 && players > 2 {
            psx.set_multitap(Some(0), players.min(4));
        } else {
            psx.set_multitap(None, 0);
            psx.set_second_pad(players > 1);
        }
    }

    fn set_game_players(&mut self, players: usize) {
        self.game_players = players;
    }

    /// The sticks are the game's once it puts the first pad in analog mode
    /// (a DualShock game); before, the left one is the d-pad.
    fn takes_stick(&self) -> bool {
        self.psx.borrow_mut().player_analog(0)
    }

    fn sticks(&mut self, left: [(f32, f32); solui::input::PLAYERS], right: [(f32, f32); solui::input::PLAYERS]) {
        let psx = self.psx.get_mut();
        for player in 0..solui::input::PLAYERS {
            psx.set_player_sticks(player, [right[player], left[player]]);
        }
    }

    /// Each player's DualShock's motors: the small one, or the large one past
    /// where it starts to turn.
    fn motors(&self) -> [bool; solui::input::PLAYERS] {
        let mut psx = self.psx.borrow_mut();
        std::array::from_fn(|player| matches!(psx.player_motors(player), (true, _) | (_, 0x30..)))
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    /// Each player's pad: in its port, or its Multitap slot (set_players).
    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        use Action::*;
        use psx::buttons as ps;
        let map = [
            (Accept, ps::CROSS),
            (Back, ps::CIRCLE),
            (X, ps::SQUARE),
            (Y, ps::TRIANGLE),
            (PrevTab, ps::L1),
            (NextTab, ps::R1),
            (PrevPage, ps::L2),
            (NextPage, ps::R2),
            (View, ps::SELECT),
            (Menu, ps::START),
            (Up, ps::UP),
            (Down, ps::DOWN),
            (Left, ps::LEFT),
            (Right, ps::RIGHT),
        ];
        let psx = self.psx.get_mut();
        for (player, &pad) in pads.iter().enumerate() {
            psx.set_player(player, buttons(pad, &map));
        }
        psx.run_frame();
        self.sound.clear();
        self.sound.extend_from_slice(psx.audio());
        let (w, h, _) = psx.picture();
        self.size = (w, h);
    }

    fn picture(&self, out: &mut [u16]) {
        let mut psx = self.psx.borrow_mut();
        let (_, _, rgb) = psx.picture();
        for (o, p) in out.iter_mut().zip(rgb.chunks_exact(3)) {
            *o = (u16::from(p[0]) >> 3) << 11 | (u16::from(p[1]) >> 2) << 5 | u16::from(p[2]) >> 3;
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound, true)
    }

    fn save_state(&self) -> Vec<u8> {
        let state = self.psx.borrow_mut().save_state();
        if self.disc == 1 {
            return state;
        }
        [Self::DISC_STATE, &(self.disc as u32).to_le_bytes(), &state].concat()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let (disc, state) = if let Some(bytes) = data.strip_prefix(Self::DISC_STATE) {
            let (n, state) = bytes.split_at_checked(4).ok_or("missing disc number")?;
            (u32::from_le_bytes(n.try_into().unwrap()) as usize, state)
        } else {
            (1, data)
        };
        let psx = self.psx.get_mut();
        if disc == self.disc {
            return psx.load_state(state).map_err(|e| e.to_string());
        }
        let image = Self::open(&self.playlist.disc(disc)?)?;
        psx.load_state_with_disc(state, image).map_err(|e| e.to_string())?;
        self.disc = disc;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.psx.borrow().memory_card(0).map(<[u8]>::to_vec)
    }

    fn state_has_sram(&self) -> bool {
        false
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: the memory card: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.psx.get_mut().insert_memory_card(0, Some(data)).map_err(|e| format!("{e:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snes_adapter_uses_the_archive_member_and_preserves_handheld_saves() {
        let dir = std::env::temp_dir().join(format!("solhost-adapter-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("demo.zip");
        let mut rom = vec![0; 0x8000];
        rom[0x100] = 0x76;
        rom[0x147] = 9;
        rom[0x149] = 2;
        let mut original = open_gb(&rom, &path, "demo.gb", None).unwrap();
        assert_eq!(original.size(), (160, 144));
        original.load_sram(&[0x37; 8192]);
        let mut adapter = open_gb(&rom, &path, "demo.SGB", None).unwrap();
        assert_eq!(adapter.size(), (256, 224));
        adapter.load_sram(&original.sram().unwrap());
        adapter.run_frame(0);
        assert_eq!(adapter.peek(0xa000), Some(0x37));
        let state = adapter.save_state();
        let mut resumed = open_gb(&rom, &path, "demo.gb", Some("1")).unwrap();
        resumed.load_state(&state).unwrap();
        assert!(resumed.save_state() == state);
        assert_eq!(resumed.sram(), original.sram());
        assert_eq!(open_gb(&rom, &path, "demo.sgb", Some("0")).unwrap().size(), (160,144));
        let mut bios = vec![0; 0x8000];
        bios[0x7fd5..0x7fd7].copy_from_slice(&[0x20,0xe3]);
        bios[0x7ffd] = 0x80;
        bios[0] = 0xdb;
        std::fs::write(dir.join("sgb.rom"), bios).unwrap();
        let mut pair = open_gb(&rom, &path, "demo.sgb", None).unwrap();
        pair.try_load_sram(&original.sram().unwrap()).unwrap();
        assert_eq!(pair.peek(0xa000), Some(0x37));
        assert!(pair.save_state().starts_with(b"SOLSNES"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn snes_firmware_beside_an_archive_is_optional_only_for_builtin_commands() {
        let dir = std::env::temp_dir().join(format!("solhost-snes-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("game.zip");
        let mut rom = vec![0; 0x8000];
        rom[0x7fbf] = 1;
        rom[0x7fd5..0x7fd7].copy_from_slice(&[0x30, 0xf6]);
        rom[0x7ffd] = 0x80;
        assert_eq!(open_snes(&rom, &path).unwrap().cartridge().mapper, snes::Mapper::St010);
        rom[0x7fc0..0x7fd2].copy_from_slice(b"2DAN MORITA SHOUGI");
        assert!(open_snes(&rom, &path).err().unwrap().contains("st011.rom"));
        std::fs::write(dir.join("st011.rom"), vec![0; 52 * 1024]).unwrap();
        assert_eq!(open_snes(&rom, &path).unwrap().cartridge().mapper, snes::Mapper::St011);
        rom[0x7fbf] = 2;
        rom[0x7fd6] = 0xf5;
        std::fs::write(dir.join("st018.rom"), [0; 10]).unwrap();
        assert!(open_snes(&rom, &path).err().unwrap().contains("st018.rom"));
        std::fs::write(dir.join("st018.rom"), vec![0; 160 * 1024]).unwrap();
        assert_eq!(open_snes(&rom, &path).unwrap().cartridge().mapper, snes::Mapper::St018);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A Sega game's region comes from its tags before its header, which only says "export": a European
    /// Master System game runs at 50 frames a second, a Game Gear never does.
    #[test]
    fn a_sega_games_region_comes_from_its_tags() {
        use sms::Region::*;
        assert_eq!(region_in_name("Alex Kidd in Miracle World (Europe).sms"), Some(Europe));
        assert_eq!(region_in_name("Sonic The Hedgehog (USA, Europe).zip"), Some(Usa));
        assert_eq!(region_in_name("Phantasy Star (Japan) (Rev 1).sms"), Some(Japan));
        assert_eq!(region_in_name("Out Run (World).sms"), Some(Usa));
        assert_eq!(region_in_name("Europe Racing.sms"), None, "only the tags count");
        assert_eq!(region_in_name("Waternet.sms"), None);
        let rom = vec![0; 0x4000];
        let hz = |game_gear, name| Sms::new(&rom, game_gear, &[name]).unwrap().frame_hz();
        assert_eq!((hz(false, "X (Europe).sms"), hz(true, "X (Europe).gg"), hz(false, "X.sms")), (50, 60, 60));
        // A zip's own tags count before its member's, and a member's when the zip has none.
        let region = |names: &[&str]| Sms::new(&rom, false, names).unwrap().0.region();
        assert_eq!(region(&["Game (Japan).zip", "Game (Europe).sms"]), Japan);
        assert_eq!(region(&["Game.zip", "Game (Europe).sms"]), Europe);
    }

    /// A Master System image tagged as a BIOS runs in the BIOS slot; a .sms file in the Game Gear's folder (or
    /// archive) runs in the Game Gear's Master System mode, whose picture has the Master System's pixels and which
    /// is never PAL.
    #[test]
    fn a_bios_image_and_a_master_system_game_on_a_game_gear() {
        let rom = vec![0; 0x4000];
        let open = |game_gear, names: &[&str]| Sms::new(&rom, game_gear, names).unwrap();
        assert!(open(false, &["(BIOS) Sonic The Hedgehog (Europe).zip", "Sonic.sms"]).0.bios_slot());
        assert!(open(false, &["[BIOS] Hang On (USA, Europe).sms"]).0.bios_slot());
        assert!(!open(false, &["Hang On (USA, Europe).sms"]).0.bios_slot());
        let gg = open(true, &["Olympic Gold (Europe).zip", "Olympic Gold (Europe).sms"]);
        assert!(gg.0.sms_mode() && gg.frame_hz() == 60 && gg.aspect() == 8.0 / 7.0);
        let gg = open(true, &["Olympic Gold (Europe).gg"]);
        assert!(!gg.0.sms_mode() && gg.aspect() == 1.0);
    }

    /// A homebrew N64 cartridge that says in its header what it has: the version byte's top four bits are its
    /// save memory (1 is a 512-byte EEPROM, 3 a 32 KB SRAM, 0 none), the country byte its television.
    fn n64_rom(save: u8, country: u8) -> Vec<u8> {
        let mut rom = vec![0; 0x1000];
        rom[..4].copy_from_slice(&0x8037_1240u32.to_be_bytes());
        rom[0x3c..0x3e].copy_from_slice(b"ED");
        rom[0x3e] = country;
        rom[0x3f] = save << 4;
        rom
    }

    /// A European N64 game runs 50 fields a second, as the core times it; the others, Brazil's included, 60.
    #[test]
    fn a_european_n64_game_runs_at_50_hz() {
        let hz = |country| N64::new(&n64_rom(0, country)).unwrap().frame_hz();
        assert_eq!((hz(b'P'), hz(b'D'), hz(b'E'), hz(b'J'), hz(b'B')), (50, 50, 60, 60, 60));
    }

    /// A file that is not the size of the cartridge's save memory is not this game's save: the core would cut it
    /// or pad it, and the next write would make that the save.
    #[test]
    fn an_n64_save_of_another_size_is_refused() {
        let mut eeprom = N64::new(&n64_rom(1, b'E')).unwrap();
        assert!(eeprom.try_load_sram(&[7; 512]).is_ok());
        assert_eq!(eeprom.sram().unwrap(), [7; 512]);
        for size in [0, 100, 2048, 32768] {
            assert!(eeprom.try_load_sram(&vec![9; size]).is_err(), "{size} bytes");
        }
        assert_eq!(eeprom.sram().unwrap(), [7; 512], "what was refused changed nothing");
        let mut sram = N64::new(&n64_rom(3, b'E')).unwrap();
        assert!(sram.try_load_sram(&[1; 512]).is_err() && sram.try_load_sram(&[1; 32768]).is_ok());
        // A game with no save memory has nothing to take a file into.
        let mut none = N64::new(&n64_rom(0, b'E')).unwrap();
        assert!(none.sram().is_none());
        assert!(none.try_load_sram(&[1; 512]).is_err() && none.try_load_sram(&[]).is_ok());
    }

    #[test]
    fn the_stylus_creeps_with_a_light_touch_and_stays_on_the_screen() {
        let centre = (128.0, 96.0);
        let step = |at, left, right| stylus_step(at, left, right, 0).0;
        assert_eq!(step(centre, (0.05, -0.1), (0.0, 0.0)), centre, "inside the dead zone");
        let light = step(centre, (0.4, 0.0), (0.0, 0.0));
        let full = step(centre, (1.0, 0.0), (0.0, 0.0));
        assert!(light.0 > centre.0 && light.0 - centre.0 < 1.0, "{light:?}");
        assert_eq!(full, (133.0, 96.0));
        // The right stick is the fine one.
        assert_eq!(step(centre, (0.0, 0.0), (0.0, -1.0)), (128.0, 94.5));
        // Pushed past an edge it stops there.
        assert_eq!(step((254.0, 1.0), (1.0, -1.0), (0.0, 0.0)), (255.0, 0.0));
    }

    #[test]
    fn nds_stylus_can_drag_with_the_dpad_without_moving_the_player() {
        use Action::*;
        let centre = (128.0, 96.0);
        let step = |pad| stylus_step(centre, (0.0, 0.0), (0.0, 0.0), pad);
        let directions = Left.bit() | Down.bit();
        let held = NextPage.bit() | Back.bit(); // RT touches the screen while A is down.
        assert_eq!(step(directions | held), (centre, directions | held));
        let drag = held | PrevPage.bit();
        assert_eq!(step(directions | drag), ((126.0, 98.0), drag));
        assert_eq!(step(directions | Up.bit() | Right.bit() | drag), (centre, drag));
    }

    #[test]
    fn colours_to_rgb565() {
        assert_eq!(rgb555(0x001f), 0xf800);
        assert_eq!(rgb555(0x03e0), 0x07e0);
        assert_eq!(rgb555(0x7c00), 0x001f);
        assert_eq!(rgb555(0x7fff), 0xffff);
    }

    #[test]
    fn nes_picture_without_the_overscan() {
        // Each pixel its own position: x in the low byte, y above.
        let frame: Vec<u16> =
            (0..nes::HEIGHT).flat_map(|y| (0..nes::WIDTH).map(move |x| (y << 8 | x) as u16)).collect();
        let mut out = vec![0; 240 * 224];
        nes_visible(&frame, &mut out, |p| p);
        assert_eq!((out[0], out[239], out[240]), (8 << 8 | 8, 8 << 8 | 247, 9 << 8 | 8));
        assert_eq!(out[240 * 224 - 1], 231 << 8 | 247);
    }

    #[test]
    fn game_boy_memory_as_retroachievements_maps_it() {
        // Work RAM bank n holds n, cartridge RAM bank n holds 0x10 + n, so that a bank is told by its byte.
        let color: Vec<u8> = (0..8u8).flat_map(|b| [b; 0x1000]).collect();
        let cart: Vec<u8> = (0..16u8).flat_map(|b| [0x10 + b; 0x2000]).collect();
        let at = |work: &[u8], real| gb_memory(work, &cart, real);
        // Bank 0 and bank 1 at $C000 and $D000, banks 2-7 from $10000: where the game's own bank is.
        assert_eq!((at(&color, 0xc000), at(&color, 0xdfff)), (Some(0), Some(1)));
        assert_eq!((at(&color, 0x10000), at(&color, 0x10fff), at(&color, 0x11000)), (Some(2), Some(2), Some(3)));
        assert_eq!((at(&color, 0x15fff), at(&color, 0x16000 - 1)), (Some(7), Some(7)));
        // Cartridge RAM bank 0 at $A000, banks 1-15 from $16000.
        assert_eq!((at(&color, 0xa000), at(&color, 0xbfff)), (Some(0x10), Some(0x10)));
        assert_eq!((at(&color, 0x16000), at(&color, 0x17fff), at(&color, 0x18000)), (Some(0x11), Some(0x11), Some(0x12)));
        assert_eq!(at(&color, 0x33fff), Some(0x1f));
        assert_eq!(at(&color, 0x34000), None);
        // The original has 8 KB of work RAM and no banks 2-7; a cartridge without RAM, none.
        let dmg = &color[..0x2000];
        assert_eq!((at(dmg, 0xd000), at(dmg, 0x10000)), (Some(1), None));
        assert_eq!(gb_memory(dmg, &[], 0xa000), None);
        assert_eq!(gb_memory(dmg, &[], 0x16000), None);
    }

    #[test]
    fn n64_rdram_as_a_little_endian_host_sees_it() {
        // Byte by byte in a word, the console's last byte first.
        assert_eq!([0x8000_0000, 0x8000_0001, 0x8000_0002, 0x8000_0003].map(n64_rdram), [3, 2, 1, 0]);
        assert_eq!(n64_rdram(0x8020_0004), 0x20_0007);
        assert_eq!(n64_rdram(0x807f_fffc), 0x7f_ffff);
        // The 32-bit value a set reads at a word is the console's own: bytes 12 34 56 78 there are 0x12345678.
        let word = [0x12u8, 0x34, 0x56, 0x78];
        let read = (0..4u32).rev().fold(0u32, |v, i| v << 8 | u32::from(word[n64_rdram(0x8000_0000 + i) as usize]));
        assert_eq!(read, 0x1234_5678);
    }

    #[test]
    fn pad_to_console_buttons() {
        let pad = Action::Accept.bit() | Action::Right.bit();
        assert_eq!(buttons(pad, &[(Action::Back, 1u8), (Action::Accept, 2), (Action::Right, 128)]), 130);
    }
}
