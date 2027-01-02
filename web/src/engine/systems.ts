// The consoles the page plays, by the ids web/core takes: what they are called, their games' files, how
// a file is told to be a game for one, and their buttons as the keyboard and the pads give them. How the
// page shows each one (its hue, its epic name, its picture) is ui/consoles.ts.

import { Pad } from './core.ts';

export type SystemId = 'nes' | 'snes' | 'sgb' | 'md' | 'sms' | 'gg' | 'gb' | 'gbc' | 'gba' | 'nds' | 'ps1' | 'ps2' | 'psp' | 'xbox' | 'gamecube' | 'dc' | 'saturn' | 'n64' | 'pce' | 'sg1000' | 'sgx' | 'a2600' | 'segacd' | 'mars' | 'pcecd' | 'neogeo' | 'a7800' | 'lynx' | 'ws' | 'vb' | 'n3ds' | 'wii' | 'pico8';

export interface System {
  id: SystemId;
  /** The name on a card's chip and a shelf's tab, the name in a sentence, and the name in full. */
  short: string;
  name: string;
  full: string;
  /** Its games' file extensions, its own first. */
  extensions: readonly string[];
  /** The pads it takes: players 1 to this. */
  players: number;
  /** Its buttons besides the d-pad, by the pad bit they are on (web/core/src/cores), as its pad
   * names them. */
  buttons: readonly (readonly [bit: number, label: string])[];
}

const NINTENDO = [[Pad.east, 'A'], [Pad.south, 'B'], [Pad.start, 'Start'], [Pad.select, 'Select']] as const;

