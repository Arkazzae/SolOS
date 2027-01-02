# Nintendo Virtual Boy

The experimental `cores/vb` core runs single-player homebrew from raw `.vb`
or `.vboy` cartridges. Import a file in the browser or place it in
`/games/vb/` on the console. To start one directly, run
`solhost vb /games/vb/Demo.vb`. No BIOS is required.

The loader accepts power-of-two images from 1 KiB to 16 MiB. The V810
executes instructions at `0xfffffff0`, which maps to the last 16 bytes of
the image. The loader rejects an all-zero or all-ones reset vector. These
checks cannot identify every invalid image. When building homebrew, put
any padding **before** the header and vectors so the reset code stays in
the correct place.

## Controls

| Gamepad | Virtual Boy |
|---|---|
| Direction pad | Left direction pad |
| Bottom and right face buttons | A and B |
| L1 and R1 | L and R |
| Top and left face buttons | Right pad up and left |
| L2 and R2 | Right pad down and right |
| Start and Select | Start and Select |

## Emulation and limits

- The interpreter runs the V810 instruction families, including bit strings,
  floating-point operations and Nintendo extensions. It models exception
  vectors, interrupt priority, the 20/100 µs timer and automatic and
  software-clocked controller reads. Timing uses nominal instruction costs
  at 20 MHz. It omits cache and bus contention. Floating-point flags,
  exception edge cases and overlapping bit strings are approximate.
- The VIP has two pairs of 384 × 256 column-major frame buffers. Programs
  can write them directly or draw backgrounds, horizontal offsets, affine
  worlds and object groups in eight-row strips. The core renders both
  eyes with parallax. The host displays the **left eye** in red and black
  at 384 × 224 and 50 Hz. It samples that buffer at the end of the left
  scan. Brightness, column repetition and [drawing time](https://skyfloogle.github.io/vip-timing/)
  are approximations. There is no stereoscopic display mode.
- The VSU mixes five wavetable voices and one noise channel, with stereo
  levels, envelopes and channel 5 frequency sweep and modulation. Each
  frame returns 960 stereo sample pairs at 48 kHz. Resampling and analog
  output filtering are approximate.
- Cartridges have 8 KiB of mirrored SRAM. Quick Resume also retains work
  RAM, the CPU, both pairs of frame buffers, pending drawing, device clocks,
  input and audio state, and the last picture. A cartridge fingerprint and
  checksum protect against mismatched or damaged states. The link port,
  cartridge expansion hardware and custom controllers are unsupported.

See [Guy Perfect’s Virtual Boy Sacred Tech Scroll](https://www.virtual-boy.com/documents/virtual-boy-sacred-tech-scroll/)
for the CPU, memory map, graphics and sound register specifications.

## Verification

Run `cargo test --locked -p vb` for generated instruction sequences, device
tests and a self-contained V810 cartridge that changes the picture with A,
writes the controller data to SRAM and plays a left-channel test tone. A
resume test compares subsequent frames, audio and states byte for byte
across two machines.

The [browser and host diagnostic](../web/tools/vb.ts) builds a separate
64 KiB cartridge with two views of a ringed planet above mountain ridges.
The guest copies them using `MOVBSU` and polls the serial controller. Hold
A or Start to brighten the planet and raise the pitch. The center pixel
changes from RGB565 `0x5000` to `0xf800`. These checks use generated
cartridges only. Compatibility with other software remains unverified.
