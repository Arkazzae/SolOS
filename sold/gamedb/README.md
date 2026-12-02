# Game tables

A trimmed copy of [libretro-database](https://github.com/libretro/libretro-database) for the Sol consoles.
`sold games` uses these tables to recognise games on the card ([docs/sold.md](../../docs/sold.md)). The
`sold` package copies them into the image, to `/usr/share/sol/gamedb/`.

Licence: **CC BY-SA 4.0**, as libretro-database. The tables are a derivative work, so the same licence
applies to them.

## Files

| File | Content |
|---|---|
| `<console>.tsv` | one row per dump of a game that was sold: `name` (a No-Intro or Redump name), the recognition key (`crc` of a cartridge, `serial` of a disc) and what the database knows about it: `year`, `developer`, `publisher`, `genre` (in Polish), `players` |
| `<console>.about.tsv` | descriptions in English by game title (`game`); `wikipedia` is the title of the article the description comes from, and an empty field means the description comes from libretro-database (today the PS1's and the homebrew games' on seven consoles) |

Lines starting with `#` are comments. The first other line names the columns, and columns are separated by
a tab. Each table has only the columns that have values for that console.

A `developer` or `publisher` keeps only the part libretro-database knows: it ends some names with `?` or
`???` for the rest ("Nintendo R&D?" for the R&D team, "Sega ???" for the studio), which a game's page would
show as it is, so the tables have "Nintendo R&D" and "Sega".

A dump that lacks a year, studio, publisher, genre, players or series has them from the game's other dumps,
the likelier first (`share()` in `sold/tools/gamedb.py`): libretro-database gives Super Mario Advance 2 a year
for Europe and Japan and none for the USA. A release date and a rating stay the release's own.

## What is cut

A dump is dropped when a tag in parentheses (in the game's name or its file name) contains one of the words
below, because it is not the retail version of a game:

- pre-release, trial and demo versions: Beta, Proto, Prototype, Demo, Sample, Kiosk, Taikenban, Debug, Test,
  Competition, `(Program)`;
- pirate copies, hacks and homebrew: Pirate, Hack, bootleg (also the publisher "bootleg"),
  Aftermarket, Homebrew, HB;
- BIOS files (`[BIOS]`).

Dumps from later releases and services are dropped only when the game has another dump in the table. A game
that came out only that way stays: 40 Winks on N64 (Piko Interactive), Sega Channel games, Star Mobile from
the Mega Drive Mini 2. The tags of such releases are: Virtual Console, Switch, Switch Online, Steam, Mini
(Classic Mini, Mega Drive Mini), Mega Drive 4, Collection, Collector's Series, Arcade Archives, Arcade
Garage, Namco Museum, Capcom Town, Animal Crossing, Disney Classic Games, Evercade, Retro-Bit, Limited Run,
iam8bit, QUByte Classics, Piko Interactive, ModRetro, Strictly Limited, Rerelease, Extract, e-Reader, Wii,
GameCube, Club Nintendo, Sega Channel, Game Toshokan, LodgeNet.

A few games leave the table by hand, whatever the database says: a title that spells a word an AI tool is
named for would only read as a stray mention in shipped data. `EXCLUDED` in `sold/tools/gamedb.py` drops
such a dump whole, `SCRUBS` cuts such a phrase out of a description so the sentence reads on after it; both
hold when the tables are regenerated.

What stays: unlicensed games (Tetris by Tengen, Codemasters) and every retail release: limited editions
(Genteiban, Premium Box), budget reissues (PlayStation the Best, Major Wave), Nintendo Power, and versions
with rumble. A file of a dropped version is still recognised as the retail game of the same title, if the
table has one. The lists are `JUNK` and `LATER` in `sold/tools/gamedb.py`.

## What is added back

Those tags are about the No-Intro and Redump sets. libretro-database also lists romhacks, translations and homebrew
in folders of their own, `hacks` and `homebrew`, and `extras()` in `sold/tools/gamedb.py` appends those to the
table: 355 rows on ten consoles, with a homebrew game's description where it has one. Nothing already in a table
changes.

- A row whose CRC is a sold game's is left out, as it would take that game's place.
- Discs get no `hacks` rows: a patched disc keeps its serial, so it is recognised as its game already.
- libretro's CRCs of NES homebrew are of the whole file with its iNES header, which `sold` tries first, so a file
  with that header is known by its CRC and one with another header by its name.

## Refreshing

The tables change only together with the libretro-database commit pinned as `COMMIT` in
`sold/tools/gamedb.py`. To take a newer database, change `COMMIT` and run from `sold/`:

```sh
python3 tools/gamedb.py --cache /tmp/lrdb
```

`--cache` is a directory for the downloaded DAT files (about 30 MB). Give an empty one when `COMMIT` is new.

These tables hold libretro-database alone. What it lacks comes from other databases in text packs that are kept
out of the repository and the image ([docs/sold.md](../../docs/sold.md), "Game data packs").

The repository holds no artwork. `sold covers` takes it on the console from the packs behind the owner's token,
then from libretro-thumbnails for what they lack: covers (`boxart`), and on request in-game frames (`snap`), title
screens (`title`) and logos (`logo`, which has no pack).
