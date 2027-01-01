# Console data and the cloud

What the console keeps in `/data`, in which format, and how saves reach the cloud: a Worker the console's
owner deploys on their own Cloudflare account (`cloud/`). This document is the contract. The Worker and
`sold` do exactly what is written here. Whose data is whose when a console has several people on it is
[docs/ui.md](ui.md); this document has the layout and the protocol.

Status (2026-11-09): the Worker and `sold` speak API v2, in which a profile's saves are kept under its key.
They are tested together on a PC against `wrangler dev` (`cloud/test/sync.sh`), and from a deployed Worker
the first real sync moved 50 saves (51 MB) over a Zero 2 W's Wi-Fi in 54 s. The game host writes saves in
this layout and the UI resolves conflicts through `sold cloud resolve`.

There is no database and none is needed. There are a dozen settings, one program writes them, and power can
disappear at any moment. Small text files written atomically are enough, and directories are the save store.

## `/data`

| Path | Content | Written by |
|---|---|---|
| `/data/settings` | the Settings screen | `solui` |
| `/data/user` | the current profile's id, one line | `solui` |
| `/data/users/<id>/profile` | the profile: its `name`, `key` and `pads` ([docs/ui.md](ui.md)) | `solui` |
| `/data/users/<id>/saves/<console>/<game>/<file>` | the profile's game saves | the game host, `sold` |
| `/data/users/<id>/saves/gamecube/card-a.raw` | the profile's shared GameCube card | the game host, `sold backup` |
| `/data/users/<id>/favourites` | the profile's favourites (Hall of Fame): console and game file name | `solui`, `sold web` |
| `/data/users/<id>/activity` | the profile's play sessions: a line each, its end in Unix time (0 when the clock could not tell), its seconds, the console and the game's file name without the extension, apart by tabs | the game host |
| `/data/users/<id>/ra/` | the profile's RetroAchievements account, unlocks and queue ([docs/cheevos.md](cheevos.md)) | `sold ra`, the game host |
| `/data/users/<id>/cloud/synced` | state of every save of the profile after its last sync | `sold` |
| `/data/users/<id>/cloud/conflicts` | saves of the profile that differ on the card and in the cloud | `sold` |
| `/data/cloud/config` | Worker URL, token, console id (mode 0600); the console's, every profile uses it | `sold cloud link` |
| `/data/hidden` | games hidden in the Library: console and game file name | `solui`, `sold web` |
| `/data/matches` | what the user matched a game to by hand ([docs/sold.md](sold.md)) | `sold games choose` |
| `/data/ra/games/<hash>.json` | the achievement sets, cached for every profile | `sold ra` |
| `/data/bluetooth`, `/data/dropbear`, `/data/boot.log` | paired pads, SSH keys, boot times | BlueZ, dropbear, init |

Every write to `/data` goes through a temporary file next to the target: write, fsync, rename onto the
target, fsync the directory. A power cut leaves the old file or the new one, never half of one. The one
exception is a profile's `activity`, a log that only grows: a session is appended as it ends (leaving the
game or falling asleep), and a reader skips a line a power cut left half written.

## Settings: `/data/settings`

UTF-8, one `key=value` pair per line, `#` starts a comment. Keys and values are fixed and do not depend on
the UI language. A missing key or an unknown value means the default. `solui` rewrites the whole file after
every change.

`solui` reads the file lossily: a byte that is not UTF-8 spoils its own line, not the file, which would
otherwise be written over with the defaults at the next change. A line this build makes nothing of (a key it
does not know, or a value of a key it knows that it does not, as a newer build wrote them) is kept: it is
written back as it was, unless the setting it belongs to is changed here.

