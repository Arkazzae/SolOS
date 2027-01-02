# Sega Saturn

The experimental Saturn core runs in the native host and the browser. It includes a BIOS
written in Rust. No separate BIOS file is required.

## Playing a disc

Put an unpacked image in `/games/saturn/` on the console, upload it in the console's web
panel or choose it in the [browser library](../web/README.md). Both libraries accept
a single data track in ISO (2048-byte sectors) or BIN (2352-byte sectors), or a CHD v5
CD image. Use CHD to keep the track table and audio tracks together. The browser keeps
one full image in worker memory while playing. Disc swapping and loose CUE sets are
unavailable in the libraries.

Each game has 32 KiB of internal backup RAM per profile. Starting over keeps that RAM.
Quick Resume and manual slots also restore the RAM as it was at the time of the snapshot.
The CD image stays outside the snapshot and must still be available.

| Saturn | Standard pad | Keyboard |
|---|---|---|
| D-pad | D-pad | Arrows |
| A, B, C | Left, bottom, right face buttons | A, Z, X |
| X, Y, Z | Left bumper, top face button, right bumper | Q, S, W |
| L, R | Left and right triggers | 1, 3 |
| Start | Start | Enter |

Two digital pads are supported. The keyboard controls player one in the browser.

## Implementation and tests

`cores/saturn` runs two SH-2 interpreters, the SCU, SMPC and CD block, software VDP1 and
VDP2 graphics, and the SCSP with a 68000 sound CPU in `shared/m68k`. Audio is stereo at
44.1 kHz. The renderer and sound emulation are experimental. Speed depends on the game
and the device. No performance measurements on ARM boards are available for this port.

VDP2 supports the [mosaic effect](https://antime.kapsi.fi/sega/files/ST-058-R2-060194.pdf#page=135)
on NBG0–3 and horizontal mosaic on RBG0. Each enabled plane repeats the upper-left
dot of each block. Windows and sprites retain their original resolution. Quick Resume
uses the existing VDP2 registers, so older snapshots need no conversion.

Run `cargo test -p saturn -p m68k` for the machine tests. The native integration test
in `host/tests/saturn.rs` generates an ISO and checks saves across four host processes.
The [browser tests](web.md) use a boot counter to verify backup RAM and state restores.
For a disc you own, compare 600 frames of native and WebAssembly output from `web/`
with `pnpm check -- saturn=/path/to/game.iso 600`.

Bumpmap and the Gouraud-shaded cloth demo ran from ISO. A CHD of the cloth demo
and the first data track of Sonic R (Europe) also resumed offline in Chromium.
Testing the data track alone does not cover CD audio or a full race.
