# Super Nintendo

The native host, the [browser](web.md) and the [headless runner](../cores/snes/examples/run-snes.rs)
share the same Super Famicom / Super Nintendo core. Ordinary cartridges and DSP-1 through DSP-4
games run without a BIOS. The [firmware table](#cartridge-firmware) and
[adapter guide](#adapters-and-media) cover the boards that take extra files.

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
drawing threads, and `--firmware CHIP.rom` supplies the board or adapter firmware.
`--spc FRAME:OUT.spc` writes the sound CPU's state as an SPC file, and
[`play-spc`](../cores/snes/examples/play-spc.rs) plays such a file on this core.

## Cartridge firmware

Put each image beside the game file or its archive. The headless runner takes an explicit
`--firmware PATH`. The library accepts the same bytes through `Snes::with_firmware`.

| Host file | Required | Layout |
|---|---|---|
| `dsp3.rom`, `dsp4.rom` | No | 8 KiB NEC dump or the older 10 KiB padded format |
| `st010.rom` | No | 48 KiB of 24-bit instructions then 4 KiB of 16-bit data |
| `st011.rom` | Yes for ST011 | Same 52 KiB format as ST010 |
| `st018.rom` | Yes for ST018 | 128 KiB of ARM program then 32 KiB of data, little-endian |

The host uses the built-in DSP-1 and DSP-2 commands. The runner and library can also
use images for those chips. Resume a state with the same firmware configuration.

## Adapters and media

Keep extra files next to the game or its archive. For a game in `Title.zip`, use
`Title` as the base name for the files below. Supply your own firmware and media.

| Device | What to launch in Sol OS | Files beside it |
|---|---|---|
| Super Game Boy | `Title.sgb` in the Game Boy library | Optional SNES system image `sgb.rom` |
| Sufami Turbo | `Title.st` in the SNES library | 256 KiB `sufami.rom` and an optional second cartridge `Title.slot-b` |
| Satellaview | `Title.bs` in the SNES library | 1 MiB `bsx.rom` |
| MSU-1 | An MSU-1 enabled SNES game such as `Title.sfc` | `Title.msu` and numbered tracks such as `Title-1.pcm` |

In the [browser](../web/README.md), select the cartridge and its companion files in one
import. The browser keeps them locally and offers Super Game Boy as a separate system.
MSU-1 and light gun controls are available on the native host only.

**Super Game Boy.** The host checks the extension of the game inside an archive.
Set `SOLHOST_SGB=1` to force the adapter for a compatible Game Boy game or
`SOLHOST_SGB=0` to use the handheld alone. The built-in adapter runs the Game Boy
core with SGB2 startup registers. It handles palettes, tile attributes, borders,
screen masks and up to four pads on a 256×224 display. It plays Game Boy audio.
VRAM transfers sample the following frame. Custom SNES programs, OBJ transfers and
SGB sound commands need the system ROM.

With `sgb.rom`, the SNES and Game Boy CPUs run together. The ICD2 interface passes
packets, LCD tiles and controller data between them. The Game Boy starts after
boot, so the interface supplies the six cartridge header packets. Use the same
adapter mode and firmware when resuming a snapshot. Battery saves use the Game
Boy cartridge format in both modes.

**Light guns.** Set `SOLHOST_SNES_GUN` to `scope`, `justifier`, `justifiers` or
`off`. OBC1 games select Super Scope by default. The first pad aims the gun and
the second aims the pink gun in two-player mode. The next pad controls port 1.
Aim with the D-pad or left stick and fine-tune with the right stick. Press RT or
the bottom face button to fire. Hold LT or the right face button to aim off
screen. Menu sends Pause or Start. On Super Scope, LB or the left face button
sends Cursor and holding RB or the top face button enables Turbo. The host draws
the sights over the picture. The core latches beam coordinates at the target
without simulating CRT brightness.

**Sufami Turbo.** Slot B takes a raw cartridge. Both battery memories share one
save, in A then B order. Keep the same pair together or use separate game paths
for different pairs. Legacy combined images contain their own base ROM.

**Satellaview.** The save contains 32 KiB of SRAM followed by the writable memory
pack. The source image stays unchanged. The receiver supplies local time and
accepts external frames through `Snes::receive_satellaview_frame`. Only Type 1
flash is modelled. Live broadcasts and SoundLink audio are unavailable.

**MSU-1.** An empty `.msu` file enables audio-only use. Tracks open on demand
and use the MSU1 header, a little-endian loop point and 44.1 kHz stereo samples.
The mixer resamples them to 32 kHz. Keep the same files available on resume.

The headless runner takes explicit paths for the adapters. MSU-1 discovery
uses the same naming rules as the host.

```sh
run-snes sgb.rom 120 out.ppm --sgb Title.gb
run-snes Title.st 120 out.ppm --firmware sufami.rom --slot-b Other.st
run-snes Title.bs 120 out.ppm --firmware bsx.rom
```

## The core

`Snes::new(rom)` picks the board (LoROM, HiROM, ExHiROM and the extended maps), the region and the
cartridge chip from the header; `Snes::with_firmware(rom, firmware)` also takes a µPD7725 dump for a
DSP-n game. Call `run_frame([pad1, pad2])` with the held button bits (`snes::A`, `snes::B`, …), or
`run_frame_players` with five pads for the Multitap; `set_mouse` plugs one in. Read `width()` and
`height()` each frame — hires is 512 wide and interlace up to 478 lines — `frame()` for packed
RGB555 pixels, and `audio()` for interleaved stereo at 32 kHz. `save_data()` and `load_save_data()`
carry the cartridge RAM; `save_state()` and `load_state()` keep the CPU, bus, video, sound and the
chip, and a load checks the ROM hash before replacing a running machine.

| Component | Behavior |
|---|---|
| CPU and timing | 65C816 at 3.58 MHz with the hardware's access times, WRAM refresh and an event deadline for the next bus duty. DMA moves whole runs of bytes; HDMA runs per scanline. Long DMA halts the CPU and defers the NMI, as the chip does. |
| Video | Modes 0–7, including Mode 7 with its rotation, fixed colour, the two windows, colour math with saturation and half, mosaic, pseudo-hires, interlace and mid-frame resolution changes. Drawing can run on up to two threads. |
| Sound | SPC700 sound CPU with IPL, timers and the shared-RAM writes, driving an S-DSP with BRR voices, the FIR echo filter and its sampling model. `render_spc` plays an `.spc` file without a machine. |
| Chips | S-DD1, SA-1, Super FX, Cx4 with an ARMv7 recompiler, DSP-1 to DSP-4, OBC1, ST010, ST011, ST018, SPC7110, S-RTC and RTC-4513. |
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

To run the optional bus and adapter probes, set `SNES_DSP_LOG` to a DSP-2 bus log,
`SNES_DSP3_INTRO` to Overload's `dsp3-intro.txt` and `SGB_TEST_ROMS` to a folder containing
`boot_regs-sgb.gb`, `boot_regs-sgb2.gb`, `command_mlt_req.gb` and
`command_mlt_req_1_incrementing.gb`. Run `cargo test --release -p snes --lib -- --include-ignored`
from the workspace root with the other fixtures in place.

Interrupt sampling and sprite evaluation timing can differ from hardware. The built-in
DSP-3, DSP-4 and ST010 commands answer immediately. DSP-3 assumes the observed map format
and DSP-4 approximates sprite limits and road interpolation. ST018 lacks the timer IRQ and
legacy 26-bit modes. Flash and cartridge clock timing, SGB mixing and gun calibration still
need hardware comparisons.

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
- Pan Docs on [SGB packets](https://github.com/gbdev/pandocs/blob/master/src/SGB_Command_Packet.md),
  [multiplayer](https://github.com/gbdev/pandocs/blob/master/src/SGB_Command_Multiplayer.md)
  and [VRAM transfers](https://github.com/gbdev/pandocs/blob/master/src/SGB_VRAM_Transfer.md).
  The probes use [SameSuite](https://github.com/LIJI32/SameSuite/tree/master/sgb)
  and the [Mooneye test suite](https://github.com/Gekkio/mooneye-test-suite/).
- [BS-X registers](https://wiki.superfamicom.org/bs-x-mmio),
  [Satellaview header](https://wiki.superfamicom.org/bs-x-satellaview-header),
  [MSU-1 notes](https://zumi.neocities.org/stuff/msu1_notes/) and
  [Super Scope](https://snes.nesdev.org/wiki/Super_Scope).
- [ST010 command registers](https://wiki.superfamicom.org/st010),
  [ST018 communication and memory layout](https://github.com/gufranco/snes-st-python/blob/main/OPEN-QUESTIONS.md)
  and [ARM60 timing](https://3dodev.com/_media/documentation/hardware/arm60_datasheet_-_gec_plessey_semiconductors.pdf#page=65).
- [SPC7110 reference model and measurements](https://github.com/gufranco/snes-spc7110-python/blob/f8e36fb8f3109e50553c781920621fd29facf970/OPEN-QUESTIONS.md)
  and [Epson RTC-4513 application manual](https://download.inventronik.de/Legacy/MiniFlex/datasheets/rtc4513.pdf).
- Overload's [DSP-3 protocol](https://www.crazysmart.net.au/dsp/dsp3.html)
  and [SD Gundam GX bus capture](https://www.crazysmart.net.au/dsp/logs/dsp3-intro.rar).
- [DSP-4 firmware measurements](https://github.com/MaChInEgUn3/tg3000-decomp/blob/efb5c13c2d627dd12fec9feb0c22238ad67c839b/docs/DECISIONS.md)
  and [Championship input sequence](https://github.com/MaChInEgUn3/tg3000-decomp/blob/efb5c13c2d627dd12fec9feb0c22238ad67c839b/tools/bench/movies/race1.txt).
