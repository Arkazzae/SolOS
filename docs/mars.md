# Sega 32X

The [mars core](../cores/mars/src/lib.rs) runs raw, big-endian `.32x` homebrew cartridges
up to 4 MiB. It uses both SH-2 processors, the Mega Drive's 68000 and Z80, and the two video
systems. The browser and console use the same Rust `retro::Machine` interface.

## Try the diagnostic

The [test cartridge](../web/tools/mars.ts) contains original machine code and artwork.
With Node.js 24, run this from the workspace root to create a cartridge in the current
directory. The command leaves any existing file with the same name untouched.

```sh
node --input-type=module -e '
  import { writeFileSync } from "node:fs"
  import { mars } from "./web/tools/mars.ts"
  writeFileSync("sol-pad.32x", mars(), { flag: "wx" })
'
```

Open `sol-pad.32x` in the browser or put it in `games/mars/` on the console. The first
SH-2 copies a packed pixel image from SDRAM to the drawing buffer. The second drives the
stereo PWM unit. Hold **B** or **Start** to turn the orange planet turquoise and double
the test tone's frequency. Release the button to restore the initial color and pitch.
The 68000 reads the controller and relays its state to both processors.

Two six-button pads are connected. The left, bottom and right face buttons map to A, B and C.
The left shoulder, top face button and right shoulder map to X, Y and Z. Select is Mode.

## Application entry

`mars::Mars::new(image)` starts at the application handoff. No external firmware is needed.
Use a 32X system identifier in the cartridge header or a module name beginning with `MARS`
at offset `$3C0`. The loader uses the user header described in section 5.1 of Sega's
[32X Hardware Manual](https://consolemods.org/wiki/images/e/e9/32X_Hardware_Manual_1994_Sega_text.pdf#page=80).
Fields are big-endian 32-bit integers.

| ROM offset | Value |
|---|---|
| `$3D4` | Initial program offset in the cartridge |
| `$3D8` | Destination offset in 256 KiB of shared SDRAM |
| `$3DC` | Transfer length in bytes, aligned to four bytes like both offsets |
| `$3E0`, `$3E4` | Master and slave entry addresses in SDRAM or ROM |
| `$3E8`, `$3EC` | Master and slave vector base addresses |

The 68000 starts at `$880800`. Exceptions use the cartridge jump table at `$880200`.
The adapter starts enabled with both SH-2s running, the 68000 holding video access and
`M_OK` and `S_OK` in the communication registers. The loader assumes this startup convention.
It does not execute a hardware power-on sequence or boot ROM.

## Timing, output and saves

The scheduler interleaves all four CPUs in 15 slices per scanline. A line lasts 3420
master clocks. The region header selects NTSC with 262 lines or PAL with 313 lines.
The output is 320 × 224 RGB565, or 320 × 240 with the PAL 240-line bit set. The 32X
mixer combines the Mega Drive's background, planes and sprites with packed pixel, direct
color or run-length graphics. It uses each Mega Drive pixel's coverage before palette
lookup. Both framebuffers support the overwrite aperture, swaps at blanking and auto-fill.

The 48 kHz stereo output mixes the 32X PWM channels with the Mega Drive PSG and YM2612.
Quick Resume records CPU and device state, RAM, both framebuffers and pending transfers.
A version, cartridge fingerprint and payload checksum protect against accidental mismatches
and corruption. The next frame regenerates the displayed picture and audio. Parallel
cartridge RAM declared by the `RA` header has a separate persistent save, up to 128 KiB.

## Verification and limits

Run `cargo test -p mars` for the synthetic cartridge, processor communication, DMA,
interrupts, rendering, sound, SRAM and deterministic replay checks. Testing has used
original diagnostics. Compatibility with commercial cartridges is unverified.

Bus wait times, blanking, DMA timing and PWM mixing are approximate. The SH-2 data
array is accessible, but cache tags, coherency, the serial link and exact contention
between the CPUs are unimplemented. Cartridge support excludes copier formats, special
mappers, serial EEPROM and CD-based 32X software.
