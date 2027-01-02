# Wii homebrew

The experimental `cores/wii` interpreter runs small, self-contained PowerPC
programs in unprotected `.dol` files. Import a DOL in the browser or place
it in `/games/wii/` on the console. A direct launch uses
`solhost wii /games/wii/Demo.dol`.

The core boots into the executable's entry point. There is no IOS, system
menu, GX renderer, Wii Remote, filesystem, disc drive or DSP microcode.
Programs that need those services, including typical libogc applications,
will usually stop at an unsupported operation or wait indefinitely. Only
the synthetic diagnostics described below have been verified.

## Preparing an executable

- Use a big-endian DOL with a 256-byte header and a total size between
  260 bytes and 96 MiB. The loader checks all seven text and eleven data
  slots. Text addresses, lengths and entry points must be word-aligned.
  The entry point must be in a text section. Sections cannot overlap in
  physical RAM. BSS may enclose initialized sections.
- The [Wii memory map](https://wiibrew.org/wiki/Memory_Map) supplies 24 MiB
  of MEM1 at `0x00000000` and 64 MiB of MEM2 at `0x10000000`. Both
  banks accept cached and uncached aliases by adding `0x80000000` or
  `0xc0000000`. The interpreter also maps 16 KiB of locked cache at
  `0xe0000000`. RAM is coherent. Custom BAT mappings, page tables and
  protection checks are unsupported.
- Execution starts with floating point enabled, external interrupts
  disabled, `r1 = 0x817fffe0` and `DEC = 0xffffffff`. The loader sets
  a few low-memory words for memory sizes, arenas and clock rates. Supply
  your own startup code, exception vectors and stack if required.

## Hardware coverage

The [Broadway](https://wiibrew.org/wiki/Broadway) interpreter shares
[integer](../cores/gamecube/src/cpu.rs) and
[floating-point](../cores/gamecube/src/fpu.rs) instructions with the
GameCube core, including paired singles. It uses a Wii processor ID,
memory bus and scheduler. Unsupported instructions or unmapped accesses
report the guest PC. Each 60 Hz frame has a budget of 202,500 instructions,
charging 60 emulated CPU clocks apiece. The time base and decrementer
advance at 60.75 MHz. Instruction timings and beam positions are approximate.

| Registers | Implemented behavior |
|---|---|
| `0xcc002000` VI | Display enable, beam counters, line interrupts and packed YUYV external framebuffers in either RAM bank |
| `0xcc003000` PI | Interrupt cause and mask for VI, SI, AI and DSP audio |
| `0xcc005030` DSP | Looping PCM DMA from aligned 32-byte blocks, block count and completion interrupt via `0xcc00500a` |
| `0xcd000010` | Read-only [Hollywood timer](https://wiibrew.org/wiki/Hardware/Starlet_Timer) |
| `0xcd006400` SI | Wired controller commands, origins, poll reports, status and interrupts |
| `0xcd006c00` AI | Sample counter, rate selection and timer interrupt |

VI decodes the final framebuffer once per frame. Adjacent interleaved
fields are woven into one image. The output is RGB565 up to 1024 × 1024.
A disabled or invalid display produces a blank 320 × 240 picture. Scaling,
filters and PAL timing are unsupported. Audio DMA reads big-endian stereo
PCM at 32 or 48 kHz. The lower rate uses sample repetition. The core
outputs 800 stereo pairs per frame at 48 kHz.

## Controls

Four GameCube controllers appear on the Wii serial interface. Each
enabled port is polled at frame start. Commands complete immediately.

| Gamepad | Wired controller |
|---|---|
| Bottom, right, left, top face buttons | A, B, X, Y |
| D-pad | D-pad and main stick |
| L1 or L2, R1 or R2 | L, R with full trigger pressure |
| Select | Z |
| Start | Start |

The C-stick stays centered. Motion, pointing, rumble and Bluetooth are
unsupported.

## Quick Resume and verification

RAM is allocated in 4 KiB pages. Quick Resume stores changed words relative
to the original DOL and loader state, using whole pages for dense writes.
It also records the CPU, FPU, pending interrupts, audio DMA buffer and
sample phases. Loading verifies the format, image CRC, state checksum and
page layout before changing the machine. The picture is regenerated from
RAM. There is no separate battery or NAND save.

Run `cargo test --locked -p wii` for generated DOLs covering execution
in both memory banks, interrupt handlers, controller input, XFB writes,
audio, malformed input and deterministic resume. The
[browser and host diagnostic](../web/tools/wii.ts) shows a 320 × 240
lighthouse. Hold A or Start to switch from night to dawn and double the
test tone frequency. An SI interrupt handler in the DOL selects the
picture and audio buffers in MEM2.
