# Atari Lynx

The experimental `cores/lynx` core runs single-player homebrew built as a
**BLL RAM executable**. Import a `.o` file in the browser or place it in
`/games/lynx/` on the console. To launch a file directly, run
`solhost lynx /games/lynx/Demo.o`. The same executable can use a `.lyx`
extension. Raw cartridge dumps, LNX images, compiler object files and software
requiring the original boot ROM are unsupported.

For a new program, select the [cc65 Lynx BLL linker configuration](https://cc65.github.io/doc/lynx.html)
(`lynx-bll.cfg`). The [BLL header](https://github.com/cc65/cc65/blob/master/libsrc/lynx/bllhdr.s)
has the following layout.

| Offset | Value |
|---|---|
| 0–1 | `80 08` in hex |
| 2–3 | Load and entry address, big-endian |
| 4–5 | Total file length including this header, big-endian |
| 6–9 | ASCII `BS93` |
| 10 onward | Program and data loaded into RAM |

The entry point must be below `$FC00` and the payload must fit in the
remaining address space. The machine starts with cleared RAM, the I/O
registers mapped in and the interrupt vectors in RAM.

## Controls

| Gamepad | Lynx |
|---|---|
| Direction pad | Direction pad |
| Bottom face button | A |
| Right face button | B |
| L1 or Select | Option 1 |
| R1 | Option 2 |
| Start | Pause |

## Emulation and limits

- The 65SC02 runs at a nominal 4 MHz with CMOS addressing, decimal arithmetic
  and IRQs. The [memory map](https://www.monlynx.de/lynx/hardware.html)
  supports RAM under the device registers.
- [Mikey's timers](https://www.monlynx.de/lynx/lynx8.html) drive interrupts,
  scanlines and linked audio counters. The display reads packed 4-bit pixels
  through a 16-entry palette, with a 160 × 102 RGB565 output and optional
  screen flip. Without the display timer pair, the core samples the whole
  display buffer at the end of each host frame.
- The [four audio channels](https://www.monlynx.de/lynx/lynx7.html) support
  programmable feedback, integration, direct output and stereo routing.
  Each 60 Hz host frame returns 800 pairs of samples at 48 kHz.
- [Suzy](https://www.monlynx.de/lynx/lynx6.html) draws linked sprite lists
  when the program starts the sprite engine and yields the bus via
  `CPUSLEEP`. It supports literal and packed data, palette reuse, flipping,
  scaling, stretch, tilt, collisions and the off-screen flag. It also
  provides multiply, accumulate and unsigned division registers.
- Bus timing, sprite costs, some scaling and clipping details, math quirks
  and audio mixing are approximate. The core processes each sprite list in
  one pass and charges the CPU for the work. Excessive lists trigger a fault
  so a malformed program cannot keep the host waiting. Serial networking,
  cartridge hardware, EEPROM and analog audio filtering are absent.
- Quick Resume preserves RAM, CPU and device registers, timer and audio
  phases, pending CPU delay and the picture. Loading checks the program
  fingerprint and state checksum before replacing the running machine.

## Verification

Run `cargo test --locked -p lynx`. Tests use generated programs and data to
check CPU execution, decimal arithmetic, IRQs, display DMA, audio, controls,
sprite lists, malformed inputs and deterministic continuation across saves.

The browser and host checks use [a separate diagnostic](../web/tools/lynx.ts).
It draws a white rocket and stars with Suzy. A turns the blue sky red,
Pause turns it green and both together turn it yellow. Each combination
also selects a different test tone. These checks cover the synthetic
programs only. Compatibility with other homebrew remains unverified.
