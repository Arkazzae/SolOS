#!/usr/bin/env python3
"""Sol's own pictures for sold games (sold/src/covers.rs), from libretro-thumbnails: a pack per console
and kind, box art by default, or --kind title or snap for its title screens or frames of play.

One picture per game, not per dump: the dumps of a game (its name without the tags, as sold's
gamedb.rs groups them, and its studio, as the picker tells Tetris by Nintendo from Tengen's) share
the box art of the likeliest of them that libretro-thumbnails has (sold's rank: a release, the
USA's, the world's, Europe's, before a revision or a later disc). Each picture is lossy WebP,
quality 70, at most 360 wide and 480 high (a landscape box, as the N64's, at most 480 wide and 360
high), never enlarged: docs/sold.md, "Covers without a network", has the measurements. A title screen
or a frame is the same, unless lossless is no larger: sharp and smaller for the 8- and 16-bit consoles.

A pack is text, then the pictures one after another:

    SOL BOXART 1
    console nes
    source libretro-thumbnails/Nintendo_-_Nintendo_Entertainment_System 4d21463bf5d5...
    pictures 1371
    <empty line>
    NAME<TAB>OFFSET<TAB>LENGTH        a line per dump of the console's table that has box art,
    ...                                sorted by name (bytes); the offset counts from the first
    <empty line>                       byte after this empty line
    WEBP...

The pictures belong to their publishers: a pack is not kept in the repository, and is copied to a
console's card (<console's folder>/media/boxart.pack, title.pack, snap.pack) by hand or by a deploy, or
kept in the owner's cloud as <console>.pack, <console>title.pack, <console>snap.pack. Pillow is needed.

    python3 tools/covers.py --work ~/sol-covers-work --out ~/sol-covers nes snes gb gbc gba ps1 n64
    python3 tools/covers.py --work ~/sol-covers-work --out ~/sol-covers --kind title nes snes
"""

import argparse
import concurrent.futures
import io
import json
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

from PIL import Image

# Each console's repository of libretro-thumbnails, at a commit of its own, so a pack only changes
# when this does.
REPOS = {
    'nes': ('Nintendo_-_Nintendo_Entertainment_System', '4d21463bf5d553afc34d99183c9ad5833f773b93'),
    'snes': ('Nintendo_-_Super_Nintendo_Entertainment_System', 'cdd8f1d44612976cc9d422b0ace53a8542667688'),
    'md': ('Sega_-_Mega_Drive_-_Genesis', 'b81fd421cc18d95a1d3df2c500267e7917ae09a1'),
    'sms': ('Sega_-_Master_System_-_Mark_III', '3bb5e044786a3bc456c3f58c5d473748899b3dca'),
    'gg': ('Sega_-_Game_Gear', 'ac963d8297e70c4f06fb9a1cf378c321f8769a64'),
    'gb': ('Nintendo_-_Game_Boy', 'f033af49af2d9761d6821aff479bb0ba5feea5e3'),
    'gbc': ('Nintendo_-_Game_Boy_Color', '0931985ba8a3a9f38fb87f006611a13dc094260f'),
    'gba': ('Nintendo_-_Game_Boy_Advance', '23b8665408e767fd3220bfb83fd5ad8dfe1a9aa1'),
    'nds': ('Nintendo_-_Nintendo_DS', 'a119dcab8fa04c9974b9c229eda824318d923322'),
    'ps1': ('Sony_-_PlayStation', 'ccee75c7744d81676b6725307aca27ef6be6231a'),
    'n64': ('Nintendo_-_Nintendo_64', 'c2f9cd21605e45b4d9dc59375c942c54d3afe7e7'),
    'psp': ('Sony_-_PlayStation_Portable', 'caa8a7f67f63ebaa470135edaa19366fd05731e8'),
    'ps2': ('Sony_-_PlayStation_2', '71422cf9c14f983bff131b9f0c0e5d32f3cdbc71'),
    'gamecube': ('Nintendo_-_GameCube', 'c0e778f3242811f31f4815ff2807022c1c5ac7bd'),
    'xbox': ('Microsoft_-_Xbox', 'de3d91e3b29f5e8ba2f12a7b0c9add22da726d2b'),
    'dreamcast': ('Sega_-_Dreamcast', '28b140d16f188301ad697e5935c6dbb412a4ceda'),
    'pce': ('NEC_-_PC_Engine_-_TurboGrafx_16', 'b0de0a0374ca23310df791cfee2292c012df1952'),
    'saturn': ('Sega_-_Saturn', '75f3cfd274b4f6c6396530404ba47b756248aef8'),
}
UA = {'User-Agent': 'SolOS-covers/0.1'}
QUALITY = 70
# The short side and the long side at most.
SHORT, LONG = 360, 480
# libretro-thumbnails' folder of each kind of picture.
FOLDERS = {'boxart': 'Named_Boxarts', 'title': 'Named_Titles', 'snap': 'Named_Snaps'}