export const SYSTEMS: Readonly<Record<SystemId, System>> = {
  nes: {
    id: 'nes', short: 'NES', name: 'NES', full: 'Nintendo Entertainment System', extensions: ['nes'], players: 2,
    buttons: NINTENDO,
  },
  snes: {
    id: 'snes', short: 'SNES', name: 'Super Nintendo', full: 'Super Nintendo Entertainment System',
    extensions: ['sfc', 'smc', 'swc', 'fig', 'st', 'bs'], players: 4,
    buttons: [...NINTENDO, [Pad.north, 'X'], [Pad.west, 'Y'], [Pad.l1, 'L'], [Pad.r1, 'R']],
  },
  sgb: {
    id: 'sgb', short: 'SGB', name: 'Super Game Boy', full: 'Super Game Boy', extensions: ['sgb'], players: 4,
    buttons: NINTENDO,
  },
  md: {
    id: 'md', short: 'MD', name: 'Mega Drive', full: 'Mega Drive', extensions: ['md', 'gen', 'smd', 'bin'], players: 2,
    buttons: [
      [Pad.west, 'A'], [Pad.south, 'B'], [Pad.east, 'C'], [Pad.l1, 'X'], [Pad.north, 'Y'], [Pad.r1, 'Z'],
      [Pad.start, 'Start'], [Pad.select, 'Mode'],
    ],
  },
  sms: {
    id: 'sms', short: 'SMS', name: 'Master System', full: 'Sega Master System', extensions: ['sms'], players: 2,
    buttons: [[Pad.south, '1'], [Pad.east, '2'], [Pad.start, 'Pause']],
  },
  gg: {
    id: 'gg', short: 'GG', name: 'Game Gear', full: 'Sega Game Gear', extensions: ['gg'], players: 1,
    buttons: [[Pad.south, '1'], [Pad.east, '2'], [Pad.start, 'Start']],
  },
  gb: {
    id: 'gb', short: 'GB', name: 'Game Boy', full: 'Game Boy', extensions: ['gb'], players: 1,
    buttons: NINTENDO,
  },
  gbc: {
    id: 'gbc', short: 'GBC', name: 'Game Boy Color', full: 'Game Boy Color', extensions: ['gbc', 'cgb'], players: 1,
    buttons: NINTENDO,
  },
  gba: {
    id: 'gba', short: 'GBA', name: 'Game Boy Advance', full: 'Game Boy Advance', extensions: ['gba'], players: 1,
    buttons: [...NINTENDO, [Pad.l1, 'L'], [Pad.r1, 'R']],
  },
  nds: {
    id: 'nds', short: 'DS', name: 'Nintendo DS', full: 'Nintendo DS', extensions: ['nds', 'srl'], players: 1,
    buttons: [...NINTENDO, [Pad.north, 'X'], [Pad.west, 'Y'], [Pad.l1, 'L'], [Pad.r1, 'R']],
  },
  dc: {
    id: 'dc', short: 'DC', name: 'Dreamcast', full: 'Sega Dreamcast', extensions: ['chd', 'iso'], players: 4,
    buttons: [[Pad.south, 'A'], [Pad.east, 'B'], [Pad.west, 'X'], [Pad.north, 'Y'],
      [Pad.l2, 'L'], [Pad.r2, 'R'], [Pad.start, 'Start']],
  },
  gamecube: {
    id: 'gamecube', short: 'GC', name: 'Nintendo GameCube', full: 'Nintendo GameCube', extensions: ['gcm', 'iso', 'rvz'], players: 4,
    buttons: [[Pad.south, 'A'], [Pad.west, 'B'], [Pad.east, 'X'], [Pad.north, 'Y'], [Pad.r1, 'Z'],
      [Pad.l2, 'L'], [Pad.r2, 'R'], [Pad.start, 'Start']],
  },
  saturn: {
    id: 'saturn', short: 'SAT', name: 'Sega Saturn', full: 'Sega Saturn', extensions: ['iso', 'bin', 'chd'], players: 2,
    buttons: [
      [Pad.west, 'A'], [Pad.south, 'B'], [Pad.east, 'C'], [Pad.l1, 'X'], [Pad.north, 'Y'], [Pad.r1, 'Z'],
      [Pad.l2, 'L'], [Pad.r2, 'R'], [Pad.start, 'Start'],
    ],
  },
  ps2: {
    id: 'ps2', short: 'PS2', name: 'PlayStation 2', full: 'Sony PlayStation 2', extensions: ['iso', 'chd', 'elf'], players: 2,
    buttons: [[Pad.south, '×'], [Pad.east, '○'], [Pad.west, '□'], [Pad.north, '△'],
      [Pad.start, 'Start'], [Pad.select, 'Select'], [Pad.l1, 'L1'], [Pad.r1, 'R1'], [Pad.l2, 'L2'], [Pad.r2, 'R2']],
  },
  psp: {
    id: 'psp', short: 'PSP', name: 'PSP', full: 'PlayStation Portable', extensions: ['iso'], players: 1,
    buttons: [[Pad.south, '×'], [Pad.east, '○'], [Pad.west, '□'], [Pad.north, '△'],
      [Pad.start, 'Start'], [Pad.select, 'Select'], [Pad.l1, 'L'], [Pad.r1, 'R']],
  },
  xbox: {
    id: 'xbox', short: 'Xbox', name: 'Xbox', full: 'Microsoft Xbox', extensions: ['xbe', 'xiso', 'iso'], players: 1,
    buttons: [[Pad.south, 'A'], [Pad.east, 'B'], [Pad.west, 'X'], [Pad.north, 'Y'],
      [Pad.start, 'Start'], [Pad.select, 'Back'], [Pad.l1, 'White'], [Pad.r1, 'Black'], [Pad.l2, 'L'], [Pad.r2, 'R']],
  },
  ps1: {
    id: 'ps1', short: 'PS1', name: 'PlayStation', full: 'PlayStation', extensions: ['chd', 'iso', 'bin', 'img'], players: 2,
    buttons: [[Pad.south, '×'], [Pad.east, '○'], [Pad.west, '□'], [Pad.north, '△'],
      [Pad.start, 'Start'], [Pad.select, 'Select'], [Pad.l1, 'L1'], [Pad.r1, 'R1'], [Pad.l2, 'L2'], [Pad.r2, 'R2']],
  },
  n64: {
    id: 'n64', short: 'N64', name: 'Nintendo 64', full: 'Nintendo 64', extensions: ['z64', 'n64', 'v64', 'u64'], players: 4,
    buttons: [[Pad.south, 'A'], [Pad.west, 'B'], [Pad.l2, 'Z'], [Pad.start, 'Start'], [Pad.l1, 'L'], [Pad.r1, 'R'],
      [Pad.select, 'C↑'], [Pad.east, 'C↓'], [Pad.north, 'C←'], [Pad.r2, 'C→']],
  },
  pce: {
    id: 'pce', short: 'PCE', name: 'PC Engine', full: 'PC Engine / TurboGrafx-16', extensions: ['pce'], players: 4,
    buttons: [[Pad.south, 'II'], [Pad.east, 'I'], [Pad.start, 'Run'], [Pad.select, 'Select']],
  },
  sg1000: {
    id: 'sg1000', short: 'SG', name: 'SG-1000', full: 'Sega SG-1000', extensions: ['sg'], players: 2,
    buttons: [[Pad.south, '1'], [Pad.east, '2'], [Pad.start, 'Pause']],
  },
  sgx: {
    id: 'sgx', short: 'SGX', name: 'SuperGrafx', full: 'NEC SuperGrafx', extensions: ['sgx'], players: 4,
    buttons: [[Pad.south, 'II'], [Pad.east, 'I'], [Pad.start, 'Run'], [Pad.select, 'Select']],
  },
  a2600: {
    id: 'a2600', short: '2600', name: 'Atari 2600', full: 'Atari 2600', extensions: ['a26'], players: 2,
    buttons: [[Pad.south, 'Fire'], [Pad.start, 'Reset'], [Pad.select, 'Select']],
  },
  segacd: {
    id: 'segacd', short: 'SCD', name: 'Sega CD', full: 'Sega Mega-CD', extensions: ['scd', 'iso', 'bin', 'img'], players: 2,
    buttons: [[Pad.west, 'A'], [Pad.south, 'B'], [Pad.east, 'C'], [Pad.l1, 'X'], [Pad.north, 'Y'], [Pad.r1, 'Z'], [Pad.start, 'Start'], [Pad.select, 'Mode']],
  },
  mars: {
    id: 'mars', short: '32X', name: 'Sega 32X', full: 'Sega 32X', extensions: ['32x', 'bin'], players: 2,
    buttons: [[Pad.west, 'A'], [Pad.south, 'B'], [Pad.east, 'C'], [Pad.l1, 'X'], [Pad.north, 'Y'], [Pad.r1, 'Z'], [Pad.start, 'Start'], [Pad.select, 'Mode']],
  },
  pcecd: {
    id: 'pcecd', short: 'PCE CD', name: 'PC Engine CD', full: 'NEC PC Engine CD-ROM²', extensions: ['pcecd', 'iso'], players: 4,
    buttons: [[Pad.south, 'II'], [Pad.east, 'I'], [Pad.start, 'Run'], [Pad.select, 'Select']],
  },
  neogeo: {
    id: 'neogeo', short: 'NG', name: 'Neo Geo', full: 'SNK Neo Geo AES', extensions: ['neo'], players: 2,
    buttons: [[Pad.south, 'A'], [Pad.east, 'B'], [Pad.west, 'C'], [Pad.north, 'D'], [Pad.start, 'Start'], [Pad.select, 'Select']],
  },
  a7800: {
    id: 'a7800', short: '7800', name: 'Atari 7800', full: 'Atari 7800 ProSystem', extensions: ['a78'], players: 2,
    buttons: [[Pad.south, 'Fire 1'], [Pad.east, 'Fire 2'], [Pad.west, 'Pause'], [Pad.start, 'Reset'], [Pad.select, 'Select']],
  },
  lynx: {
    id: 'lynx', short: 'Lynx', name: 'Atari Lynx', full: 'Atari Lynx', extensions: ['lyx', 'o'], players: 1,
    buttons: [[Pad.south, 'A'], [Pad.east, 'B'], [Pad.l1, 'Option 1'], [Pad.r1, 'Option 2'], [Pad.start, 'Pause']],
  },
  ws: {
    id: 'ws', short: 'WS', name: 'WonderSwan', full: 'Bandai WonderSwan', extensions: ['ws', 'wsc'], players: 1,
    buttons: [[Pad.south, 'A'], [Pad.east, 'B'], [Pad.north, 'Y1'], [Pad.r1, 'Y2'], [Pad.west, 'Y3'], [Pad.l1, 'Y4'], [Pad.start, 'Start']],
  },
  vb: {
    id: 'vb', short: 'VB', name: 'Virtual Boy', full: 'Nintendo Virtual Boy', extensions: ['vb', 'vboy'], players: 1,
    buttons: [[Pad.south, 'A'], [Pad.east, 'B'], [Pad.l1, 'L'], [Pad.r1, 'R'], [Pad.north, '↑ R'], [Pad.west, '← R'], [Pad.r2, '→ R'], [Pad.l2, '↓ R'], [Pad.start, 'Start'], [Pad.select, 'Select']],
  },
  n3ds: {
    id: 'n3ds', short: '3DS', name: 'Nintendo 3DS', full: 'Nintendo 3DS', extensions: ['3dsx'], players: 1,
    buttons: [...NINTENDO, [Pad.north, 'X'], [Pad.west, 'Y'], [Pad.l1, 'L'], [Pad.r1, 'R']],
  },
  wii: {
    id: 'wii', short: 'Wii', name: 'Wii', full: 'Nintendo Wii', extensions: ['dol'], players: 4,
    buttons: [[Pad.south, 'A'], [Pad.east, 'B'], [Pad.west, 'X'], [Pad.north, 'Y'], [Pad.l1, 'L'], [Pad.r1, 'R'], [Pad.select, 'Z'], [Pad.start, 'Start']],
  },
  pico8: {
    id: 'pico8', short: 'PICO-8', name: 'PICO-8', full: 'PICO-8', extensions: ['p8.png', 'p8'], players: 4,
    buttons: [[Pad.south, 'O'], [Pad.east, 'X'], [Pad.start, 'Pause']],
  },
};

