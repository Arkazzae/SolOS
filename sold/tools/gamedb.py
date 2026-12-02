#!/usr/bin/env python3
"""The consoles' game tables for sold games (sold/src/gamedb.rs), from libretro-database.

Writes sold/gamedb/<console>.tsv, which the image keeps in /usr/share/sol/gamedb. Each line is
one dump of a game that was sold: its No-Intro, Redump or FBNeo name, what the console recognises
it by (the CRCs of a cartridge's dumps, a disc's serial, an arcade set's zip), and its year,
studio, publisher, genre (in Polish), players, series, release date, ESRB rating and whether it
rumbles or takes analog sticks. Prototypes, demos, pirate copies, hacks and homebrew are left out
(JUNK, README.md), and so are dumps taken from later re-releases and services while the game has
another (LATER): one that came out only on the Sega Channel or a Mega Drive Mini stays. The games'
descriptions go to
<console>.about.tsv, by the game's title. Beside them come the romhacks, translations and homebrew
libretro-database lists on their own (extras).
libretro-database is CC BY-SA 4.0, and so are the tables.

    python3 tools/gamedb.py --cache /tmp/lrdb      # from sold/
"""

import argparse
import re
import urllib.parse
import urllib.request
from pathlib import Path

# libretro-database at a commit of its own, so the tables only change when this does.
COMMIT = '77f15a815241163fe4af9631ebce4c3adc954eac'
DB = f'https://raw.githubusercontent.com/libretro/libretro-database/{COMMIT}/metadat'
UA = {'User-Agent': 'SolOS-gamedb/0.1 (+https://github.com/Arkazzae/SolOS)'}

# The consoles the game host runs (host/src/core.rs). arcade() reads FBNeo's sets for when an arcade
# core comes ('arcade': 'FBNeo - Arcade Games').
SYSTEMS = {
    'nes': 'Nintendo - Nintendo Entertainment System',
    'snes': 'Nintendo - Super Nintendo Entertainment System',
    'md': 'Sega - Mega Drive - Genesis',
    'sms': 'Sega - Master System - Mark III',
    'gg': 'Sega - Game Gear',
    'gb': 'Nintendo - Game Boy',
    'gbc': 'Nintendo - Game Boy Color',
    'gba': 'Nintendo - Game Boy Advance',
    'nds': 'Nintendo - Nintendo DS',
    'ps1': 'Sony - PlayStation',
    'n64': 'Nintendo - Nintendo 64',
    'psp': 'Sony - PlayStation Portable',
    'ps2': 'Sony - PlayStation 2',
    'gamecube': 'Nintendo - GameCube',
    'xbox': 'Microsoft - Xbox',
    'dreamcast': 'Sega - Dreamcast',
}
# The consoles whose games are Redump's discs, known by their serials.
DISCS = {'ps1', 'psp', 'ps2', 'gamecube', 'xbox', 'dreamcast'}

# A dump is left out when a tag of its name or of its file's (No-Intro puts Aftermarket and Unl on
# the file only) has one of these words: not a game as it was sold. Unlicensed games stay (Tengen's
# Tetris, Codemasters). "(Program)" is a test cartridge, while an arcade set's "(... sound program)"
# is the game.
JUNK = ['Beta', 'Proto', 'Prototype', 'Demo', 'Sample', 'Kiosk', 'Taikenban', 'Pirate', 'Hack', 'Debug', 'Test',
        'Competition', 'Aftermarket', 'Homebrew', 'HB', 'bootleg']
# A dump with one of these is the game taken from a later re-release or a service: left out while
# the game has another dump.
LATER = ['Virtual Console', 'Switch', 'Switch Online', 'Steam', 'Mini', 'Mega Drive 4', 'Collection',
         "Collector's Series", 'Arcade Archives', 'Arcade Garage', 'Namco Museum', 'Capcom Town', 'Animal Crossing',
         'Disney Classic Games', 'Evercade', 'Retro-Bit', 'Limited Run', 'iam8bit', 'QUByte Classics', 'Piko Interactive',
         'ModRetro', 'Strictly Limited', 'Rerelease', 'Extract', 'e-Reader', 'Wii', 'GameCube', 'Club Nintendo',
         'Sega Channel', 'Game Toshokan', 'LodgeNet']
