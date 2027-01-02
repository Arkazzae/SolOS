# Bandai WonderSwan

The experimental `cores/ws` core runs single-player homebrew from raw
`.ws` and `.wsc` cartridges. Import the file in the browser or place it
in `/games/ws/` on the console. To start a program directly, run
`solhost ws /games/ws/Demo.ws`.

## Cartridge format

The core expects 64 KiB to 16 MiB in whole 64 KiB banks. It reads the
[16-byte footer](https://ws.nesdev.org/wiki/ROM_header) at the end of the
file. Byte 0 must be a far jump (`EA`). Byte 7 selects the monochrome
or Color model. The cartridge begins execution at physical address
`FFFF0` with cleared RAM and no boot ROM. Programs should set their own
stack, segment registers, palettes and interrupt vectors.

The core accepts mapper IDs 0 and 1 and implements their
[common bank registers](https://ws.nesdev.org/wiki/Mapper) at `C0–C3`.
It uses the actual file length and pads non-power-of-two images at the
beginning. It does not enforce the footer checksum. Save types 1 and 2
provide 32 KiB of SRAM. Types 3, 4 and 5 provide 128, 256 and 512 KiB.
The loader rejects cartridges declaring EEPROM.

## Controls

| Gamepad | WonderSwan |
|---|---|
| Up, right, down, left | X1, X2, X3, X4 |
| Top face button, R1, left face button, L1 | Y1, Y2, Y3, Y4 |
| Bottom face button | A |
| Right face button | B |
| Start | Start |

The [keypad matrix](https://ws.nesdev.org/wiki/Keypad) is sampled once
per frame. The picture stays in landscape orientation.

## Emulation and limits

- The [V30MZ](https://ws.nesdev.org/wiki/NEC_V30MZ) interpreter handles
  segmented addressing, integer arithmetic, calls, string and port
  operations, interrupts and halt. Unsupported instructions report a
  fault with the physical address. CPU timings and initial registers
  are approximate.
- [Scanline timing](https://ws.nesdev.org/wiki/Timing) uses 256 CPU clocks
  per line and a fixed 159 lines per frame, about 75.47 Hz. The core
  supports line compare, vertical blank, keypad and both timer interrupts.
- The [display](https://ws.nesdev.org/wiki/Display) produces 224 × 144 RGB565
  pixels. Both scrolling tile maps, windows, flips and up to 32 sprites
  per line are supported. Color mode adds 64 KiB RAM, 12-bit palette
  colors and planar or packed 4-bit tiles. General DMA copies words in
  one pass and charges the CPU for the transfer. Display changes within
  a line and exact bus contention are approximated.
- The [sound unit](https://ws.nesdev.org/wiki/Sound) mixes four wavetable
  channels with stereo volume, channel 2 PCM, channel 3 sweep and
  channel 4 noise. Color cartridges can stream channel 2 PCM with
  [sound DMA](https://ws.nesdev.org/wiki/DMA). Output is 636 stereo
  sample pairs per frame at 48 kHz. Speaker gain and filtering are
  approximate.
- Hyper Voice, internal EEPROM, RTC, serial communication, custom
  cartridge hardware and LCD segment icons are unsupported.
- Quick Resume includes the CPU, RAM, SRAM, ports, pending timing,
  buffered sprites, picture and audio phases. Loading verifies a
  cartridge fingerprint and state checksum before replacing the machine.

## Verification

Run `cargo test --locked -p ws`. Generated cartridges exercise the CPU,
interrupts, graphics, banking, saves, sound, DMA and deterministic resume.
The [browser and host diagnostic](../web/tools/ws.ts) draws a swan on a
mountain lake. Hold A or Start to invert the shades and raise the tone.
Release the button to return to daylight. Compatibility with other
programs remains unverified.
