# Nintendo GameCube

GameCube is experimental on the native host and in the browser. Compatibility
and speed vary by title and hardware.

## Browser

Choose an ISO, GCM or RVZ in the [browser library](../web/README.md). RVZ supports
zstd or uncompressed data. The browser uses the PowerPC interpreter and software
GX. Expect slow video and audio gaps. The first 600 fields of Luigi's Mansion
averaged about 8 fields per second in a headless WebAssembly check on an x86-64
server. This measures the start of the game, including the logo.

The browser stores a separate 251-block card in slot A for each game and profile.
Quick Resume and the manual slot leave the latest card contents in place.
Disc switching, shared cards across games, JIT, GPU rendering and rumble
are native features. The two sticks, analog triggers and buttons work through
the standard gamepad mapping. See the [keyboard layout](../web/README.md#controls).

## Native console

Put unpacked disc images in `games/gamecube/` or upload them in the web panel.
Existing `gc` and `ngc` folders work too. Use ISO, GCM, or RVZ with zstd or
no compression. Wii images and RVZ with bzip2 or LZMA are unsupported.
The disc's own apploader boots the game without an external IPL.

Open **Library → Nintendo GameCube** and select a title. On a development
system with a working display, the equivalent command is

```sh
cargo run --locked --release -p solhost -- gamecube "games/gamecube/Game.rvz"
```

For two-disc games, keep both images in the same folder and use matching
names such as `Game (Disc 1).rvz` and `Game (Disc 2).rvz`. Launch disc 1.
When prompted, use **Change disc** in the game menu. The host checks the
game, maker and disc number before switching. Resume from the same library
entry you launched. Both images must remain available for paired states.

## Controls

Up to four players can use separate controllers. The default mapping follows
button position. The letters setting maps A, B, X and Y by name.

| Controller | GameCube |
|---|---|
| Bottom, left, right, top | A, B, X, Y |
| Left stick, right stick | Control stick, C stick |
| D-pad | D-pad |
| LT, RT | L, R with analog travel and a click near full press |
| RB | Z |
| Menu | Start |

Digital triggers use zero or full travel. Games can request rumble through the
controller polling commands when the pad and system settings allow it.

## Saves

Each profile shares one slot A card across its games. The host creates a
251-block card on first use and writes it atomically to
`saves/gamecube/card-a.raw` when a game saves. Keep `card-a.raw` reserved
when naming images. A full backup includes the card. The web panel also
offers a separate download.

Quick Resume and numbered states live under `saves/gamecube/<game>/` and
participate in per-game cloud sync. Restoring a state keeps the current
card contents, including progress made in other games. A stopped core
leaves the previous Quick Resume intact. Single-disc states use format 16
and the loader also accepts version 15. Paired states add a disc identifier.

## Runtime and checks

`cores/gamecube` implements the PowerPC CPU, devices, software GX renderer
and save states. The host enables native blocks on supported ARM, AArch64
and Linux x86-64 CPUs. `cores/gamecube-gl` handles GPU rendering on compatible
OpenGL ES 3.1 drivers. The host tries a separate graphics thread first.
Use `SOLHOST_GX=software` to compare against software rendering or
`SOLHOST_GX=same-thread` to use the display context. The host converts
32 kHz stereo output to 48 kHz.

The tests below use generated discs for boot, card writes, disc switching,
state restore and fault recovery. The optional audio test needs a disc with
a visible picture and audible samples in the first 120 fields.

```sh
EGL_PLATFORM=surfaceless LIBGL_ALWAYS_SOFTWARE=1 cargo test --locked \
  -p gamecube -p gamecube-gl -p disc -p solhost -p solui -p sold
GAMECUBE_DISC=/path/to/Game.rvz SOLHOST_SAVES="$(mktemp -d)" \
  cargo test --locked --release -p solhost --bin solhost a_disc_runs -- --ignored
```

For repeatable graphics checks, build the diagnostic runner and supply your
own discs and matching states. The script lists the seven scenes and compares
42 software-rendered pictures with the stored hashes.

```sh
cargo build --locked --release -p gamecube --example run-gamecube
python3 cores/gamecube/tools/gamecube-gate.py DISCS STATES --jit
```

Host FPS measures presentation cadence. A game can repeat the same picture
over several fields. A fast host can therefore report 60 FPS for a title
that produces fewer distinct images. RetroAchievements are unavailable for
GameCube.