tags = lambda words: re.compile(r'\((?:[^)]*\b)?(?:' + '|'.join(map(re.escape, words)) + r')\b[^)]*\)', re.I)
JUNK_TAG, LATER_TAG = tags(JUNK), tags(LATER)

# The database's genres in Polish, by their first part ("Board / Shogi" is Board); the mockup's
# (the mockup's table tool) and the rest. What is not a genre is left out.
GENRES = {
    'Action': 'Akcja', 'Platform': 'Platformówka', 'Platformer': 'Platformówka', 'Role-playing (RPG)': 'RPG', 'Role-Playing (RPG)': 'RPG', 'RPG': 'RPG',
    'Action RPG': 'RPG akcji', 'Action-Adventure': 'Przygodowa akcji', 'Adventure': 'Przygodowa', 'Casual Game': 'Rodzinna',
    'Shooter': 'Strzelanka', "Shoot'em Up": 'Strzelanka', 'Gun': 'Strzelanka', 'Lightgun Shooter': 'Strzelanka',
    'Light-Gun Shooter': 'Strzelanka', 'Fighting': 'Bijatyka', "Beat'em Up": 'Bijatyka chodzona', 'Racing': 'Wyścigi',
    'Driving': 'Wyścigi', 'Sports': 'Sport', 'Basketball': 'Sport', 'Football': 'Sport', 'Tennis': 'Sport', 'Boxing': 'Sport',
    'Wrestling': 'Sport', 'Sports with Animals': 'Sport', 'Hunting and Fishing': 'Łowiectwo i wędkarstwo',
    'Puzzle': 'Logiczna', 'Thinking': 'Logiczna', 'Breakout': 'Zręcznościowa', 'Arcade': 'Zręcznościowa', 'Pinball': 'Pinball',
    'Strategy': 'Strategia', 'Simulation': 'Symulacja', 'Flight Simulator': 'Symulacja', 'Breeding': 'Symulacja',
    'Building': 'Symulacja', 'Constructing': 'Symulacja', 'Dating': 'Randkowa', 'Survival Horror': 'Survival horror',
    'Stealth': 'Skradanka', 'Compilation': 'Kompilacja', 'Board': 'Planszowa', 'Chess': 'Planszowa', 'Shogi': 'Planszowa',
    'Mahjong': 'Mahjong', 'Mahjong & Puzzle': 'Mahjong', 'Card': 'Karciana', 'Tarot': 'Karciana', 'Gambling': 'Hazardowa',
    'Quiz': 'Quiz', 'Educational': 'Edukacyjna', 'Mini Games': 'Minigry', 'Party': 'Imprezowa', 'Music': 'Muzyczna',
    'Dancing': 'Muzyczna', 'Interactive Movie': 'Film interaktywny', 'Interactive Comic': 'Komiks interaktywny',
    'Sound Novel': 'Powieść wizualna', 'Visual Novel': 'Powieść wizualna', 'Adult': 'Dla dorosłych',
}
NOT_GENRES = {'Various', 'Data', 'Demo', 'N/A', 'Browser'}

# A table's columns, in this order; each console's has those it has values for.
COLUMNS = ['name', 'crc', 'serial', 'zip', 'year', 'developer', 'publisher', 'genre', 'players', 'franchise', 'released',
           'esrb', 'rumble', 'analog']

# The DATs a dump's metadata comes from, by its CRC or (the PlayStation's) its serial.
META = ['developer', 'publisher', 'releaseyear', 'releasemonth', 'genre', 'maxusers', 'franchise', 'esrb', 'rumble', 'analog']
# What a game's dumps have in common.
SHARED = ['year', 'developer', 'publisher', 'genre', 'players', 'franchise']


