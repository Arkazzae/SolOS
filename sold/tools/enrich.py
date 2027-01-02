#!/usr/bin/env python3
"""What the libretro tables lack, from other game databases: a text pack per console for sold games
(sold/src/gamedb.rs), kept in the owner's cloud next to the box art. It never goes into the repository
or the image: the owner's choice (2026-11-09) is to use these sources behind the cloud's token, and
LaunchBox and GameTDB give no licence to publish what is made of them (docs/sold.md).

What it adds, game by game (a game is a table's dumps with one title, as gamedb.rs base() has it), and
only where no dump of the game has the value:

- a description: GameTDB's (box copy, the DS and the GameCube only), then LaunchBox's;
- a year, studio, publisher, genre (in Polish, gamedb.py's) and players: GameTDB's, then LaunchBox's;
- a studio, publisher or genre from Wikidata (CC0) where neither has one. Never a year: its dates
  disagree with libretro's for 5-20% of the games even taking the earliest.

A game is found by its DS game code (GameTDB), else by its dump's exact name, else by its title with
articles, punctuation and accents gone and Roman numerals as digits. A title is a weak key, so a source
whose year is more than a year away from the table's is left out for that game: another game or edition
is worse than none. A description is one line, without a footnote mark, cut at a sentence so a game's
page takes it as it takes the PlayStation's (CAP is about libretro's longest).

    python3 tools/enrich.py collect --work ~/gamedata/2026-11-09
    python3 tools/enrich.py build --work ~/gamedata/2026-11-09 --out ~/packs                     # from sold/

--without launchbox,gametdb,wikidata leaves a source out, and a console's pack with it. The pack is

    SOL GAMEDB 1
    console nes
    source LaunchBox 2026-11-09
    <empty line>
    game<TAB>year<TAB>developer<TAB>publisher<TAB>genre<TAB>players<TAB>about<TAB>about_source
    the legend of zelda<TAB>...
"""

import argparse
import csv
import datetime
import html
import json
import re
import sys
import unicodedata
import urllib.parse
import urllib.request
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import gamedb  # noqa: E402

UA = {'User-Agent': 'SolOS-gamedb/0.1'}
SOURCES = ('gametdb', 'launchbox', 'wikidata')
CONSOLES = 'nes snes md sms gg gb gbc gba n64 ps1 nds psp ps2 gamecube xbox dreamcast pce saturn'.split()
# A description's length at most: libretro's PlayStation ones run to 1132, 804 for the 99th percentile.
CAP = 1000
# The year each console came out and the last one a game for it can plausibly be from.
YEARS = {'nes': (1983, 2000), 'snes': (1990, 2004), 'md': (1988, 2004), 'gb': (1989, 2004), 'gbc': (1998, 2006),
         'gba': (2001, 2011), 'n64': (1996, 2005), 'ps1': (1994, 2008), 'nds': (2004, 2016), 'psp': (2004, 2016),
         'ps2': (2000, 2014), 'gamecube': (2001, 2009), 'xbox': (2001, 2010), 'dreamcast': (1998, 2009),
         'sms': (1985, 2000), 'gg': (1990, 2000), 'pce': (1987, 1995), 'saturn': (1994, 2001)}

LAUNCHBOX = {'Nintendo Entertainment System': 'nes', 'Super Nintendo Entertainment System': 'snes', 'Sega Genesis': 'md',
             'Nintendo Game Boy': 'gb', 'Nintendo Game Boy Color': 'gbc', 'Nintendo Game Boy Advance': 'gba',
             'Nintendo 64': 'n64', 'Sony Playstation': 'ps1', 'Nintendo DS': 'nds', 'Sony PSP': 'psp',
             'Sony Playstation 2': 'ps2', 'Nintendo GameCube': 'gamecube', 'Microsoft Xbox': 'xbox',
             'Sega Dreamcast': 'dreamcast', 'Sega Master System': 'sms', 'Sega Game Gear': 'gg',
             'NEC TurboGrafx-16': 'pce', 'Sega Saturn': 'saturn'}
