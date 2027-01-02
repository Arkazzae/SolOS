'use strict';

/* Every console Sol knows, in one place: what this panel reads and what solui's model.rs and
   sold's games.rs mirror. The order is the game host's (host/src/core.rs CONSOLES).

     id        the console's folder on the card and its key in every table
     folders   the folder names sold accepts for it (the first is the one it makes); exts: its games'
               file extensions as sold reads them, by the end of the name (.p8.png is one, .png is not), its own first;
               cartridges other than Nintendo DS can also be in a .zip, .rar or .7z
     name      the official name, said small; short: its badge where a name is long (a table, a chip's alt)
     epic      the name said big on the TV, with its tagline (Polish here; en.js has them in English)
     hue       the console's colour: a colour of content, not of the brand (docs/brand/02-system.md), so it
               lives outside the palette. On the TV it is the wave and the card behind the console in
               focus, the ground of a drawn cover and of the console chip; on the web the card's block.
               Beside the console's name the panel shows the console itself (img/ID.webp, 120×80). The tones the
               TV mixes from it are in TONES below. The hues are one set (2026-11-09): OKLCH lightness
               0.50 and chroma 0.105 for all (the teal and the blue as much as sRGB holds, PlayStation a
               slate at a third of it), only the hue angle differing, spread round the wheel with the
               accent's orange (35-85°) left empty; so no block outweighs another on the card's bar and
               white reads on every one (5.4-6.1:1).
               ink (derived): a label printed on the hue is near-black where white would fall under
               4.5:1; with this set none does.
     mark      the size the TV draws the console's white mark at (solui's marks: its logo in
               one colour, cut to what reads in a chip; the file is twice that, and model.rs's
               MARKS keeps them). The mark is the TV's only; the panel says a console by its
               picture and its name, and by its hue on the card's bar.
     res       a game's frame when it has no screenshot of its own; tile: a grid tile's height at 216
               wide, the shape of the console's boxes (288 portrait, 216 square, 152 landscape; PICO-8's
               cartridge label 276)
     status    active: the host runs its games. development: a core exists, no game plays yet, so the
               console is shown nowhere and has no folder. planned: a core is
               early or only its art is made; no identity is decided (no hue, epic or tagline), so
                nothing lists it yet beyond its name.
     partial   only part of its games run on the Zero 2 W. tables: its games are in libretro's tables, so
               one can be matched by hand (PICO-8's are not: a cartridge's name and picture are its own). */

