# PC Engine CD-ROM²

Sol OS runs **standalone homebrew on a single data track**. Import a `.pcecd` or `.iso`
file containing 2048 bytes per sector (MODE1/2048). The browser recognises the PC Engine
signature at file offset `$820`. The console uses `games/pcecd/`. Controls are the
[same as on PC Engine](pce.md), including Enter for Run.

The Rust entry point is `pce::Pce::new_cd(image)`. The HuC6280, video, PSG and pads are
shared with the cartridge core. An [original boot program](../cores/pce/src/cd/boot.rs)
takes the place of a System Card for the small set of services below. It runs on the
emulated CPU and reads the program through the CD registers. No firmware file is needed.

The `Pce::with_cd_track` constructor takes ownership of a byte buffer or
read-only file mapping and shares it with the drive across resets and restores.

## Run the diagnostic

From the workspace root with Node 22.18 or later, generate a four-sector homebrew image
and run it for twelve frames.

```sh
node --input-type=module -e 'import {pcecd} from "./web/tools/pcecd.ts"; import {writeFileSync} from "node:fs"; writeFileSync("diagnostic.pcecd", pcecd())'
cargo run --release -p pce --example run-pce -- diagnostic.pcecd 12 out.ppm --press run@8:5 --wav out.wav --save-state out.state
```

[The program](../web/tools/pcecd.ts) boots from sector 2, reads the colours and a marker
from sector 3, then turns the backdrop from blue to red while Run is held. The first
three bytes of battery RAM record the boot count, the active-low Run bit and the
marker `$42`. The program also sends the Run bit to the PSG's direct D/A output.

## Preparing a data track

The loader reads the IPL information in sector 1. Sector numbers start at zero.
Sector 0 can be blank. An ISO 9660 directory is unnecessary.

| Offset within sector 1 | Meaning |
|---|---|
| `$00–02` | First sector of the program, most significant byte first |
| `$03` | Number of whole sectors to load, at least one |
| `$04–05` | Logical load address, low byte first |
| `$06–07` | Logical entry point within the loaded program, low byte first |
| `$08–0C` | Banks to map through MPR2 to MPR6 |
| `$20` | ASCII `PC Engine CD-ROM SYSTEM` |

The program must fit within `$2300–$DFFF`. The loader maps I/O at `$0000`, work RAM at
`$2000` and the boot routines at `$E000`. Every page used by program data above `$3FFF`
must map to expansion RAM. The machine starts the program at high speed with interrupts
disabled. Put IRQ2, IRQ1, timer and NMI handler addresses in `$2200–$2207` before using them.

The boot routines provide CD_BOOT, CD_RESET, CD_READ, CD_EXEC, CD_DINFO and basic
AD_RESET, AD_STOP and AD_STAT. For CD_READ (`JSR $E009`), set the sector in
`$20FC–$20FE` from high byte to low, the sector count in `$20F8` and the mode in
`$20FF`. Mode 1 writes to the logical address in `$20FA–$20FB`, modes 2–6 use the
corresponding MPR starting with the physical bank in `$20FA`, and mode `$FF` writes to
the VRAM word address in `$20FA–$20FB`. A successful call returns zero in A. The CD
routines clear the drive's interrupt enables. The
[System Card notes](https://www.zeograd.com/download/pce_bios.html) describe the calling
convention and the [CD BIOS manual](https://www.scribd.com/document/942024379/Hu7-CD-System-BIOS-Manual)
describes the IPL layout.

## CD hardware and saves

| Banks or I/O ports | Function |
|---|---|
| `$68–$7F`, `$80–$87` | 192 KiB of Super CD RAM and 64 KiB of CD RAM |
| `$F7` | 2 KiB of persistent backup RAM. Write `$80` to `$1807` to open it. Reading `$1803` closes it. |
| `$1800–$1804` | SCSI selection, phase, data, ACK, interrupt enable and pending bits, and bus reset |
| `$1808` read | Data with automatic acknowledgement |
| `$1808–$180E` | ADPCM address, sample RAM, DMA, status, control and rate |
| `$18C1–$18C3`, `$18C5–$18C7` | Super CD identification bytes |

The [drive](../cores/pce/src/cd/mod.rs) accepts TEST UNIT READY, REQUEST SENSE, READ(6),
SEEK(6), subchannel Q and directory queries for one track. It schedules sectors at
75 per second. Data ready, transfer completion and ADPCM half and end signals share
IRQ2. A 64 KiB sample buffer feeds a four-bit differential decoder. Its output mixes
with the PSG at 48 kHz stereo. The [PCEdev memory map](https://pce.nesdev.org/wiki/CPU_memory_map),
[LLVM-MOS CD notes](https://www.llvm-mos.org/wiki/PCE_target) and
[CD register table](https://emuforge.org/emulators/pcemu/docs/hw/cdrom/) cover the
banks and interface registers.

Quick Resume stores the machine, including pending handshakes, sector offsets, transfer
timing, backup RAM and decoder state. The `SOLCD` version 1 state identifies the complete
data track by its fingerprint and omits the track itself. Reset preserves backup RAM.
Other discs and the PC Engine and SuperGrafx layouts are rejected on state load.

## Verification and limits

`cargo test --release -p pce` includes [CD register tests](../cores/pce/src/cd/tests.rs)
and [generated homebrew tracks](../cores/pce/tests/cd.rs). These exercise requests and
acknowledgements, IRQ2 handlers, CPU and DMA reads, work RAM boot, bank changes, VRAM
writes, pad input, audio, battery saves and deterministic resume during playback.

Support has been checked with these diagnostics. Commercial game compatibility is
unverified. Programs requiring the complete System Card, IPL splash graphics or sound,
Arcade Card, CD-DA tracks, CUE/BIN or CHD images are outside this implementation.
The model approximates drive timing, ADPCM DMA and sample playback. It omits mechanical
seek delays, audio fading and the full set of System Card handlers.