WIKIDATA = {'nes': 'Q172742', 'snes': 'Q183259', 'md': 'Q10676', 'gb': 'Q186437', 'gbc': 'Q203992', 'gba': 'Q188642',
            'n64': 'Q184839', 'ps1': 'Q10677', 'nds': 'Q170323', 'psp': 'Q170325', 'ps2': 'Q10680', 'gamecube': 'Q182172',
            'xbox': 'Q132020', 'dreamcast': 'Q184198', 'sms': 'Q209868', 'gg': 'Q751719',
            'pce': 'Q1057377', 'saturn': 'Q200912'}
QUERY = '''SELECT ?g ?label ?dev ?pub ?genre WHERE {
 ?g wdt:P400 wd:%s . ?g rdfs:label ?label . FILTER(LANG(?label)="en")
 OPTIONAL { ?g wdt:P178/rdfs:label ?dev . FILTER(LANG(?dev)="en") }
 OPTIONAL { ?g wdt:P123/rdfs:label ?pub . FILTER(LANG(?pub)="en") }
 OPTIONAL { ?g wdt:P136/rdfs:label ?genre . FILTER(LANG(?genre)="en") }
}'''

# The other databases' genres, in lowercase, as gamedb.py's GENRES has them in Polish. What is not here
# (a theme such as science fiction) is passed over for a game's next one.
GENRES = {
    'action': 'Akcja', 'platform': 'Platformówka', 'platformer': 'Platformówka', '3d platformer': 'Platformówka',
    'platform game': 'Platformówka', 'sports': 'Sport', 'sports video game': 'Sport', 'football': 'Sport', 'soccer': 'Sport',
    'golf': 'Sport', 'baseball': 'Sport', 'basketball': 'Sport', 'association football video game': 'Sport',
    'american football video game': 'Sport', 'basketball video game': 'Sport', 'baseball video game': 'Sport',
    'ice hockey video game': 'Sport', 'professional wrestling video game': 'Sport', 'role-playing': 'RPG',
    'role-playing video game': 'RPG', 'tactical role-playing game': 'RPG', 'action rpg': 'RPG akcji',
    'action role-playing game': 'RPG akcji', 'adventure': 'Przygodowa', 'adventure video game': 'Przygodowa',
    'action-adventure game': 'Przygodowa akcji', 'shooter': 'Strzelanka', 'shooter game': 'Strzelanka',
    "shoot 'em up": 'Strzelanka', 'first-person shooter': 'Strzelanka', 'third-person shooter': 'Strzelanka',
    'action game': 'Akcja', 'puzzle': 'Logiczna', 'puzzle video game': 'Logiczna', 'racing': 'Wyścigi',
    'kart racing': 'Wyścigi', 'racing video game': 'Wyścigi', 'strategy': 'Strategia', 'strategy video game': 'Strategia',
    'turn-based strategy video game': 'Strategia', 'real-time strategy': 'Strategia', 'fighting': 'Bijatyka',
    'fighting game': 'Bijatyka', "beat 'em up": 'Bijatyka chodzona', 'hack and slash': 'Akcja', 'visual novel': 'Powieść wizualna',
    'education': 'Edukacyjna', 'educational': 'Edukacyjna', 'educational video game': 'Edukacyjna', 'board game': 'Planszowa',
    'compilation': 'Kompilacja', 'life simulation': 'Symulacja', 'life simulation game': 'Symulacja', 'virtual pet': 'Symulacja',
    'simulation': 'Symulacja', 'simulation video game': 'Symulacja', 'business simulation': 'Symulacja',
    'management simulation': 'Symulacja', 'construction and management simulation': 'Symulacja', 'vehicle simulation': 'Symulacja',
    'flight simulator': 'Symulacja', 'dating sim': 'Randkowa', 'music': 'Muzyczna', 'music video game': 'Muzyczna',
    'rhythm': 'Muzyczna', 'dance': 'Muzyczna', 'karaoke': 'Muzyczna', 'casino': 'Hazardowa', 'horror': 'Survival horror',
    'survival horror': 'Survival horror', 'quiz': 'Quiz', 'trivia': 'Quiz', 'party': 'Imprezowa', 'party video game': 'Imprezowa',
    'stealth': 'Skradanka', 'stealth game': 'Skradanka', 'pinball': 'Pinball', 'cards': 'Karciana', 'arcade': 'Zręcznościowa',
}
ROMAN = {'ii': '2', 'iii': '3', 'iv': '4', 'v': '5', 'vi': '6', 'vii': '7', 'viii': '8', 'ix': '9', 'x': '10', 'xi': '11',
         'xii': '12', 'xiii': '13'}


