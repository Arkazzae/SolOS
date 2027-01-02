# Sega Dreamcast

Dreamcast is experimental on the native console and in the browser. The core
boots the executable named by IP.BIN with built-in BIOS services. It emulates
the SH-4, Holly, PowerVR2, AICA and Maple. It mixes the voices sent directly
to the output. DSP effects are missing. Expect slow scenes and audio gaps.

The PowerVR2 YUV converter accepts 4:2:0 and 4:2:2 macroblocks through
channel 2 DMA and SH-4 store queues. It writes packed UYVY textures to video
RAM and signals completion when the last block arrives.

## Games

On the console, put an unpacked GD-ROM CHD in `games/dc/` or add it through
the web panel. The scanner also accepts `games/dreamcast/`. Open **Library →
Dreamcast**. A development system with a display can launch the game directly.

```sh
cargo run --locked --release -p solhost -- dc games/dc/Game.chd
```

In the [browser](../web/README.md), choose a CHD v5 or a single-track ISO
with 2048-byte sectors, IP.BIN at sector zero and a directly bootable SH-4
program. For GD-ROMs the boot sector is on the last data track. The initial
import reads the entire file. On launch the worker reads ranges from the local
library. The browser uses the interpreter and a single rendering thread.
The native host enables the SH-4 recompiler on AArch64.

## Controls and saves

Connect up to four pads. Use the left stick, D-pad, A/B/X/Y, analog triggers
and Start. On the browser keyboard use I/J/K/L for the stick, arrows for the
D-pad, Z/X/A/S for A/B/X/Y, 1/3 for L/R and Enter for Start.

Each game and profile has one 128 KiB VMU in port A1. The console web panel
can import and export the complete card as a `.vmu` file. **Quick Resume and
manual states restore the VMU too.** Loading an older state rolls back later
in-game saves. To use a newly imported VMU, start the game from boot.

Snapshots include pending graphics commands, partial YUV transfers, audio
voices, timers, memory and controller devices. Older snapshots still load.
Keep the same disc available. The loader checks the format version,
checksum and disc identifiers before replacing the machine.

## Checks

```sh
cargo test --locked -p dreamcast
SOL_DC_DISCS=/path/to/discs cargo test --locked -p dreamcast --test disc
cd web
pnpm test
pnpm check -- dc=/path/to/Game.chd 600
```

The optional disc test looks for `crazy-taxi.chd` and `crazy-taxi-2.chd`.
The [web setup](../web/README.md) builds the WebAssembly module used by both
browser tests and the comparison with the native build. The browser test
generates its own ISO and changes a VMU byte between sessions to check both
restores. No retail discs are included.
