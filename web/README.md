# Sol in a browser

The Sol console's own emulators on a web page, with the console's interface: Start, the Library and Settings,
driven by a pad or the keyboard. Players add their own game files; games, saves and profiles stay in their
browser. Two-player NES rooms relay pad input and temporary emulator snapshots. Once loaded, the page works offline and can be installed as an app.

Consoles: NES (`.nes`), Mega Drive (`.md`, `.gen`, `.smd`, `.bin`), Master System (`.sms`), Game Gear (`.gg`), SG-1000 (`.sg`), SuperGrafx (`.sgx`), Atari 2600 (`.a26`),
Game Boy (`.gb`), Super Game Boy (`.sgb`), Game Boy Color (`.gbc`, `.cgb`), Game Boy Advance (`.gba`), Nintendo DS (`.nds`, `.srl`), Nintendo 64 (`.z64`, `.n64`, `.v64`, `.u64`), PC Engine / TurboGrafx-16 HuCards (`.pce`) and PICO-8 (`.p8`, `.p8.png`).
Super Nintendo accepts `.sfc`, `.smc`, `.swc`, `.fig`, Sufami Turbo (`.st`) and Satellaview (`.bs`).

Use the [interactive diagnostic set](../docs/diagnostics.md) to try the experimental systems and check their controls.

[Sega CD](../docs/segacd.md) accepts homebrew data tracks in `.scd`, `.iso`, `.bin` or `.img` files.
[PC Engine CD](../docs/pcecd.md) accepts single 2048-byte sector data tracks in `.pcecd` or `.iso` files.
[Sega 32X](../docs/mars.md) accepts raw `.32x` and `.bin` cartridges. These three cores have
interactive diagnostics, limited boot services and no confirmed commercial compatibility.

[Neo Geo AES](../docs/neogeo.md) takes plain homebrew `.neo` images.
[Atari 7800](../docs/a7800.md) takes NTSC `.a78` cartridges.
[Atari Lynx](../docs/lynx.md) loads BLL programs marked BS93 in `.o` and `.lyx` files.
[WonderSwan](../docs/ws.md) takes raw `.ws` or `.wsc` images with a 16-byte cartridge footer.
[Virtual Boy](../docs/vb.md) shows the left eye from `.vb` and `.vboy` cartridges.
[Nintendo 3DS](../docs/n3ds.md) runs experimental `.3dsx` homebrew. Touch or drag on the lower screen, or hold LT and steer the D-pad, then press RT.
[Wii](../docs/wii.md) runs experimental PowerPC homebrew programs in plain `.dol` format.

[Nintendo GameCube](../docs/gamecube.md) accepts `.iso`, `.gcm` and `.rvz` (zstd or uncompressed).
This experimental port can run well below real time. Each game has its own 251-block
card per profile. Use single-disc images. Import requires enough memory to read the file.

[PlayStation 2](../docs/ps2.md) accepts ISO, CHD and ELF, [PSP](../docs/psp.md) accepts UMD ISO
and [original Xbox](../docs/xbox.md) accepts XBE, ISO and XISO. All three are experimental
and support manual states and Quick Resume. Large disc imports need free browser storage.
Slow games can have audio gaps. See the system guides for controls and save formats.

[Dreamcast](../docs/dreamcast.md) (experimental) accepts GD-ROM CHD v5 and bootable single-track ISO.
Games may run slowly with gaps in the audio. Each game has a 128 KiB VMU per profile.
Loading a slot or Quick Resume also restores the VMU from that point.

Sega Saturn (experimental) accepts single-track `.iso` and `.bin` files and CD images in CHD v5.
Use CHD for games with audio tracks. Each game has 32 KiB of backup RAM per profile.
See [Sega Saturn](../docs/saturn.md) for compatibility and controls.

PlayStation accepts CD images in CHD v5 (`.chd`) and single data tracks (`.iso`, `.bin`, `.img`)
with a PlayStation volume header. Use CHD for games with audio tracks. The whole image must fit
in browser memory. Each profile gets a separate 128 KiB memory card for each game.