def dat(cache, folder, system):
    path = cache / folder / f'{system}.dat'
    if not path.exists():
        req = urllib.request.Request(f'{DB}/{folder}/{urllib.parse.quote(system)}.dat', headers=UA)
        try:
            with urllib.request.urlopen(req, timeout=120) as r:
                text = r.read().decode('utf-8', 'replace')
        except urllib.error.HTTPError as e:
            if e.code != 404:
                raise
            text = ''
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding='utf-8')
    return path.read_text(encoding='utf-8')


def blocks(text):
    """Every game ( ... ) block: its names (name and comment lines), {field: value} of its own
    lines, and its roms' CRCs, serials and file names."""
    for b in re.findall(r'^game \($(.*?)^\)$', text, re.M | re.S):
        names = re.findall(r'^\t(?:name|comment) "(.*)"$', b, re.M)
        fields = dict(re.findall(r'^\t(\w+) "?(.*?)"?$', b, re.M))
        crcs = [c.upper() for c in re.findall(r'\bcrc ([0-9A-Fa-f]{8})', b)]
        serials = re.findall(r'\bserial "([^"]+)"', b)
        roms = re.findall(r'\brom \( name "?(.+?)"? size', b)
        yield names, fields, crcs, serials, roms


def junk(names, roms, fields):
    """Whether a dump is left out ('junk'), left out while its game has another ('later'), or kept."""
    if (any(JUNK_TAG.search(n) or '(Program)' in n for n in names + roms) or any(n.startswith('[BIOS]') for n in names)
            or fields.get('publisher', '').lower() == 'bootleg'):
        return 'junk'
    return 'later' if any(LATER_TAG.search(n) for n in names + roms) else None


def title(name):
    """A game's title from a dump's name, as sold's gamedb.rs base() has it (without its case):
    the tags in brackets cut, "Zelda, The - X" as "The Zelda: X"."""
    cut = min([name.find(t) for t in (' (', ' [') if t in name] or [len(name)])
    main, sep, rest = name[:cut].strip().partition(' - ')
    if main.endswith(', The'):
        main = 'The ' + main[:-5]
    return f'{main}: {rest}' if sep else main


def rank(name):
    """The dump that stands for its game, the likelier first: the USA's, the world's, Europe's;
    before a revision or a later disc; the shorter name."""
    region = next((i for i, r in enumerate(('USA', 'World', 'Europe')) if r in name), 3)
    return (region, '(Rev' in name, '(Disc' in name and '(Disc 1' not in name, len(name))


def genre(value):
    first = (value or '').split('/')[0].strip()
    if not first or first in NOT_GENRES:
        return ''
    return GENRES.get(first, GENRES.get(value, ''))


def clean(value):
    """A field as a line of the table: no tabs or line breaks, '' for the unknown."""
    value = (value or '').strip()
    return '' if value in ('N/A', '?', '-') else re.sub(r'\s*[\t\r\n]+\s*', ' ', value)


def studio(value):
    """A developer or publisher as the game's page shows it: libretro-database ends a name with ?
    or ??? for the part it does not know (Nintendo R&D?, the R&D team; Sega ???, the studio), which
    a player would read as a fault, so the known part stays alone. A title may end in ? and is not
    this."""
    return re.sub(r'\s*\?+$', '', clean(value))