/** The consoles in the order the console lists them. */
export const SYSTEM_IDS: readonly SystemId[] = ['nes', 'snes', 'md', 'sms', 'gb', 'sgb', 'gbc', 'gba', 'gg', 'nds', 'ps1', 'ps2', 'psp', 'xbox', 'saturn', 'n64', 'dc', 'gamecube', 'pce', 'sg1000', 'sgx', 'a2600', 'segacd', 'mars', 'pcecd', 'neogeo', 'a7800', 'lynx', 'ws', 'vb', 'n3ds', 'wii', 'pico8'];

export const isSystem = (id: unknown): id is SystemId => typeof id === 'string' && id in SYSTEMS;

/** Every extension the page takes, for the file picker: a picker knows a file's last extension only, so
 * PICO-8's .p8.png is .png there. */
export const ACCEPT = ['.rom', '.slot-b', ...new Set(SYSTEM_IDS.flatMap((id) => SYSTEMS[id].extensions.map((ext) => `.${ext.replace(/^.*\./, '')}`)))].join(',');

/** Extra files selected alongside the cartridge, never standalone games. */
export function isAccessory(name: string): boolean {
  return /^(?:sgb|bsx|sufami|st010|st011|st018|dsp[34])\.rom$|\.slot-b$/i.test(name);
}