Select the game and any extra files together. For `Title.st`, add `sufami.rom` and optionally a
second cartridge named `Title.slot-b`. For `Title.bs`, add `bsx.rom`. For Super Game Boy, use
`Title.sgb` alone or add `sgb.rom` for the original SNES adapter software. The browser keeps these
files in the local library. See [SNES](../docs/snes.md#cartridge-firmware) for chip firmware and
adapter limits. MSU-1 and light guns require the native host.

Single-player runs from any static host. For online play, use Docker Compose or the Cloudflare demo Worker.
Both run the same Rust room logic. Players join without accounts.

## Run it with Docker

From this folder:

```sh
docker compose up -d
```

Then open <http://localhost:8080>. The image builds the emulators (Rust to WebAssembly) and the page (Vite),
and serves them with [Caddy](https://caddyserver.com).

### Play NES together

Open the game's details in the library and choose **Play online**. Copy the invitation link or tell the
other player the room code. They can open the link or choose **Join by code** on Start on the same
installation. Both players need the same NES file and emulator build. Each presses **Ready to play**.
Each browser's first gamepad or keyboard controls its assigned seat, P1 or P2.

The host may start with their local progress. With Quick Resume off, the room starts from the
cartridge save. The session uses temporary saves for both players. A brief delay can be covered by
up to six predicted frames. Longer stalls show a waiting message. Each screen also indicates when
either player’s emulator is running slowly.
Opening the game menu pauses the room. A brief network drop reconnects automatically while the tab
remains open. Choosing **Exit** closes the room for both players.

### HTTPS

Browsers let a page keep games, play sound through an AudioWorklet and work offline only on a secure page:
`https://`, or `http://localhost`. To use Sol from other devices, set `SOL_ADDRESS` in `compose.yaml` and
publish port 443:

| `SOL_ADDRESS` | What it is for |
|---|---|
| `:80` (the default) | `http://localhost`, or behind a proxy that already does HTTPS |
| `sol.example.org` | a public name pointing at the server: Caddy gets and renews its certificate |
| `https://192.168.1.10` | an address at home: Caddy makes its own certificate, which each device must trust once |

### Build arguments

| Argument | Default | Meaning |
|---|---|---|
| `SOL_BASE` | `/` | the path the page is served under, e.g. `/sol/` for `https://example.org/sol/` |
| `SOL_COMMIT` | empty | the commit Settings › System shows beside the version |

```sh
docker build -f web/Dockerfile --build-arg SOL_BASE=/sol/ -t sol-web .   # from the repository's root
```

## Cloudflare demo

The Worker in `web/cloud` serves the built page at the root of its domain. Each room gets its own
Durable Object. The Worker has no account or cloud-save dependency. Build the root-path web assets
and the Rust room module locally. From `web/`:

```sh
rustup target add wasm32-unknown-unknown
cargo install --locked wasm-bindgen-cli --version 0.2.127
pnpm install --frozen-lockfile
pnpm core
pnpm build
cd cloud
pnpm install --frozen-lockfile
pnpm dev
```

Open <http://localhost:8787>. To check the bundle locally, run `pnpm exec wrangler deploy --dry-run`
from `web/cloud/`. To publish this separate demo to your account, use `pnpm exec wrangler deploy`
from the same directory. The supplied configuration provisions the room namespace and serves the assets
together. [Durable Object WebSockets](https://developers.cloudflare.com/durable-objects/best-practices/websockets/)

## Host it anywhere else

Build it once, then copy `dist/` to any static host (nginx, Apache, Netlify, Cloudflare Pages, GitHub Pages,
Vercel, an S3 bucket). You need stable Rust with the wasm32 target, Node 22.18 or newer (the tools are
TypeScript that Node runs as it is) and pnpm:

```sh
rustup target add wasm32-unknown-unknown
pnpm install
pnpm core     # the emulator and netplay WASM modules
pnpm build    # the page, to dist/ (SOL_BASE=/sol/ for a sub-path)
```

What the server should do:

- Serve `.wasm` as `application/wasm` (most servers already do).
- Keep `assets/` for a long time (the names carry a hash) and ask again for `index.html`, `sw.js` and
  `manifest.webmanifest` (`Cache-Control: no-cache`), so a new build reaches the players.
- Serve over HTTPS (see above).

No special headers (COOP, COEP) are needed: the page does not use SharedArrayBuffer.

For multiplayer on a separate static host, route the WebSocket at the app's base path (for example
`/sol/netplay`) to `/netplay` on your room server. Build it from the workspace with
`cargo build --release -p sol-rooms`. Its default listen address is `127.0.0.1:8788`, configurable
with `SOL_ROOMS_LISTEN`. A static-only deployment still supports offline solo play.

## Updating

Build and deploy again. A player's browser fetches the new version in the background and starts it the next
time Sol is opened; a game being played is never reloaded.

## What players need to know

- **Where their data is.** In the browser they use, in that browser's storage for this site: games, each
  profile's saves, Quick Resume states and favourites, and the settings. Another browser or device starts
  empty. Clearing the site's data in the browser removes it all.
- **Keeping it.** Settings › Games › Keep the games asks the browser not to clear the games when it runs short
  of room; installing Sol as an app usually gets this too.
- **Saves to and from other emulators.** A game's page (Menu, or `I`) downloads its cartridge save as a `.sav`
  and takes one back.
- **Recognised cartridges.** Master System and Game Gear files are matched by checksum, even after a
  rename. Nintendo DS uses the game code in the card header. A recognised game shows its catalogue title in the library. Open its details to see the
  release year, developer and player count when available. Other games keep their filename-based title.
  Recognition works offline and also applies to cartridges already in your library.
- **Profiles.** Each person has their own saves, Quick Resume and favourites; the games are shared.

You can try Master System and Game Gear with the [two small diagnostic cartridges](../docs/sms.md#run-a-cartridge)
built from this repository. Add both files, open one and hold Z to change the screen from red to green.

### Controls

The menus follow a pad (A chooses, B goes back, LB/RB change section) and the keyboard stands in for it. In a
game the keyboard is the first player's pad, its buttons where they sit on the console's own pad (Settings ›
Pads and keyboard lists them for every console):

On GameCube, I/J/K/L move the main stick, T/R/G/Y move the C stick and arrows control
the D-pad. Z/A/X/S press A/B/X/Y, W presses Z, 1/3 press L/R and Enter presses Start.
Up to four standard controllers can use both sticks and analog triggers.

On Dreamcast use I/J/K/L for the stick, arrows for the D-pad, Z/X/A/S for A/B/X/Y,
1/3 for the triggers and Enter for Start. Up to four gamepads are supported.

On Sega Saturn press A/Z/X for A/B/C, Q/S/W for X/Y/Z and 1/3 for L/R. Enter starts the game.
The triggers control L/R on a gamepad. Use Tab to fast-forward.

On [PlayStation](../docs/psx.md) use up to two digital pads. Z/X/A/S press Cross, Circle,
Square and Triangle. Q/W press L1/R1 and 1/3 press L2/R2. Tab fast-forwards.

On [Nintendo 64](../docs/n64.md) the left stick moves and the right stick presses the C buttons.
Use I/J/K/L for the stick and the arrows for the D-pad. Z and A press A and B, 1 presses Z,
Q and W press L and R, and Shift/X/S/3 press C up/down/left/right. Tab fast-forwards.

On [Nintendo DS](../docs/nds.md) press or drag on the lower screen with a mouse, pen or finger.
Hold LT and use the D-pad to move the stylus, then press RT to touch. On the keyboard use
1 with the arrows to move and 3 to touch. Tab fast-forwards.

| Key | In the menus | In a game |
|---|---|---|
| Arrows | move | d-pad |
| Enter | choose (A) | Start |
| Esc | back (B) | game menu |
| Q, E | sections, consoles (LB, RB) | |
| PgUp, PgDn | letter (LT, RT) | |
| F, R, I | favourite (X), start over (Y), details (Menu) | F: full screen |
| X, Z | | the pad's right and bottom buttons (A and B on Nintendo's consoles) |
| A, S | | the pad's left and top buttons |
| Q, W | | the bumpers (the GBA's L and R) |
| Shift | | Select |
| Tab | | fast forward while held |
| `` ` `` | | performance counter |

Pads (the standard gamepad mapping: Xbox, PlayStation, Switch Pro and most others) work in both as soon as a
button is pressed. Pads in the order they were connected are players 1 to 4.

## Development

```sh
cargo run -p sol-rooms  # for online play, in a separate terminal
pnpm dev      # the page with live reload (build the emulators once first: pnpm core)
pnpm types    # svelte-check and the tools' types
pnpm test     # browser tests in a fresh headless profile (SOL_BROWSER names the browser's executable)
pnpm check    # the WebAssembly build against the native one, frame by frame
pnpm test:rooms  # two Chromium profiles against Compose, SOL_TEST_URL selects another deployment
```

The design and the internals are in [docs/web.md](../docs/web.md).

## Licences

The emulators are Sol's own (MIT). The font is Figtree (SIL Open Font License, `public/Figtree-OFL.txt`); the
icons are Phosphor (MIT). The cartridge catalogue contains data adapted from libretro-database under
CC BY-SA 4.0. [Source and licence](public/gamedb-LICENSE.txt)