def cartridges(cache, system):
    """No-Intro dumps, the metadata of each by its CRC (every regional name of a dump finds it)
    and by its name. NES lists a dump twice, with its iNES header and without: one line, both CRCs.
    A DS card's dump keeps its game code too (BKAJ), which its header has: a dump trimmed or of
    another size is known by it."""
    rows = {}
    for names, fields, crcs, serials, roms in blocks(dat(cache, 'no-intro', system)):
        if (left := junk(names, roms, fields)) == 'junk':
            continue
        row = rows.setdefault(names[0], {'name': names[0], 'crc': [], 'serial': [], 'later': left == 'later'})
        row['crc'] += [c for c in crcs if c not in row['crc']]
        if system == SYSTEMS['nds']:
            codes = [s for s in serials if re.fullmatch(r'[A-Z0-9]{4}', s)]
            row['serial'] = list(dict.fromkeys(row['serial'] + codes))
    by_crc, by_name = {}, {}
    for folder in META:
        for names, fields, crcs, _, _ in blocks(dat(cache, folder, system)):
            for c in crcs:
                by_crc.setdefault(c, {}).update(fields)
            for n in names:
                by_name.setdefault(n, {}).update(fields)
    for row in rows.values():
        meta = dict(by_name.get(row['name'], {}))
        for c in row['crc']:
            meta.update(by_crc.get(c, {}))
        row.update({k: v for k, v in meta.items() if k not in ('name', 'crc', 'serial')})
    return list(rows.values()), {}


def discs(cache, system):
    """Redump discs, the metadata of each by its serial (SYSTEM.CNF on the disc), as the developer
    table names its games differently ("(Disc 1 of 3)"); its descriptions, by the game's title."""
    by_serial = {}
    for folder in ['developer'] + [f for f in META if f != 'developer']:
        for _, fields, _, serials, _ in blocks(dat(cache, folder, system)):
            for s in filter(None, serials + [fields.get('serial', '')]):
                by_serial.setdefault(s, {}).update({k: v for k, v in fields.items() if k not in by_serial.get(s, {})})
    rows, about = {}, {}
    for names, fields, _, serials, roms in blocks(dat(cache, 'redump', system)):
        if (left := junk(names, roms, fields)) == 'junk':
            continue
        serial = fields.get('serial') or (serials or [''])[0]
        row = rows.setdefault(names[0], {'name': names[0], 'serial': [], 'later': left == 'later'})
        row['serial'] += [s for s in [serial] if s and s not in row['serial']]
        meta = by_serial.get(serial, {})
        row.update({k: v for k, v in meta.items() if k not in ('name', 'serial', 'description')})
        if clean(meta.get('description')):
            about.setdefault(title(names[0]), []).append((rank(names[0]), clean(meta['description'])))
    return list(rows.values()), {t: min(texts)[1] for t, texts in about.items()}


def extras(cache, system, disc, sold_crcs):
    """The romhacks, translations and homebrew libretro-database lists apart (hacks, homebrew), as
    rows like No-Intro's, with a homebrew game's description; a game whose CRC is one of a sold game's
    is left out, as it would take that game's place, and it says how many. A disc's patch keeps its
    serial, so a hacked disc is its game already: no hacks for discs."""
    rows, about, clashes = [], {}, 0
    for folder in ([] if disc else ['hacks']) + ['homebrew']:
        # Four spaces in some of these files, a tab in the rest.
        for names, fields, crcs, _, _ in blocks(re.sub(r'^ {4}', '\t', dat(cache, folder, system), flags=re.M)):
            if not names:
                continue
            if sold_crcs & set(crcs):
                clashes += 1
                continue
            rows.append({**{k: v for k, v in fields.items() if k not in ('name', 'crc', 'serial')},
                         'name': names[0], 'crc': [] if disc else crcs, 'serial': [], 'later': False})
            if folder == 'homebrew' and clean(fields.get('description')):
                about[title(names[0])] = clean(fields['description'])
    return rows, about, clashes


def arcade(cache, system):
    """FBNeo sets, by their zip's name: an arcade game's file is its set."""
    rows = []
    for names, fields, _, _, roms in blocks(dat(cache, 'fbneo-split', system)):
        if (left := junk(names, [], fields)) == 'junk':
            continue
        zips = [r[:-4] for r in roms if r.lower().endswith('.zip')]
        rows.append({**fields, 'name': names[0], 'zip': zips[:1], 'later': left == 'later'})
    return rows, {}