def table(sys):
    """The dumps of a console's table (sold/gamedb/<sys>.tsv): name and studio."""
    path = Path(__file__).resolve().parent.parent / 'gamedb' / f'{sys}.tsv'
    lines = [l for l in path.read_text(encoding='utf-8').splitlines() if not l.startswith('#')]
    head = lines[0].split('\t')
    name, dev = head.index('name'), head.index('developer') if 'developer' in head else None
    rows = [l.split('\t') for l in lines[1:]]
    return [(r[name], r[dev] if dev is not None and dev < len(r) else '') for r in rows if r[name]]


def base(name):
    """A name as the dumps of one game share it (gamedb.rs base): without its tags in brackets,
    "Zelda, The - X" as "the zelda: x"."""
    cuts = [i for i in (name.find(' ('), name.find(' [')) if i >= 0]
    name = name[:min(cuts)].strip() if cuts else name.strip()
    main, _, rest = name.partition(' - ')
    if main.endswith(', The'):
        main = 'The ' + main[:-5]
    return (f'{main}: {rest}' if rest else main).lower()


def rank(name):
    """How likely libretro is to have a dump's box art, the likelier first (gamedb.rs rank)."""
    odd = ['Beta', 'Proto', 'Demo', 'Sample', 'Pirate', 'Hack', 'Unl', 'Aftermarket', 'Virtual Console']
    region = next((i for i, r in enumerate(['USA', 'World', 'Europe']) if r in name), 3)
    later_disc = '(Disc' in name and '(Disc 1' not in name
    return (any(w in name for w in odd), region, '(Rev' in name, later_disc, len(name))


def libretro_name(name):
    """A name as libretro-thumbnails files it (covers.rs libretro_name)."""
    return ''.join('_' if c in '&*/:`<>?\\|"' else c for c in name)


def listing(work, repo, commit, folder):
    """The repository's pictures of a folder at the commit, without the pictures: file name (without
    .png) to (mode, blob)."""
    git = work / repo
    if not git.exists():
        subprocess.run(['git', 'init', '-q', str(git)], check=True)
        subprocess.run(['git', '-C', str(git), 'remote', 'add', 'origin',
                        f'https://github.com/libretro-thumbnails/{repo}'], check=True)
    subprocess.run(['git', '-C', str(git), 'fetch', '-q', '--depth', '1', '--filter=blob:none', 'origin', commit],
                   check=True)
    out = subprocess.run(['git', '-C', str(git), 'ls-tree', '-z', commit, f'{folder}/'], check=True,
                         capture_output=True).stdout.decode('utf-8')
    files = {}
    for line in filter(None, out.split('\0')):
        meta, path = line.split('\t', 1)
        mode, _, blob = meta.split(' ')
        if path.endswith('.png'):
            files[path[len(folder) + 1:-4]] = (mode, blob)
    return files


def get(url):
    """A file from GitHub, tried again after a pause when it is busy."""
    for wait in (2, 5, 15, 30, 60, None):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers=UA), timeout=60) as r:
                return r.read()
        except (urllib.error.URLError, TimeoutError) as e:
            if wait is None or getattr(e, 'code', 0) == 404:
                raise
            time.sleep(wait)


def raw(repo, commit, folder, name):
    return f'https://raw.githubusercontent.com/libretro-thumbnails/{repo}/{commit}/{folder}/' + \
        urllib.parse.quote(name + '.png')


def webp(png, sharp):
    """A picture as the pack keeps it; sharp takes lossless where that is no larger."""
    img = Image.open(io.BytesIO(png))
    img.load()
    if img.mode in ('P', 'LA', 'PA') or (img.mode == 'RGBA'):
        img = img.convert('RGBA')
        if img.getchannel('A').getextrema()[0] == 255:
            img = img.convert('RGB')
    elif img.mode != 'RGB':
        img = img.convert('RGB')
    w, h = img.size
    scale = min(1.0, SHORT / min(w, h), LONG / max(w, h))
    if scale < 1.0:
        img = img.resize((max(1, round(w * scale)), max(1, round(h * scale))), Image.LANCZOS)
    out = io.BytesIO()
    img.save(out, 'WEBP', quality=QUALITY, method=6)
    if not sharp:
        return out.getvalue()
    exact = io.BytesIO()
    img.save(exact, 'WEBP', lossless=True, quality=100, method=6)
    return exact.getvalue() if exact.tell() <= out.tell() else out.getvalue()


def pick(dumps, files):
    """Each dump's picture: the libretro name of its game's likeliest dump with box art, else of the
    likeliest picture filed under the game's title with other tags: libretro-thumbnails has many PSP
    games under another release's languages than Redump's."""
    games = {}
    for name, dev in dumps:
        games.setdefault((base(name), dev), []).append(name)
    titled = {}
    for file in files:
        titled.setdefault(base(file), []).append(file)
    chosen = {}
    for names in games.values():
        for n in sorted(names, key=rank):
            found = next((c for c in (libretro_name(n), libretro_name(n.replace(' (Disc 1)', ''))) if c in files), None)
            if found:
                chosen.update((d, found) for d in names)
                break
        else:
            others = titled.get(base(libretro_name(names[0])))
            if others:
                chosen.update((d, min(others, key=rank)) for d in names)
    return chosen, len(games)


