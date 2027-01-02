# Original Xbox

This experimental core runs x86 code with emulated kernel services, an NV2A
software renderer, audio and one XID controller. Compatibility varies by title.
A game may stop at boot or run slowly enough for sound to break up.

## Graphics compatibility

The software NV2A path supports vertex programs and a subset of the fixed
vertex pipeline. The latter handles model and projection matrices, skinning,
directional lighting, texture coordinate generation and depth clipping.
Fragment processing includes fog, packed RGB565 color masks and stencil
operations on Z24S8 surfaces. Projected shadows sample linear X8Y24 and
Y16 fixed-point depth maps. The sampler filters the depth before comparing
it with the projected reference. Point sprites can use distance attenuation
and generated coordinates on texture stage 3. Line primitives, floating-point
shadow maps, positional lights and two-sided lighting remain unsupported.

On Raspberry Pi 5, Ninja Gaiden Black reaches the rendered waterfall sequence
in Chapter I. The first 60 refreshes after the chapter prompt transition took
about 100 seconds with both accelerators enabled. The GPU handled 60 of
34,953 draws. The state and per-refresh video and audio hashes matched the
x86-64 software reference. Real-time gameplay remains out of reach in this
scene.

After the cutscene, movement and attacks change the rendered game. To
replay the input check from a checkpoint just before control returns,
compare 60 refreshes with no input, with `--pad-at 0 lx=32767`, and with
`--pad-at 0 x --pad-at 17 0 --pad-at 24 x --pad-at 30 0`. The latter two
runs showed the player running through water and swinging a sword. Input
in these checks came from the benchmark's emulated XID pad.

On a Raspberry Pi 5 the run through water from refresh 24,009 took 120.7 s
for 60 refreshes with JIT and GLES enabled, compared with 160.5 s before
sharing DXT reads and testing depth earlier. Both runs executed 186,772,670
steps. Final states matched byte for byte, as did the CPU counters, input,
video and audio hashes per refresh. Of 29,626 draws only 60 ran on V3D.
The remaining work still makes this scene too slow for real-time play.

## Playing

Put a standalone `.xbe` or an Xbox `.iso` or `.xiso` in `/games/xbox`.
Run `solhost xbox /games/xbox/Title.iso` or select the game in the library.
For games that read other files, use a disc containing `default.xbe` and its data.

In the browser choose **Add games**. The importer checks both XDVDFS signatures
on the game partition. Large discs need enough storage for the whole image plus
saves. If a private window runs out of space, try a normal browser profile.

Use A/B/X/Y on a standard controller. In the browser Z/X/A/S press those
buttons. The arrows control the D-pad and I/J/K/L and T/R/G/Y control the sticks.
Q/W are White and Black, 1/3 operate the triggers, Enter is Start and Shift is Back.

## Saves

The game writes to its own E: volume in each profile. Sol backs up that volume
as a single file. Manual states and Quick Resume restore the volume as it was
when the state was taken. Keep the original game mounted when resuming.

## Experimental acceleration

The native host defaults to the interpreter and software NV2A. Two independent
settings enable the experimental paths for a single launch.

```sh
SOL_XBOX_JIT=1 SOL_XBOX_GPU=1 solhost xbox /games/xbox/Title.iso
```

- `SOL_XBOX_JIT=1` translates short, frequently used x86 integer and MMX
  sequences on little-endian Linux AArch64. Other instructions, device
  accesses and exceptions go through the interpreter. Compiled code stays
  on the host. A successful restore clears the translations.
- `SOL_XBOX_GPU=1` runs selected full-surface bilinear ARGB8888 draws on
  OpenGL ES 3.1. On Pi 5 the worker opens a private GBM render node.
  It writes finished draws back into Xbox RAM before returning. Unsupported
  draws use the software renderer. A device failure disables GPU submission
  for the rest of the session.

The host logs the active paths. It can start without either accelerator.
The browser continues to use the software paths.

## Measuring a game

Build the scene benchmark with `cargo build --locked --release -p xbox-gl --example bench-xbox`.
Run it on the target machine with an image you own. These commands create
a checkpoint and replay the next 60 refreshes twice with the same input.
Use a fresh output directory for each comparison.

```sh
bench=target/release/examples/bench-xbox
game=/games/xbox/Title.iso
"$bench" "$game" 300 --save scene.state
"$bench" "$game" 60 --load scene.state --pad-at 0 start --pad-at 15 0 \
  --save reference.state --trace reference.tsv
"$bench" "$game" 60 --load scene.state --pad-at 0 start --pad-at 15 0 \
  --jit --gpu --save candidate.state --trace candidate.tsv
cmp reference.state candidate.state
cut -f1-7 reference.tsv > reference.trace
cut -f1-7 candidate.tsv > candidate.trace
cmp reference.trace candidate.trace
```

A pad on port 1 starts neutral. `--pad-at` replaces its entire state at a
zero-based offset from the start of this run, using the controls accepted by
`run-xbox`. The two accelerator flags require successful initialization.
Check the counters to see how much work reached each backend.

Timing includes emulation, pad input, audio mixing and copying the displayed
pixels. It excludes display presentation, audio playback, pacing and trace
output. `speed=1.0x` means 60 emulated display refreshes per wall second.
Games can reuse a frame or flip at a different rate. `late` counts samples
taking over 1/60 s. The last TSV column contains the elapsed microseconds.
Compare the other columns within a build to check CPU steps, flips, pad
reports, pixel and audio hashes and stereo sample counts. The hashes use
Rust's default hasher and can change between toolchains.

## Tests

Run `cargo test --locked -p xbox` and `cargo test --locked -p solhost --bin solhost core::xbox`.
On Linux with x86 GCC and GNU binutils, `cargo test --release -p xbox --test beacon -- --ignored`
builds a small homebrew game and tests play, resume and a cold boot with saved data.
The [browser tests](web.md) generate a tiny XBE that changes the first displayed pixel
between fields to distinguish a restored session from a reboot.

`cargo test --locked -p xbox --test jit` compares the recompiler and
interpreter on Linux AArch64 and checks the interpreter fallback elsewhere.
`cargo test --locked -p xbox-gl --test blit -- --include-ignored` requires
GLES 3.1. It compares the final RAM contents and exercises rounding, mixed
software and hardware submissions, and recovery after a failed readback.
