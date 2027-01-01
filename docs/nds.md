# Nintendo DS

Sol OS runs Nintendo DS cards on the console and in the browser. The native
library reads unpacked `.nds` and `.srl` files from `games/nds`. You can also
upload one through the console's web panel. In the browser edition, add the
same files to the local library. Both editions identify cards by the four
characters at offset `0x0C`, so a trimmed image can keep its catalogue title.

The core boots the two programs from the card with generated firmware settings
and built-in BIOS services. It needs no external BIOS or firmware. Both
256 × 192 screens appear one above the other. The lower screen accepts touch.

## Controls

| Device | Move the stylus | Touch or drag |
| --- | --- | --- |
| Console controller | Left stick, right stick for fine adjustment, or LT + D-pad | Hold RT |
| Browser controller | LT + D-pad | Hold RT |
| Browser keyboard | Hold 1 and use the arrows | Hold 3 |
| Mouse, pen or finger | Point at the lower screen | Press or drag on it |

The D-pad sends directions to the game when LT is up. The shoulder
buttons are L and R. In the browser, Tab still fast-forwards during DS games.

## Saves

Use the in-game save command for a cartridge save. Sol recognises EEPROM,
flash and FRAM. A manual state or Quick Resume also keeps CPU, video, audio,
timers and cartridge protocol state. Each profile has its own saves. The
browser stores the game in IndexedDB as a Blob and transfers the buffer to
the worker on startup. The native host maps images larger than 128 MiB
from the card so a 512 MiB game does not need an equally large RAM buffer.

On the console the RetroAchievements integration reads main RAM and ARM9
data TCM. It identifies a game from its header, ARM9 and ARM7 programs and
icon block. Achievements depend on the exact edition and available sets.

## Core

`cores/nds` contains the ARM946E-S and ARM7TDMI interpreters, ARMv7 and
AArch64 dynamic recompilers, the memory bus, timers, DMA, interrupt handling,
IPC, SPI, real-time clock and stereo mixer. The scheduler accounts for the
two clocks at a 2:1 ratio. The 2D engines draw backgrounds and objects, with
windows, blending and display capture. The geometry engine and software
rasterizer handle 3D polygons, textures and depth. Native builds can spread
rendering across threads. WebAssembly runs the interpreter and renders
in the game worker without shared memory.

Compatibility varies by game. DSi mode, Wi-Fi play and 3D anti-aliasing are
unavailable. The Zero 2 W can fall below real time in demanding scenes.

## Verification

Run the following from the repository root. The Rust and browser tests build
small test cartridges in memory.

```sh
cargo test --locked -p nds
cargo test --locked -p solhost -p solui -p solweb --test nds
cargo build --locked --release --target wasm32-unknown-unknown -p solweb -p sol-netplay
pnpm --dir web types
pnpm --dir web test
```

With your own cards, the runner accepts button and stylus input and can
export a stacked picture, stereo audio and a state.

```sh
cargo run --release -p nds --example run-nds -- game.nds 600 /tmp/nds.ppm \
  --press start@300:6 --touch 128,96@450:6 --wav /tmp/nds.wav --frame-times
python3 cores/nds/tools/nds-check.py ROMDIR --frames 300
python3 cores/nds/tools/nds-gate.py ROMDIR --realtime
python3 cores/nds/tools/nds-gate.py ROMDIR --gameplay --realtime
```

The picture checks use Pokémon Black Version 2 (USA, Europe) and
Scribblenauts Collection (USA). The first run compares 30 pictures during
startup. The gameplay run starts new profiles, reaches the starting room
and the camera tutorial, saves, boots each game again and compares four
more pictures. It uses temporary save files. A missing game is skipped.
The repository contains only the input scripts and expected digests.

`--realtime` runs each game separately and requires an average of at least
60 fps with at least 99% of frames within 16.7 ms. The frame timer measures
the core with audio and both screens. For board timings, compile the runner
for that board, keep the images on it and run this from the developer machine.

```sh
python3 cores/nds/tools/nds-gate.py /games/nds --ssh root@BOARD \
  --runner PATH --runner-arg=--jit --realtime
```
