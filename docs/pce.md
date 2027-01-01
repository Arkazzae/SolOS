# PC Engine (TurboGrafx-16)

One Rust library for the PC Engine. The host supplies a HuCard and up to five pads and reads the
picture, audio, card saves and save states; a HuCard starts from its own reset vector, no BIOS. The
HuC6280 is a 65C02 with an MMU of eight 8 KiB pages over 2 MiB, a timer, a PSG and the pad port;
video is the HuC6270 controller behind the HuC6260 colour encoder. The SuperGrafx and the CD-ROM²
are not there yet, and no commercial game has been run on this core — what is checked is the free
software of the [HuC](https://github.com/pce-devel/huc) toolchain and Peter Lemon's demos. The
[headless runner](../cores/pce/examples/run-pce.rs) uses the same core.

## Run a card

In the browser, import a single `.pce` file. On the console put it in `games/pce/` or
upload it through the web panel. The native host also accepts a cartridge in a ZIP, RAR
or 7z archive. Both versions connect the first four multitap ports. On a keyboard Z is II,
X is I, Enter is Run and Shift is Select.

Quick Resume and the manual save slot capture the machine. A HuCard with battery RAM
also has its own persistent save. The browser test uses a diagnostic HuCard with a boot
counter and a pad-controlled backdrop to check both kinds of storage.

From the workspace root:

```sh
cargo run --release -p pce --example run-pce -- GAME.pce 300 out.ppm --wav out.wav
```

The runner plays `FRAMES` fields without a window and writes the last one as a picture; an optional
fourth positional argument also writes every Nth frame. Buttons: `up down left right 1 2 select
run`, pressed with `--press 1:2@600:30` (player 2's button 2 at frame 600 for 30 frames).
`--region japan|usa` overrides the card's country, `--save-state FILE` and `--load-state FILE` keep
and resume the whole machine, `--warmup N` excludes the first frames from the timing printout,
`--ram ADDRESS:LENGTH` and `--vram FILE` dump memory, and `--hash` prints a hash of the picture.

## The core

`Pce::new(rom)` takes a HuCard, with a copier's 512-byte header and bit-reversed American dumps
recognised; `Pce::with_region` chooses the country explicitly. Call `run_frame([pad1, .., pad5])`
with the held button bits (`pce::I`, `pce::II`, `pce::RUN`, …) — a five-player multitap is always
attached. Read `dimensions()` each frame (the VDC's own width and active lines, without overscan),
`pixel_aspect()` for the pixel shape the dot clock asks for (8:7, 6:7 or 4:7), `frame()` for packed
RGB565, and `audio()` for interleaved stereo at 48 kHz. `save_data()` and `load_save_data()` carry
the card's backup RAM, `save_state()` and `load_state()` the whole machine.

| Component | Behavior |
|---|---|
| CPU and timing | The HuC6280 with its MMU instructions, block transfers, bit tests and the T flag. Every cycle of an instruction is one call on the bus, in the chip's order and with its idle cycles. One clock, the 21.48 MHz master: a line is 1365 ticks and a frame 262 or 263 lines; the processor runs at the master over 12 until the game calls CSH, then over 3. |
| HuCards | Mirrors by size, the 384 KiB wiring, the bank switch above 1 MiB and 32 KiB of card RAM at banks `$40`–`$43`, which is that game's save. |
| Video | The HuC6270 drawn a line at a time: tile maps up to 128×64, 64 sprites of 16 to 32×64 with flips and two-plane mode, the per-line sprite limit the dot clock leaves, sprite 0 collision, raster and blank interrupts, the sprite-table copy and VRAM DMA. The encoder holds 512 nine-bit colours at three dot clocks. |
| Sound | Six PSG channels of 32 five-bit samples with direct D/A, noise on the last two and the LFO from channel 1 to 0. Each channel integrates its held level over the clocks, so a 48 kHz sample is a mean and a high tone does not alias; volumes are the chip's 1.5 dB attenuation steps. |
| Timing in a line | The moments a program can see follow the console measurements of HuC's `pcengine-notes.txt`: scroll registers taken and the line drawn at its start, the raster interrupt ahead of the blank by a dot-clock figure and a narrower line's time, the blank nine dots into its line, DMA four dots a word and one more every 16. |

## Verification and limits

`cargo test --release -p pce` runs the unit and machine tests — card wiring, pads and multitap,
timer and interrupt mask, PSG pitch and noise, sprites, tile maps and DMA, and a state taken in a
game replaying the same 100 frames and sound. Third-party suites are public data kept out of the
repository: point `SOL_PCE_TESTS` at a directory holding them, and the tests that miss a file print
a note and pass, so the default run works everywhere.

```sh
git clone --depth 1 https://github.com/SingleStepTests/huc6280  # into $SOL_PCE_TESTS/huc6280
```

With the suite in place all 640,000 HuC6280 cases pass on registers, flags, MPRs, memory, cycle
counts and the address of every bus cycle. The suite was recorded with Mesen, so it says what Mesen
does. Elmer's `dmatest` and `rcrtest`, from HuC's examples (`$SOL_PCE_TESTS/homebrew/`), hold the
VDC timing to within 8 cycles of the same figures measured on a real console — vertical blank
exactly, a 512-word DMA within 2, the sprite-table copy exactly — and Peter Lemon's demos draw,
scroll and take the pad. Alone on a Raspberry Pi Zero 2 W the core reaches 147–164 frames a second
on six homebrew programs; these are light programs, a sprite-heavy game costs more.

Not done: the SuperGrafx (a second VDC and the VPC) and `.sgx` files; the CD-ROM² and its System
Card, which most of the library past the HuCards needs; the six-button pad; the Tennokoe Bank's
backup RAM; the processor waiting for a video-memory slot while the display is on; register changes
inside a line (the line is drawn at its start). Noise frequency `$1F` and channel 1 being silent
while it modulates are unverified against a console. The multitap being always attached is known to
cost one commercial game a black screen on real hardware.

## Sources

- [SingleStepTests/huc6280](https://github.com/SingleStepTests/huc6280), MIT: the CPU suite.
- [HuC](https://github.com/pce-devel/huc): `doc/pce/` for the registers and
  `examples/asm/elmer/doc/pcengine-notes.txt` for the measured timing, plus the test programs.
- [PCE_Controller_Info](https://github.com/pce-devel/PCE_Controller_Info): the pad and multitap protocols.
- [PCEdev wiki](https://pce.nesdev.org/wiki/Main_Page): clocks and memory map.
- MAME (BSD-3-Clause): `huc6270.cpp`, `huc6260.cpp`, `c6280.cpp` and `pce_slot.cpp`, read as
  references for the VDC's vertical state machine, the PSG's volumes and the HuCard wiring.