| Key | Values (first is the default) | Row in Settings |
|---|---|---|
| `video.scaling` | `pixel` (auto, the whole height), `whole` (even pixels), `2x` … `6x`; the old `smooth` and `fill` read as `pixel` | Display › Scaling |
| `video.aspect` | `console`, `square`, `stretch`, `panorama` | Display › Aspect ratio |
| `video.background` | `black`, `blur` | Display › Background |
| `video.shader` | `clean`, `upscale`, `crt`, `lcd` | Display › Picture look |
| `video.edges` | percent of the picture, e.g. `97.5` (default `100`) | Display › Screen edges |
| `video.resolution` | `1080p`, `720p` | Display › Resolution |
| `video.pal` | `auto`, `60hz` | Display › PAL games (50 Hz) |
| `pad.rumble` | `on`, `off` | Pads and players › Rumble |
| `pad.buttons` | `console`, `xbox` | Pads and players › Buttons in games |
| `tv.wake` | `on`, `off` | TV › Turn the TV on with the console |
| `tv.sleep` | `on`, `off` | TV › Put the TV to sleep with the console |
| `tv.input` | `on`, `off` | TV › Switch the HDMI input |
| `saves.quick-resume` | `on`, `off` | Saves and cloud › Quick Resume |
| `saves.upload` | `after-game`, `manual` | Saves and cloud › Upload saves |
| `ra.mode` | `normal`, `hardcore` | RetroAchievements › Mode |
| `ra.notify` | `on`, `off` | RetroAchievements › Notifications |
| `system.lang` | `pl`, `en` | System › Language |
| `system.sleep` | `30m`, `15m`, `1h`, `never` | System › Sleep after inactivity |

## Saves: `/data/users/<id>/saves`

A profile's saves ([docs/ui.md](ui.md)). `<console>` is the short name used in the mockup (`nes`,
`snes`, `gb`, `gbc`, `gba`, `ps1`, `n64`, …). `<game>` is the game's file name in `/games` without the
extension. Each console has its own directory.

[GameCube](gamecube.md) games in one profile share `gamecube/card-a.raw`. Full backups include
the card. The per-game sync transfers Quick Resume and numbered states independently of the card.
A state restore leaves the card unchanged.