def key(name):
    """A title as sources spelling it differently share it."""
    text = unicodedata.normalize('NFKD', html.unescape(name or ''))
    text = ''.join(c for c in text if not unicodedata.combining(c)).lower()
    text = re.sub(r'^(the|a|an)\s+', ' ', re.sub(r',\s*(the|a|an)\b', ' ', text)).replace('&', ' and ')
    return ''.join(ROMAN.get(w, w) for w in re.findall(r'[a-z0-9]+', text))


def plain(name):
    """A dump's name without its tags."""
    return re.sub(r'\s*[(\[].*$', '', name or '').strip()


def year_of(value, sys_):
    """A year, if it is one a game of the console can be from."""
    found = re.search(r'(19[6-9]\d|20[0-3]\d)', str(value or ''))
    first, last = YEARS[sys_]
    return found.group(1) if found and first <= int(found.group(1)) <= last else ''


def description(text):
    """A description as a game's page shows it: one line, no entities or footnote marks, at most CAP
    characters, ending at a sentence."""
    text = re.sub(r'\[[a-z0-9]{1,3}\]', '', html.unescape(text or ''))
    text = re.sub(r'\s+', ' ', text).strip()
    if len(text) <= CAP:
        return text
    cut = max(text.rfind(end, 0, CAP) for end in ('. ', '! ', '? '))
    return text[:cut + 1] if cut > CAP // 2 else text[:CAP].rsplit(' ', 1)[0] + '…'


def genre_of(values):
    """The first of a game's genres the console has a name for."""
    return next((GENRES[v.strip().lower()] for v in values if v.strip().lower() in GENRES), '')


def studio_of(value):
    """The first of a database's studios (gamedb.py's studio cleans what is left)."""
    return gamedb.studio(re.split(r'\s*;\s*', value or '')[0])


def game(source, sys_, about='', year='', developer='', publisher='', genre='', players=''):
    return {'source': source, 'about': description(about), 'year': year_of(year, sys_), 'developer': studio_of(developer),
            'publisher': studio_of(publisher), 'genre': genre, 'players': players if players.isdigit() and players != '0' else ''}


# The sources, each read into {console: {key: game}} and exact names and codes: {console: {name or code: game}}.

def launchbox(work):
    titles, ids = {c: {} for c in CONSOLES}, {}
    for _, el in ET.iterparse(work / 'launchbox' / 'Metadata.xml'):
        if el.tag == 'Game':
            sys_ = LAUNCHBOX.get(el.findtext('Platform'))
            if sys_:
                record = game('launchbox', sys_, el.findtext('Overview'), el.findtext('ReleaseYear') or el.findtext('ReleaseDate'),
                              el.findtext('Developer'), el.findtext('Publisher'), genre_of(re.split(r'[;,]', el.findtext('Genres') or '')),
                              el.findtext('MaxPlayers') or '')
                titles[sys_].setdefault(key(el.findtext('Name')), record)
                ids[el.findtext('DatabaseID')] = (sys_, record)
            el.clear()
        elif el.tag == 'GameAlternateName':
            found = ids.get(el.findtext('DatabaseID'))
            if found:
                titles[found[0]].setdefault(key(el.findtext('AlternateName') or el.findtext('Name')), found[1])
            el.clear()
        elif el.tag == 'GameImage':
            el.clear()
    return titles, {c: {} for c in CONSOLES}


