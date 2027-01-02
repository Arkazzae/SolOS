# Neo Geo AES

The experimental `cores/neogeo` core runs plain NTSC homebrew cartridges.
Import a `.neo` file in the browser or place it in `/games/neogeo/` on the
console. To run one directly, use `solhost neogeo /games/neogeo/Demo.neo`.
No firmware is required.

## Cartridges and startup

The [NeoSD v1 container](https://pkg.go.dev/github.com/bodgit/terraonion/neo)
starts with a 4096-byte header. The first four bytes are `4E 45 4F 01` in
hex. Six little-endian 32-bit sizes follow in this order. The regions must
fill the rest of the file exactly. Only the P region is required.

| Region | Purpose | Core limit |
|---|---|---|
| P | 68000 program in CPU order or byte-swapped within words | 9 MiB |
| S | Fixed layer, 32 bytes per 8 × 8 tile | 128 KiB |
| M1 | Z80 program | 4 MiB |
| V1 | ADPCM-A samples, also used by B if V2 is empty | 16 MiB |
| V2 | Separate ADPCM-B samples | 16 MiB |
| C | Byte-interleaved pairs of sprite ROMs, 128 bytes per tile | 128 MiB |

A freestanding program can use a reset vector pointing into the first MiB
of P. The initial stack must be aligned in work RAM or at its upper boundary.
The core also accepts the [cartridge entry convention](https://wiki.neogeodev.org/index.php/68k_program_header)
with reset vector `$C00402`, `NEO-GEO` at `$100` and an absolute long jump
at `$122`. The [USER routine](https://wiki.neogeodev.org/index.php/USER_subroutine)
gets request 0 at startup. Returning through `SYSTEM_RETURN` advances to
request 1 if the cartridge asks to draw its own logo, then request 2.

The core implements a subset of [AES system calls](https://wiki.neogeodev.org/index.php/BIOS_calls)
for interrupt acknowledgement, controller polling, clearing sprites and
text, and queued VRAM output. The [message queue](https://wiki.neogeodev.org/index.php/MESS_OUT)
handles commands 0–7 and A–D with at most five nested calls and a limit of
8192 command and data steps per invocation. Unsupported calls can stop the
program. There is no system font, card manager, calendar, arcade mode or CD
drive. Special cartridge hardware, encrypted data and split arcade ROM sets
are unsupported.

## Controls and saves

Both players have independent controllers. Use the D-pad for movement,
the bottom, right, left and top face buttons for A, B, C and D respectively,
and Start and Select for the corresponding AES buttons.

The host saves a raw 2 KiB [memory card](https://wiki.neogeodev.org/index.php/Memory_card)
per cartridge. It starts erased. Programs can access it through the low
byte of word transfers at `$800000` after unlocking writes. Quick Resume
and manual states include the card, picture, both CPUs, RAM, video and
audio registers, timers and synthesis phases. The loader checks cartridge
identity, the state checksum and device bounds before replacing a machine.

## Emulation and limits

- The shared 68000 and Z80 interpreters alternate in 96-master-clock
  slices. The [NTSC AES clock](https://wiki.neogeodev.org/index.php/Framerate)
  yields about 59.6 frames per second. VBlank and raster timer interrupts
  have separate pending flags. The program bus has mirrored work RAM and
  a selectable one-MiB window at `$200000`.
- The 320 × 224 RGB565 renderer draws up to 96 [sprite strips](https://wiki.neogeodev.org/index.php/Sprites)
  per line with chaining, flips, shrinking and auto-animation. The
  [FIX layer](https://wiki.neogeodev.org/index.php/Fix_layer) draws last.
  Vertical shrink uses calculated line selection. Mid-line changes, video
  bus contention, shadows and the analogue palette are approximate.
- The Z80 runs the cartridge's sound driver with [banked ROM and I/O](https://wiki.neogeodev.org/index.php/Z80_port_map).
  The [YM2610](https://wiki.neogeodev.org/index.php/YM2610_registers) model
  mixes SSG tones, noise and envelopes, four FM channels and both ADPCM
  formats into 48 kHz stereo. FM synthesis, sample timing and levels are
  approximate. LFO, detune, key scaling and special FM modes are absent.

## Verification

Run `cargo test --locked -p neogeo` from the workspace. The tests generate
small cartridges and exercise CPU execution, two-player input, interrupts,
memory mapping, graphics, sound, malformed data and deterministic resume.

The browser and native checks share [a separate diagnostic](../web/tools/neogeo.ts).
It draws a sunset using chained sprites and captions using FIX tiles.
Move the sun with either D-pad. Hold A or Start to turn it green and raise
the test tone. A counter in the first byte of the memory card increments
on each cold boot. Validation covers these original diagnostics only.
Compatibility with third-party software remains unverified.
