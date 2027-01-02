// Run the browser diagnostics through solhost, or write a portable test set for a board.
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { segacd } from './segacd.ts';
import { mars } from './mars.ts';
import { pcecd } from './pcecd.ts';
import { huCard } from './hucard.ts';
import * as images from './resume-images.ts';

const script = fileURLToPath(new URL('../../host/tools/check-resume.sh', import.meta.url));

// The native Dreamcast host takes CHDs. Wrap the browser's single-track
// ISO in one uncompressed v5 hunk, as in sold/src/serial.rs.
function dreamcastChd() {
  const iso = images.dreamcast();
  const frames = iso.length / 2048;
  const frame = 2448;
  const hunk = frames * frame;
  const chd = Buffer.alloc(2 * hunk);
  chd.write('MComprHD');
  chd.writeUInt32BE(124, 8);
  chd.writeUInt32BE(5, 12);
  chd.writeBigUInt64BE(BigInt(hunk), 32);
  chd.writeBigUInt64BE(124n, 40);
  chd.writeBigUInt64BE(128n, 48);
  chd.writeUInt32BE(hunk, 56);
  chd.writeUInt32BE(frame, 60);
  chd.writeUInt32BE(1, 124);
  chd.write('CHT2', 128);
  const track = 'TRACK:1 TYPE:MODE1 SUBTYPE:NONE FRAMES:' + frames + ' PREGAP:0 PGTYPE:MODE1\0';
  chd.writeUInt32BE(track.length, 132);
  chd.write(track, 144);
  for (let i = 0; i < frames; i++) chd.set(iso.subarray(i * 2048, (i + 1) * 2048), hunk + i * frame);
  return chd;
}

function prepare(dir: string) {
  function add(id: string, ext: string, bytes: Uint8Array) {
    const file = join(dir, id + '.' + ext);
    writeFileSync(file, bytes, { flag: 'wx' });
  }
  add('ps2', 'elf', images.ps2());
  add('xbox', 'xbe', images.xbox());
  add('psp', 'iso', images.psp());
  add('nes', 'nes', images.cartridge());
  add('snes', 'sfc', images.snes());
  add('sms', 'sms', images.segaCartridge(4));
  add('gg', 'gg', images.segaCartridge(6));
  for (const id of ['gb', 'gbc', 'gba', 'md', 'pico8'] as const) {
    const { rom, ext } = images.counterCartridge(id);
    add(id, ext, rom);
  }
  add('nds', 'nds', images.ds());
  add('n64', 'z64', images.n64());
  add('ps1', 'iso', images.playStation());
  add('sg1000', 'sg', images.sg1000());
  add('segacd', 'scd', segacd());
  add('mars', '32x', mars());
  add('pcecd', 'pcecd', pcecd());
  add('sgx', 'sgx', huCard(true));
  add('a2600', 'a26', images.atari2600());
  add('pce', 'pce', huCard());
  add('saturn', 'iso', images.saturn());
  add('gamecube', 'iso', images.gameCube());
  add('dc', 'chd', dreamcastChd());
  // Use separate directories so the integrated SGB path cannot pick up
  // the synthetic adapter ROM that selects the paired SNES core.
  const { handheld, sgb, bios, a, b, bsx, pack } = images.nintendoAdapters();
  mkdirSync(join(dir, 'adapters', 'paired'), { recursive: true });
  add('adapters/builtin', 'sgb', handheld);
  add('adapters/paired/tv', 'sgb', handheld);
  add('adapters/paired/sgb', 'rom', sgb);
  add('adapters/duo', 'st', a);
  add('adapters/duo', 'slot-b', b);
  add('adapters/sufami', 'rom', bios);
  add('adapters/pack', 'bs', pack);
  add('adapters/bsx', 'rom', bsx);
}

if (process.argv.length === 4 && process.argv[2] === '--write') {
  const dir = resolve(process.argv[3]!);
  mkdirSync(dir);
  prepare(dir);
} else if (process.argv.length === 2) {
  const dir = mkdtempSync(join(tmpdir(), 'sol-images-'));
  try {
    prepare(dir);
    execFileSync('sh', [script, '--fixtures', dir], { stdio: 'inherit' });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
} else {
  throw new Error('usage: node tools/check-resume.ts [--write NEW_DIRECTORY]');
}