/** A file's extension, lower case: PICO-8's .p8.png whole, else the last. */
export function extension(name: string): string {
  const lower = name.toLowerCase();
  if (lower.endsWith('.p8.png')) return 'p8.png';
  const dot = lower.lastIndexOf('.');
  return dot < 0 ? '' : lower.slice(dot + 1);
}

/** Probe DVD and UMD images by range. Even a single Xbox disc can exceed 4 GiB. */
export async function probeDisc(file: File): Promise<'xbox' | 'ps2' | 'psp' | null> {
  const ext = extension(file.name);
  const read = async (start: number, length: number) => new Uint8Array(await file.slice(start, start + length).arrayBuffer());
  if (ext === 'chd') return detect(file.name, await read(0, 124)) === 'ps2' ? 'ps2' : null;
  if (ext !== 'iso' && ext !== 'xiso') return null;
  const block = 2048;
  // Match the XDVDFS volume offsets used by xbox::image, including full DVD dumps.
  for (const partition of [0, 0x0fd90000, 0x02080000, 0x18300000]) {
    const at = partition + 32 * block;
    if (at + block > file.size) continue;
    const volume = await read(at, block);
    if (matchAt(volume, 0, 'MICROSOFT*XBOX*MEDIA') && matchAt(volume, block - 20, 'MICROSOFT*XBOX*MEDIA')) return 'xbox';
  }
  // PS1 and PS2 share the PLAYSTATION system ID. Only a BOOT2 entry selects PS2.
  const pvd = await read(16 * block, block);
  if (pvd.length !== block || pvd[0] !== 1 || !matchAt(pvd, 1, 'CD001')) return null;
  const extent = (bytes: Uint8Array, at: number, limit: number) => {
    const record = new DataView(bytes.buffer, bytes.byteOffset + at);
    return read(record.getUint32(2, true) * block, Math.min(record.getUint32(10, true), limit));
  };
  const root = await extent(pvd, 156, 1024 * 1024);
  const decoder = new TextDecoder();
  for (let at = 0; at < root.length;) {
    const len = root[at]!;
    if (!len) {
      at += block - at % block;
      continue;
    }
    if (len < 34 || at + len > root.length || root[at + 32]! > len - 33) break;
    const name = decoder.decode(root.subarray(at + 33, at + 33 + root[at + 32]!)).split(';')[0]!.toUpperCase();
    if (name === 'PSP_GAME' || name === 'UMD_DATA.BIN') return 'psp';
    if (name === 'SYSTEM.CNF' && /^\s*BOOT2\s*=/im.test(decoder.decode(await extent(root, at, 65536)))) return 'ps2';
    at += len;
  }
  return null;
}