def build(sys, work, out, jobs, kind):
    repo, commit = REPOS[sys]
    folder = FOLDERS[kind]
    work.mkdir(parents=True, exist_ok=True)
    files = listing(work, repo, commit, folder)
    dumps = table(sys)
    cache = work / (f'{sys}-webp' if kind == 'boxart' else f'{sys}-{kind}-webp')
    cache.mkdir(exist_ok=True)
    # Pictures that are not one (a link to nothing, a file Pillow cannot read): left out, and their
    # games take the next dump's.
    bad = set()
    while True:
        chosen, games = pick(dumps, files)
        # A link names another picture of the folder: the picture is the target's.
        links = {f for f in set(chosen.values()) if files[f][0] == '120000'}
        target = {}
        for f in links:
            to = get(raw(repo, commit, folder, f)).decode('utf-8')
            to = to.rsplit('/', 1)[-1].removesuffix('.png')
            target[f] = to if to in files and files[to][0] != '120000' else None
        lost = {f for f, to in target.items() if to is None}
        picture = {d: target.get(f, f) for d, f in chosen.items() if target.get(f, f)}
        blobs = {f: files[f][1] for f in set(picture.values())}
        by_blob = {}
        for f, b in blobs.items():
            by_blob.setdefault(b, f)
        failed = encode(sys, repo, commit, folder, cache, by_blob, jobs, kind != 'boxart')
        if not failed and not lost:
            break
        for f in sorted(failed | lost):
            print(f'{sys}: not a picture: {f}', flush=True)
        bad |= failed | lost
        # Left out under every name of the same bytes, and the links that led to nothing.
        blobs_out = {files[f][1] for f in failed}
        for f in [f for f, (_, b) in files.items() if b in blobs_out or f in lost]:
            del files[f]

    # The pack: the index sorted by name, each picture once, in the order the index first names it.
    names = sorted(picture, key=lambda n: n.encode('utf-8'))
    place, data = {}, bytearray()
    for n in names:
        b = blobs[picture[n]]
        if b not in place:
            bytes_ = (cache / f'{b}.webp').read_bytes()
            place[b] = (len(data), len(bytes_))
            data += bytes_
    named = '' if kind == 'boxart' else f'kind {kind}\n'
    head = f'SOL BOXART 1\nconsole {sys}\n{named}source libretro-thumbnails/{repo} {commit}\npictures {len(place)}\n\n'
    index = ''.join(f'{n}\t{place[blobs[picture[n]]][0]}\t{place[blobs[picture[n]]][1]}\n' for n in names)
    out.mkdir(parents=True, exist_ok=True)
    pack = out / f"{sys}{'' if kind == 'boxart' else kind}.pack"
    pack.with_suffix('.tmp').write_bytes(head.encode('utf-8') + index.encode('utf-8') + b'\n' + bytes(data))
    pack.with_suffix('.tmp').rename(pack)
    stats = {'console': sys, 'kind': kind, 'dumps': len(dumps), 'games': games, 'dumps with art': len(names),
             'pictures': len(place), 'MB': round(pack.stat().st_size / 1e6, 1), 'left out': len(bad)}
    print(json.dumps(stats), flush=True)


def encode(sys, repo, commit, folder, cache, by_blob, jobs, sharp):
    """Each blob's picture encoded once into the cache (by blob, so a rerun only does what is new);
    the names of those that are not pictures."""

    def one(item):
        blob, f = item
        path = cache / f'{blob}.webp'
        if path.exists():
            return None
        try:
            data = webp(get(raw(repo, commit, folder, f)), sharp)
        except (OSError, SyntaxError, ValueError):
            # Pillow's UnidentifiedImageError is an OSError; a truncated PNG raises one or the others.
            return f
        path.with_suffix('.tmp').write_bytes(data)
        path.with_suffix('.tmp').rename(path)
        return None

    failed, done = set(), 0
    with concurrent.futures.ThreadPoolExecutor(jobs) as pool:
        for f in pool.map(one, sorted(by_blob.items())):
            done += 1
            if f:
                failed.add(f)
            if done % 500 == 0:
                print(f'{sys}: {done}/{len(by_blob)}', flush=True)
    return failed


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--work', type=Path, required=True, help='the listings and the encoded pictures, kept for a rerun')
    ap.add_argument('--out', type=Path, required=True, help='where the packs go')
    ap.add_argument('--jobs', type=int, default=8)
    ap.add_argument('--kind', choices=sorted(FOLDERS), default='boxart')
    ap.add_argument('consoles', nargs='+', choices=sorted(REPOS))
    args = ap.parse_args()
    for sys in args.consoles:
        build(sys, args.work, args.out, args.jobs, args.kind)


if __name__ == '__main__':
    main()
