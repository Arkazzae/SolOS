# The console frontend

`solui/` is the console's front: the screens a pad drives — first run, Start, the Library, a
game's page, Settings, the system menu, the keyboard, Wi-Fi and RetroAchievements sign-in, the
players' seats, the web panel's QR. It draws on the console's own display path and hands the
display and the pads to the game host (`host/`, [docs/host.md](host.md)); the system service
the front asks about Wi-Fi, the clock, the card, covers and the account is `sold`
([docs/sold.md](sold.md)). On a PC, `solui/sim` runs the same screens in a window.

## How a frame is made

The UI is described as the mockup's screens were: nodes with the part of CSS they used. A frame
is laid out with flexbox and grid, text is measured and lined with the baked font's advances and
kerning, and the boxes become batched quads drawn with GLES 2. The font and the icon atlas are
rasterized at build time (build.rs) — the Figtree variable font from [docs/brand/fonts](brand/fonts)
(SIL OFL 1.1; `SOLUI_FONT` names another TTF) and the icons from `icons/icons.txt` (Phosphor,
MIT, plus Font Awesome's xbox, CC BY 4.0) — so the board needs neither FreeType nor a font file
at runtime. A frame is drawn only when something changed or still moves; each one is animated
for the moment it will show (from the kernel's vblank timestamps) and built on the CPU while the
GPU still draws the one before, then page-flipped. `solui --headless [SCENE] --shot FILE.ppm`
runs the same drawing code with no display, and `--layers` / `--repeat N` print the passes, the
megapixels they cover and the CPU time per frame, which is how the cost of a screen is measured
on a board (`tools/pi-build.sh` cross-builds the binary against the board's own libraries).

## The machines

`device.rs` reads `/etc/sol-board`: a TV console (`zero2w`, `rpi5` — picture on HDMI, Bluetooth
pads, the TV over HDMI-CEC) or the TrimUI Smart Pro (`tsp`, `FORM=handheld` — its own screen,
built-in pad, speakers, battery, stick lights and motor; the pad is always Player 1). The
handheld's life while a game owns the display — settings, keys, battery warnings, suspend —
lives in `handheld_run.rs`; `solui/sim --device tsp` simulates all of it on a PC.

## Games, players, words

`games.rs` scans the card: one folder per console, `media/games.tsv` for what the game tables
know of a dump (name, year, studio, genre, players, the about text), `media/boxart` for covers,
the play time and Quick Resume of each played game beside its saves. `solui/marks` holds every
console's white mark, drawn on covers and headers at half its file's size (a test checks that).
`users.rs` keeps the player profiles; each player's saves, states and play time are theirs. The
UI's words are Polish as written; `lang.rs` carries their English (Settings › System › Język).

## Party mode

On a TV, open **Xbox → Tryb imprezy** before starting a game, or find it under
**Ustawienia → Pady i gracze**. Turn on known pads and hold the pairing button
on each new one in turn. The window stays open as each pad connects and stops
searching at four. To change the order, press A on each pad in turn. X clears
the selection. Menu confirms the displayed order and B leaves the previous
order in place. Bluetooth bonds survive either choice. The in-game menu still
allows changing the order of connected pads.

## PlayStation controllers on Raspberry Pi

DualShock 4 and DualSense use the kernel's `hid_playstation` driver over USB
or Bluetooth Classic. For a wired connection use a data cable. For Bluetooth,
unplug the cable and switch off the pad first. Hold **SHARE + PS** on a
[DualShock 4](https://www.playstation.com/en-us/support/hardware/ps4-pair-dualshock-4-wireless-with-pc-or-mac/)
or **Create + PS** on a
[DualSense](https://www.playstation.com/en-us/support/hardware/pair-dualsense-controller-bluetooth/)
until the light bar flashes. Pair one at a time in the party window.
Press PS on a known controller to reconnect.

The TV follows the last pad used for its button hints. Cross confirms or
claims a player number, circle goes back, and Options confirms the group.
Square and triangle occupy the Xbox X and Y positions. PS opens the system
or game menu. PS + L1 saves a state and holding PS + R1 speeds up the game.
Touch gestures, motion controls and adaptive trigger effects are outside
the input mapping. To preview mixed hints in the frontend, run
`solui --headless ui --state pads=2 --state padLabel=DualSense --do guide,down,down,a --shot pads.ppm`.

The paired pad, pairing buttons, confirmation and sleep diagrams are
rendered from `solui/tools/controllers.svg`. Run `solui/tools/controllers.sh`
with librsvg and ImageMagick to regenerate the eight WebP assets.

## The network side

`net.rs` asks the system service and reads its answers: scans and joins, the web panel's code
and address with the QR a phone reads (`qrcodegen`), RetroAchievements sign-in and its unlocks,
covers, the card as a USB disk. Nothing here opens a socket itself — the requests belong to the
system service, and `tests/console.rs` runs the screens against a shell script that answers as
one would, so the whole UI is exercised headless.

## Trying it on a PC

```sh
cargo run --release -p solui -- --headless ui --do guide --shot /tmp/start.ppm  # one screen
cd solui/sim && cargo run                                                     # a live window
```

The window needs no display server beyond X or Wayland (SDL2). Game pictures come from
`SOLSIM_ART`, a directory holding `libretro/boxart` and `libretro/snap` (libretro-thumbnails,
CC BY-SA 4.0) next to `platforms/`, `console-logos/`, `illo/` and `shots/`; without it the menu
shows placeholders and only the marks.

## Verification

`LIBGL_ALWAYS_SOFTWARE=1 cargo test --release -p solui` — 165 library tests and 16 integration
ones: the catalog's scans and their keeping texts between scans, profiles and favourites, play
time, the handheld's run, every Settings row and a full console run on a made card with a mock
system service, and the real EGL surface lifecycle on Mesa including the two contexts a
frontend/game handover uses. `tools/trace.py` reads a `--trace` run for late frames and leaks,
`tools/hdmi-view.sh` shows a console's HDMI on a PC through a USB grabber, and
`tools/boot-picture.py` cuts the handheld's first picture from the Boot screen.
