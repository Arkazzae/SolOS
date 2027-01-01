# RetroAchievements

`cheevos/` carries everything a RetroAchievements client needs except the network and the screen: a
dump's hash as the site knows it, an achievement set judged over the emulated memory, each console's
memory as RetroAchievements addresses it, the Connect API's requests and answers, and the file
format of unlocks waiting to be sent. It is a Rust port of [rcheevos](https://github.com/RetroAchievements/rcheevos)
(MIT, pinned at `0aea57b`), the C library RetroAchievements' emulators use — judged exactly as that
library judges, because the server only accepts what matches its own evaluation.

Like rcheevos itself the crate does no HTTP: the caller supplies the requests' transport, the
memory reader and what the player sees. rcheevos bundles a client (`rc_client`) that owns all three;
here they stay apart, a game host judging over the runtime and the program that owns the account
making the calls.

## The parts

- **`hash`** — a game's hash by console rule: NES, SNES, Game Boy and GBA from the file bytes, N64
  in any byte order, larger dumps hashed over a windowed read. Nintendo DS follows the
  [rcheevos DS hash](https://github.com/RetroAchievements/rcheevos/blob/master/src/rhash/hash_rom.c)
  and exposes 4 MiB of main RAM and 16 KiB of data TCM at the
  [DS memory regions](https://github.com/RetroAchievements/rcheevos/blob/master/src/rcheevos/consoleinfo.c). **`disc`** gives a PlayStation
  disc's hash through its ISO 9660 file system: the MD5 of the program `SYSTEM.CNF` boots, then of
  that program as far as its PS-X EXE header says it goes; the boot name is hashed in so that games
  on one engine differ. It reads a CHD through [shared/disc](../shared/disc), a raw CUE's 2352-byte
  sectors or the first disc of an M3U.
- **`runtime`** — parse a set's conditions (`MemAddr`) and judge them each frame: comparison and
  condition sets, hit counts, deltas and prior values, AddSource/SubSource, bit counts, pointer
  reads through memory, Measured and the leaderboard value, ResetIf/PauseIf, triggers and the
  pause/unpause/leaderboard macros of Rich Presence. `do_frame` reads and judges together;
  `read`/`judge` apart for a host that takes one memory snapshot a frame — the two give the same
  events, and the test says so for 200,000 frames.
- **`consoles`** — each console's memory as RetroAchievements numbers it (the NES's 2 KB of RAM and
  cartridge RAM, the SNES's WRAM and SRAM, the GBA's IWRAM and EWRAM, the PlayStation's RAM and
  scratchpad), which the host reads out of its own core and hands to the runtime as a peek function.
- **`api`** — the Connect API: login, the game by its hash, its set, the heartbeat, each unlock with
  its MD5 check code, Rich Presence; request forms percent-encoded, answers read with the crate's
  own small JSON reader. Every request carries a user agent of the form `Sol/<version> (<os>)
  <core>/<version>`, which the site asks of every client.
- **`queue`** — unlocks queued offline, one per tab-separated line, kept in a file with an
  exclusive lock: the host writes each unlock and syncs before showing it, and the sender removes
  only what the server has taken.

## What the server expects

Unlocks from an emulator RetroAchievements has not approved count in softcore only; an unknown
client is told so with a warning achievement (`api::WARNING_ID`), which is shown and never sent
back. Approval needs among other things a stable, unique user agent, hardcore rules (no loading
states, no cheats — a Quick Resume state drops the session to softcore), an achievement list,
Measured and Trigger on screen, and offline unlocks queued until they can be sent. See the site's
Hardcore Compliance Requirements for the full list.

## Verification

`cargo test --release -p cheevos` — 260 unit tests, taken case for case from rcheevos' own suite at
the pinned commit (condition, condset, memref, operand and trigger parsing and evaluation), plus
the JSON reader, MD5 and the API forms, and the 200,000-frame read/judge equivalence run with
unlocks, resets and an achievement deactivated mid-way.

One test asks for real data kept out of the repository: point `SOL_RA_SET` at a set's JSON as the
API returns it and the test pulls every `MemAddr` out of it and runs the whole set through one
runtime — every address must parse and every achievement be judged. The PlayStation's disc hash
is checked against rc_hash's stated rule on synthetic file systems.

Not here: HTTP and caching, the leaderboard table, and any UI — those belong to the caller, as they
do for rcheevos. A CUE whose first track keeps an INDEX 00 pregap shifts the disc hash, the same
limit rc_hash's file reading has.
