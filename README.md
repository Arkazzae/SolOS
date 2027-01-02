<p align="center">
  <img src="docs/assets/banner.png" alt="Sol OS — Console OS and original Rust emulators" width="100%" />
</p>

<p align="center">
  <a href="#play-in-a-browser">Browser Edition</a> ·
  <a href="#the-emulator-cores">Emulator Cores</a> ·
  <a href="#raspberry-pi-images">Pi Zero 2 W and Pi 5</a> ·
  <a href="#building-from-source">Building</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="#license">License</a>
</p>

**Sol OS** is a console operating system for small ARM boards: a minimal Linux, its own controller-first interface, and original emulators written from scratch in Rust.

Each emulator core is a pure, I/O-free library crate. Give it a game and controller state, and it hands back video frames, audio samples, cartridge saves, and save states. The same cores power both the native ARM console and the WebAssembly browser edition, matching bit for bit on the test ROMs they are checked against.

> [!NOTE]
> The repository is being opened part by part, starting with the emulator cores, shared libraries, and the browser edition (`web/`).

---

## Why Sol OS

- **Original Rust cores.** Game Boy Advance and PlayStation ship with their own built-in BIOS implementations, and Game Boy starts directly in post-boot state. Some [SNES boards and adapters](docs/snes.md#cartridge-firmware) need firmware.
- **One codebase for console and browser.** The cores in `cores/` compile natively for Linux/ARM and to `wasm32-unknown-unknown` in `web/core/`.
- **Built for modest hardware.** Runs on Raspberry Pi Zero 2 W and Raspberry Pi 5 with custom 32-bit/64-bit ARM dynarecs, NEON acceleration, and multithreaded software rendering where needed.
- **Verified against hardware test suites.** Checked against Blargg, Mooneye, `acid2`, `nestest`, jsmolka, FuzzARM, ARMWrestler, Tonc, GSUTest, and all 821,967 non-address-error 68000, 1,604,000 Z80, 508,400 65C816, 256,000 SPC700 and 640,000 HuC6280 SingleStepTests cases.

---

## Play in a browser

<p align="center">
  <img src="docs/assets/consoles.png" alt="Eight consoles running in Sol OS for the browser" width="100%" />
</p>

`web/` brings the console interface (Start, Library, Settings, and the in-game menu) to the browser in Svelte, backed by the NES, SNES, Super Game Boy, Mega Drive, Master System, Game Gear, Game Boy, Game Boy Color, Game Boy Advance, Nintendo DS, Nintendo 64, GameCube (experimental), Dreamcast (experimental), PlayStation, PlayStation 2 (experimental), PSP (experimental), original Xbox (experimental), Sega Saturn, PC Engine, SuperGrafx, SG-1000, Atari 2600, Sega CD, 32X, PC Engine CD, Neo Geo, Atari 7800, Lynx, WonderSwan, Virtual Boy, Nintendo 3DS, Wii, and PICO-8 cores compiled to WebAssembly.

- **Your library stays yours.** Games, cartridge saves, PlayStation, PS2 and GameCube memory cards, PSP Memory Sticks, Xbox saves, Dreamcast VMUs, Quick Resume states, and player profiles live locally in your browser's IndexedDB storage. No accounts, no cloud lock-in.
- **Works offline as an app.** Installs as a PWA and keeps playing without a network connection.
- **Two-player NES rooms.** Share an invite link or room code to play NES games together online. Both browsers run the game and synchronize over a Rust room server (Docker Compose or Cloudflare Durable Objects).
- **Zero special server headers.** Does not require `SharedArrayBuffer`, COOP, or COEP. Any static HTTPS host works for solo play.

### Quick start with Docker

From `web/`:

```sh
cd web
docker compose up -d
```

Open <http://localhost:8080>, drop in your own game files, and play with a gamepad or keyboard. See [web/README.md](web/README.md) for hosting, HTTPS, Cloudflare Worker deployment, and controls, or [docs/web.md](docs/web.md) for the internals.

---

## The emulator cores

The libraries in `cores/` power the native host and browser. Try the
[13 interactive homebrew diagnostics](docs/diagnostics.md) to check controller
input, video and saves. Support for these systems is experimental. The tests
use original programs and do not establish commercial game compatibility.

| System | Crate | Highlights | Docs |
|---|---|---|---|
| **Game Boy / GBC** | `cores/gb` | Single core switching by cartridge header; MBC1, MBC2, MBC3 (+RTC), MBC5; passes Blargg, Mooneye DMG acceptance, `dmg-acid2`, and `cgb-acid2`; no boot ROM needed | [docs/gb.md](docs/gb.md) |
| **Game Boy Advance** | `cores/gba` | ARM7TDMI with cartridge prefetch, all PPU modes (affine, windows, blending, mosaic), DMA, timers, FIFO audio, SRAM/Flash/EEPROM, RTC and rumble; built-in BIOS; passes jsmolka, FuzzARM, ARMWrestler, and 26 Tonc demos | [docs/gba.md](docs/gba.md) |
| **Nintendo DS** | `cores/nds` | Dual ARM CPUs with ARMv7 and AArch64 recompilers, stacked screens, stylus input, 2D and 3D graphics, stereo sound, cartridge saves and Quick Resume on console and in the browser | [docs/nds.md](docs/nds.md) |
| **Mega Drive / Genesis** | `cores/md` | 68000 and Z80 verified against SingleStepTests (821,967 68000 and 1,604,000 Z80 cases), VDP Mode 5, PSG, YM2612 (approximate FM), SRAM, 6-button pads; plays Sonic 1/2/3&K and Streets of Rage 3 | [docs/md.md](docs/md.md) |
| **SG-1000** | `cores/sms` | Z80 with TMS video, PSG, two controllers and cartridge snapshots, checked on a diagnostic cartridge | [docs/sms.md](docs/sms.md) |
| **Sega CD** | `cores/segacd` | Two 68000s, sector reads, Word RAM, stamp graphics and PCM for homebrew data tracks | [docs/segacd.md](docs/segacd.md) |
| **Sega 32X** | `cores/mars` | Two SH-2s, 68000 and Z80, palette, direct colour and run-length video, PWM and controller input for homebrew | [docs/mars.md](docs/mars.md) |
| **PC Engine CD** | `cores/pce` | Single MODE1 data tracks, CD transfers, backup RAM and ADPCM for homebrew | [docs/pcecd.md](docs/pcecd.md) |
| **Neo Geo AES** | `cores/neogeo` | Plain homebrew cartridges with 68000 and Z80 programs, sprites and fixed text layer | [docs/neogeo.md](docs/neogeo.md) |
| **Atari 7800** | `cores/a7800` | NTSC cartridges, MARIA display lists, joystick input and TIA sound | [docs/a7800.md](docs/a7800.md) |
| **Atari Lynx** | `cores/lynx` | RAM-loaded BLL programs, Mikey and Suzy devices | [docs/lynx.md](docs/lynx.md) |
| **WonderSwan / WonderSwan Color** | `cores/ws` | Raw cartridges, monochrome and colour video, X and Y direction pads | [docs/ws.md](docs/ws.md) |
| **Virtual Boy** | `cores/vb` | Raw cartridges, left-eye output, two direction pads and VSU sound | [docs/vb.md](docs/vb.md) |
| **Nintendo 3DS** (experimental) | `cores/n3ds` | 3DSX homebrew, two screens and touch input | [docs/n3ds.md](docs/n3ds.md) |
| **Wii** (experimental) | `cores/wii` | PowerPC DOL homebrew, XFB video, stereo sound and SI gamepads | [docs/wii.md](docs/wii.md) |
| **Atari 2600** | `cores/a2600` | 6507, TIA and RIOT, two joysticks, NTSC video and bank switching, checked with synthetic cartridges | [docs/a2600.md](docs/a2600.md) |
| **Master System / Game Gear** | `cores/sms` | Shared Z80, Mode 4 video, PSG sound with Game Gear stereo, Sega and Codemasters mappers, cartridge RAM, save states, and offline cartridge recognition in `web/` | [docs/sms.md](docs/sms.md) |
| **NES** | `cores/nes` | Cycle-by-cycle CPU, PPU and APU, NROM, MMC1, UxROM, CNROM, MMC3, AxROM, Color Dreams, BNROM and NINA. Passes `nestest` and 70+ Blargg ROMs. Supports 2-player online rooms in the browser. | [docs/nes.md](docs/nes.md) |
| **Super Nintendo** | `cores/snes` | 65C816 with bus access times and DMA/HDMA, every PPU mode up to 512×478 (interlace, pseudo-hires), SPC700 and S-DSP verified sample for sample against `snes_spc`; S-DD1, SA-1, Super FX, Cx4, DSP-1 to DSP-4, OBC1, Seta chips, SPC7110, cartridge clocks, Super Game Boy, Sufami Turbo, offline Satellaview, MSU-1 and light guns; passes `cputest`, `spctest` and GSUTest and runs Super Mario RPG, Star Ocean and Yoshi's Island | [docs/snes.md](docs/snes.md) |
| **Nintendo GameCube** (experimental) | `cores/gamecube`, `cores/gamecube-gl` | PowerPC interpreter, software GX, stereo audio, four controllers, memory cards and Quick Resume. Native builds also support JIT, GPU rendering and paired discs. | [docs/gamecube.md](docs/gamecube.md) |
| **Nintendo 64** | `cores/n64` | Interpreter and ARM dynarecs (CPU & RSP), NEON vector unit, multithreaded software RDP, graphics/audio HLE; boots and plays Super Mario 64, Mario Kart 64, GoldenEye 007, Paper Mario, Ocarina of Time, and Donkey Kong 64 with sound and saves | [docs/n64.md](docs/n64.md) |
| **PlayStation** | `cores/psx` | R3000A with 32-bit/64-bit ARM dynarec, GTE, threaded software GPU, SPU (XA and CD-DA), MDEC, DualShock, Multitap, memory cards, CHD discs, and a built-in BIOS | [docs/psx.md](docs/psx.md) |
| **Sega Dreamcast** (experimental) | `cores/dreamcast` | GD-ROM CHD, SH-4, software PowerVR2, AICA audio, four controllers, a VMU per game and Quick Resume | [docs/dreamcast.md](docs/dreamcast.md) |
| **Sega Saturn** (experimental) | `cores/saturn` | Dual SH-2 interpreters, software VDP1 and VDP2, SCSP audio, built-in BIOS, two digital pads, backup RAM and Quick Resume on console and in the browser | [docs/saturn.md](docs/saturn.md) |
| **PlayStation 2** (experimental) | `cores/ps2` | ISO, CHD and ELF boot, EE and IOP, software graphics, stereo sound, a memory card per game and Quick Resume | [docs/ps2.md](docs/ps2.md) |
| **Original Xbox** (experimental) | `cores/xbox`, `cores/xbox-gl` | XBE and XDVDFS, x86 interpreter, software NV2A, XID input, per-game E: volume and Quick Resume. Native builds have optional AArch64 JIT and GLES acceleration. | [docs/xbox.md](docs/xbox.md) |
| **PlayStation Portable** (experimental) | `cores/psp`, `cores/psp-gl` | UMD ISO playback, Allegrex CPU, 480×272 display, stereo audio, analog input, Memory Stick and Quick Resume on console and web | [docs/psp.md](docs/psp.md) |
| **PICO-8** | `cores/pico8` | Compatible console with its own P8 Lua compiler, register VM, coroutines, metatables, GC, 4-channel synth, and pause menu; 200 of 200 test carts run and replay from save state | [docs/pico8.md](docs/pico8.md) |
| **PC Engine / TurboGrafx-16** | `cores/pce` | HuC6280 with every bus cycle in the chip's own order, VDC with per-line sprite limits, raster interrupts and VRAM DMA, six-channel PSG at 48 kHz; passes all 640,000 HuC6280 SingleStepTests cases and the console-measured VDC timing tests. SuperGrafx adds a second VDC, video priority controller and 32 KiB of work RAM | [docs/pce.md](docs/pce.md) |

Common infrastructure lives in `shared/`:
- `shared/savestate` for deterministic save states across cores
- `shared/disc` for Dreamcast, GameCube, PlayStation, PS2 and Saturn discs
- `shared/m68k` for the Saturn sound processor
- `shared/archive` for reading a cartridge kept inside a `.zip`, `.rar` or `.7z`
- `shared/z80` shared between Master System, Game Gear, and Mega Drive
- `shared/netplay` shared room synchronization logic used by both Compose and the Cloudflare Worker

Achievements live in the top-level `cheevos/` crate, a Rust port of rcheevos: a dump's RetroAchievements hash, a set judged over emulated memory, and the Connect API's requests — everything but the network itself.

On the console itself, `solui/` is the front: the screens a pad drives, laid out and drawn with the same batching on the board's display path. Behind it `host/` runs the game — the pad, the frame each refresh, the saves, Quick Resume and achievements — and takes the display back when it ends. `sold/` is the system service beneath both: Wi-Fi, pad pairing, the TV over HDMI-CEC, the game tables built from libretro-database, saves in the cloud, achievements on the network, the web panel, and the A/B system update. All three run on a PC too: `solui/sim` opens the console's UI in a window, the TrimUI Smart Pro included, and the host's and service's tests run their real code headless, down to the EGL presentation: [docs/ui.md](docs/ui.md), [docs/host.md](docs/host.md), [docs/sold.md](docs/sold.md). Saves ride to [cloud/](cloud/) — a Cloudflare Worker the owner deploys on their own account, storing them in their own bucket: [docs/cloud.md](docs/cloud.md).

---

## Raspberry Pi images

Sol OS supports Raspberry Pi Zero 2 W and Raspberry Pi 5 Model B. Choose
the files for your board from a [release](https://github.com/Arkazzae/SolOS/releases)
that lists it. Each board has its own kernel, drivers and update package.

| Board | Userspace | Fresh SD card | Web panel update |
| --- | --- | --- | --- |
| Pi Zero 2 W | 32-bit ARM | `sdcard.img` | `sol-update-zero2w.tar` |
| Pi 5 Model B | 64-bit ARM | `sdcard-rpi5.img` | `sol-update-rpi5.tar` |

Verify downloads against the release’s `SHA256SUMS`. For a fresh install,
write the matching image to a spare microSD card. **Writing an image erases
the card.** To update an existing installation, upload the matching tar file
through the console web panel. Release images have SSH disabled.

[Build and test both images](docs/raspberry-pi.md) or use the latest successful
[Build and test run](https://github.com/Arkazzae/SolOS/actions/workflows/build.yml)
on `main`. Each Actions artifact contains its own `sdcard.img` and checksum file.

### Pi 5 performance

On a Pi 5 Model B, the ARM64 host passed Quick Resume and manual slot
restoration for all 32 native systems and four additional adapter setups
using offscreen EGL. The PSP hardware renderer ran a Tekken 6 fight at about
32 fps. On PS2, Mister Mosquito averaged about 28 fields/s across the first
1,980 fields and about 2.5 fields/s at the title screen. On Xbox, 60 refreshes
of [Ninja Gaiden Black gameplay](docs/xbox.md) took 121 seconds with JIT and
GLES enabled, down from 161 seconds in the same scene. PS2, Xbox and PSP
remain experimental.

### Pi Zero 2 W performance

<p align="center">
  <img src="docs/assets/performance.png" alt="Measured headless frame rates on Raspberry Pi Zero 2 W" width="100%" />
</p>

Headless measurements on the Zero 2 W vary by game.
- **PICO-8** runs Celeste Classic at **322 fps**, **Game Boy / GBC** runs at **170–300 fps**, **NES** at **107–113 fps**, and **GBA** at **96–120 fps** in commercial games.
- **PlayStation** runs Crash Bandicoot 2 gameplay at **95–112 fps** using the ARM JIT.
- **Nintendo 64** runs at **60 fps or more** in six of eight measured scenes (Ocarina of Time at 34 fps and the Super Mario 64 title scene at 46 fps are still below target).
- **Mega Drive** runs just above full speed at **63–67 fps** in play, leaving little headroom for the host yet.

---

## Building from source

Requires stable Rust.

```sh
cargo build --release
cargo test --release
```

Test ROMs are not included in the repository. Each core's `tests/roms/fetch.sh` downloads the public test suites it uses (without them, those tests skip). N64 games are read from `N64_ROMS`, and the Mega Drive / Z80 single-step suites (~2 GB) from `SOL_MD_SINGLESTEP` (see [docs/md.md](docs/md.md)). PICO-8 tests need no extra files.

### Run any core headless

Render 600 frames of a game and save the final picture:

```sh
cargo run --release -p gb    --example run-gb    -- game.gbc 600 out.pnm
cargo run --release -p gba   --example run-gba   -- game.gba 600 out.ppm
cargo run --release -p md    --example run-md    -- game.md  600 out.ppm
cargo run --release -p sms   --example run-sms   -- game.sms 600 out.ppm
cargo run --release -p nes   --example run       -- game.nes 600 out.ppm
cargo run --release -p n64   --example run-n64   -- game.z64 600 out.ppm
cargo run --release -p psx   --example run-psx   -- game.chd 600 --picture out.ppm
cargo run --release -p pico8 --example run-pico8 -- game.p8.png 600 out.ppm
```

---

## License

MIT, see [LICENSE](LICENSE).

- PICO-8's font (`cores/pico8/src/font.bin`) is Lexaloffle's, released under CC0.
- The web frontend uses [Figtree](web/public/Figtree-OFL.txt) (SIL Open Font License) and Phosphor icons (MIT).
- Master System and Game Gear catalogue metadata uses data from `libretro-database` under [CC BY-SA 4.0](web/public/gamedb-LICENSE.txt).
- PICO-8 is a trademark of Lexaloffle Games; this project is not affiliated with them.