def gametdb(work):
    titles, exact = {c: {} for c in CONSOLES}, {c: {} for c in CONSOLES}
    for file, sys_ in (('dstdb.xml', 'nds'), ('wiitdb.xml', 'gamecube')):
        for _, el in ET.iterparse(work / 'gametdb' / file):
            if el.tag != 'game':
                continue
            if sys_ != 'gamecube' or el.findtext('type') == 'GameCube':
                english = next((l for l in el.findall('locale') if l.get('lang') == 'EN'), None)
                title = english.findtext('title') if english is not None else ''
                date, entry = el.find('date'), el.find('input')
                record = game('gametdb', sys_, english.findtext('synopsis') if english is not None else '',
                              date.get('year') if date is not None else '', el.findtext('developer'), el.findtext('publisher'),
                              genre_of((el.findtext('genre') or '').split(',')), entry.get('players', '') if entry is not None else '')
                exact[sys_][el.get('name')] = record
                if el.findtext('id'):
                    exact[sys_][el.findtext('id')[:4]] = record
                for name in (plain(el.get('name')), title):
                    if key(name):
                        titles[sys_].setdefault(key(name), record)
            el.clear()
    return titles, exact


def wikidata(work):
    titles = {c: {} for c in CONSOLES}
    for sys_ in CONSOLES:
        path = work / 'wikidata' / f'{sys_}.csv'
        # Dated collections made before these consoles shipped lack their CSVs.
        if sys_ in ('pce', 'saturn') and not path.exists():
            continue
        with path.open(encoding='utf-8', newline='') as f:
            for row in csv.DictReader(f):
                record = titles[sys_].setdefault(key(row['label']), {'source': 'wikidata', 'about': '', 'year': '', 'developer': '',
                                                                     'publisher': '', 'genre': '', 'players': ''})
                record['developer'] = record['developer'] or gamedb.studio(row['dev'])
                record['publisher'] = record['publisher'] or gamedb.studio(row['pub'])
                record['genre'] = record['genre'] or genre_of([row['genre']])
    return titles, {c: {} for c in CONSOLES}


READERS = {'gametdb': gametdb, 'launchbox': launchbox, 'wikidata': wikidata}
FIELDS = ['year', 'developer', 'publisher', 'genre', 'players']


def table(tables, sys_):
    """A console's games from its table: {title as gamedb.rs base() has it: its dumps}, each a dict of
    the table's columns."""
    lines = [l.split('\t') for l in (tables / f'{sys_}.tsv').read_text(encoding='utf-8').splitlines() if not l.startswith('#')]
    head = lines[0]
    games = {}
    for row in lines[1:]:
        dump = dict(zip(head, row))
        games.setdefault(gamedb.title(dump['name']).lower(), []).append(dump)
    described = set()
    path = tables / f'{sys_}.about.tsv'
    if path.exists():
        rows = [l.split('\t') for l in path.read_text(encoding='utf-8').splitlines() if not l.startswith('#')]
        described = {r[rows[0].index('game')].lower() for r in rows[1:]}
    return games, described


def codes(dump):
    """What a source may know a dump by exactly: its serials (a DS card's game code; a GameCube disc's
    DL-DOL-GAFE-USA is GAFE), then its name."""
    serials = dump.get('serial', '').split()
    return [s.split('-')[2] if s.startswith('DL-DOL-') else s for s in serials] + [dump['name']]


def record_of(dumps, titles, exact):
    """A source's game for a game's dumps: by code or exact name, else by title."""
    found = next((exact[c] for d in dumps for c in codes(d) if c in exact), None)
    return found or next((titles[key(plain(d['name']))] for d in dumps if key(plain(d['name'])) in titles), None)


def merge(sys_, games, described, sources):
    """What a console's games take from the sources, and how many were refused for their year."""
    rows, refused = {}, 0
    for base, dumps in games.items():
        known = next((d['year'] for d in dumps if d.get('year')), '')
        row = {}
        for name in SOURCES:
            if name not in sources:
                continue
            record = record_of(dumps, sources[name][0][sys_], sources[name][1][sys_])
            if not record:
                continue
            if known and record['year'] and abs(int(known) - int(record['year'])) > 1:
                refused += 1
                continue
            for field in FIELDS:
                if not any(d.get(field) for d in dumps) and not row.get(field) and record[field]:
                    row[field] = record[field]
            if record['about'] and base not in described and not row.get('about'):
                row['about'], row['about_source'] = record['about'], name
        if row:
            rows[base] = row
    return rows, refused