/** The console a file is a game for: by its header where it has one, else by its extension; null if
 * neither says. A Game Boy game made for the Color (alone or as well) is the Color's: the core runs it as
 * one. */
export function detect(name: string, rom: Uint8Array): SystemId | null {
  const ext = extension(name);
  if (ext === 'p8' || ext === 'p8.png') return 'pico8';
  if (ext === 'nds' || ext === 'srl') return 'nds';
  if (ext === 'xbe') return matchAt(rom, 0, 'XBEH') ? 'xbox' : null;
  if (ext === 'elf') return rom.length >= 52 && matchAt(rom, 0, '\x7fELF') && rom[18] === 8 && rom[19] === 0 ? 'ps2' : null;
  if (ext === 'scd' || ext === 'iso' || ext === 'bin' || ext === 'img') {
    const sega = (at: number) => matchAt(rom, at, 'SEGADISCSYSTEM');
    if ((rom.length % 2048 === 0 && sega(0)) ||
        (ext !== 'iso' && rom.length % 2352 === 0 && (sega(16) || sega(24)))) return 'segacd';
    if (ext === 'scd') return null;
  }
  if ((ext === 'pcecd' || ext === 'iso') && rom.length % 2048 === 0 &&
      matchAt(rom, 0x820, 'PC Engine CD-ROM SYSTEM')) return 'pcecd';
  if (ext === 'pcecd') return null;
  if (ext === '32x' || ext === 'bin') {
    if (rom.length >= 0x802 && rom.length <= 0x400000 && rom.length % 2 === 0 &&
        (matchAt(rom, 0x3c0, 'MARS') || new TextDecoder().decode(rom.subarray(0x100, 0x110)).includes('32X'))) return 'mars';
    if (ext === '32x') return null;
  }
  if (ext === 'iso' && rom.length % 2048 === 0 && matchAt(rom, 0, 'SEGA SEGAKATANA ')) return 'dc';
  if (ext === 'iso' || ext === 'gcm' || ext === 'rvz') {
    // RVZ stores the original disc header in the uncompressed metadata.
    const header = new DataView(rom.buffer, rom.byteOffset, rom.byteLength);
    const rvz = ext === 'rvz';
    const offset = rvz ? 0x58 : 0;
    if (rom.length >= (rvz ? 0x124 : 0x440) &&
        (!rvz || (header.getUint32(0) === 0x52565a01 && header.getUint32(0x48) === 1)) &&
        header.getUint32(offset + 0x18) !== 0x5d1c9ea3 && header.getUint32(offset + 0x1c) === 0xc2339f3d) return 'gamecube';
    if (ext !== 'iso') return null;
  }
  if (ext === 'chd') {
    // CD and GD-ROM CHDs have 2448-byte units. The library probes the disc for Saturn and Dreamcast.
    if (rom.length < 124 || !matchAt(rom, 0, 'MComprHD')) return null;
    const header = new DataView(rom.buffer, rom.byteOffset, 124);
    if (header.getUint32(12) === 5 && header.getUint32(60) === 2048) return 'ps2';
    return header.getUint32(12) === 5 && header.getUint32(60) === 2448 ? 'ps1' : null;
  }
  if (ext === 'iso' || ext === 'bin') {
    const saturn = (at: number) => matchAt(rom, at, 'SEGA SEGASATURN ');
    if ((rom.length % 2048 === 0 && saturn(0)) ||
        (rom.length % 2352 === 0 && (saturn(16) || saturn(24)))) return 'saturn';
  }
  if (ext === 'iso' || ext === 'img' || ext === 'bin') {
    // Identify PlayStation data tracks before trying Mega Drive .bin images.
    const playStation = (pvd: number) => matchAt(rom, pvd + 1, 'CD001') && matchAt(rom, pvd + 8, 'PLAYSTATION');
    if ((rom.length % 2048 === 0 && playStation(16 * 2048)) ||
        (rom.length % 2352 === 0 && [16, 24].some(skip => playStation(16 * 2352 + skip)))) return 'ps1';
    if (ext !== 'bin') return null;
  }
  if (SYSTEMS.n64.extensions.includes(ext)) {
    if (rom.length < 0x1000) return null;
    // The dump's first word distinguishes the three byte orders, even for mislabeled .n64 files.
    const magic = new DataView(rom.buffer, rom.byteOffset, 4).getUint32(0);
    return [0x80371240, 0x37804012, 0x40123780].includes(magic) ? 'n64' : null;
  }
  if (ext === 'neo') {
    if (rom.length < 4096 || !matchAt(rom, 0, 'NEO\x01')) return null;
    const sizes = new DataView(rom.buffer, rom.byteOffset, 28);
    let used = 4096;
    for (let at = 4; at < 28; at += 4) used += sizes.getUint32(at, true);
    return used === rom.length && sizes.getUint32(4, true) >= 10 ? 'neogeo' : null;
  }
  if (ext === 'a78') {
    if (!matchAt(rom, 1, 'ATARI7800')) return [4, 8, 16, 32, 48].includes(rom.length / 1024) ? 'a7800' : null;
    return rom.length > 128 && rom[0]! >= 1 && rom[0]! <= 4 && !(rom[57]! & 1) &&
      new DataView(rom.buffer, rom.byteOffset, 128).getUint32(49) === rom.length - 128 ? 'a7800' : null;
  }
  if (ext === 'lyx' || ext === 'o') {
    if (rom.length <= 10 || rom[0] !== 0x80 || rom[1] !== 8 || !matchAt(rom, 6, 'BS93')) return null;
    const bll = new DataView(rom.buffer, rom.byteOffset, 10);
    const start = bll.getUint16(2);
    return bll.getUint16(4) === rom.length && start < 0xfc00 && start + rom.length - 10 <= 65536 ? 'lynx' : null;
  }
  if (ext === 'ws' || ext === 'wsc') {
    if (rom.length < 65536 || rom.length > 0x1000000 || rom.length % 65536) return null;
    const footer = rom.subarray(-16);
    return footer[0] === 0xea && footer[7]! <= 1 && footer[10]! <= 9 && footer[13]! <= 1 ? 'ws' : null;
  }
  if (ext === 'vb' || ext === 'vboy') {
    if (rom.length < 1024 || rom.length > 0x1000000 || (rom.length & (rom.length - 1))) return null;
    const reset = rom.subarray(-16);
    return reset.every(b => b === 0) || reset.every(b => b === 255) ? null : 'vb';
  }
  if (ext === '3dsx') {
    if (rom.length < 32 || !matchAt(rom, 0, '3DSX')) return null;
    const h = new DataView(rom.buffer, rom.byteOffset, 32);
    const header = h.getUint16(4, true);
    const reloc = h.getUint16(6, true);
    const code = h.getUint32(16, true);
    const ro = h.getUint32(20, true);
    const data = h.getUint32(24, true);
    const bss = h.getUint32(28, true);
    if (header < 32 || reloc < 8 || reloc % 4 || h.getUint32(8, true) || h.getUint32(12, true) ||
        code < 4 || data < bss || [code, ro, data].reduce((n, size) => n + Math.ceil(size / 4096), 0) > 0x3f00) return null;
    // Each relocation header records how many four-byte entries follow the segments.
    let used = header + 3 * reloc + code + ro + data - bss;
    if (used > rom.length) return null;
    const tables = new DataView(rom.buffer, rom.byteOffset + header, 3 * reloc);
    for (let at = 0; at < tables.byteLength; at += 4) used += tables.getUint32(at, true) * 4;
    return used <= rom.length ? 'n3ds' : null;
  }
  if (ext === 'dol') return wiiDol(rom) ? 'wii' : null;
  if (ext === 'sg') return rom.length > 0 && rom.length <= 48 * 1024 ? 'sg1000' : null;
  if (ext === 'a26') return [2048, 4096, 8192, 16384, 32768].includes(rom.length) ? 'a2600' : null;
  if (ext === 'pce' || ext === 'sgx') {
    // HuCards may start with a 512-byte copier header. Match the core's size limits.
    const size = rom.length - (rom.length % 0x2000 === 512 ? 512 : 0);
    return size >= 0x2000 && size <= 0x280000 ? ext : null;
  }
  if (ext === 'sgb') return 'sgb';
  if (SYSTEMS.snes.extensions.includes(ext)) return 'snes';
  if (ines(rom)) return 'nes';
  const sega = sega8(ext, rom);
  if (sega) return sega;
  if (megaDrive(rom)) return 'md';
  if (gbaHeader(rom)) return 'gba';
  const color = (rom[0x143] ?? 0) & 0x80 ? 'gbc' : 'gb';
  if (gbHeader(rom) || ['gb', 'gbc', 'cgb'].includes(ext)) return color;
  if (ext === 'gba') return 'gba';
  return null;
}