def values(row):
    users = row.get('users') or row.get('maxusers') or ''
    year = row.get('releaseyear', '')
    # A list of keys, or one from a table's own line.
    keys = lambda k: ' '.join(v for v in ([row[k]] if isinstance(row.get(k), str) else row.get(k, [])) if v)
    return {
        'name': clean(row['name']),
        'crc': keys('crc'),
        'serial': keys('serial'),
        'zip': keys('zip'),
        'year': year if re.fullmatch(r'(19|20)\d\d', year) else '',
        'developer': studio(row.get('developer')),
        'publisher': studio(row.get('publisher')),
        'genre': genre(row.get('genre')),
        'players': users if users.isdigit() and users != '0' else '',
        'franchise': clean(row.get('franchise')),
        'released': released(year, row.get('releasemonth', ''), row.get('releaseday', '')),
        'esrb': '' if row.get('esrb_rating', '').upper() in ('', 'NOT RATED', 'RP') else clean(row['esrb_rating']),
        'rumble': '1' if row.get('rumble') == '1' else '',
        'analog': '1' if row.get('analog') == '1' else '',
    }


def share(rows):
    """What a dump lacks, from the game's other dumps, the likelier first: libretro-database has
    Super Mario Advance 2's year for Europe and Japan and not for the USA. A release date and a
    rating are the release's own, and stay as they are."""
    games = {}
    for row in sorted(rows, key=lambda r: rank(r['name'])):
        games.setdefault(title(row['name']).lower(), []).append(row)
    for dumps in games.values():
        for column in SHARED:
            known = next((d[column] for d in dumps if d[column]), '')
            for dump in dumps:
                dump[column] = dump[column] or known


def released(year, month, day):
    """A release date as far as it is known: 1996-09-09, 1990-02, or nothing without the month."""
    if not re.fullmatch(r'(19|20)\d\d', year) or not month.isdigit() or not 1 <= int(month) <= 12:
        return ''
    if day.isdigit() and 1 <= int(day) <= 31:
        return f'{year}-{int(month):02}-{int(day):02}'
    return f'{year}-{int(month):02}'


def table(path, head, columns, lines):
    path.write_text(head + '\t'.join(columns) + '\n' + ''.join('\t'.join(l) + '\n' for l in lines), encoding='utf-8')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--cache', type=Path, required=True)
    ap.add_argument('--out', type=Path, default=Path(__file__).resolve().parent.parent / 'gamedb')
    ap.add_argument('--only', nargs='+', metavar='CONSOLE', help='write only these consoles\' tables (a new console, say)')
    args = ap.parse_args()
    args.out.mkdir(parents=True, exist_ok=True)
    for sid, system in SYSTEMS.items():
        if args.only and sid not in args.only:
            continue
        read = arcade if sid == 'arcade' else discs if sid in DISCS else cartridges
        rows, about = read(args.cache, system)
        sold = {title(r['name']).lower() for r in rows if not r['later']}
        rows = [values(r) for r in rows if not r['later'] or title(r['name']).lower() not in sold]
        sold_crcs = {c for r in rows for c in r['crc'].split()}
        added, more, clashes = extras(args.cache, system, sid in DISCS, sold_crcs)
        known = {r['name'] for r in rows}
        rows += [values(r) for r in added if r['name'] not in known]
        about = {**more, **about}
        share(rows)
        columns = [c for c in COLUMNS if any(r[c] for r in rows)]
        lines = sorted({tuple(r[c] for c in columns) for r in rows})
        head = f'# {system}: libretro-database {COMMIT[:7]} (CC BY-SA 4.0), by sold/tools/gamedb.py.\n'
        table(args.out / f'{sid}.tsv', head, columns, lines)
        if about:
            head = f'# {system}: descriptions from libretro-database {COMMIT[:7]} (CC BY-SA 4.0), by sold/tools/gamedb.py.\n'
            table(args.out / f'{sid}.about.tsv', head, ['game', 'about'], sorted(about.items()))
        print(f'{sid}: {len(lines)}' + (f', {len(about)} described' if about else '') + (f', {len(added)} extras' if added else '')
              + (f', {clashes} left out for a sold CRC' if clashes else ''))


if __name__ == '__main__':
    main()
