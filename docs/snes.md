# Super Nintendo

One Rust library for the Super Famicom / Super Nintendo. The host supplies a cartridge and two pads
and reads the picture, audio, cartridge saves and save states; no BIOS file is needed. The 65C816
runs with bus access times and DMA/HDMA, the scanline PPU draws every display mode up to 512×478,
and the sound CPU runs its own SPC700 into an S-DSP. Games with enhancement chips run too: DSP-1 and
DSP-2 without their firmware, plus Cx4, SA-1, Super FX and S-DD1. The
[headless runner](../cores/snes/examples/run-snes.rs) uses the same core.

## Run a cartridge

From the workspace root:

```sh
cargo run --release -p snes --example run-snes -- GAME.sfc 300 out.ppm --wav out.wav
```

The runner plays `FRAMES` fields without a window and writes the last one as a picture. An optional
fifth positional argument also writes every Nth frame. Buttons: `--press start@700 --press a@900
--press right@1600:180` (a hold length, and a `2:` prefix for pad 2). `--save FILE` loads and
updates cartridge RAM; `--save-state FILE` and `--load-state FILE` keep and resume the whole
machine. `--warmup N` excludes the first frames from the timing printout, `--ppu-threads N` sets the
drawing threads, and `--firmware DSP.rom` gives a DSP-n cartridge a dump of the chip's own program.
`--spc FRAME:OUT.spc` writes the sound CPU's state as an SPC file, and
[`play-spc`](../cores/snes/examples/play-spc.rs) plays such a file on this core.

## The core

`Snes::new(rom)` picks the board (LoROM, HiROM, ExHiROM and the extended maps), the region and the
cartridge chip from the header; `Snes::with_firmware(rom, firmware)` also takes a µPD7725 dump for a
DSP-n game. Call `run_frame([pad1, pad2])` with the held button bits (`snes::A`, `snes::B`, …), or
`run_frame_players` with five pads for the Multitap; `set_mouse` plugs one in. Read `width()` and
`height()` each frame — hires is 512 wide and interlace up to 478 lines — `frame()` for packed
RGB565 pixels, and `audio()` for interleaved stereo at 32 kHz. `save_data()` and `load_save_data()`
carry the cartridge RAM; `save_state()` and `load_state()` keep the CPU, bus, video, sound and the
chip, and a load checks the ROM hash before replacing a running machine.

| Component | Behavior |
|---|---|
| CPU and timing | 65C816 at 3.58 MHz with the hardware's access times, WRAM refresh and an event deadline for the next bus duty. DMA moves whole runs of bytes; HDMA runs per scanline. Long DMA halts the CPU and defers the NMI, as the chip does. |
| Video | Modes 0–7, including Mode 7 with its rotation, fixed colour, the two windows, colour math with saturation and half, mosaic, pseudo-hires, interlace and mid-frame resolution changes. Drawing can run on up to two threads. |
| Sound | SPC700 sound CPU with IPL, timers and the shared-RAM writes, driving an S-DSP with BRR voices, the FIR echo filter and its sampling model. `render_spc` plays an `.spc` file without a machine. |
| Chips | S-DD1 decompression streamed into DMA, SA-1 with its second CPU, bitmap converter and DMA, Super FX (GSU1 and GSU2 maps) with its cache, Cx4, and the µPD77C25 DSP family — DSP-1 and DSP-2 have clean-room command tables, so those games need no firmware. |
| Saves | Cartridge RAM of every board map through `save_data`; save states keep both CPUs, the PPU counters, the DSP's sample phase and any transfer a chip has in progress. |

## Verification and limits

`cargo test --release -p snes` runs the CPU, bus, PPU, APU and chip unit tests and the machine tests,
which assemble their own cartridges and check the whole picture and PCM. Optional fixtures come from
public sources and are fetched, pinned by hash, outside the repository:

```sh
cd cores/snes/tests/roms
sh fetch.sh              # SingleStepTests vectors and gilyon/snes-tests ROMs
python3 fetch-gsu-roms.py  # Krom's 31 GSUTest ROMs and reference pictures
sh fetch-ppu-roms.sh     # builds the Object dropout test (needs git, make, C++, Pillow)
```

With those in place: all 508,400 `SingleStepTests/65816` and 256,000 `SingleStepTests/spc700` cases
pass; `cputest-full` and `spctest` from [gilyon/snes-tests](https://github.com/gilyon/snes-tests)
pass; the 31 [GSUTest](https://github.com/PeterLemon/SNES) ROMs end on images that match the
author's reference pictures in RGB555 for every pixel; and
[Object dropout test v3](https://github.com/undisbeliever/snes-test-roms) exercises the sprite
dropout boundaries through real DMA. The S-DSP is checked sample for sample against bsnes'
`snes_spc` reference under identical writes, and the S-DD1 decoder against Snes9x's independent one.
Commercial games of every supported chip have been run through their menus and into gameplay
(Super Mario RPG, Star Ocean, Yoshi's Island, Mega Man X2, Super Mario Kart, Dungeon Master, Chrono
Trigger, EarthBound and others), with the pictures compared against reference emulators.

Known limits: interrupts are sampled at instruction boundaries, and the auto-joypad read, sprite
evaluation timing and some counter sampling are simplified, so a game can run a frame or two out of
phase with the references. The DSP-1 and DSP-2 tables equal the reference emulators, not measured
hardware. DSP-3 and DSP-4 still need a firmware dump. Not emulated: ST010/ST011/ST018, OBC1,
SPC7110, S-RTC, the Satellaview, Sufami Turbo and Super Game Boy add-ons, MSU-1, the Super Scope
and the Justifier.

## Sources

- [WDC W65C816S datasheet](https://www.westerndesigncenter.com/wdc/documentation/w65c816s.pdf)
- [Fullsnes, hardware documentation by nocash](https://problemkaputt.de/fullsnes.htm)
- [SingleStepTests/65816](https://github.com/SingleStepTests/65816) and
  [SingleStepTests/spc700](https://github.com/SingleStepTests/spc700), MIT
- [gilyon/snes-tests](https://github.com/gilyon/snes-tests), MIT
- [Krom's GSUTest](https://github.com/PeterLemon/SNES),
  [Object dropout test v3](https://github.com/undisbeliever/snes-test-roms), Zlib
- [bsnes' snes_spc S-DSP](https://github.com/bsnes-emu/bsnes), the sample-level reference, and
  [Snes9x](https://github.com/snes9xgit/snes9x), used only as comparison tools outside this repository.
