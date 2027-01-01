// The cases tools/browser-test.ts runs in a real browser: real IndexedDB transactions, the page's own
// worker and module, and a tiny homebrew NES cartridge made here, which writes its battery RAM.

import { huCard } from './hucard.ts';
import { Pad } from '../src/engine/core.ts';
import { touchPoint } from '../src/engine/stylus.ts';
import { Input } from '../src/engine/input.ts';
import type { FromWorker, Saved, ToWorker } from '../src/engine/protocol.ts';
import { Session, type SessionEvents } from '../src/engine/session.ts';
import { Speaker } from '../src/engine/sound.ts';
import * as store from '../src/engine/store.ts';
import { detect, probeDisc } from '../src/engine/systems.ts';

function check(value: unknown, why: string): asserts value {
  if (!value) throw new Error(why);
}

async function bounded<T>(promise: Promise<T>, ms = 3000): Promise<T> {
  let timer = 0;
  try {
    return await Promise.race([promise, new Promise<never>((_, reject) => {
      timer = window.setTimeout(() => reject(new Error('test timed out')), ms);
    })]);
  } finally {
    clearTimeout(timer);
  }
}

async function rejected(promise: Promise<unknown>): Promise<void> {
  let failure: unknown;
  try {
    await bounded(promise, 1000);
  } catch (error) {
    failure = error;
  }
  check(failure, 'the failed operation was reported as successful');
  check(!(failure instanceof Error) || failure.message !== 'test timed out', 'the failed operation left its promise pending');
}

async function until(test: () => boolean | Promise<boolean>, why: string, ms = 3000): Promise<void> {
  const deadline = performance.now() + ms;
  while (performance.now() < deadline) {
    if (await test()) return;
    await new Promise((resolve) => window.setTimeout(resolve, 10));
  }
  throw new Error(why);
}

const wait = (ms: number) => new Promise((resolve) => window.setTimeout(resolve, ms));

/** Gives a session animation frames for a while, as the page's loop does. */
async function drive(session: Session, ms: number, pad = 0): Promise<void> {
  const poll = { pads: [pad, 0, 0, 0], fast: false, pressed: 0, held: 0, connected: 0 };
  const end = performance.now() + ms;
  while (performance.now() < end) {
    session.frame(performance.now(), poll);
    await wait(16);
  }
}

/** Makes the next put into a store abort its transaction once the request succeeded: the request's
 * success comes before the commit, which never happens. */
function abortNextPut(name: string): { happened: Promise<void>; restore(): void } {
  const put = IDBObjectStore.prototype.put;
  let resolve!: () => void;
  const happened = new Promise<void>((done) => (resolve = done));
  const restore = () => {
    IDBObjectStore.prototype.put = put;
  };
  IDBObjectStore.prototype.put = function (value: unknown, key?: IDBValidKey) {
    const request = put.call(this, value, key);
    if (this.name === name) {
      restore();
      request.addEventListener('success', () => {
        this.transaction.abort();
        resolve();
      }, { once: true });
    }
    return request;
  };
  return { happened, restore };
}

/** An NROM cartridge with battery-backed RAM that writes `value` at $6000, then loops. */
function cartridge(value = 0x5a): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(16 + 16384);
  rom.set([0x4e, 0x45, 0x53, 0x1a, 1, 0, 2]);
  rom.fill(0xea, 16);
  rom.set([0x78, 0xa9, value, 0x8d, 0, 0x60, 0x4c, 6, 0x80], 16);
  for (const at of [0x3ffa, 0x3ffc, 0x3ffe]) rom.set([0, 0x80], 16 + at);
  return rom;
}

/** A session on a canvas of its own, with what it says collected. */
async function openSession(game: store.Game, speaker: Speaker) {
  const canvas = document.body.appendChild(document.createElement('canvas'));
  const said = { saveFailed: 0, failed: [] as string[], menu: 0 };
  const events: SessionEvents = {
    status() {},
    menu: () => void said.menu++,
    saveFailed: () => void said.saveFailed++,
    failed: (error) => void said.failed.push(error),
  };
  const session = await Session.open(canvas, game, speaker, new Input(new EventTarget()), { shader: 'clean', quickResume: true }, events);
  return { session, said, canvas, done: () => canvas.remove() };
}

async function atomicAdd(): Promise<void> {
  const rom = cartridge(0x21);
  const digest = new Uint8Array(await crypto.subtle.digest('SHA-1', rom));
  const id = [...digest].map((b) => b.toString(16).padStart(2, '0')).join('');
  const file = new File([rom], 'atomic.nes');
  const abort = abortNextPut('games');
  try {
    await rejected(store.add(file));
  } finally {
    abort.restore();
  }
  check((await store.game(id)) === undefined, 'an aborted import left a library record');
  check((await store.rom(id)) === undefined, 'an aborted import left orphan ROM bytes');
  check((await store.add(file)).added, 'the import could not be retried');
  await store.remove(id);
}

/** Each cartridge enables SRAM, writes its marker to the first byte and halts. */
async function segaCartridges(): Promise<void> {
  for (const [system, code, width, height] of [['sms', 4, 256, 192], ['gg', 6, 160, 144]] as const) {
    const rom = new Uint8Array(0x4000);
    rom.set([0x3e, 8, 0x32, 0xfc, 0xff, 0x3e, code, 0x32, 0, 0x80, 0x76]);
    const ext = system.toUpperCase();
    check(detect(`cart.${ext}`, rom) === system, 'headerless cartridge was not recognised');
    rom.set(new TextEncoder().encode('TMR SEGA'), 0x3ff0);
    rom[0x3fff] = code << 4;
    const prefixed = new Uint8Array(512 + rom.length);
    prefixed.set([0xaa, 0xbb], 8); // Also found in Mega Drive copier headers.
    prefixed.set(rom, 512);
    check(detect('cart.bin', prefixed) === system, 'copier-prefixed header was not recognised');
    check(detect('cart.gg', prefixed) === 'gg', 'Game Gear cartridge selected the wrong machine');
    const { game } = await store.add(new File([rom], `diagnostic.${ext}`));
    check(game.system === system, 'import selected the wrong console');
    const speaker = await Speaker.start();
    try {
      const first = await openSession(game, speaker);
      try {
        await drive(first.session, 150);
        check(await first.session.leave(), 'the running game could not save');
      } finally {
        first.done();
      }
      check((await store.sram(game.id))?.[0] === code, 'the cartridge save was lost');
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'Quick Resume did not keep a picture');
      const shot = await createImageBitmap(saved.shot);
      check(shot.width === width && shot.height === height, 'the picture has the wrong dimensions');
      shot.close();
      const second = await openSession(saved, speaker);
      try {
        check(second.session.resumed, 'the game did not resume');
        check(await second.session.leave(), 'the resumed game could not save');
      } finally {
        second.done();
      }
    } finally {
      speaker.close();
      await store.remove(game.id);
    }
  }
  check(detect('empty.sms', new Uint8Array()) === null, 'an empty cartridge was accepted');
}

// Each cartridge increments a byte of its own save exactly once on power-up.
type CounterSystem = 'gb' | 'gbc' | 'gba' | 'md' | 'pico8';

function counterCartridge(system: CounterSystem) {
  const text = new TextEncoder();
  if (system === 'pico8') {
    const rom = text.encode(`pico-8 cartridge // http://www.pico-8.com
version 42
__lua__
function _init()
 cartdata("sol_resume")
 poke(0x5e00,peek(0x5e00)+1)
end
function _draw() cls(3) end
`);
    return { rom, size: 256, ext: 'p8' };
  }
  const rom = new Uint8Array(0x8000);
  const view = new DataView(rom.buffer);
  if (system === 'md') {
    view.setUint32(0, 0x00ffff00);
    view.setUint32(4, 0x200);
    rom.set(text.encode('SEGA MEGA DRIVE'), 0x100);
    rom.set(text.encode('RA'), 0x1b0);
    view.setUint32(0x1b4, 0x200000);
    view.setUint32(0x1b8, 0x201fff);
    // ADDQ.B #1,($200000).L and BRA.S to itself.
    rom.set([0x52, 0x39, 0, 0x20, 0, 0, 0x60, 0xfe], 0x200);
  } else if (system === 'gba') {
    // r1 = 0x0e000000 (SRAM), load the byte into r0, increment, store and loop.
    [0xe3a0140e, 0xe5d10000, 0xe2800001, 0xe5c10000, 0xeafffffe].forEach((word, i) => view.setUint32(i * 4, word, true));
    rom.set(text.encode('SRAM_V113'), 0xc0);
  } else {
    // LD HL,$A000, INC (HL) and JR to itself on a ROM + RAM + battery board.
    rom.set([0x21, 0, 0xa0, 0x34, 0x18, 0xfe], 0x100);
    rom[0x143] = system === 'gbc' ? 0x80 : 0;
    rom[0x147] = 9;
    rom[0x149] = 2;
  }
  return { rom, size: system === 'gba' ? 32768 : 8192, ext: system };
}

