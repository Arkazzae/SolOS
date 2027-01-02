# The game host

`host/` is the process that owns a game on the console: the front gives up the display (DRM
master), runs `solhost CONSOLE GAME`, and waits. Once a refresh the host reads the pad, runs a
frame of the core and hands its picture to the GPU while the core is already at work on the
next; when the game ends the display is the front's again. `solhost --consoles` prints the
consoles it runs, which is how the front learns what it can play: the ids in
`core::CONSOLES` — the cartridge cores read whole (or out of a `.zip`, `.rar`, `.7z` through
[shared/archive](../shared/archive)), the PlayStation from a CHD or a Redump CUE with its LBAs
as a CHD would have them (`cue.rs`), [GameCube](gamecube.md) from an ISO, GCM or RVZ image,
and PICO-8. A *native*
game (`native.rs`) is a program of its own that draws and plays by itself: the host gives it
the display, speaks to it over a control socket and carries the pad across as `pad` lines.

[Nintendo DS](nds.md) accepts unpacked `.nds` and `.srl` images. The host stacks the two screens
and draws a cursor on the lower one. Move it with either stick or LT and the D-pad. RT touches
the screen. Images over 128 MiB use a read-only file mapping.

[Sega CD](segacd.md) and [PC Engine CD](pcecd.md) take an unpacked data track.
The host owns small tracks in memory and maps tracks above 128 MiB read-only.
It reads the whole track once to identify the disc. Keep the file available
and unchanged while the game is running. Save states exclude the track.

[Nintendo 3DS](n3ds.md) runs plain `.3dsx` homebrew from `games/n3ds`.
Hold LT and use the D-pad to steer the stylus, then press RT to touch the lower screen.

[Wii](wii.md) runs plain `.dol` homebrew from `games/wii` with SI gamepads.

[PlayStation Portable](psp.md) reads uncompressed UMD images from `games/psp`.
[PlayStation 2](ps2.md) reads ELF, ISO and CHD files from `games/ps2`.
[Original Xbox](xbox.md) reads XBE, ISO and XISO files from `games/xbox`.
All three support manual snapshots and Quick Resume. PSP keeps the profile’s
current Memory Stick mounted. PS2 restores its per-game memory card and Xbox
restores its per-game E: volume from the snapshot.

For multi-disc PlayStation games, put the images and a `Title.m3u` together in a folder under
`games/psx`. List the relative filenames in disc order, one per line. The playlist starts on
disc 1 and shares one memory card across all discs. When the game asks for a disc, open the
game menu, choose **Zmień płytę** (Change disc), select the number with Left or Right and
confirm with A. Return to the game to continue. Quick Resume and manual states restore the
selected disc automatically. Keep the playlist order unchanged. Older states use disc 1.

## The picture and the sound

`screen.rs` puts the console's RGB565 frame on the TV as Settings › Obraz says — whole
multiples or the whole height, the pixels' original aspect, letterboxed on black — with
single-pass GLES 2 shaders written for the VideoCore IV and Mali (`shaders.rs`: sharp
bandlimited bilinear, or the 5-tap edge-directed upscale). `backdrop.rs` fills the bars with
the frame itself: averaged down on the CPU, blurred, eased frame to frame so a flash doesn't
flicker the sides. `pace.rs` tracks fractional frame rates on the 60 Hz display.
A 50 Hz console runs five frames per six refreshes. WonderSwan runs about 75.47 frames/s,
so some refreshes include two frames. The host displays the last picture and plays
both frames' audio at normal speed. Fast forward drops intermediate audio and stops
running extra frames when the display deadline approaches.
`sound.rs` talks to ALSA with raw PCM ioctls (the image carries no alsa-lib): the handheld's
codec, or the vc4 HDMI controller, whose IEC 958 subframes — sync preamble, 24 bits of sound,
status bit and parity in a 32-bit word — the host builds itself.

## Saves, achievements, the menu

