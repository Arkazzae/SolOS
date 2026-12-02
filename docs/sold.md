# The system service

`sold` is the console's system service: the program the image starts first and everything else
asks. The front and the host name it in their code (`sold wifi status`, `sold ra fetch`); this
page is its interface. It runs as root and opens no listening port except the web panel's, and
never dials out on its own beyond NTP, the achievement site, the thumbnail site and whatever
cloud server the owner links.

```
sold cloud link URL TOKEN | unlink | sync [--after-game] | resolve PATH local|cloud
sold backup [list | restore NAME]        sold time [--dry]
sold wifi scan | join SSID [PASSWORD] | forget | status
sold pad pair | off | battery
sold web                                 sold games [find SYS TEXT | choose SYS STEM NAME|- | forget SYS STEM]
sold covers [boxart|snap|title|logo]...  sold ra login USER | logout | status | set SYS FILE | fetch | send
sold usb disk                            sold cec status | wake [--input] | standby | lang | follow
sold update FILE                         sold slot commit
sold splash                              sold user
```

`SOL_DATA` moves the data partition off `/data` and `SOL_USER` stands in for the current
profile, which is how the whole suite runs on a PC. `sold user` prints the profile's id and
directory for scripts.

## What each part is

- **wifi** drives `wpa_supplicant`'s control socket; **pad** pairs Bluetooth gamepads through
  BlueZ over D-Bus; **cec** wakes the TV, makes it the source, reads its language; **time**
  sets the clock from NTP when it has Wi-Fi.
- **data** is the layout every other part reads: `/data/user` names the current profile,
  `/data/users/<id>/` holds what is one person's — saves and Quick Resume (with the host),
  favourites, the journal, the RetroAchievements account and unlock queue, the cloud journal.
- **cloud** syncs the saves with a server of the owner's own — `sold cloud link` stores its
  address and token in `/data/cloud/config` and everything moves by the cloud protocol the
  service speaks (API v2): saves keyed by profile, SHA-256 of content, a journal so the same
  file on card and cloud is recognized, `resolve` to say which side wins. **backup** keeps the
  card's save tree as dated backups. The server is `cloud/` — a Cloudflare Worker over an R2 bucket the
  owner deploys on their own account; the protocol, the `/data` layout and the conflict rules are the
  contract in [docs/cloud.md](cloud.md), which the Worker and `sold` both follow exactly.
- **games** recognizes what is on the card from the tables in `sold/gamedb` — a trimmed copy
  of [libretro-database](https://github.com/libretro/libretro-database) (CC BY-SA 4.0, see the
  folder's README; `tools/gamedb.py` regenerates them from a pinned commit). A game is what
  the player said it is, else its CRC (N64 in any byte order), DS game code, PlayStation
  serial or arcade zip name, else its name without the dump tags; the findings go to the
  console folder's `media/games.tsv`, which the front and the host then read. **covers**
  fetches box art and frames from libretro-thumbnails. The description tables cite the
  Wikipedia article each text came from; richer packs the owner's account can reach stay
  outside the repository, and `tools/enrich.py` folds such a pack into a console folder's
  `media/gamedb.pack`.
- **ra** is the RetroAchievements half that needs the network ([docs/cheevos.md](cheevos.md)):
  it logs in with the password typed at the prompt — which only the request carries, never a
  file — fetches each played dump's set into the console's shared `/data/ra/games`, and sends
  the unlocks the host queued, removing from the queue only what the server confirmed.
- **web** serves the panel on the home network while the front's WebUI screen is open, at
  `sol.local` (announced over mDNS): the card's games and their data, saves, days of play,
  achievements, uploads, the board's resources, a reboot. The page in `sold/web` is the
  console's own WebUI. It can also expose an MCP server, on the owner's switch and token:
  an assistant may read the game data, search the console's own databases, propose fixes to
  titles and descriptions, and set covers — with changes held for approval, never deleting or
  moving files, never touching saves, accounts or settings. The console calls no one; the
  assistant connects to it.
- **update** puts a system update — a tar the image build writes (`board`, `version`, the
  slot's `slot.txt` and kernel `cmdline`, `boot/`, and a `rootfs.squashfs` streamed straight
  to the slot) — into the other system slot, which the firmware starts once on trial;
  `slot commit`, called by the image's init once the front is up and staying up, keeps it,
  the watchdog brings the old slot back otherwise. On the TrimUI Smart Pro the slots live in
  U-Boot's environment (`ubootenv`). **splash** draws the boot picture on the handheld from
  the first moment init runs until the front's first frame; **usb disk** offers the games
  partition to a computer over the USB cable.

## Verification

`cargo test -p sold` — 202 tests in the code itself: the cloud protocol against a fake server
(that a synced file is not resent, conflicts, resolutions, the journal), the game tables'
matching (CRCs in every byte order, tags, translations, the archive crate's and the scan's
file lists agreeing), the achievement login and queue against a fake Connect API (a password
that never reaches the account file), the update tar and its slots, CUE playlists that cycle,
the panel's requests, the pacing of the splash bar. Nothing needs the board: `SOL_DATA` puts
every file in a temporary directory.

Not published here: the board images that package all of this together, and the art packs behind
third-party accounts — the interfaces they meet (`cloud link`, the update tar, `media/gamedb.pack`)
are the ones above.
