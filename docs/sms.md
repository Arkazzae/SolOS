# Sega SG-1000, Master System and Game Gear

One Rust library runs all three consoles. The host supplies a cartridge and buttons and reads the picture,
audio and saves. A cartridge starts directly without a BIOS file. The [headless runner](../cores/sms/examples/run-sms.rs)
and the browser use the same core.

## Run a cartridge

From the workspace root, the following commands make and run three diagnostic cartridges.
All start with a red background and a tone. Hold button 1 to turn the background green.
The SG-1000 program also draws a white stripe from video memory in the upper-left corner.

```sh
mkdir -p target/sms-demo
cargo run --release -p sms --example make-sms-test-rom -- target/sms-demo/demo.sms target/sms-demo/demo.gg target/sms-demo/demo.sg
cargo run --release -p sms --example run-sms -- target/sms-demo/demo.sg 120 target/sms-demo/sg.ppm --press 1@119:2 --ram c000:6
cargo run --release -p sms --example run-sms -- target/sms-demo/demo.sms 120 target/sms-demo/sms.ppm --press 1@119:2 --wav target/sms-demo/sound.wav
cargo run --release -p sms --example run-sms -- target/sms-demo/demo.gg 120 target/sms-demo/gg.ppm
```

Use a game file in place of the diagnostic to play another cartridge. The runner takes the console from
`.sg`, `.sms` or `.gg`, then falls back to the cartridge header. Use `--system sg|sms|gg` or
`--region japan|usa|europe` to override detection. The optional fourth positional argument writes a
picture every N frames. `--save FILE` loads and updates cartridge RAM. `--save-state FILE` and
`--load-state FILE` keep and resume the whole machine.

In the [browser](../web/README.md), add a cartridge to the library. Z and X are buttons 1 and 2.
Enter presses Pause on SG-1000 and Master System and Start on Game Gear. Both home consoles
accept a second local controller. Game Gear uses one.

## The core

Call `Sms::new(rom, system)` with `System::Sg1000`, `System::MasterSystem` or `System::GameGear`.
Call `run_frame([pad1, pad2])` with the held button bits. Read `dimensions()` each frame, `frame()`
for packed RGB565 pixels, and `audio()` for interleaved 48 kHz stereo samples. `frame_hz()` gives the
refresh rate for the machine's video standard.

| Component | Behavior |
|---|---|
| CPU and timing | The [shared Z80](../shared/z80) runs 228 cycles per scanline. NTSC has 262 lines at 59.92 Hz. PAL has 313 at 49.70 Hz. Game Gear uses NTSC timing in every region. |
| SG-1000 | Linear ROM up to 48 KiB, 1 KiB of mirrored system RAM, TMS9918A video at 256×192, two controllers and discrete SN76489 audio. |
| Cartridge | Sega and Codemasters bank switching, up to 4 MiB of ROM and optional 512-byte copier headers. The Sega mapper exposes two 16 KiB RAM banks. Codemasters cartridges can map 8 KiB of work RAM. |
| Video | Mode 4 backgrounds and sprites, scrolling, priority, collision, overflow and line interrupts. Master System draws 256×192 or 256×224, and can draw 256×240 in PAL. Game Gear shows a 160×144 window with a 12-bit palette. Known Game Gear cartridges that select Master System mode get the full TV picture. |
| Sound | SN76489 PSG with three tones and a noise channel. Game Gear can route each channel to the left and right speakers independently. |
| Saves | `save_data()` exposes 32 KiB once the Sega mapper enables battery RAM. `save_state()` keeps the CPU, video, sound, mapper and cartridge RAM. Loading a state checks the ROM hash, machine and region before replacing the running state. |

The [Codemasters mapper](https://www.smspower.org/Development/Mappers) starts with ROM banks 0, 1
and 0. Bit 7 of the second bank register at `$4000` maps work RAM into `$A000–$BFFF`, leaving
`$8000–$9FFF` on ROM. The [Game Gear cartridge that uses this RAM](https://www.smspower.org/Games/ErnieElsGolf-GG)
has no battery. Quick Resume keeps the contents and the active mapping. A reset clears the work RAM.

The export cartridge header alone does not distinguish Europe from North America. The core defaults to
US timing for generic export cartridges and PAL for Codemasters Master System cartridges.
`Sms::with_region` lets a native host choose explicitly.

## SG-1000

Select SG-1000 explicitly for raw cartridge bytes. These images have no required identification header.
The default is Japanese NTSC. The [SG-1000 hardware](https://www.sega.jp/history/hard/sg1000/)
starts directly at address zero. Work RAM repeats every 1 KiB from `$C000` through `$FFFF`.
The [Othello and The Castle boards](https://github.com/mamedev/mame/blob/master/hash/sg1000.xml)
have 2 and 8 KiB of additional RAM at `$8000`, respectively. The core identifies these by CRC.
Their volatile memory survives Quick Resume and clears on reset. It does not create a battery file.

The [TMS9918A](https://github.com/cbmeeks/TMS9918/blob/master/tms9918a.txt) supports graphics I and II,
40-column text and multicolor. It uses 16 KiB of VRAM and a fixed palette. The first four sprites on
a scanline can draw. The fifth sets overflow and supplies its index in the status register. Magnification,
early clock, transparent pattern collisions and frame interrupts are supported. The
[PSG](https://www.smspower.org/Development/SN76489) uses a 15-stage noise register. Controller reads at
`$DC` and `$DD` use active-low signals. Pause sends one NMI per press.

The diagnostic's first six RAM bytes report the frame interrupt count, last VDP status, both controller
ports, Pause count and first tile name. The tests use synthetic cartridges. Compatibility limits include
the SC-3000 keyboard and expansion hardware, nonstandard cartridge layouts, the 4 KiB DRAM wiring option
and exact raster timing of sprite evaluation. The palette approximates the analog display.

## Verification and limits

`cargo test --release -p sms` exercises the CPU bus, cartridge maps, VDP, PSG, controller input, both
video standards, save RAM and deterministic state replay. The machine tests assemble their own cartridges.
To run the optional [FluBBa VDP Test 1.31](https://www.smspower.org/Homebrew/SMSVDPTest-SMS),
set `SOL_SMS_VDPTEST` to the unpacked ROM when running the test.

```sh
SOL_SMS_VDPTEST=/path/to/VDPTEST.sms cargo test --release -p sms --test vdp_test_rom
```

The VDP test passes all 19 data checks, all 16 miscellaneous checks and 18 of 20 sprite checks.
Cases 46 and 54 cover quirks of the first Master System video chip. The core targets the later chip.
The web [parity check](web.md#checked-against-the-native-build) also runs both diagnostic cartridges.

Earlier headless measurements on a Raspberry Pi Zero 2 W ranged from 409 fps in Balloon Master to
489 fps in Waternet, with rendering to the display and audio playback excluded. Compatibility limits
on Master System and Game Gear include mid-scanline palette changes, TMS9918 compatibility modes,
YM2413 FM audio and the Game Gear link cable.
