# PlayStation Portable

PSP support is experimental on the console and in the browser. Compatibility
and speed vary by game and device. Both use the same frame and audio routines.

## Playing a game

1. Copy an uncompressed UMD image to `/games/psp/Title.iso` or upload it in the console's web
   panel. The panel reads `UMD_DATA.BIN` to distinguish PSP images from PlayStation discs.
   Choose PlayStation Portable manually if the panel cannot identify the image.
2. Select the game in the library. The left stick controls the analog nub. The D-pad works
   independently. The four face buttons follow the positions of Cross, Circle, Square and
   Triangle. The shoulder buttons or triggers act as L and R. Menu and View act as Start
   and Select.
3. Use the game menu to save or load a manual state. Leaving with Quick Resume
   enabled also saves the running game. Loading a snapshot keeps the current
   contents of the Memory Stick, so in-game saves can be newer than the snapshot.

In the browser choose **Add games** and select the ISO. Each game in a profile
has its own 32 MiB Memory Stick. The private backup includes its virtual console
identity. Use the arrows for the D-pad, I/J/K/L for the nub, Z/X/A/S for Cross,
Circle, Square and Triangle, Q/W for L/R, Enter for Start and Shift for Select.

On the native console, each profile has one shared Memory Stick under `saves/psp/memory-stick`. Keep the entire
`saves/psp` directory together when transferring a profile, including its `console-key` file.
Treat the backup as private. The filenames `memory-stick.iso` and `console-key.iso` are reserved
because the host keeps play time in a directory named after each disc.

## Native host

Run `solhost psp /games/psp/Title.iso` on the console. The host reads disc data on demand,
presents a 480×272 frame and delivers 48 kHz stereo audio. It draws the system dialogs over
the running game.

The default renderer is software. The US release of Tekken 6 (`ULUS-10466`) tries a separate
OpenGL ES 3 worker and falls back to software if initialization fails. Set `SOL_PSP_GPU=0`
to force software or `SOL_PSP_GPU=1` to try the experimental GPU path with another disc.

The software renderer clips transformed lines and line strips at the near plane
when depth clipping is enabled. Wireframe patches share this path. A fully hidden
line now leaves the rest of the display list running. Line antialiasing remains
unsupported.

## Tests

Run from the workspace root. The host integration test uses a synthetic disc and a temporary
profile. It checks the picture, guest restart, in-game writes, exit and manual snapshots. The browser test restores a changing LCD pixel through both a slot and Quick Resume.

```sh
cargo test --locked -p psp -p psp-gl
cargo test --locked -p solui --test psp
EGL_PLATFORM=surfaceless cargo test --locked -p solhost --test runtime psp_saves
cargo test --locked -p sold psp
```

The following optional tests require local US disc images. Each creates its own profile.
The Final Fantasy test walks on the world map. The Tekken 6 test enters Arcade Battle and
checks the health bars, sound samples and saved profile. Its optional timing window measures
the host adapter during combat, without physical display or audio output.

```sh
PSP_FF1_ISO=/path/to/ff1.iso cargo test --release -p solhost --bin solhost psp_ff1 -- --ignored
PSP_TK6_ISO=/path/to/tekken-6.iso PSP_TK6_PACED=900 \
  cargo test --release -p solhost --bin solhost psp_tekken6 -- --ignored --nocapture
```

## Reproducing the software renderer measurements

God of War: Chains of Olympus repeatedly clears colour and depth with strips of adjacent
rectangles, draws small indexed textures and blends a black overlay. The renderer fills rows
directly when interpolation is exact, retains the decoded base CLUT8 palette across draws
and skips the RGB calculation for black destination pixels during a black fade.

On a shared x86-64 Linux server, three runs per build on the same four CPU cores gave the
following wall times for the opening 250 million instruction budget. Both builds reached
756,111 µs of guest time at PC `0x0899aa70`. The median improved by 3.2×. This section of
the game still runs below real time.

| Build | Wall times in seconds | Median |
|---|---|---|
| `418d15c` | 12.00, 13.41, 14.23 | 13.41 s |
| `dd9c9e4` | 4.00, 4.19, 4.58 | 4.19 s |

Small rectangular triangle fans can now reuse previously filtered CLUT8 pixels. The cache
checks the projected vertices, texture settings, palette and sampled texture bytes before
each reuse. It blends against the current framebuffer on every draw. At most 256 entries
hold up to 512 pixels each. Unsupported draws use the regular triangle path.

A second comparison alternated both builds on the same four cores, with five runs each.
Server load varied between experiments, so compare times within each table. The median
fell by 35% for the same 756,111 µs of guest time. This measures the opening sequence.

| Build | Wall times in seconds | Median |
|---|---|---|
| `dd9c9e4` | 5.03, 4.60, 5.62, 6.02, 6.41 | 5.62 s |
| Indexed fan cache | 3.64, 3.68, 3.72, 3.66, 4.15 | 3.68 s |

Use the same disc, toolchain and CPU affinity for both revisions. Build before timing and
create a fresh Memory Stick for each run. Set `ISO` to the path to the unpacked UMD image.

```sh
CARGO_PROFILE_RELEASE_DEBUG=1 cargo build --locked --release -p psp --example run-psp
run=$(mktemp -d)
mkdir "$run/stick"
time PSP_GE_THREADS=4 target/release/examples/run-psp --hle --host-dialogs \
  --memory-stick "$run/stick" "$ISO" 250000000
```

For a separate correctness check, add `--capture-frames "$run/lcd" --capture-interval-ms 16`
and `--capture-limit 300 --audio "$run/sound.wav"` before the disc path, and use a budget
of 1,332,000,000 instructions.
Compare the two LCD directories with `diff -qr`, the WAV files with `cmp` and the printed
emulated time, instruction count and registers. Set `PSP_GE_STATES=1` on a separate run to
see where the renderer spends time.