function matchAt(rom: Uint8Array, offset: number, tag: string): boolean {
  return [...tag].every((c, i) => rom[offset + i] === c.charCodeAt(0));
}

/** iNES and NES 2.0: "NES" and an end-of-file byte. */
function ines(rom: Uint8Array): boolean {
  return rom[0] === 0x4e && rom[1] === 0x45 && rom[2] === 0x53 && rom[3] === 0x1a;
}

/** "SEGA" at 0x100, byte-swapped ("ESAG"), or a copier's SMD image (512 bytes, then 16 KB blocks). */
function megaDrive(rom: Uint8Array): boolean {
  const at = (text: string) => [...text].every((c, i) => rom[0x100 + i] === c.charCodeAt(0));
  if (at('SEGA') || at('ESAG')) return true;
  return rom.length % 0x4000 === 512 && rom[8] === 0xaa && rom[9] === 0xbb;
}

// Plain DOL has no magic. Check each declared section and require a
// word-aligned entry in text. MEM1 and MEM2 have cached and uncached aliases.
function wiiDol(rom: Uint8Array): boolean {
  if (rom.length < 0x104 || rom.length > 96 * 1024 * 1024) return false;
  const h = new DataView(rom.buffer, rom.byteOffset, 0x100);
  const phys = (addr: number) => (addr >>> 30) === 1 ? -1 : addr & 0x3fffffff;
  const inRam = (start: number, size: number) =>
    (start >= 0 && start + size <= 0x01800000) || (start >= 0x10000000 && start + size <= 0x14000000);
  const entry = phys(h.getUint32(0xe0));
  if (entry & 3) return false;
  const bss = h.getUint32(0xdc);
  if (bss && !inRam(phys(h.getUint32(0xd8)), bss)) return false;
  const ranges: [number, number][] = [];
  let found = false;
  for (let i = 0; i < 18; i++) {
    const size = h.getUint32(0x90 + 4 * i);
    if (!size) continue;
    const offset = h.getUint32(4 * i);
    const start = phys(h.getUint32(0x48 + 4 * i));
    if (offset < 0x100 || offset + size > rom.length || !inRam(start, size)) return false;
    if (ranges.some(([from, to]) => start < to && from < start + size)) return false;
    ranges.push([start, start + size]);
    if (i < 7) {
      if ((start | size) & 3) return false;
      if (entry >= start && entry < start + size) found = true;
    }
  }
  return found;
}