| File | Content |
|---|---|
| `sram` | the game's own save: cartridge SRAM, EEPROM or Flash, or the PS1 memory card |
| `qr` | Quick Resume: the state saved when leaving the game, and when the game falls asleep (a power cut while asleep then loses nothing) |
| `state-<n>` | a state saved by hand in the game menu (numbers only grow, nothing is overwritten) |
| `qr.ppm`, `state-<n>.ppm` | the frame at the moment of the save (for `qr.ppm` the last one the player saw, which Start's Quick Resume card shows), at the game's resolution (binary PPM); the header holds the play time (`# played <seconds>`); `solui` shows the save by it |
| `time` | play time in seconds, by the clock while the game runs (not in its menu nor asleep), written each minute and on leaving |
| `<file>.copy` | the other version after a conflict |
| `<file>.cloud` | the cloud version waiting for a decision in a conflict (never uploaded) |
| `.qr-sram` | which cartridge save `qr` was taken with (a hash and the length, or `none` for a game without one): a machine state carries the cartridge's RAM, so one older than the `sram` on the card is not loaded, and the game starts from the save |
| `.sram-refused`, `.sram-refused-2`, … | a cartridge save the core refused (a size it does not expect: the ROM replaced under the same name, a core that sizes its save differently since an update), put aside before the game's empty one can be written over it; the first free name is taken, and the file is never overwritten |
| `.sol-<pid>-<n>.tmp` | the temporary file of an atomic write, there until it is renamed over its target |

A name starting with a dot is the console's own bookkeeping, not a save. The cloud receives every other file
under a profile's `saves`, except `*.cloud`; the dot files stay on the card.

## Cloud: a Cloudflare Worker

One Worker and one R2 bucket on the console owner's Cloudflare account. The free R2 plan holds 10 GB, which
is thousands of saves and states. Deployment and development: [cloud/README.md](../cloud/README.md).

The console is linked with the Worker URL and the token chosen at deployment: in the WebUI (Console tab, also
from the cloud screen on the TV) or with `sold cloud link`. The link is the console's: every profile on it
uses it.

### A profile's key

A profile's saves are kept in the cloud under its key, 1 to 32 of `a-z`, `0-9` and `-`: the `key` line of
`/data/users/<id>/profile` when it is one, and `p<id>` when the file has no such line or the line is not
([docs/ui.md](ui.md)). Two profiles on any consoles with the same key share their saves; two with
different keys never see each other's.

### API v2

Every call under `/v2/` needs `Authorization: Bearer <token>`, otherwise 401. Calls that write also need
`X-Sol-Console: <id>` (1–32 characters from `a-z`, `0-9`, `-`), the console id that the cloud records with
the write. A save is `<key>/<path>`: `<key>` is the profile's key, `<path>` is `<console>/<game>/<file>`,
URL-encoded, as it is on the card below the profile's `saves`. A key that is not 1 to 32 of `a-z`, `0-9` and
`-`, a path of another shape, empty segments, `.`, `..`, control characters and paths over 512 bytes give 400.

Everything under `/v1/` answers 410 with one line that says the console needs an update, whatever token it
sends: nothing of API v1 is read any more. A console that finds no `/v2/ping` (a 404 or a 410 there) says
that the Worker is older than it is and that `cloud/` is to be deployed again.

Lists are plain text, one entry per line, tab-separated, path last (it may contain spaces). A deleted save
has `-` instead of the hash and `0` for its time:

```
<sha256>	<size>	<writer>	<time>	<path>
```

`<writer>` is the id of the console that wrote this version. `<time>` is when the save was written on it, in
Unix seconds, `0` when that console could not tell. `<path>` is `<console>/<game>/<file>`, without the key.
The list of backups keeps four columns, as the first API had them: hash, size, writer and the backup's name.

| Call | Response |
|---|---|
| `GET /v2/ping` | 200 `ok`: URL and token work |
| `GET /v2/saves?user=<key>` | 200, list of that profile's saves, deleted ones included, however many; 400 when `user` is missing or is not a key |
| `GET /v2/saves/<key>/<path>` | 200 with the content, `X-Sol-Sha256` and `X-Sol-Mtime`; 404 |
| `GET /v2/saves/<key>/<path>?sha256=<h>` | an older version if the cloud still keeps it, with its own `X-Sol-Mtime`; 404 |
| `PUT /v2/saves/<key>/<path>` | stores the content; headers `X-Sol-Sha256` (SHA-256 of the content), `X-Sol-Base` and `X-Sol-Mtime` |
| `DELETE /v2/saves/<key>/<path>` | deletes; header `X-Sol-Base` |
| `PUT /v2/backups` | 201, stores a backup (tar); the response is its name `<console>/<time>.tar` |
| `GET /v2/backups` | 200, list of backups (the path is the name) |
| `GET /v2/backups/<console>/<time>.tar` | 200 with the backup; 404 |
| `GET /v2/packs` | 200, the packs kept: box art, text, title screens and in-game frames (a line each: file name and size) |
| `GET /v2/packs/<console>.pack`, `<console>db.pack`, `<console>title.pack`, `<console>snap.pack` | 200 with that pack; 404. The owner puts them in the bucket under `packs/` ([docs/sold.md](sold.md)) |
| `GET /` | page without login: the Worker is running, and what to enter on the console |

Backups and packs belong to the console, not to a profile.

`X-Sol-Base` is the SHA-256 of the version the console sees in the cloud (from the list fetched at the start
of the sync), or `none` if the console thinks the cloud has no such save or has it deleted. The cloud writes
or deletes only if its current version is exactly that, or if the uploaded content is already there.
Otherwise it answers 409 and returns its current version as a list line (empty when there is no save). A
body that does not match `X-Sol-Sha256` gives 400. Two consoles uploading at once cannot overwrite each
other: the first wins, the second gets 409. Two profiles never meet in this: the same path under two keys
is two saves, with a version and a conflict each.

`X-Sol-Mtime` is the time the save was written on the console that sends it, Unix seconds as a decimal
number; `0` or no header when it is not known, and anything else is 400. The cloud keeps it with that
version and gives it back with the content and in the list. Bytes the cloud has already change nothing,
the time included.

The cloud keeps the last five versions of every save (deleted ones too) and the last eight backups of every
console (`VERSIONS_KEPT` and `BACKUPS_KEPT` in `wrangler.jsonc`). The cloud puts the time in a backup's name,
because the console has no clock.

R2 layout:

- `head/<key>/<path>`: a unique revision marker whose metadata holds the current version, size, console,
  version history with the time of each, immutable data object names and the deletion marker. Its body
  changes on every update, so an ETag condition rejects a competing write;
- `data/<key>/<path>/<sha256>/<upload>`: the content of each version. Every upload has its own object, so
  cleanup from a losing write or an older revision cannot delete bytes a newer write just published;
- `backups/<console>/<time>-<upload>.tar`: the cloud's timestamp and a unique upload id. Names from
  older versions without the upload id remain readable;
- `packs/<name>.pack`: the box art packs the owner put there.

What API v1 left in a bucket (`head/<console>/…`, `data/<console>/…`) is never read, and the lists show
only what is exactly `<console>/<game>/<file>` below a key.

### Sync

`sold cloud sync` syncs the current profile ([docs/ui.md](ui.md)): it fetches the list of its key in
one call, uploads and downloads only what differs, then exits so the Wi-Fi can switch off. For every path it
compares three versions: on the card (L), remembered after the last sync (S) and in the cloud (C). A missing
file is a version too. S is the profile's `cloud/synced`.

| Situation | Action |
|---|---|
| L = C | nothing (remembers S = L) |
| L = S, C differs | changed in the cloud: downloads C, or deletes the file on the card |
| C = S, L differs | changed on the card: uploads L, or deletes the save in the cloud |
| both changed, L and C exist | conflict: C goes to `<file>.cloud`, the path to `conflicts` |
| both changed, L deleted | the change wins: downloads C |
| both changed, C deleted | the change wins: uploads L |

A deleted save is on the list (with `-`). A save the cloud does not have at all is not treated as deleted:
the console forgets its S and uploads it again. A new or emptied bucket therefore never deletes saves from
the card. Running `sold cloud link` again with a different URL, or `unlink`, also starts from an empty S, for
every profile on the card.

A path in conflict waits until the UI asks which version to keep (`sold cloud resolve <path> local|cloud`).
The kept version goes to the cloud or the card, the other stays as `<file>.copy`. A 409 on upload means
another console was first: the path keeps its S and comes back at the next sync.

What else a sync does:

- **A game being played is left alone.** While the game host has a game loaded it keeps the marker
  `/run/sol-playing` (`SOL_PLAYING` puts it elsewhere): one line, the host's process id and the game's
  folder `<console>/<game>`, apart by a tab. A save in that folder is neither downloaded, nor uploaded, nor
  removed, nor decided: it is left for the next sync with its S and its conflict as they were. A marker whose
  process is gone (a crash leaves the file), one that cannot be read and one that names less than a console
  and a game mean nobody is playing. The marker is looked at again before every save, and again before a
  download replaces a file.
- **A save that changed while the sync ran is not overwritten or removed.** The file is hashed when the sync
  begins, and a body takes time to come. Right before it is replaced, the card is looked at again: if the
  file is not what it was, the case is decided as if the card had changed all along, so the card's version
  stays and the cloud's waits as `<file>.cloud` (a conflict). A save the cloud deleted and the card changed
  meanwhile is not removed; the next sync sends it. An upload hashes the bytes it sends.
- **One save that fails does not stop the others.** The failure is said at once (`sold: cloud: <path>: <why>`),
  counted, and the sync goes on. At the end it prints its tally line (`N sent, N fetched, N removed, N in
  conflict, N for the next sync`, and `, N failed` when some did) and then exits non-zero with the first
  failure. Nothing about a save that failed changes.
- **Conflicts survive a failed run.** `conflicts` is written at the end of every run, whatever failed: a
  path leaves it only when its save is settled (the same on both sides, or resolved), never because a run
  could not fetch its cloud version.
- **A cloud that cannot be reached ends the run.** Three saves in a row that fail for want of a network (not
  for the cloud's refusals) end it: the rest would only wait out their timeouts. They are counted among
  those left for the next sync.
- **Timeouts.** No timeout spans a whole request, which a large save on a weak link could never keep.
  Connecting (name, TCP, TLS) may take 20 s. The cloud's answer to a request, and a transfer that stands still,
  60 s. A body, in or out, has a time of its own: 30 s for a sync (10 min for a backup) and its size at
  16 KiB/s on top, so a save of tens of MB gets minutes.
- **The save's time.** `sold` sends the modification time of the file it uploads as `X-Sol-Mtime`, `0` when
  that is not a time between 2020 and 2038 (a board that had no clock yet wrote 1970). After a download it
  sets the time the cloud gave on the new file before the file is renamed into place, when it is in the same
  range; the file waiting as `<file>.cloud` is dated too, so that keeping it keeps the time. The game host's
  clock catch-up for a resumed cartridge and the order of games on Start go by these times, and so no longer
  depend on which console fetched a save when.

### Backups

`sold backup` packs one tar of the console's own data: `/data/settings` and every profile on the card
(`/data/users/<id>/`). From a profile it takes `profile`, `favourites`, `activity` and its saves (without
`*.cloud` and the dot files). It leaves out:

- `/data/cloud` (the token), `/data/bluetooth` (pad keys only fit this board), `/data/dropbear` (SSH keys),
  and Wi-Fi passwords;
- a profile's `cloud/` (what it synced belongs to the cloud linked, not to a backup) and its `ra/`: the
  RetroAchievements token, and with it the unlocks and points, which the server has again at the next
  login, and the queue of unlocks still to send, which a backup could only replace with an older one;
- the console's `hidden`, `matches`, `user`, the pads' order and the cached achievement sets.

Each file goes in with its modification time, and comes back with it when it is a time between 2020 and
2038 (the game host works out a cartridge's clock from the age of its state file, and Home orders the games
by the age of their play time); otherwise it has the time of the restore.

`sold backup restore <name>` unpacks a backup onto the card atomically, file by file, and takes only regular
files from those places: `settings`, and `users/<id>/` with `<id>` a profile's id as the frontend writes it
and one of the files above. The backup comes from the network, so it cannot overwrite the token or keys, or
plant a link. A profile in the backup that is not on the card is made, with its saves; one that is has these
files replaced. The next sync of a profile sees its restored saves as changes on the card and uploads them.
A backup from API v1 holds `saves/…` and `settings`: restoring it takes the settings and leaves the saves
out, each said (`sold: left out of the backup: …`).

### Time

The board has no clock, so after boot it does not know the date, and HTTPS certificate checks fail without
it. Before an HTTPS connection, when the clock shows a date before 2026, `sold` asks an NTP server
(`pool.ntp.org`, SNTP) and sets the system clock (`sold time`).

### `sold` commands

```sh
sold cloud link https://sol-cloud.ACCOUNT.workers.dev TOKEN   # checks, then saves
sold cloud unlink
sold cloud sync [--after-game]     # --after-game: only when saves.upload=after-game
sold cloud resolve snes/Super\ Mario\ World/sram local|cloud
sold backup [list | restore NAME]
sold time [--dry]                  # --dry: only shows the time from NTP
```

`sync` and `resolve` work on the current profile (`/data/user`). `SOL_DATA` changes the data directory
(default `/data`), `SOL_USER` the profile and `SOL_PLAYING` the game host's marker, for tests on a PC.
