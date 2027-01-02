// Run the browser diagnostics through solhost, or write a portable test set for a board.
import { createHash } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { Machine } from '../src/engine/core.ts';
import { segacd } from './segacd.ts';
import { mars } from './mars.ts';
import { pcecd } from './pcecd.ts';
import { neogeo } from './neogeo.ts';
import { a7800 } from './a7800.ts';
import { lynx } from './lynx.ts';
import { ws } from './ws.ts';
import { vb } from './vb.ts';
import { n3ds } from './n3ds.ts';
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

// Run the same number of frames without a restart in WebAssembly.
// The native host opens a fresh process for each of the three runs.
// Keep just the digests so the set still fits a board's temporary disk.
async function references(dir: string, modulePath: string, carts: Map<string, Uint8Array>) {
  const count = Number(process.env.FRAMES ?? 12);
  if (!Number.isSafeInteger(count) || count < 3) throw new Error('need at least three frames');
  const wasm = await WebAssembly.compile(readFileSync(modulePath));
  const folder = join(dir, 'reference');
  mkdirSync(folder);
  writeFileSync(join(folder, 'frames'), String(count));
  for (const [id, image] of carts) {
    const machine = await Machine.load(wasm);
    machine.open(id, image);
    try {
      for (let frame = 1; frame <= count * 2; frame++) {
        machine.runFrame([]);
        if (![2, count, 2 + count, 2 * count].includes(frame)) continue;
        const state = machine.saveState();
        if (!state.length) throw new Error(id + ' produced an empty snapshot');
        writeFileSync(join(folder, id + '-' + frame), createHash('sha256').update(state).digest('hex'));
      }
    } finally {
      machine.close();
    }
  }
}

async function prepare(dir: string) {
  const carts = new Map<string, Uint8Array>();
  const deterministic: readonly string[] = [
    'sg1000', 'sgx', 'a2600', 'segacd', 'mars', 'pcecd', 'neogeo', 'a7800', 'lynx', 'ws', 'vb', 'n3ds',
  ];
  function add(id: string, ext: string, bytes: Uint8Array) {
    const file = join(dir, id + '.' + ext);
    writeFileSync(file, bytes, { flag: 'wx' });
    if (deterministic.includes(id)) carts.set(id, bytes);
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
  add('neogeo', 'neo', neogeo());
  add('a7800', 'a78', a7800());
  add('lynx', 'lyx', lynx());
  add('ws', 'ws', ws());
  add('vb', 'vb', vb());
  add('n3ds', '3dsx', n3ds());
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
  if (process.env.SOLWEB_REFERENCE) {
    if (carts.size !== deterministic.length) throw new Error('missing reference cartridge');
    await references(dir, process.env.SOLWEB_REFERENCE, carts);
  }
}

if (process.argv.length === 4 && process.argv[2] === '--write') {
  const dir = resolve(process.argv[3]!);
  mkdirSync(dir);
  await prepare(dir);
} else if (process.argv.length === 2) {
  const dir = mkdtempSync(join(tmpdir(), 'sol-images-'));
  try {
    await prepare(dir);
    execFileSync('sh', [script, '--fixtures', dir], { stdio: 'inherit' });
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
} else {
  throw new Error('usage: node tools/check-resume.ts [--write NEW_DIRECTORY]');
}