async function cartridgeResume(system: CounterSystem): Promise<void> {
  const { rom, size, ext } = counterCartridge(system);
  const { game } = await store.add(new File([rom], 'counter.' + ext));
  check(game.system === system, 'wrong console for ' + ext);
  const speaker = await Speaker.start();
  try {
    for (const resume of [false, true]) {
      // On the second launch the state must override the changed battery save.
      const ram = new Uint8Array(size);
      ram[0] = resume ? 0x30 : 0x40;
      await store.putSram(game.id, ram);
      const current = await store.game(game.id);
      check(current, 'missing cartridge');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === resume, 'unexpected Quick Resume status');
        await drive(session, 150);
        check(!said.failed.length && await session.leave(), 'cartridge exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'missing Quick Resume picture');
      const data = await store.sram(game.id);
      check(data?.length === size && data[0] === 0x41, 'wrong boot count after ' + (resume ? 'resume' : 'start'));
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

async function pcEngine(): Promise<void> {
  const rom = huCard();
  check(detect('empty.pce', new Uint8Array()) === null, 'empty HuCard accepted');
  const prefixed = new Uint8Array(512 + rom.length);
  prefixed.set(rom, 512);
  const { game } = await store.add(new File([prefixed], 'diagnostic.PCE'));
  check(game.system === 'pce', 'HuCard selected the wrong console');
  const speaker = await Speaker.start();
  try {
    const first = await openSession(game, speaker);
    try {
      await drive(first.session, 150);
      check(await first.session.saveSlot(), 'HuCard slot write failed');
      await drive(first.session, 200, Pad.start);
      check(!first.said.failed.length && await first.session.leave(), 'HuCard exit failed');
    } finally {
      first.done();
    }
    const ram = await store.sram(game.id);
    check(ram?.length === 32768 && ram[0] === 1 && ram[1] === 0, 'boot count or Run bit lost');
    const saved = await store.game(game.id);
    check(saved?.resume && saved.shot, 'missing PC Engine resume');
    const shot = await createImageBitmap(saved.shot);
    const context = new OffscreenCanvas(1, 1).getContext('2d')!;
    context.drawImage(shot, 0, 0);
    check(shot.width === 256 && shot.height === 240 && context.getImageData(0, 0, 1, 1).data[0] === 255,
      'Run did not turn the PC Engine picture red');
    shot.close();
    const next = await openSession(saved, speaker);
    try {
      check(next.session.resumed, 'HuCard did not resume');
      await drive(next.session, 150);
      check(await next.session.leave(), 'resumed HuCard exit failed');
    } finally {
      next.done();
    }
    const after = await store.sram(game.id);
    check(after?.[0] === 1 && after[1] === 8, 'HuCard rebooted or stopped reading the pad');
    const slot = await openSession(saved, speaker);
    try {
      check(await slot.session.loadSlot(), 'HuCard slot failed to load');
      check(await slot.session.leave(), 'HuCard exit after slot load failed');
    } finally {
      slot.done();
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// The self-contained apploader and PowerPC program from host/tests/gamecube.rs.
async function gameCube(): Promise<void> {
  const iso = new Uint8Array(0x2600);
  const bytes = new DataView(iso.buffer);
  const put = (at: number, words: number[]) => words.forEach((word, i) => bytes.setUint32(at + 4 * i, word));
  iso.set(new TextEncoder().encode('GTEE01'));
  put(0x1c, [0xc2339f3d]);
  put(0x2450, [0x81200000, 0x180, 0]);
  put(0x2460, [
    0x3cc08120, 0x60c70040, 0x90e30000, 0x60c70044, 0x90e40000, 0x60c7004c, 0x90e50000, 0x4e800020,
  ]);
  put(0x24a0, [0x4e800020, 0x38600000, 0x4e800020, 0x3c608120, 0x60630080, 0x4e800020]);
  put(0x24e0, [
    // Point both interlaced VI fields (0x201c and 0x2024) at the same line of 16 pixels.
    0x3c60cc00, 0x38800010, 0xb0832000, 0x38804000, 0x9083201c, 0x90832024, 0x38800101, 0xb0832048,
    0x3c801080, 0x6084eb80, 0x90804000,
    // Write 0x5a to card A at 0xa000 through EXI, then wait forever.
    0x38800080, 0x90836800, 0x3c80f200, 0x60845000, 0x90836810, 0x38800035, 0x9083680c,
    0x3c80005a, 0x90836810, 0x38800015, 0x9083680c, 0x38800000, 0x90836800,
    0x80000500, 0x2c000000, 0x4182fff8,
  ]);
  const target = new EventTarget();
  const input = new Input(target);
  input.system = 'gamecube';
  input.keyboard = true;
  for (const code of ['KeyI', 'KeyJ', 'KeyY', 'Digit3']) target.dispatchEvent(new KeyboardEvent('keydown', { code }));
  const poll = input.poll();
  check(poll.sticks?.[0] === 0x7f800000 && (poll.analog?.axes[0]! >>> 0) === 0xff0080ff && !poll.fast,
    'GameCube main stick, C stick or R mapping');
  input.keyboard = false;
  const header = new Uint8Array(0x124);
  const rvz = new DataView(header.buffer);
  rvz.setUint32(0, 0x52565a01);
  rvz.setUint32(0x48, 1);
  rvz.setUint32(0x74, 0xc2339f3d);
  check(detect('test.rvz', header) === 'gamecube', 'GameCube RVZ header not recognised');
  rvz.setUint32(0x70, 0x5d1c9ea3);
  check(detect('wii.rvz', header) === null, 'Wii image accepted as GameCube');
  check(detect('test.gcm', iso) === 'gamecube', 'GameCube GCM not recognised');
  const { game } = await store.add(new File([iso], 'test.ISO'));
  check(game.system === 'gamecube', 'wrong console for GameCube ISO');
  const speaker = await Speaker.start();
  try {
    for (const step of ['boot', 'resume', 'slot'] as const) {
      // Start the slot test without a Quick Resume state so that only the manual slot can restore the loop.
      if (step === 'slot') await store.dropResumeState(game.id);
      const current = await store.game(game.id);
      check(current, 'GameCube disc missing');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === (step === 'resume'), 'unexpected GameCube resume status');
        if (step === 'slot') check(await session.loadSlot(), 'GameCube slot restore failed');
        // Run one field per step. A batch of two can stop after one on a slow worker.
        const poll = { pads: [0, 0, 0, 0], fast: false, pressed: 0, held: 0, connected: 0 };
        const now = performance.now();
        session.frame(now, poll);
        session.frame(now + 17, poll);
        if (step === 'boot') check(await session.saveSlot(), 'GameCube slot save failed');
        check(await session.leave() && !said.failed.length, 'GameCube exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'GameCube resume picture missing');
      const shot = await createImageBitmap(saved.shot);
      const context = new OffscreenCanvas(2, 1).getContext('2d')!;
      context.drawImage(shot, 0, 0);
      const pair = context.getImageData(0, 0, 2, 1).data;
      const { width, height } = shot;
      shot.close();
      check(width === 16 && height === 1 && pair.every((channel, i) => channel === (i < 3 ? 0 : 255)),
        `wrong GameCube frame after ${step}: ${width}x${height}, first two RGBA pixels [${pair}]`);
      const card = await store.sram(game.id);
      check(card?.length === 2 * 1024 * 1024 && card[0x6007] === 251, 'missing 251-block GameCube card');
      check(card[0xa000] === (step === 'boot' ? 0x5a : 0x42), 'wrong GameCube card contents after ' + step);
      if (step === 'boot') {
        // A save made after both snapshots must survive both restores.
        card[0xa000] = 0x42;
        await store.putSram(game.id, card);
      }
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

async function discImports(): Promise<void> {
  const block = 2048;
  const bytes = new Uint8Array(33 * block);
  const put = (at: number, s: string) => bytes.set(new TextEncoder().encode(s), at);
  const view = new DataView(bytes.buffer);
  const iso = () => new File([bytes], 'Disc.iso');
  const pvd = block * 16;
  put(pvd, '\x01CD001\x01 PLAYSTATION');
  view.setUint32(pvd + 158, 19, true);
  view.setUint32(pvd + 166, 2 * block, true);
  // A directory can have padding to the end of one sector before the next record.
  const entry = 20 * block;
  bytes[entry] = 46;
  bytes[entry + 32] = 12;
  put(entry + 33, 'SYSTEM.CNF;1');
  view.setUint32(entry + 2, 21, true);
  view.setUint32(entry + 10, 64, true);
  put(21 * block, 'BOOT = cdrom:\\SLUS_000.00;1');
  check(await probeDisc(iso()) === null && detect('Disc.iso', bytes) === 'ps1', 'PS1 ISO mistaken for DVD');
  put(21 * block, 'BOOT2 = cdrom0:\\SLUS_000.00;1');
  const { game } = await store.add(iso());
  check(game.system === 'ps2' && game.size === bytes.length, 'PS2 disc not identified by BOOT2');
  check(!(await store.add(iso())).added, 'reimported PS2 disc has a different id');
  await store.remove(game.id);
  bytes.fill(0);
  put(32 * block, 'MICROSOFT*XBOX*MEDIA');
  check(await probeDisc(iso()) === null, 'half an Xbox volume header was accepted');
  put(bytes.length - 20, 'MICROSOFT*XBOX*MEDIA');
  const disc = await store.add(iso());
  check(disc.game.system === 'xbox' && await store.storedImage(disc.game.id) instanceof Blob, 'Xbox disc import');
  await store.remove(disc.game.id);
}

// One ELF32 PT_LOAD segment with a two-instruction MIPS polling loop.
async function ps2(): Promise<void> {
  const elf = new Uint8Array(0x108);
  const bytes = new DataView(elf.buffer);
  elf.set([0x7f, 0x45, 0x4c, 0x46, 1, 1, 1]);
  const half = (at: number, x: number) => bytes.setUint16(at, x, true);
  const word = (at: number, x: number) => bytes.setUint32(at, x, true);
  half(16, 2);
  half(18, 8);
  word(20, 1);
  word(24, 0x1000);
  word(28, 52);
  half(40, 52);
  half(42, 32);
  half(44, 1);
  [1, 0x100, 0x1000, 0x1000, 8, 8, 5, 4].forEach((value, i) => word(52 + 4 * i, value));
  word(0x100, 0x1000ffff); // BEQ zero, zero, -1. The delay slot is a NOP.

  const { game } = await store.add(new File([elf], 'ps2.elf'));
  check(game.system === 'ps2', 'wrong console for PS2 ELF');
  const speaker = await Speaker.start();
  try {
    for (const step of ['boot', 'resume', 'slot'] as const) {
      if (step === 'slot') await store.dropResumeState(game.id);
      const current = await store.game(game.id);
      check(current, 'PS2 ELF missing');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === (step === 'resume'), 'unexpected PS2 resume status');
        if (step === 'slot') check(await session.loadSlot(), 'PS2 slot restore failed');
        const poll = { pads: [0, 0, 0, 0], fast: false, pressed: 0, held: 0, connected: 0 };
        const now = performance.now();
        session.frame(now, poll);
        session.frame(now + 17, poll);
        if (step === 'boot') check(await session.saveSlot(), 'PS2 slot save failed');
        check(await session.leave() && !said.failed.length, 'PS2 exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'PS2 resume picture missing');
      const card = await store.sram(game.id);
      check(card?.length === 16384 * 528, 'missing PS2 card with spare bytes');
      check(new TextDecoder().decode(card.subarray(0, 28)) === 'Sony PS2 Memory Card Format ',
        'wrong PS2 card contents after ' + step);
      if (step !== 'slot') {
        // Both saves must restore the card over an edit made after the snapshot.
        card[0] = 0;
        await store.putSram(game.id, card);
      }
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// An ISO with a tiny Allegrex program. It increases the first LCD pixel's red
// channel once per vblank so a cold boot cannot pass either restore check.
async function psp(): Promise<void> {
  const block = 2048;
  const iso = new Uint8Array(32 * block);
  const bytes = new DataView(iso.buffer);
  const text = (at: number, s: string) => iso.set(new TextEncoder().encode(s), at);
  const both16 = (at: number, n: number) => {
    bytes.setUint16(at, n, true);
    bytes.setUint16(at + 2, n);
  };
  const both32 = (at: number, n: number) => {
    bytes.setUint32(at, n, true);
    bytes.setUint32(at + 4, n);
  };
  const record = (at: number, name: string, sector: number, dir = true) => {
    iso[at] = (34 + name.length) & ~1;
    both32(at + 2, sector);
    both32(at + 10, dir ? block : 0x300);
    iso[at + 25] = dir ? 2 : 0;
    both16(at + 28, 1);
    iso[at + 32] = name.length;
    text(at + 33, name);
  };
  const pvd = 16 * block;
  iso[pvd] = iso[pvd + 6] = iso[pvd + 881] = 1;
  text(pvd + 1, 'CD001');
  text(pvd + 8, 'PSP GAME');
  both32(pvd + 80, 32);
  both16(pvd + 120, 1);
  both16(pvd + 124, 1);
  both16(pvd + 128, block);
  record(pvd + 156, '\0', 20);
  iso[pvd + block] = 255;
  text(pvd + block + 1, 'CD001\x01');
  record(20 * block, 'PSP_GAME', 21);
  record(21 * block, 'SYSDIR', 22);
  record(22 * block, 'EBOOT.BIN;1', 23, false);

  // The stripped ELF layout from cores/psp/tests/elf.rs, with the module
  // header at file offset 0x140 and sceDisplay's two import stubs at 0x1e0.
  const exe = 23 * block;
  const entry = 0x08804000;
  const put = (at: number, words: number[]) =>
    words.forEach((v, i) => bytes.setUint32(exe + at + 4 * i, v, true));
  text(exe, '\x7fELF\x01\x01\x01');
  put(16, [0x00080002, 1, entry, 52]);
  put(40, [0x00200034, 1]);
  put(52, [1, 0x100, entry, 0x140, 0x200, 0x200, 5, 0x100]);
  text(exe + 0x144, 'Sol');
  put(0x160, [entry + 0x100, 0, 0, entry + 0x80, entry + 0x94]);
  put(0x180, [entry + 0xa0, 0, 0x00020005, entry + 0xc0, entry + 0xe0]);
  text(exe + 0x1a0, 'sceDisplay');
  put(0x1c0, [0x289d82fe, 0x984c27e7]); // SetFrameBuf, WaitVblankStart
  put(0x1e0, [0x03e00008, 0, 0x03e00008, 0]);
  const call = (offset: number) => 0x0c000000 | ((entry + offset) >>> 2);
  put(0x100, [
    0x3c100400, 0x02002021, 0x24050200, 0x24060003, 0x24070000, // LCD at 0x04000000, stride 512, RGBA
    call(0xe0), 0, 0x24110000,
    0x26310020, 0xae110000, call(0xe8), 0, 0x1000fffb, 0,       // add 32, store, wait, repeat
  ]);

  const { game } = await store.add(new File([iso], 'test-psp.iso'));
  check(game.system === 'psp', 'wrong console for PSP ISO');
  const speaker = await Speaker.start();
  let first = 0;
  let second = 0;
  try {
    for (const step of ['boot', 'resume', 'slot'] as const) {
      if (step === 'slot') await store.dropResumeState(game.id);
      const current = await store.game(game.id);
      check(current, 'PSP disc missing');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === (step === 'resume'), 'unexpected PSP resume status');
        if (step === 'slot') check(await session.loadSlot(), 'PSP slot restore failed');
        const poll = { pads: [0, 0, 0, 0], fast: false, pressed: 0, held: 0, connected: 0 };
        const now = performance.now();
        session.frame(now, poll);
        session.frame(now + 17, poll);
        if (step === 'boot') check(await session.saveSlot(), 'PSP slot save failed');
        check(await session.leave() && !said.failed.length, 'PSP exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      if (step === 'boot') {
        const stick = await store.sram(game.id);
        check(stick && stick.length > 16, 'missing PSP Memory Stick backup');
        await rejected(store.replaceSram(game.id, stick.slice(1)));
        check((await store.game(game.id))?.resume, 'invalid PSP stick cleared Quick Resume');
      }
      check(saved?.resume && saved.shot, 'PSP resume picture missing');
      const shot = await createImageBitmap(saved.shot);
      const context = new OffscreenCanvas(1, 1).getContext('2d')!;
      context.drawImage(shot, 0, 0);
      const red = context.getImageData(0, 0, 1, 1).data[0]!;
      const { width, height } = shot;
      shot.close();
      if (step === 'boot') first = red;
      if (step === 'resume') second = red;
      check(width === 480 && height === 272 && first > 0 &&
        (step === 'boot' || (red === second && second > first)),
        `wrong PSP frame after ${step}: ${width}x${height}, red ${red}, boot ${first}, resume ${second}`);
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// A freestanding XBE like cores/xbox/tests/common/mod.rs. Paint the first pixel
// red, stall for one field, then paint it green. Rebooting would show red again.
async function xbox(): Promise<void> {
  const xbe = new Uint8Array(0x1100);
  const bytes = new DataView(xbe.buffer);
  const put = (at: number, words: number[]) => words.forEach((v, i) => bytes.setUint32(at + 4 * i, v, true));
  xbe.set(new TextEncoder().encode('XBEH'));
  put(0x104, [0x10000, 0x1000, 0x2000, 0x178]);
  put(0x11c, [1, 0x10200, 0, 0x11000 ^ 0xa8fc57ab]);
  put(0x130, [0x10000]);
  put(0x158, [0x11080 ^ 0x5b6d40b6]);
  put(0x200, [7, 0x11000, 4096, 0x1000, 0x100, 0x10300, 0, 0x10400, 0x10400]);
  xbe.set(new TextEncoder().encode('.text'), 0x300);
  put(0x1080, [0x800000a5, 0x80000003, 0x80000097, 0]);
  xbe.set([
    // MmAllocateContiguousMemory(720 * 480 * 2), EDI = guest pointer, EAX = physical base.
    0x68, 0, 0x8c, 0x0a, 0, 0xff, 0x15, 0x80, 0x10, 1, 0, 0x89, 0xc7, 0x25, 0xff, 0xff, 0xff, 3,
    // AvSetDisplayMode(0xfd000000, 0, 0x0802021a, RGB565, 1440, base).
    0x50, 0x68, 0xa0, 5, 0, 0, 0x6a, 0x11, 0x68, 0x1a, 2, 2, 8, 0x6a, 0,
    0x68, 0, 0, 0, 0xfd, 0xff, 0x15, 0x84, 0x10, 1, 0,
    // Red, KeStallExecutionProcessor(17000), green, then stall in a loop.
    0xc7, 7, 0, 0xf8, 0, 0, 0x68, 0x68, 0x42, 0, 0, 0xff, 0x15, 0x88, 0x10, 1, 0,
    0xc7, 7, 0xe0, 7, 0, 0, 0x68, 0x68, 0x42, 0, 0, 0xff, 0x15, 0x88, 0x10, 1, 0, 0xeb, 0xf3,
  ], 0x1000);
  const { game } = await store.add(new File([xbe], 'test.XBE'));
  check(game.system === 'xbox', 'wrong console for Xbox executable');
  const speaker = await Speaker.start();
  try {
    for (const step of ['boot', 'resume', 'slot'] as const) {
      if (step === 'slot') await store.dropResumeState(game.id);
      const current = await store.game(game.id);
      check(current, 'Xbox executable missing');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === (step === 'resume'), 'unexpected Xbox resume status');
        if (step === 'slot') check(await session.loadSlot(), 'Xbox slot restore failed');
        const poll = { pads: [0, 0, 0, 0], fast: false, pressed: 0, held: 0, connected: 0 };
        const now = performance.now();
        session.frame(now, poll);
        session.frame(now + 17, poll);
        if (step === 'boot') check(await session.saveSlot(), 'Xbox slot save failed');
        check(await session.leave() && !said.failed.length, 'Xbox exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'Xbox resume picture missing');
      const shot = await createImageBitmap(saved.shot);
      const context = new OffscreenCanvas(1, 1).getContext('2d')!;
      context.drawImage(shot, 0, 0);
      const pixel = context.getImageData(0, 0, 1, 1).data;
      const { width, height } = shot;
      shot.close();
      const expected = step === 'boot' ? [255, 0, 0, 255] : [0, 255, 0, 255];
      check(width === 720 && height === 480 && pixel.every((channel, i) => channel === expected[i]),
        `wrong Xbox frame after ${step}: ${width}x${height}, pixel [${pixel}]`);
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}


// A minimal ISO 9660 volume like cores/dreamcast/tests/disc.rs, with an SH-4 idle loop.
async function dreamcast(): Promise<void> {
  const iso = new Uint8Array(32 * 2048);
  const bytes = new DataView(iso.buffer);
  const text = new TextEncoder();
  iso.set(text.encode('SEGA SEGAKATANA '));
  iso.set(text.encode('JUE'), 0x30);
  iso.set(text.encode('1ST_READ.BIN'), 0x60);
  const pvd = 16 * 2048;
  iso[pvd] = 1;
  iso.set(text.encode('CD001'), pvd + 1);
  const root = pvd + 156;
  iso[root] = 34;
  bytes.setUint32(root + 2, 20, true);
  bytes.setUint32(root + 10, 2048, true);
  iso[root + 25] = 2;
  const entry = 20 * 2048;
  iso[entry] = 48;
  bytes.setUint32(entry + 2, 21, true);
  bytes.setUint32(entry + 10, 4, true);
  iso[entry + 32] = 14;
  iso.set(text.encode('1ST_READ.BIN;1'), entry + 33);
  iso.set([0xfe, 0xaf, 0x09, 0x00], 21 * 2048); // BRA . / NOP

  const target = new EventTarget();
  const input = new Input(target);
  input.system = 'dc';
  input.keyboard = true;
  for (const code of ['KeyI', 'KeyJ', 'KeyZ', 'Digit1', 'Digit3']) target.dispatchEvent(new KeyboardEvent('keydown', { code }));
  const poll = input.poll();
  check(poll.sticks?.[0] === 0x7f800000 && (poll.analog?.axes[0]! >>> 16) === 0xffff &&
    (poll.pads[0]! & Pad.south) && !poll.fast, 'Dreamcast stick, A or trigger mapping');
  input.keyboard = false;

  check(detect('test.iso', iso.subarray(1)) === null, 'invalid Dreamcast header accepted');
  const { game } = await store.add(new File([iso], 'dreamcast.iso'));
  check(game.system === 'dc', 'wrong console for Dreamcast ISO');
  const speaker = await Speaker.start();
  try {
    for (const step of ['boot', 'resume', 'slot'] as const) {
      if (step === 'slot') await store.dropResumeState(game.id);
      const current = await store.game(game.id);
      check(current, 'Dreamcast disc missing');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === (step === 'resume'), 'unexpected Dreamcast resume status');
        if (step === 'slot') check(await session.loadSlot(), 'Dreamcast slot restore failed');
        const now = performance.now();
        session.frame(now, poll);
        session.frame(now + 35, poll);
        if (step === 'boot') check(await session.saveSlot(), 'Dreamcast slot save failed');
        check(await session.leave() && !said.failed.length, 'Dreamcast exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'Dreamcast resume picture missing');
      const card = await store.sram(game.id);
      check(card?.length === 128 * 1024 && card[255 * 512] === 0x55, 'missing formatted Dreamcast VMU');
      check(card[0] === 0, 'wrong VMU contents after ' + step);
      if (step !== 'slot') {
        // Both snapshots should restore the original VMU over a later change.
        card[0] = 0x42;
        await store.putSram(game.id, card);
      }
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// The Saturn BIOS test disc. Its SH-2 program increments the first byte of backup RAM once per boot.
async function saturn(): Promise<void> {
  const iso = new Uint8Array(32 * 2048);
  const bytes = new DataView(iso.buffer);
  iso.set(new TextEncoder().encode('SEGA SEGASATURN '));
  iso.set(new TextEncoder().encode('JTUBKAEL'), 0x40);
  bytes.setUint32(0xe0, 0x1000);
  bytes.setUint32(0xe4, 0x06004000);
  bytes.setUint32(0xec, 0x06001e00);
  // Load the address into r1, read the byte into r0, increment, store and sleep.
  [0xd102, 0x6010, 0x7001, 0x2100, 0x001b, 0x0009].forEach((word, i) => bytes.setUint16(0xe00 + 2 * i, word));
  bytes.setUint32(0xe0c, 0x00180001);
  const raw = new Uint8Array(32 * 2352);
  for (let i = 0; i < 32; i++) {
    const at = i * 2352;
    raw.fill(0xff, at + 1, at + 11);
    raw[at + 15] = 1;
    raw.set(iso.subarray(i * 2048, (i + 1) * 2048), at + 16);
  }
  check(detect('track.bin', raw) === 'saturn', 'raw Saturn track not recognised');
  const { game } = await store.add(new File([iso], 'saturn.ISO'));
  check(game.system === 'saturn', 'wrong console for Saturn ISO');
  const speaker = await Speaker.start();
  try {
    const backup = new Uint8Array(32768);
    backup[0] = 0x40;
    await store.putSram(game.id, backup);
    for (const step of ['boot', 'resume', 'slot'] as const) {
      const current = await store.game(game.id);
      check(current, 'Saturn disc missing');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === (step !== 'boot'), 'unexpected Saturn resume status');
        if (step === 'boot') {
          await drive(session, 200);
          check(await session.saveSlot(), 'Saturn slot save failed');
          check((await store.sram(game.id))?.[0] === 0x41, 'Saturn backup RAM was not loaded');
          await session.restart();
        }
        if (step === 'slot') check(await session.loadSlot(), 'Saturn slot restore failed');
        await drive(session, 200);
        check(!said.failed.length && await session.leave(), 'Saturn exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'Saturn Quick Resume picture missing');
      const ram = await store.sram(game.id);
      check(ram?.length === 32768 && ram[0] === (step === 'slot' ? 0x41 : 0x42), 'wrong Saturn boot count after ' + step);
      // Make the next boot distinguishable from a successful restore of the whole machine.
      if (step === 'boot') await store.putSram(game.id, backup);
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// The host's single-file ISO fixture. PSX.EXE loops in place.
async function playStation(): Promise<void> {
  const iso = new Uint8Array(20 * 2048);
  const bytes = new DataView(iso.buffer);
  const pvd = 16 * 2048;
  const dir = 17 * 2048;
  const exe = 18 * 2048;
  const text = (offset: number, tag: string) => iso.set(new TextEncoder().encode(tag), offset);
  iso[pvd] = iso[pvd + 6] = 1;
  text(pvd + 1, 'CD001');
  check(detect('other.iso', iso) === null, 'non-PlayStation ISO accepted');
  text(pvd + 8, 'PLAYSTATION');
  bytes.setUint32(pvd + 158, 17, true);
  bytes.setUint32(pvd + 166, 2048, true);
  iso[dir] = 42;
  bytes.setUint32(dir + 2, 18, true);
  bytes.setUint32(dir + 10, 4096, true);
  iso[dir + 32] = 9;
  text(dir + 33, 'PSX.EXE;1');
  text(exe, 'PS-X EXE');
  for (const at of [0x10, 0x18]) bytes.setUint32(exe + at, 0x80010000, true);
  iso[exe + 0x1c] = 8;
  bytes.setUint32(exe + 2048, 0x1000ffff, true);
  const raw = new Uint8Array(20 * 2352);
  raw.set(iso.subarray(pvd, dir), 16 * 2352 + 24);
  check(detect('track.bin', raw) === 'ps1', 'raw data track not recognised');
  raw.set(new TextEncoder().encode('SEGA'), 0x100);
  raw.fill(0, 16 * 2352);
  check(detect('cart.bin', raw) === 'md', 'Mega Drive .bin misidentified');
  const { game } = await store.add(new File([iso], 'disc.ISO'));
  check(game.system === 'ps1', 'wrong console for ISO');
  const speaker = await Speaker.start();
  try {
    for (const resume of [false, true]) {
      const current = await store.game(game.id);
      check(current, 'disc missing from library');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === resume, 'unexpected PS1 resume status');
        await drive(session, 200);
        if (!resume) {
          check(await session.saveSlot(), 'PS1 slot save failed');
          await session.restart();
          check(await session.loadSlot(), 'PS1 slot restore failed');
          await drive(session, 150);
        }
        check(!said.failed.length && await session.leave(), 'PS1 session failed');
      } finally {
        session.stop();
        done();
      }
      const card = await store.sram(game.id);
      check(card?.length === 131072 && card[0] === 77 && card[1] === 67, 'formatted PS1 memory card missing');
      check((await store.game(game.id))?.shot, 'PS1 screenshot missing');
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// A cartridge with its own tiny boot program. Set up 320x240 RGBA32 and
// leave a red pixel in RDRAM. The header selects a 32 KiB SRAM board.
async function nintendo64(): Promise<void> {
  const rom = new Uint8Array(4096);
  const words = new DataView(rom.buffer);
  for (const [magic, ext] of [[0x40123780, 'n64'], [0x37804012, 'v64'], [0x80371240, 'Z64']] as const) {
    words.setUint32(0, magic);
    check(detect('test.' + ext, rom) === 'n64', 'Nintendo 64 byte order rejected');
  }
  check(detect('wrong.n64', new Uint8Array(4096)) === null, 'invalid N64 header accepted');
  rom.set([0x45, 0x44, 0x45, 0x30], 0x3c);
  [
    0x3c08a440,                       // t0 = VI base
    0x24090003, 0xad090000,           // 32-bit pixels
    0x24090140, 0xad090008, 0xad090024, // stride and H_VIDEO
    0x240901e0, 0xad090028,           // V_VIDEO in half lines
    0x24090400, 0xad090030, 0xad090034, // X_SCALE and Y_SCALE
    0x3c08a000, 0x3c09ff00, 0xad090000, // red at the origin
    0x1000ffff, 0,                    // wait
  ].forEach((word, i) => words.setUint32(0x40 + i * 4, word));

  const target = new EventTarget();
  const input = new Input(target);
  input.system = 'n64';
  input.keyboard = true;
  for (const code of ['KeyI', 'KeyJ', 'Digit3']) target.dispatchEvent(new KeyboardEvent('keydown', { code }));
  const poll = input.poll();
  check(poll.sticks?.[0] === 0x50b00000 && poll.pads[0] === Pad.r2 && !poll.fast, 'N64 stick or C-right mapping');
  input.keyboard = false;

  const { game } = await store.add(new File([rom], 'diagnostic.z64'));
  check(game.system === 'n64', 'N64 import failed');
  const speaker = await Speaker.start();
  try {
    for (const resume of [false, true]) {
      const current = await store.game(game.id);
      check(current, 'N64 game missing');
      const { session, said, done } = await openSession(current, speaker);
      try {
        check(session.resumed === resume, 'unexpected N64 resume status');
        await drive(session, 250);
        if (!resume) check(await session.saveSlot() && await session.loadSlot(), 'N64 slot failed');
        await drive(session, 150);
        check(!said.failed.length && await session.leave(), 'N64 exit failed');
      } finally {
        session.stop();
        done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, 'N64 did not keep a frame');
      const shot = await createImageBitmap(saved.shot);
      const context = new OffscreenCanvas(1, 1).getContext('2d')!;
      context.drawImage(shot, 0, 0);
      check(shot.width === 320 && shot.height === 240 && context.getImageData(0, 0, 1, 1).data[0] === 255,
        'N64 video did not survive the save');
      shot.close();
      check((await store.sram(game.id))?.length === 32768, 'N64 SRAM missing');
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// The host's two-colour DS cartridge. ARM9 sets red and blue backdrops, then both CPUs halt.
async function dsCartridge(): Promise<void> {
  const rom = new Uint8Array(0x408);
  rom.set(new TextEncoder().encode('SOL NDS TESTAMCE'));
  const data = new DataView(rom.buffer);
  const write = (at: number, words: number[]) => words.forEach((v, i) => data.setUint32(at + i * 4, v, true));
  const arm9 = [0xe3a00301, 0xe3a01801, 0xe5801000, 0xe2800a01, 0xe5801000, 0xe3a00405,
    0xe3a0101f, 0xe5801000, 0xe3a01b1f, 0xe5801400, 0xef060000, 0xeafffffe];
  write(0x20, [0x200, 0x02000000, 0x02000000, arm9.length * 4]);
  write(0x30, [0x400, 0x03800000, 0x03800000, 8]);
  write(0x200, arm9);
  write(0x400, [0xef060000, 0xeafffffe]);
  check(detect('pair.NDS', rom) === 'nds', 'DS extension not recognised');
  check(touchPoint(400, 100, 800, 384) === null, 'the top screen took a touch');
  check(touchPoint(128, 200, 800, 384) === null, 'a black bar took a touch');
  check(touchPoint(128, 480, 256, 768)?.join() === '128,96', 'letterboxed touch missed its target');
  const { game } = await store.add(new File([rom], 'pair.srl'));
  check(game.system === 'nds', 'SRL selected the wrong console');
  check(game.name === 'Mario Kart DS' && game.metadata?.year === 2005, 'DS card serial was not recognised');
  const speaker = await Speaker.start();
  try {
    const { session, canvas, said, done } = await openSession(game, speaker);
    try {
      await drive(session, 150);
      session.pause();
      check(await bounded(session.saveSlot()), 'DS slot save failed');
      check(await bounded(session.loadSlot()), 'DS slot restore failed');
      session.resume();
      // A quick tap between frames. Synthetic events have no real pointer to capture.
      canvas.style.cssText = 'width: 800px; height: 384px';
      canvas.setPointerCapture = () => {};
      const box = canvas.getBoundingClientRect();
      for (const type of ['pointerdown', 'pointerup']) {
        canvas.dispatchEvent(new PointerEvent(type, { pointerId: 7, clientX: box.left + 336, clientY: box.top + 240 }));
      }
      await drive(session, 150);
      await drive(session, 150, Pad.r2); // Show the pad cursor at the last tap.
      check(!said.failed.length && await session.leave(), 'DS failed to run or save');
    } finally {
      session.stop();
      done();
    }
    const saved = await store.game(game.id);
    check(saved?.resume && saved.shot, 'DS Quick Resume picture missing');
    const shot = await createImageBitmap(saved.shot);
    check(shot.width === 256 && shot.height === 384, 'DS screens not stacked');
    const context = new OffscreenCanvas(256, 384).getContext('2d')!;
    context.drawImage(shot, 0, 0);
    shot.close();
    const pixel = (x: number, y: number) => context.getImageData(x, y, 1, 1).data.join();
    check(pixel(128, 96) === '255,0,0,255', 'DS top screen was not red');
    check(pixel(128, 288) === '0,0,255,255', 'DS bottom screen was not blue');
    check(pixel(64, 240) === '255,255,255,255', 'DS cursor did not follow the tap');
    const next = await openSession(saved, speaker);
    try {
      check(next.session.resumed, 'DS did not resume');
      check(await next.session.leave(), 'the resumed DS could not save');
    } finally {
      next.session.stop();
      next.done();
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

// Synthetic cartridge and base images, including a real slot B read.
async function nintendoAdapters(): Promise<void> {
  const handheld = new Uint8Array(0x8000);
  handheld[0x100] = 0x76;
  handheld[0x146] = 3;
  handheld[0x14b] = 0x33;
  const cart = new Uint8Array(0x8000);
  cart.set([0xa9, 0x5a, 0x8f, 0, 0, 0x70, 0xdb]);
  cart.set([0x20, 2, 5, 3], 0x7fd5);
  cart[0x7ffd] = 0x80;
  const bios = new Uint8Array(0x40000);
  const a = new Uint8Array(0x80000);
  const b = new Uint8Array(0x80000);
  for (const image of [bios, a, b]) image.set(new TextEncoder().encode('BANDAI SFC-ADX'));
  bios.set(new TextEncoder().encode('SFC-ADX BACKUP'), 16);
  bios.set([0x5c, 0x80, 0x80, 0x20], 0x40);
  bios.set([0x40, 0x80], 0x7ffc);
  a.set([4, 1], 0x36);
  b.set([4, 4], 0x36);
  b[16] = 0x37;
  a.set([0xaf, 0x10, 0, 0x40, 0x8f, 0, 0x80, 0x60, 0xdb], 0x80);
  const sgb = new Uint8Array(0x8000);
  sgb.set([0x20, 0xe3], 0x7fd5);
  sgb[0x7ffd] = 0x80;
  sgb[0] = 0xdb;
  const bsx = new Uint8Array(0x100000);
  bsx[0] = 0xdb;
  bsx.set([0x30, 0xe5], 0x7fd5);
  bsx[0x7ffd] = 0x80;
  const pack = new Uint8Array(0x100000).fill(0xff);
  pack.set(new TextEncoder().encode('LOCAL TEST      '), 0xffc0);
  pack.set([0x31, 0x90, 0x33], 0xffd8);
  const gb = await store.add(new File([handheld], 'demo.gb'));
  const speaker = await Speaker.start();
  try {
    for (const [file, extra, expected] of [
      [new File([cart], 'demo.SFC'), [], 0x5a],
      [new File([handheld], 'demo.sgb'), [], null],
      [new File([handheld], 'demo.sgb'), [new File([sgb], 'sgb.rom')], null],
      [new File([a], 'duo.st'), [new File([bios], 'sufami.rom'), new File([b], 'duo.slot-b')], 0x37],
      [new File([pack], 'demo.bs'), [new File([bsx], 'bsx.rom')], null],
    ] as const) {
      const { game } = await store.add(file, extra);
      check(game.id !== gb.game.id, 'an SGB snapshot would overwrite GB');
      check(game.system === (file.name.endsWith('.sgb') ? 'sgb' : 'snes'), 'wrong adapter');
      const first = await openSession(game, speaker);
      try {
        await drive(first.session, 240);
        check(!first.said.failed.length && await first.session.leave(), file.name + ' failed to run');
      } finally {
        first.done();
      }
      const saved = await store.game(game.id);
      check(saved?.resume && saved.shot, file.name + ' did not save');
      const image = await createImageBitmap(saved.shot);
      check(image.width === 256 && image.height === 224, file.name + ' TV size');
      image.close();
      if (expected !== null) check((await store.sram(game.id))?.[0] === expected, file.name + ' SRAM');
      if (game.system === 'sgb') {
        const state = await store.resumeState(game.id);
        const magic = extra.length ? 'SOLSNES' : 'SOLSGB';
        check(state && new TextDecoder().decode(state.slice(0, magic.length)) === magic, 'wrong SGB mode');
      }
      if (file.name === 'demo.bs') {
        const battery = await store.sram(game.id);
        check(battery?.length === 0x8000 + pack.length && battery[0x8000 + 0xffc0] === 0x4c, 'missing BS-X pack');
      }
      const second = await openSession(saved, speaker);
      try {
        check(second.session.resumed, file.name + ' did not resume');
        check(await second.session.leave(), file.name + ' failed to exit');
      } finally {
        second.done();
      }
      await store.remove(game.id);
      check(!await store.media(game.id), 'firmware left behind');
    }
  } finally {
    speaker.close();
    await store.remove(gb.game.id);
  }
}

async function openRetry(): Promise<void> {
  // A separate module instance keeps this deliberately failed open out of the other cases.
  const path = '/src/engine/store.ts?open-retry-test';
  const isolated = (await import(/* @vite-ignore */ path)) as typeof store;
  const create = IDBDatabase.prototype.createObjectStore;
  IDBDatabase.prototype.createObjectStore = function (name: string, options?: IDBObjectStoreParameters) {
    const objectStore = create.call(this, name, options);
    if (name === 'slots') objectStore.transaction.abort();
    return objectStore;
  };
  try {
    await rejected(isolated.games());
  } finally {
    IDBDatabase.prototype.createObjectStore = create;
  }
  check((await bounded(isolated.games())).length === 0, 'a failed database open was cached permanently');
}

/** A HALT and padding with four checksum bytes. No commercial ROM data is needed for catalogue tests. */
function catalogCartridge(tail: number[]): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(0x4000);
  rom[0] = 0x76;
  rom.set(tail, rom.length - 4);
  return rom;
}

async function upgradeCatalog(): Promise<void> {
  const id = '6b0d16a8bbe86b672d82ab760aa039b90683ab9f';
  const rom = catalogCartridge([49, 249, 150, 14]); // Master System Sonic, CRC B519E833.
  await new Promise<void>((resolve, reject) => {
    const request = indexedDB.open('sol', 2);
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const db = request.result;
      const tx = db.transaction(['games', 'roms', 'progress', 'saves', 'resume', 'slots'], 'readwrite');
      tx.oncomplete = () => { db.close(); resolve(); };
      tx.onabort = () => { db.close(); reject(tx.error); };
      tx.objectStore('games').put({
        id, system: 'sms', name: 'From the old library', tags: '', size: rom.length, added: 123,
      });
      tx.objectStore('roms').put(rom, id);
      tx.objectStore('progress').put({ played: 456, shot: null, fav: true, resume: true, slot: true }, `1/${id}`);
      for (const name of ['saves', 'resume', 'slots']) tx.objectStore(name).put(Uint8Array.of(7), `1/${id}`);
    };
  });
  const [game] = await store.games();
  check(game?.id === id && game.name === 'Sonic The Hedgehog' && game.tags === '(USA, Europe, Brazil) (En)', 'existing title was not matched');
  check(game.metadata?.year === 1991 && game.metadata.studio === 'Ancient' && game.metadata.players === 1, 'legacy metadata mismatch');
  check(game.added === 123 && game.played === 456 && game.fav && game.resume && game.slot, 'upgrade changed profile progress');
  for (const read of [store.sram, store.resumeState, store.slot]) check((await read(id))?.[0] === 7, 'upgrade lost saved data');
  // After the first read, neither a game lookup nor a library refresh needs the ROM again.
  const get = IDBObjectStore.prototype.get;
  IDBObjectStore.prototype.get = function (key) {
    if (this.name === 'roms') throw new Error('a cached cartridge was read again');
    return get.call(this, key);
  };
  try {
    check((await store.game(id))?.crc === 'B519E833' && (await store.games())[0]?.name === game.name, 'legacy CRC was not cached');
  } finally {
    IDBObjectStore.prototype.get = get;
  }
  const duplicate = await store.add(new File([rom], 'renamed.sms'));
  check(!duplicate.added && duplicate.game.id === id && duplicate.game.name === game.name, 'renaming duplicated the game');
  await store.remove(id);
}

async function recognizeCartridges(): Promise<void> {
  const rom = catalogCartridge([185, 8, 207, 253]); // Game Gear Sonic Chaos, CRC 663F2ABB.
  const prefixed = new Uint8Array(rom.length + 512);
  prefixed.fill(0x55, 0, 512);
  prefixed.set(rom, 512);
  const plain = await store.add(new File([rom], 'game.gg'));
  const wrapped = await store.add(new File([prefixed], 'backup.gg'));
  for (const { game } of [plain, wrapped]) {
    check(game.name === 'Sonic Chaos' && game.tags === '(USA, Europe, Brazil) (En)', 'wrong title or release tags');
    check(game.metadata?.year === 1993 && game.metadata.studio === 'Aspect' && game.metadata.players === 2, 'wrong cartridge facts');
    check((await store.game(game.id))?.metadata?.title === game.metadata.title, 'facts did not survive a read');
  }
  check(plain.game.id !== wrapped.game.id, 'catalogue lookup replaced the file identity');
  await store.remove(plain.game.id);
  // The same bytes on a different machine must not match the Game Gear catalogue.
  const other = await store.add(new File([rom], 'My_copy (JP).sms'));
  check(other.game.name === 'My copy' && other.game.tags === '(JP)' && !other.game.metadata, 'wrong-console CRC selected a game');
  const unknown = await store.add(new File([Uint8Array.of(0x76)], 'Sonic Chaos.gg'));
  check(unknown.game.name === 'Sonic Chaos' && !unknown.game.metadata, 'a filename alone supplied catalogue facts');
  const sparse = await store.add(new File([catalogCartridge([235, 2, 99, 30])], 'backup.gg'));
  check(sparse.game.name === 'Prince of Persia' && sparse.game.metadata?.studio === 'Domark'
    && sparse.game.metadata.year === undefined, 'a missing catalogue field changed the match');
  for (const { game } of [wrapped, other, unknown, sparse]) await store.remove(game.id);
}

async function abortedWrite(): Promise<void> {
  await store.putSram('retry', new Uint8Array([1]));
  const abort = abortNextPut('saves');
  try {
    await rejected(store.putSram('retry', new Uint8Array([2])));
  } finally {
    abort.restore();
  }
  check((await store.sram('retry'))?.[0] === 1, 'an aborted transaction changed the old save');
  await bounded(store.putSram('retry', new Uint8Array([2])));
  check((await store.sram('retry'))?.[0] === 2, 'the next write could not recover');
}

async function uncommittedWorkerSave(): Promise<void> {
  const worker = new Worker(new URL('../src/engine/worker.ts', import.meta.url), { type: 'module' });
  let next = 0;
  const call = <T>(message: object): Promise<T> => bounded(new Promise((resolve, reject) => {
    const id = ++next;
    const heard = ({ data }: MessageEvent<FromWorker>) => {
      if (data.kind !== 'reply' || data.id !== id) return;
      worker.removeEventListener('message', heard);
      if (data.ok) resolve(data.value as T);
      else reject(new Error(data.error));
    };
    worker.addEventListener('message', heard);
    worker.postMessage({ ...message, id });
  }));
  try {
    await call({ kind: 'open', system: 'nes', rom: cartridge(), sram: new Uint8Array(8192), state: null });
    worker.postMessage({ kind: 'run', frames: 1, pads: [0], speed: 1, budget: 0 } satisfies ToWorker);
    const first = await call<Saved>({ kind: 'save', state: false, shot: false });
    check(first.sram?.[0] === 0x5a, 'the homebrew ROM did not change battery RAM');
    const retry = await call<Saved>({ kind: 'save', state: false, shot: false });
    check(retry.sram?.[0] === 0x5a, 'SRAM disappeared from the retry before a database commit');
    await store.putSram('worker', retry.sram);
    worker.postMessage({ kind: 'sram-kept', sram: retry.sram } satisfies ToWorker);
    const committed = await call<Saved>({ kind: 'save', state: false, shot: false });
    check(committed.sram === null, 'an acknowledged unchanged save was sent again');
  } finally {
    worker.terminate();
  }
}

async function manualRetry(): Promise<void> {
  const { game } = await store.add(new File([cartridge(0x6b)], 'manual.nes'));
  await store.putSram(game.id, new Uint8Array(8192));
  const speaker = await Speaker.start();
  const { session, said, done } = await openSession(game, speaker);
  try {
    // Frames, so that the cartridge writes its RAM.
    await drive(session, 150);
    const abort = abortNextPut('saves');
    try {
      // The game menu keeps the save; that write fails.
      session.pause();
      await bounded(abort.happened);
      await until(() => said.saveFailed > 0, 'the failed automatic save was not reported');
    } finally {
      abort.restore();
    }
    check(await bounded(session.saveSlot()), 'manual save did not recover after the database failure');
    check((await store.sram(game.id))?.[0] === 0x6b, 'manual save consumed but did not persist changed SRAM');
    check((await store.slot(game.id))?.length, 'manual save left no machine state');
    check((await store.game(game.id))?.slot, 'manual state and library flags disagreed');
    check(await bounded(session.leave()), 'leaving after a recovered save failed');
  } finally {
    speaker.close();
    done();
  }
}

async function failedExit(): Promise<void> {
  const { game } = await store.add(new File([cartridge()], 'persistence.nes'));
  await store.putSram(game.id, new Uint8Array(8192));
  const speaker = await Speaker.start();
  const { session, said, done } = await openSession(game, speaker);
  try {
    await drive(session, 150);
    const abort = abortNextPut('resume');
    try {
      check(!(await bounded(session.leave())), 'leaving reported success although its save failed');
      await bounded(abort.happened);
    } finally {
      abort.restore();
    }
    check(said.saveFailed > 0, 'a failed save left no notice');
    check((await store.sram(game.id))?.[0] === 0, 'the aborted checkpoint partially committed SRAM');
    check(!(await store.game(game.id))?.resume, 'the aborted checkpoint changed the library flag');
    check((await store.resumeState(game.id)) === undefined, 'the aborted checkpoint left a machine state');
    check(await bounded(session.leave()), 'leaving could not be retried');
    check((await store.sram(game.id))?.[0] === 0x5a, 'the retry lost changed cartridge data');
    check((await store.game(game.id))?.resume, 'the Quick Resume record was not committed');
  } finally {
    speaker.close();
    done();
  }
}

async function slotAndRestart(): Promise<void> {
  const { game } = await store.add(new File([cartridge(0x52)], 'slot.nes'));
  const speaker = await Speaker.start();
  const { session, said, done } = await openSession(game, speaker);
  try {
    await drive(session, 150);
    check(!(await session.loadSlot()), 'a state loaded from an empty slot');
    check(await bounded(session.saveSlot()), 'the state was not saved');
    check((await store.slot(game.id))?.length, 'the slot is empty after saving');
    check(await bounded(session.loadSlot()), 'the saved state did not load');
    await drive(session, 100);
    await bounded(session.restart());
    await drive(session, 100);
    check(said.failed.length === 0, `the machine stopped: ${said.failed.join(', ')}`);
    check(await bounded(session.leave()), 'leaving after starting over failed');
    check((await store.sram(game.id))?.[0] === 0x52, 'starting over lost the cartridge save');
  } finally {
    speaker.close();
    done();
  }
}

async function workerStartupError(): Promise<void> {
  const { game } = await store.add(new File([cartridge(0x33)], 'startup.nes'));
  const speaker = await Speaker.start();
  const Original = window.Worker;
  const workers: Worker[] = [];
  window.Worker = new Proxy(Original, {
    construct(target, args) {
      const worker = Reflect.construct(target, [new URL('/missing-worker.js', location.href), args[1]]) as Worker;
      workers.push(worker);
      return worker;
    },
  });
  const canvas = document.body.appendChild(document.createElement('canvas'));
  try {
    const events: SessionEvents = { status() {}, menu() {}, saveFailed() {}, failed() {} };
    await rejected(Session.open(canvas, game, speaker, new Input(new EventTarget()), { shader: 'clean', quickResume: true }, events));
  } finally {
    window.Worker = Original;
    for (const worker of workers) worker.terminate();
    speaker.close();
    canvas.remove();
  }
}

async function profilesKeepSavesApart(): Promise<void> {
  const { game } = await store.add(new File([cartridge(0x31)], 'profiles.nes'));
  const before = store.currentProfile();
  const ania = await store.addProfile('Ania');
  const bartek = await store.addProfile('Bartek');
  try {
    store.useProfile(ania.id);
    await store.putSram(game.id, new Uint8Array([1]));
    await store.saveGame({ ...game, fav: true, played: 5 });
    store.useProfile(bartek.id);
    check((await store.sram(game.id)) === undefined, 'one profile saw another profile\'s save');
    const seen = await store.game(game.id);
    check(seen !== undefined && !seen.fav && seen.played === 0, 'one profile saw another profile\'s favourite');
    await store.putSram(game.id, new Uint8Array([2]));
    await store.removeProfile(ania.id);
    store.useProfile(ania.id);
    check((await store.sram(game.id)) === undefined, 'a removed profile left its save');
    store.useProfile(bartek.id);
    check((await store.sram(game.id))?.[0] === 2, 'removing a profile took another profile\'s save');
    await store.remove(game.id);
    check((await store.sram(game.id)) === undefined, 'removing a game left a profile\'s save');
  } finally {
    store.useProfile(before);
    await store.removeProfile(ania.id).catch(() => {});
    await store.removeProfile(bartek.id).catch(() => {});
  }
}

/** The whole app: a game from Start, a failed sound start reported, a double click starting one game,
 * the game running and leaving back to Start. */
async function singleLaunch(): Promise<void> {
  const root = document.body.appendChild(document.createElement('div'));
  root.id = 'app';
  const Original = window.Worker;
  const startSound = Speaker.start;
  Speaker.start = async () => {
    throw new Error('forced audio startup failure');
  };
  const workers: Worker[] = [];
  window.Worker = new Proxy(Original, {
    construct(target, args) {
      const worker = Reflect.construct(target, args) as Worker;
      workers.push(worker);
      return worker;
    },
  });
  try {
    // A profile and a game, so that the app opens on Start with a card.
    if ((await store.profiles()).length === 0) await store.addProfile('Test');
    await store.add(new File([cartridge(0x44)], 'launch.nes'));
    const path = '/src/main.ts';
    await import(/* @vite-ignore */ path);
    const card = '.card[data-game]';
    await until(() => root.querySelector(card) !== null, 'the library did not load');
    root.querySelector<HTMLButtonElement>(card)!.click();
    await until(() => document.querySelector('.toast')?.textContent?.includes('forced audio startup failure') ?? false,
      'the audio startup failure was not reported');
    Speaker.start = startSound;
    const button = root.querySelector<HTMLButtonElement>(card)!;
    button.click();
    button.click();
    await until(() => workers.length > 0, 'the game did not start');
    await until(() => root.querySelector('.player canvas') !== null, 'the game did not show');
    // Started: the page lets go of what it held back while the game opened.
    // The app's own module instance, as the page loaded it.
    const state = '/src/ui/state/play.svelte.ts';
    const { play } = (await import(/* @vite-ignore */ state)) as typeof import('../src/ui/state/play.svelte.ts');
    await until(() => !play.opening, 'the game did not finish starting', 10_000);
    await wait(500);
    check(workers.length === 1, `double click started ${workers.length} game workers`);
    // The bar's first button leaves the game.
    root.querySelector<HTMLButtonElement>('.player .bar button')!.click();
    // Leaving keeps the game first, its last frame as a PNG too: slow on a busy machine.
    await until(() => root.querySelector('.player') === null && root.querySelector('.home') !== null, 'the launched game did not exit', 10_000);
  } finally {
    window.Worker = Original;
    Speaker.start = startSound;
    for (const worker of workers) worker.terminate();
  }
}

export async function run(): Promise<{ ok: boolean; cases: { name: string; result: string }[] }> {
  const cases: { name: string; result: string }[] = [];
  for (const [name, test] of [
    ['database open can be retried', openRetry],
    ['v2 Sega cartridges gain metadata and keep their saves', upgradeCatalog],
    ['Sega cartridge metadata follows content and console', recognizeCartridges],
    ['transaction abort rejects and allows retry', abortedWrite],
    ['game import is atomic and can be retried', atomicAdd],
    ['Master System and Game Gear import, play and resume', segaCartridges],
    ['GameCube ISO, GCM, 251-block card, slot and Quick Resume', gameCube],
    ['distinguish PS1, PS2 and Xbox discs by content', discImports],
    ['PS2 ELF and memory card, slot and Quick Resume', ps2],
    ['PSP ISO and LCD, slot and Quick Resume', psp],
    ['Xbox XBE and video, slot and Quick Resume', xbox],
    ['Dreamcast ISO, controls, 128 KiB VMU, slot and Quick Resume', dreamcast],
    ['Saturn ISO, BIN, backup RAM, slot and Quick Resume', saturn],
    ['PlayStation disc, memory card, restart, slot and Quick Resume', playStation],
    ['Nintendo 64 input, byte orders, video, SRAM, slot and Quick Resume', nintendo64],
    ['PC Engine HuCard, Run, SRAM, slot and Quick Resume', pcEngine],
    ['Nintendo DS import, two screens, touch, slot and resume', dsCartridge],
    ['SNES, Super Game Boy, Sufami Turbo and Satellaview import and resume', nintendoAdapters],
    ['Game Boy SRAM and Quick Resume', () => cartridgeResume('gb')],
    ['Game Boy Color SRAM and Quick Resume', () => cartridgeResume('gbc')],
    ['Game Boy Advance SRAM and Quick Resume', () => cartridgeResume('gba')],
    ['Mega Drive SRAM and Quick Resume', () => cartridgeResume('md')],
    ['PICO-8 cartdata and Quick Resume', () => cartridgeResume('pico8')],
    ['worker retains uncommitted SRAM', uncommittedWorkerSave],
    ['manual save retries failed cartridge persistence', manualRetry],
    ['failed exit retains the game and saves on retry', failedExit],
    ['save, load and start over', slotAndRestart],
    ['worker startup failures reject pending calls', workerStartupError],
    ['profiles keep their saves apart', profilesKeepSavesApart],
    ['double click launches one game', singleLaunch],
  ] as const) {
    try {
      await test();
      cases.push({ name, result: 'passed' });
    } catch (error) {
      cases.push({ name, result: String(error) });
    }
  }
  return { ok: cases.every((test) => test.result === 'passed'), cases };
}
