# Sega CD / Mega-CD

`cores/segacd` runs homebrew from a single plain data track. Supply an ISO
or SCD with 2048-byte sectors, or a raw BIN or IMG with 2352-byte sectors.
The first user data must begin with `SEGADISCSYSTEM`. The library accepts
bytes through `segacd::SegaCd::new` and implements `retro::Machine`.
It opens no files and needs no external BIOS. Use `SegaCd::with_track`
to transfer ownership of a buffer or file mapping without copying the data.

## Try it

Run the tests and make a short diagnostic disc from the repository root
with Rust and a Node version supporting TypeScript.

```sh
cargo test -p segacd
node --input-type=module -e '
  import {segacd} from "./web/tools/segacd.ts"
  import {writeFileSync} from "node:fs"
  writeFileSync("orbit.scd", segacd())
'
```

Open `orbit.scd` in the Sega CD player. The sub CPU reads the ship and
stars from sector 16 into Word RAM. The main CPU uploads them to the
VDP and scrolls the star field. Fly with the D-pad and hold B to change
the ship's colour and raise the engine pitch. The first byte of backup
RAM counts cold boots. Restoring a saved game keeps the same count.

Both pads use the Mega Drive layout. West, South and East are A, B and C.
L1, North and R1 are X, Y and Z. Select is Mode and Start is Start.

## Hardware and boot path

- The two 68000s share the `m68k` interpreter. The sub CPU runs at
  12.5 MHz. The Mega Drive side reuses the Mode 5 VDP, YM2612, PSG,
  Z80 and six-button controllers. Output is RGB565 and 48 kHz stereo.
- The loader reads the IP and SP descriptors at offsets `$30` and
  `$40` in the first 16 sectors. A direct IP at `$200` starts in
  main RAM at `$FF0000`. The extended layout retains the first
  `$600` bytes before the continuation. A blank prefix starts the
  continuation directly. The SP module loads at `$6000` in sub CPU
  program RAM. Its relative table at the offset in `SP+$18` supplies
  initialisation, main and level 2 callbacks.
- The gate array provides program RAM banking and protection, reset
  and bus request, command and status words, flags, timers and
  interrupts. The 256 KiB Word RAM switches between unified ownership
  and two 128 KiB banks with dot and cell views. The graphics unit
  reads per-line trace vectors, transforms 16- or 32-pixel stamps,
  writes packed tiles and raises level 1 on completion.
- The drive queues up to five sectors at 75 sectors per second. The
  `$5F22` sub CPU service handles ROMREAD, ROMREADN, ROMREADE,
  ROMSEEK, pause, CDC status, selection, transfer and acknowledgement.
  There is also a partial CDD command interface and a 16 KiB CDC ring
  with CPU data ports and DMA to program RAM, Word RAM and PCM.
- The eight-channel RF5C164 uses 64 KiB of banked sample memory with
  loop markers, level, pan and fractional pitch. Save states retain
  CPU timing, device state, in-flight operations and RAM. They check
  the disc fingerprint and state checksum before replacing the
  machine. The host can also persist 8 KiB of backup RAM separately.

## Limits

Only synthetic homebrew has been tested. There is no full BIOS,
boot menu, backup filesystem service, audio track playback, CUE or
CHD support. Programs that depend on additional firmware calls or
precise drive and bus timing can fail. The drive omits mechanical
latency, error correction and subcode. The CDC, graphics unit and DMA
use approximate timings. The PCM mixer holds each sample between chip
ticks. The [Mega Drive](md.md) video and FM limitations apply as well.

The register layout follows the [Mega-CD Hardware Manual](https://segaretro.org/images/5/51/Mega-CD_Hardware_Manual.pdf).
The boot callbacks and high-level data services follow the
[Mega-CD BIOS Manual](https://segaretro.org/images/archive/4/44/20190509114241%21MCDBios.pdf).
The [LC8950 and LC8951 design manual](https://segaretro.org/images/5/55/Sanyo_LC8950_%26_LC8951.pdf)
describes the CDC register interface.