const CONSOLES = [
  { id: 'nes', folders: ['nes', 'famicom'], exts: ['nes'], name: 'NES', short: 'NES',
    epic: 'Ośmiobitowy Pionier', tagline: 'Tu wszystko się zaczęło.', hue: '#964944', mark: [83, 20], res: [256, 240], tile: 288, status: 'active' },
  { id: 'snes', folders: ['snes', 'sfc', 'superfamicom'], exts: ['sfc', 'smc', 'swc', 'fig', 'st', 'bs'], name: 'SNES', short: 'SNES',
    epic: 'Król 16 Bitów', tagline: 'Złota era kartridży.', hue: '#715293', mark: [83, 14], res: [256, 224], tile: 152, status: 'active' },
  { id: 'md', folders: ['md', 'megadrive', 'genesis'], exts: ['md', 'gen', 'smd', 'bin'], name: 'Mega Drive', short: 'MD',
    epic: 'Błękitna Błyskawica', tagline: 'Szybkość ponad wszystko.', hue: '#116b98', mark: [81, 18], res: [320, 224], tile: 288, status: 'active' },
  { id: 'sms', folders: ['sms', 'mastersystem', 'master-system'], exts: ['sms'], name: 'Master System', short: 'SMS',
    epic: 'Automat w Salonie', tagline: 'Hity z salonów gier na domowym ekranie.', hue: '#9a5a2e', mark: [70, 26], res: [256, 192], tile: 288, status: 'active' },
  { id: 'gb', folders: ['gb', 'gameboy'], exts: ['gb', 'sgb', 'gbc'], name: 'Game Boy', short: 'GB',
    epic: 'Zielony Weteran', tagline: 'Cztery odcienie zieleni, tysiące godzin.', hue: '#65690f', mark: [85, 16], res: [160, 144], tile: 216, status: 'active' },
  { id: 'gbc', folders: ['gbc', 'gameboycolor'], exts: ['gbc', 'cgb', 'gb'], name: 'Game Boy Color', short: 'GBC',
    epic: 'Kieszonkowa Tęcza', tagline: 'Kolor trafił do kieszeni.', hue: '#047270', mark: [58, 26], res: [160, 144], tile: 216, status: 'active' },
  { id: 'gba', folders: ['gba', 'gameboyadvance'], exts: ['gba', 'agb'], name: 'Game Boy Advance', short: 'GBA',
    epic: 'Kieszonkowy Tytan', tagline: '32 bity w dłoni.', hue: '#4f5e9f', mark: [79, 24], res: [240, 160], tile: 216, status: 'active' },
  { id: 'gg', folders: ['gg', 'gamegear', 'game-gear'], exts: ['gg'], name: 'Game Gear', short: 'GG',
    epic: 'Kieszonkowy Rywal', tagline: 'Kolorowy ekran, zanim to było normą.', hue: '#3a7627', mark: [78, 26], res: [160, 144], tile: 216, status: 'active' },
  { id: 'nds', folders: ['nds'], exts: ['nds', 'srl'], name: 'Nintendo DS', short: 'DS',
    epic: 'Podwójny Ekran', tagline: 'Dwa ekrany, rysik i dotyk.', hue: '#844b80', mark: [61, 26], res: [256, 384], tile: 216, status: 'active', partial: true },
  { id: 'ps1', folders: ['ps1', 'psx', 'playstation'], exts: ['chd', 'cue', 'pbp', 'm3u', 'iso', 'img', 'mdf'], name: 'PlayStation', short: 'PS1',
    epic: 'Rewolucja na Płycie', tagline: 'Trzeci wymiar na srebrnym krążku.', hue: '#576476', mark: [33, 26], res: [320, 240], tile: 216, status: 'active' },
  { id: 'ps2', folders: ['ps2', 'playstation2', 'playstation 2'], exts: ['iso', 'chd', 'elf'], name: 'PlayStation 2', short: 'PS2',
    epic: 'Niebieska Dwójka', tagline: 'Gry z płyt CD i DVD.', hue: '#244b94', mark: [78, 14], res: [640, 480], tile: 288, status: 'active', partial: true },
  { id: 'psp', folders: ['psp'], exts: ['iso'], name: 'PlayStation Portable', short: 'PSP',
    epic: 'PlayStation w Kieszeni', tagline: 'Gry z płyt UMD na szerokim ekranie.', hue: '#336789', mark: [82, 14], res: [480, 272], tile: 360, status: 'active', partial: true },
  { id: 'n64', folders: ['n64'], exts: ['z64', 'n64', 'v64', 'u64'], name: 'Nintendo 64', short: 'N64',
    epic: 'Potęga 64 Bitów', tagline: 'Cztery pady, jeden kanapowy turniej.', hue: '#2f7442', mark: [29, 26], res: [320, 240], tile: 152, status: 'active', partial: true },
  { id: 'pce', folders: ['pce', 'pcengine', 'tg16'], exts: ['pce'], name: 'PC Engine', short: 'PCE',
    epic: 'Kieszonkowy Salon Gier', tagline: 'Gry z kart HuCard.', hue: '#216f68', mark: [72, 20], res: [256, 240], tile: 216, status: 'active', tables: false },
  { id: 'saturn', folders: ['saturn', 'segasaturn'], exts: ['iso', 'bin', 'chd'], name: 'Sega Saturn', short: 'SAT',
    epic: 'Dwa procesory', tagline: 'Gry z płyt CD.', hue: '#494f91', mark: [80, 20], res: [320, 224], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'gamecube', folders: ['gamecube', 'gc', 'ngc'], exts: ['gcm', 'rvz', 'iso'], name: 'Nintendo GameCube', short: 'GC',
    epic: 'Fioletowa Kostka', tagline: 'Gry Nintendo na małych płytach.', hue: '#554794', mark: [36, 26], res: [640, 480], tile: 288, status: 'active', partial: true },
  { id: 'xbox', folders: ['xbox'], exts: ['xbe', 'iso', 'xiso'], name: 'Xbox', short: 'Xbox',
    epic: 'Zielony Iks', tagline: 'Pierwsza konsola Microsoftu.', hue: '#327339', mark: [86, 26], res: [720, 480], tile: 288, status: 'active', partial: true },
  { id: 'dc', folders: ['dc', 'dreamcast'], exts: ['chd'], name: 'Dreamcast', short: 'DC',
    epic: 'Ostatnia Sega', tagline: 'Gry z automatów w Twoim salonie.', hue: '#a74942', mark: [86, 18], res: [640, 480], tile: 216, status: 'active', partial: true },
  { id: 'sg1000', folders: ['sg1000', 'sg-1000'], exts: ['sg'], name: 'SG-1000', short: 'SG',
    epic: 'Pierwsza Sega', tagline: 'Gry z kartridży SG-1000.', hue: '#295c92', mark: [80, 20], res: [256, 192], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'sgx', folders: ['sgx', 'supergrafx'], exts: ['sgx'], name: 'SuperGrafx', short: 'SGX',
    epic: 'Dwie warstwy obrazu', tagline: 'Karty HuCard dla SuperGrafx.', hue: '#365c70', mark: [80, 20], res: [256, 240], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'a2600', folders: ['a2600', 'atari2600', 'atari-2600'], exts: ['a26'], name: 'Atari 2600', short: '2600',
    epic: 'Joystick i przycisk', tagline: 'Kartridże Atari VCS.', hue: '#91502c', mark: [80, 20], res: [160, 192], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'segacd', folders: ['segacd', 'mega-cd', 'megacd', 'sega-cd'], exts: ['scd', 'iso', 'bin', 'img'], name: 'Sega CD', short: 'SCD',
    epic: 'Mega Drive z napędem CD', tagline: 'Obrazy ścieżek danych Mega-CD.', hue: '#365595', mark: [80, 20], res: [320, 224], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'mars', folders: ['mars', '32x', 'sega32x'], exts: ['32x', 'bin'], name: 'Sega 32X', short: '32X',
    epic: 'Dwa procesory SH-2', tagline: 'Kartridże rozszerzenia 32X.', hue: '#774b8b', mark: [80, 20], res: [320, 224], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'pcecd', folders: ['pcecd', 'pcenginecd', 'tgcd', 'pce-cd'], exts: ['pcecd', 'iso'], name: 'PC Engine CD', short: 'PCE CD',
    epic: 'Płyty dla PC Engine', tagline: 'Ścieżki danych CD-ROM².', hue: '#984031', mark: [80, 20], res: [256, 240], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'neogeo', folders: ['neogeo', 'neo-geo', 'aes'], exts: ['neo'], name: 'Neo Geo', short: 'NG',
    epic: 'Salon gier w domu', tagline: 'Kartridże Neo Geo AES w formacie NEO.', hue: '#826326', mark: [80, 20], res: [320, 224], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'a7800', folders: ['a7800', 'atari7800', 'atari-7800'], exts: ['a78'], name: 'Atari 7800', short: '7800',
    epic: 'Dwa przyciski akcji', tagline: 'Kartridże ProSystem w standardzie NTSC.', hue: '#6c5058', mark: [80, 20], res: [320, 240], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'lynx', folders: ['lynx', 'atarilynx', 'atari-lynx'], exts: ['lyx', 'o'], name: 'Atari Lynx', short: 'Lynx',
    epic: 'Kolorowy ekran Atari', tagline: 'Programy BLL z nagłówkiem BS93.', hue: '#405686', mark: [80, 20], res: [160, 102], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'ws', folders: ['ws', 'wsc', 'wonderswan', 'wonderswancolor'], exts: ['ws', 'wsc'], name: 'WonderSwan', short: 'WS',
    epic: 'Dwa zestawy kierunków', tagline: 'Kartridże WonderSwan i WonderSwan Color.', hue: '#485c89', mark: [80, 20], res: [224, 144], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'vb', folders: ['vb', 'virtualboy', 'virtual-boy'], exts: ['vb', 'vboy'], name: 'Virtual Boy', short: 'VB',
    epic: 'Czerwony obraz', tagline: 'Obraz z lewego wyświetlacza Virtual Boy.', hue: '#af322b', mark: [80, 20], res: [384, 224], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'n3ds', folders: ['n3ds', '3ds', 'nintendo3ds'], exts: ['3dsx'], name: 'Nintendo 3DS', short: '3DS',
    epic: 'Dwa ekrany 3DS', tagline: 'Programy homebrew w formacie 3DSX.', hue: '#8a3853', mark: [80, 20], res: [400, 480], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'wii', folders: ['wii', 'nintendowii', 'nintendo-wii'], exts: ['dol'], name: 'Wii', short: 'Wii',
    epic: 'Cztery kontrolery', tagline: 'Programy homebrew w formacie DOL.', hue: '#306887', mark: [80, 20], res: [320, 240], tile: 216, status: 'active', partial: true, tables: false },
  { id: 'pico8', folders: ['pico8', 'pico-8', 'p8'], exts: ['p8.png', 'p8'], name: 'PICO-8', short: 'P8',
    epic: 'Fantazyjna Konsola', tagline: '128 na 128 pikseli i szesnaście kolorów.', hue: '#8f4869', mark: [78, 14], res: [128, 128], tile: 276, status: 'active', tables: false },
];

