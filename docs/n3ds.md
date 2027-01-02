# Nintendo 3DS homebrew

The experimental `n3ds` core runs small, single-threaded programs in plain
[`.3dsx` format](https://www.3dbrew.org/wiki/3DSX_Format). Add the file to the
browser library or place it in `games/n3ds/` on the console. To start it from
the command line, run `solhost n3ds /games/n3ds/Demo.3dsx`. No firmware or
keys are needed. Cartridge images, installed titles and encrypted files
are unsupported.

## Try it

Follow the [diagnostic instructions](diagnostics.md) to generate a test
program. Load the file from the `n3ds` folder. Holding B, A or Start changes
the sky behind the planet from blue to red. Touching the lower screen turns
the radar yellow. A quiet square wave tests stereo playback.

The upper screen is 400 × 240. The 320 × 240 touch screen sits below it,
with a 40-pixel margin on each side.

| Input | 3DS action |
| --- | --- |
| Right, bottom, top and left face buttons | A, B, X and Y respectively |
| D-pad, Start, Select | D-pad, Start, Select |
| L1 and R1 | L and R |
| Hold LT and use the D-pad | Move the stylus instead of sending directions |
| Hold RT | Touch at the stylus position |
| Browser keyboard | Hold 1 and use the arrows to aim, hold 3 to touch |
| Browser mouse, pen or finger | Press or drag on the lower screen |

## Compatibility

The [core](../cores/n3ds) targets programs that use the ARM11 user-mode
interfaces directly. The generated examples exercise these paths. Other
homebrew, including programs built against the full libctru runtime, may
fail during startup.

- The loader maps code at `0x00100000`, aligns segments to 4 KiB, applies
  absolute and relative relocations and clears BSS. It skips optional icons
  and embedded filesystems.
- Common ARM and Thumb instructions use the interpreter shared with
  [Nintendo DS](nds.md). The ARM11 decoder adds thread-local storage,
  exclusive accesses, byte reversal, saturation, packing, extension and
  scalar VFP operations. Unaligned accesses, floating-point exceptions
  and rounding modes are approximate.
- A subset of [system calls](https://www.3dbrew.org/wiki/SVC) handles
  memory allocation, events, waits, sleep, ticks and IPC. The emulator
  samples [buttons and touch](https://www.3dbrew.org/wiki/HID_Shared_Memory)
  once per frame. Execution has a fixed instruction budget at 60 Hz.
  Timing is approximate.
- [GSP](https://www.3dbrew.org/wiki/GSP_Shared_Memory) supports framebuffer
  swaps, vertical blank events, DMA and memory fills. It displays the left
  view of each column-major framebuffer in a 400 × 480 RGB565 picture.
- [CSND](https://www.3dbrew.org/wiki/CSND_Services) plays signed 8-bit and
  16-bit PCM or square waves through a stereo 48 kHz mixer.
- Unsupported features include additional guest threads, applets, SD card
  files, PICA200 drawing, stereoscopic output, the DSP, ADPCM, Circle Pad,
  sensors and wireless services.

## Saves and verification

Quick Resume and manual states preserve the CPU, floating-point registers,
pending waits, clocks, input reports, displays and sound channels. The core
stores only modified 4 KiB pages alongside device state. It reconstructs the
picture from the restored framebuffers and checks both the state checksum and
program fingerprint before replacing the running machine. There is no separate
battery or filesystem save.

Run `cargo test --locked -p n3ds` from the repository root. The Rust tests
generate a small ARM program independently of the
[browser diagnostic](../web/tools/n3ds.ts). They check loader bounds,
relocations, instructions, service calls, LCD orientation, audio, input and
deterministic continuation across saves. Browser and native checks use the
same generated planet and radar program.
