# PC Engine (TurboGrafx-16) and NEC SuperGrafx

The browser, native host and [headless runner](../cores/pce/examples/run-pce.rs) use the same Rust
core. It takes HuCard images and up to five pads, and supplies video, sound, card saves and save
states. Each HuCard starts from its own reset vector without a BIOS. The HuC6280 combines a 65C02
processor with an MMU mapping eight 8 KiB pages across 2 MiB, a timer, a PSG and the pad port.
SuperGrafx adds a second video controller, a priority controller and extra work RAM.

## Run a card

In the browser, import a `.pce` file for PC Engine or a `.sgx` file for SuperGrafx. Some HuCards
support both machines, so the extension selects the hardware. On the console put the image in
`games/pce/` or `games/sgx/` respectively, or upload it through the web panel.
The native host also accepts a cartridge in a ZIP, RAR or 7z archive.
Both versions connect the first four multitap ports. On a keyboard Z is II,
X is I, Enter is Run and Shift is Select.

Quick Resume and the manual save slot capture the machine. A HuCard with battery RAM
also has its own persistent save. The browser test uses a diagnostic HuCard with a boot
counter and a pad-controlled backdrop to check both kinds of storage.

Run either command from the workspace root.

```sh
cargo run --release -p pce --example run-pce -- GAME.pce 300 out.ppm --wav out.wav
cargo run --release -p pce --example run-pce -- GAME.sgx 300 out.ppm --save-state game.state
```

The runner plays `FRAMES` fields without a window and writes the last one as a picture. An optional
fourth positional argument also writes every Nth frame. The available buttons are `up down left
right 1 2 select run`. For example, `--press 1:2@600:30` presses player 1's button 2 at frame 600
for 30 frames. `--region japan|usa` overrides the PC Engine country. SuperGrafx uses Japan.
`--save-state FILE` and `--load-state FILE` keep and resume the whole machine.
`--warmup N` excludes the first frames from the timing printout. `--ram ADDRESS:LENGTH` dumps
work RAM, `--vram FILE` dumps the first VDC's memory, and `--hash` prints a hash of the picture.

## The core

`Pce::new(rom)` takes a PC Engine HuCard and `Pce::with_region` chooses the country explicitly.
`Pce::new_sgx(rom)` starts a Japanese SuperGrafx. Both models recognise a copier's 512-byte
header and bit-reversed dumps. Call `run_frame([pad1, .., pad5])`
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

## SuperGrafx

The SGX maps pages `$F8`–`$FB` to four separate 8 KiB banks of work RAM. The PC Engine mirrors a
single bank. Each HuC6270 has 64 KiB of VRAM, its own tile map, sprites, scroll registers, DMA
and raster counter. `ram()` exposes all work RAM. `vram()` returns VDC A's words and `vram_b()`
returns `Some` with VDC B's words on SuperGrafx.

| I/O offset | Function |
|---|---|
| `$00`–`$07`, `$10`–`$17` | VDC A and B. Both drive IRQ1. Reading one status port acknowledges only that VDC. |
| `$08`–`$09` | HuC6202 priority and visibility nibbles for the overlap, window 2 alone, window 1 alone and the area outside both windows. |
| `$0A`–`$0D` | Two 10-bit horizontal window edges. Each window runs from sync through its programmed dot. |
| `$0E` | Bit 0 routes ST0, ST1 and ST2 to A or B. Ordinary stores use the addressed port. |

The video ports repeat every 32 bytes up to `$03FF`. Each VDC resolves its sprites and background
before the HuC6202 chooses between the two pixel indices. An opaque pixel wins over a transparent
one when both controllers are visible. Modes 0 and 3 prefer A, mode 1 lets B sprites cover A
background, and mode 2 lets B background cover A sprites. The shared HuC6260 converts the result
to RGB565. The output follows A's active rectangle and clips B to it.

Quick Resume keeps the PC Engine `SOLPC` version 1 layout. SuperGrafx uses `SOLSG` version 1,
including all 32 KiB of RAM, both VDCs, their in-flight transfers and the HuC6202 registers.
Loading a state for a different model or HuCard leaves the running machine intact.

## Verification and limits

`cargo test -p pce --test supergrafx` runs [generated HuCards](../cores/pce/tests/supergrafx.rs)
without external files. They check RAM banking, ST writes, a split two-layer picture, sprite
priority in each window and an IRQ1 handler for VDC B. The resume test compares pixels, non-silent
PCM and machine state after loading into a fresh console. Unit tests cover the four priority
modes, both window orders, concurrent DMA and acknowledgement of shared IRQ1.

SuperGrafx has been checked with these diagnostics. Commercial games and the exact positions of
window edges at unusual video timings still need hardware comparisons. The core assumes bit 0
of `$0E` can be read back. It draws once per scanline, so mid-line priority, scroll or palette
changes appear on the next line.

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

See [PC Engine CD](pcecd.md) for CD-ROM² boot support and limitations. The core lacks the six-button pad, the Tennokoe Bank's backup RAM
and CPU waits for a video-memory slot during display. Noise frequency `$1F` and channel 1 being silent
while it modulates are unverified against a console. The multitap being always attached is known to
cost one commercial game a black screen on real hardware.

## Sources

- [Geargrafx HuC6202 notes](https://github.com/drhelius/Geargrafx/blob/main/platforms/shared/desktop/mcp/resources/hardware/huc6202_vpc.md)
  describe the priority modes, window edges and store-immediate selector.
- [MAME HuC6202](https://github.com/mamedev/mame/blob/master/src/devices/video/huc6202.cpp) and
  [Mesen's PCE VPC](https://github.com/SourMesen/Mesen2/blob/master/Core/PCE/PceVpc.cpp)
  provide reference behaviour for video register decoding and window selection.
- [SingleStepTests/huc6280](https://github.com/SingleStepTests/huc6280), MIT: the CPU suite.
- [HuC](https://github.com/pce-devel/huc): `doc/pce/` for the registers and
  `examples/asm/elmer/doc/pcengine-notes.txt` for the measured timing, plus the test programs.
- [PCE_Controller_Info](https://github.com/pce-devel/PCE_Controller_Info): the pad and multitap protocols.
- [PCEdev wiki](https://pce.nesdev.org/wiki/Main_Page): clocks and memory map.
- MAME (BSD-3-Clause): `huc6270.cpp`, `huc6260.cpp`, `c6280.cpp` and `pce_slot.cpp`, read as
  references for the VDC's vertical state machine, the PSG's volumes and the HuCard wiring.