def write(out, sys_, rows, stamps):
    columns = ['game', *FIELDS, 'about', 'about_source']
    head = f'SOL GAMEDB 1\nconsole {sys_}\n' + ''.join(f'source {s}\n' for s in stamps) + '\n' + '\t'.join(columns) + '\n'
    body = ''.join('\t'.join([base] + [row.get(c, '') for c in columns[1:]]) + '\n' for base, row in sorted(rows.items()))
    out.mkdir(parents=True, exist_ok=True)
    path = out / f'{sys_}db.pack'
    path.with_suffix('.tmp').write_text(head + body, encoding='utf-8')
    path.with_suffix('.tmp').rename(path)
    return path.stat().st_size


def fetch(url, data=None, headers=UA, timeout=600):
    with urllib.request.urlopen(urllib.request.Request(url, data=data, headers=headers), timeout=timeout) as r:
        return r.read()


def collect(work):
    """A dated copy of each source. The dumps are kept as they came, each in a folder of its own."""
    for folder, url, zipped in (('launchbox', 'https://gamesdb.launchbox-app.com/Metadata.zip', True),
                                ('gametdb', 'https://www.gametdb.com/dstdb.zip', True),
                                ('gametdb', 'https://www.gametdb.com/wiitdb.zip', True)):
        (work / folder).mkdir(parents=True, exist_ok=True)
        path = work / folder / url.rsplit('/', 1)[1]
        path.write_bytes(fetch(url))
        with zipfile.ZipFile(path) as z:
            z.extractall(work / folder)
    (work / 'wikidata').mkdir(parents=True, exist_ok=True)
    for sys_, item in WIKIDATA.items():
        data = urllib.parse.urlencode({'query': QUERY % item}).encode()
        headers = {**UA, 'Accept': 'text/csv'}
        (work / 'wikidata' / f'{sys_}.csv').write_bytes(fetch('https://query.wikidata.org/sparql', data, headers, 75))
    (work / 'collected').write_text(datetime.date.today().isoformat() + '\n', encoding='utf-8')


def build(work, tables, out, without):
    date = (work / 'collected').read_text(encoding='utf-8').strip()
    names = {'gametdb': 'GameTDB', 'launchbox': 'LaunchBox', 'wikidata': 'Wikidata'}
    sources = {n: READERS[n](work) for n in SOURCES if n not in without}
    stamps = [f'{names[n]} {date}' for n in SOURCES if n in sources]
    report = {}
    for sys_ in CONSOLES:
        games, described = table(tables, sys_)
        rows, refused = merge(sys_, games, described, sources)
        size = write(out, sys_, rows, stamps)
        total = len(games)
        share = lambda field: round(100 * sum(1 for g, dumps in games.items()
                                              if any(d.get(field) for d in dumps) or rows.get(g, {}).get(field)) / total)
        about = round(100 * sum(1 for g in games if g in described or rows.get(g, {}).get('about')) / total)
        report[sys_] = {'games': total, 'about %': about, **{f'{f} %': share(f) for f in FIELDS[:4]}, 'refused': refused, 'KB': size // 1024}
        print(sys_, json.dumps(report[sys_], ensure_ascii=False), flush=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('action', choices=['collect', 'build'])
    ap.add_argument('--work', type=Path, required=True, help="a date's copy of the sources")
    ap.add_argument('--out', type=Path, help='where the packs go')
    ap.add_argument('--tables', type=Path, default=Path(__file__).resolve().parent.parent / 'gamedb')
    ap.add_argument('--without', default='', help='sources to leave out, by comma')
    args = ap.parse_args()
    if args.action == 'collect':
        collect(args.work)
    else:
        build(args.work, args.tables, args.out, set(filter(None, args.without.split(','))))


if __name__ == '__main__':
    main()