/** The two consoles share a cartridge format. The extension selects the machine (a .gg can contain
 * a Master System-mode game). For an unlabelled dump, use the region nibble of its TMR SEGA header. */
function sega8(ext: string, rom: Uint8Array): 'sms' | 'gg' | null {
  const offset = rom.length > 512 && rom.length % 0x4000 === 512 ? 512 : 0;
  const size = rom.length - offset;
  if (size === 0 || size > 0x400000) return null;
  if (ext === 'sms' || ext === 'gg') return ext;
  for (const end of [0x8000, 0x4000, 0x2000]) {
    if (size < end) continue;
    const at = offset + end - 16;
    if (!Array.from('TMR SEGA').every((ch, i) => rom[at + i] === ch.charCodeAt(0))) continue;
    const code = rom[at + 15]! >>> 4;
    if (code === 3 || code === 4) return 'sms';
    if (code >= 5 && code <= 7) return 'gg';
  }
  return null;
}

/** A GBA cartridge's header: the fixed value 0x96 at 0xb2, and a checksum over 0xa0-0xbc. */
function gbaHeader(rom: Uint8Array): boolean {
  if (rom.length < 0xc0 || rom[0xb2] !== 0x96) return false;
  let sum = 0;
  for (let i = 0xa0; i <= 0xbc; i++) sum = (sum - rom[i]!) & 0xff;
  return ((sum - 0x19) & 0xff) === rom[0xbd];
}

/** A Game Boy cartridge's header: the start of the Nintendo logo at 0x104, and its checksum at 0x14d. */
function gbHeader(rom: Uint8Array): boolean {
  if (rom.length < 0x150) return false;
  const logo = [0xce, 0xed, 0x66, 0x66, 0xcc, 0x0d, 0x00, 0x0b];
  if (!logo.every((b, i) => rom[0x104 + i] === b)) return false;
  let sum = 0;
  for (let i = 0x134; i <= 0x14c; i++) sum = (sum - rom[i]! - 1) & 0xff;
  return sum === rom[0x14d];
}

/** A game's name from its file's: without the extension, and the bracketed tags of a No-Intro name
 * ("(USA)", "[!]") apart, for the card's second line. */
export function nameOf(file: string): { name: string; tags: string } {
  const ext = extension(file);
  return titleParts((ext ? file.slice(0, file.length - ext.length - 1) : file).replace(/_/g, ' '));
}

/** Split a display title and its release tags after any file extension has been removed. */
export function titleParts(base: string): { name: string; tags: string } {
  const at = base.search(/\s*[([]/);
  if (at <= 0) return { name: base.trim(), tags: '' };
  return { name: base.slice(0, at).trim(), tags: base.slice(at).trim() };
}