// The tones the TV mixes from a console's hue (the mockup's css, color-mix in sRGB): what is mixed in and how
// much of the hue stays. The sheet prints them; solui mixes the same way from model.rs's hue.
const TONES = [
  ['wave', 'fala za ekranem konsoli', '#071a1e', 46],
  ['tile', 'kafel w mozaice, początek', '#0a0a0c', 30],
  ['tile-end', 'kafel w mozaice, koniec', '#0a0a0c', 12],
  ['cover-end', 'rysowana okładka, koniec gradientu', '#000000', 30],
  ['art-end', 'karta konsoli, koniec gradientu', '#000000', 45],
];

const consoleById = id => CONSOLES.find(c => c.id === id);
const activeConsoles = () => CONSOLES.filter(c => c.status === 'active');
const developmentConsoles = () => CONSOLES.filter(c => c.status === 'development');

// sRGB relative luminance, and the contrast of two colours (WCAG), for the label on a hue.
const hexRgb = hex => [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16));
const luminance = hex => hexRgb(hex).map(c => c / 255).map(c => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4))
  .reduce((n, c, i) => n + c * [0.2126, 0.7152, 0.0722][i], 0);
const contrast = (a, b) => { const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p); return (x + 0.05) / (y + 0.05); };
// What color-mix(in srgb, hue pct%, other) gives, as a hex, so the tones can be printed and ported.
const mixHex = (hue, pct, other) => '#' + hexRgb(hue).map((c, i) => Math.round(c * pct / 100 + hexRgb(other)[i] * (100 - pct) / 100).toString(16).padStart(2, '0')).join('');

for (const c of CONSOLES) {
  if (c.hue) c.ink = contrast(c.hue, '#fafaf8') < 4.5;
}