Saves live in the current profile's folder (`docs/ui.md`):
`/data/users/<id>/saves/<console>/<game>/` with `sram` (the cartridge's own save), `qr` (Quick
Resume: the machine as the game was left) and its `qr.ppm` frame, `state-<n>` states from the
game's menu, and `time`, the seconds played. A save whose size is not the game's save memory is
refused rather than cut or padded. RetroAchievements (`ra.rs`, [docs/cheevos.md](cheevos.md)):
while a player is logged in, the set the network side fetched (the console's, shared) is judged
over the core's memory after every frame, and each unlock goes to the player's queue, synced
before it is said in the corner; softcore only, as RetroAchievements gives hardcore to approved
emulators alone. The Xbox button opens the game's menu, which the front draws: the game stands
still, its frame goes over to the front and comes back with the choice.

The card's layout and the environment the front passes (`SOLHOST_SAVES`, `SOLHOST_MENU`,
`SOL_PLAYING`, …) belong to the console's image, whose system service is [sold](sold.md);
without the front, the host still runs a game from a shell.

## Tools and verification

The [homebrew guide](diagnostics.md) explains how to generate a card-ready test set for the experimental systems.

`tools/gpu-probe/` asks a board's drivers what they really expose (EGL/GLES and Vulkan, pure
Rust, loading the vendor libraries at run time). `tools/pi-run.sh` builds the host for a Pi
with [solui's cross-linker](../solui/tools/pi-build.sh), waits for no other run to hold the
board and plays a list of games there, with their saves kept out of the console's own.

To check all native cores with the browser suite’s small test programs, run
the following from the repository root with Node 24 and a release build.

```sh
SOLHOST=./target/release/solhost node web/tools/check-resume.ts
```

For a board without Node, run `node web/tools/check-resume.ts --write games-test`
on the build machine. Copy the new directory, `host/tools/check-resume.sh` and
the board build of `solhost` into one directory on the board, then run
`SOLHOST=./solhost sh check-resume.sh --fixtures games-test`.

Copy the entire directory, including `adapters/`. The generated set checks
all 32 native console IDs plus four adapter configurations under `gb` and
`snes`. Super Game Boy runs once with the built-in adapter and once with a
synthetic SNES base image. The test checks the state headers and TV preview
size so both paths must work. It also checks a Sufami Turbo slot B read and
a BS-X pack label in the battery saves. All inputs are generated locally.
Older fixture sets without `adapters/` still run the console checks.

For deterministic homebrew, generate reference digests from the WebAssembly build.
Run both commands with the same frame count (default 12). The shell script uses
`sha256sum` to compare four complete machine snapshots per supported system with
one uninterrupted run in WebAssembly. At five frames per process, the manual slot
captures frame 2, the first exit frame 5, the resumed exit frame 10 and the exit
after loading the manual slot frame 7. A reference mismatch fails the test.
In reference mode the script sets `SOLHOST_ONE_FRAME=1` with `SOLHOST_FRAMES`, so
one guest frame runs per refresh regardless of the machine's normal rate.

```sh
cargo build --locked --release --target wasm32-unknown-unknown -p solweb
SOLWEB_REFERENCE=target/wasm32-unknown-unknown/release/solweb.wasm FRAMES=5 \
    node web/tools/check-resume.ts --write games-reference
FRAMES=5 SOLHOST=./solhost sh check-resume.sh --fixtures games-reference
```

Run `host/tools/check-resume.sh` on the board or a Linux machine with EGL. Give
it a console id and game path for each case. Add `--all` to require coverage
of every id in `solhost --consoles`.

```sh
SOLHOST=./target/release/solhost FRAMES=12 host/tools/check-resume.sh \
    ps2 "$PS2_GAME" xbox "$XBOX_GAME" psp "$PSP_GAME"
```

Each case starts fresh, saves slot 1 at frame 2, exits and launches two new
processes to load Quick Resume and slot 1. Each process must reach the requested
frame offscreen. The check verifies the snapshots and previews under a temporary
profile in `TMPDIR` and removes it afterwards. Use a matching host build.
`SOLHOST_REQUIRE_STATE=1` makes either restore fail if the core falls back to
a cold start. Normal launches retain the fallback.

`LIBGL_ALWAYS_SOFTWARE=1 cargo test -p solhost` — unit tests (the save layout and its
refusals, the CUE sheets and their LBAs, the pacing, the picture's placement, the archives)
plus runtime tests that run the **real binary** headless: a tiny mapper-0 cartridge painted
red through the NES core, EGL presentation offscreen and Quick Resume, archives taken apart
(empty one refused), the handheld's runtime with its menu and resume, and the front's and the
archive's game tables checked against each other — the Game Gear's being wider on purpose, as
its card is a Master System card.
