// The cases tools/browser-test.ts runs in a real browser: real IndexedDB transactions, the page's own
// worker and module, and a tiny homebrew NES cartridge made here, which writes its battery RAM.

import * as images from './resume-images.ts';
import { segacd } from './segacd.ts';
import { mars } from './mars.ts';
import { pcecd } from './pcecd.ts';
import { neogeo } from './neogeo.ts';
import { a7800 } from './a7800.ts';
import { lynx } from './lynx.ts';
import { ws } from './ws.ts';
import { vb } from './vb.ts';
import { n3ds } from './n3ds.ts';
import { wii } from './wii.ts';
import { huCard } from './hucard.ts';
import { checkMbc3Clock } from './rtc.ts';
import { catalogEntry } from '../src/engine/gamedb.ts';
import { Pad } from '../src/engine/core.ts';
import { touchPoint } from '../src/engine/stylus.ts';
import { Input } from '../src/engine/input.ts';
import type { FromWorker, Saved, ToWorker } from '../src/engine/protocol.ts';
import { Session, type SessionEvents } from '../src/engine/session.ts';
import { Speaker } from '../src/engine/sound.ts';
import * as store from '../src/engine/store.ts';
import { detect, probeDisc, type SystemId } from '../src/engine/systems.ts';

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
  const rom = images.cartridge(0x21);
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
    const rom = images.segaCartridge(code);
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

async function cartridgeResume(system: images.CounterSystem): Promise<void> {
  const { rom, size, ext } = images.counterCartridge(system);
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

// Boot a small console-specific diagnostic. No SRAM is needed for either
// persistent snapshot. Reopen with a fresh worker to exercise IndexedDB.
async function resumeDiagnostic(
  system: SystemId, file: string, rom: Uint8Array<ArrayBuffer>, width: number, height: number,
): Promise<void> {
  check(detect(file, new Uint8Array()) === null, system + ' accepted an empty image');
  if (system === 'segacd' || system === 'pcecd') {
    check(detect('track.iso', rom) === system, system + ' ISO not identified');
    check(detect('bad.iso', rom.subarray(0, rom.length - 1)) === null, 'truncated CD track accepted');
  }
  if (system === 'neogeo' || system === 'a7800' || system === 'lynx' || system === 'ws' || system === 'vb') {
    check(detect(file, rom.subarray(0, rom.length - 1)) === null, system + ' accepted truncated payload');
  }
  if (system === 'n3ds') {
    check(!detect(file, rom.subarray(0, 32)), '3DSX accepted a missing relocation table');
    check(touchPoint(200, 239, 400, 480, system) === null, '3DS upper screen accepted touch');
    check(touchPoint(39, 240, 400, 480, system) === null, '3DS left border accepted touch');
    check(touchPoint(360, 240, 400, 480, system) === null, '3DS right border accepted touch');
    check(touchPoint(40, 240, 400, 480, system)?.join() === '0,0', '3DS lower screen origin');
    check(touchPoint(719, 959, 800, 960, system)?.join() === '319,239', '3DS scaled lower corner');
  }
  if (system === 'wii') {
    const broken = rom.slice();
    new DataView(broken.buffer).setUint32(0xe0, 0x80000001);
    check(detect(file, broken) === null, 'Wii DOL accepted an unaligned entry point');
    const header = new DataView(broken.buffer);
    header.setUint32(0xe0, new DataView(rom.buffer).getUint32(0xe0));
    // Mirror the first text section into a data slot at the same address.
    for (const at of [0, 0x48, 0x90]) header.setUint32(at + 7 * 4, header.getUint32(at));
    check(detect(file, broken) === null, 'Wii DOL accepted overlapping sections');
    check(detect(file, rom.subarray(0, 0x100)) === null, 'Wii DOL accepted missing sections');
  }
  if (system === 'n3ds' || system === 'vb' || system === 'wii') {
    const target = new EventTarget();
    const input = new Input(target);
    input.system = system;
    input.keyboard = true;
    for (const code of ['Digit1', 'Digit3']) target.dispatchEvent(new KeyboardEvent('keydown', { code }));
    const poll = input.poll();
    check(poll.pads[0] === (Pad.l2 | Pad.r2) && !poll.fast, system + ' lost a trigger');
    input.keyboard = false;
  }
  if (system === 'mars') check(detect('game.bin', rom) === 'mars', '32X misidentified as Mega Drive');
  const { game } = await store.add(new File([rom], file));
  check(game.system === system, system + ' imported on the wrong shelf');
  if (system === 'segacd' || system === 'pcecd') {
    check(await store.storedImage(game.id) instanceof Blob, system + ' must store the track as a Blob');
  }
  const speaker = await Speaker.start();
  try {
    const first = await openSession(game, speaker);
    try {
      await drive(first.session, 200);
      check(await first.session.saveSlot(), system + ' could not save a slot');
      if (system === 'n3ds') {
        // Hold the stylus near the bottom right, past both DS limits.
        const { canvas } = first;
        canvas.style.cssText = 'width: 400px; height: 480px';
        canvas.setPointerCapture = () => {};
        const box = canvas.getBoundingClientRect();
        canvas.dispatchEvent(new PointerEvent('pointerdown', {
          pointerId: 7, clientX: box.left + 350, clientY: box.top + 470,
        }));
      }
      await drive(first.session, 200, system === 'pcecd' ? Pad.start : Pad.south);
      check(await first.session.leave() && !first.said.failed.length, system + ' failed on exit');
    } finally {
      first.done();
    }
    const saved = await store.game(game.id);
    check(saved?.resume && saved.shot, system + ' missing Quick Resume or preview');
    const shot = await createImageBitmap(saved.shot);
    check(shot.width === width && shot.height === height, system + ' wrong preview dimensions');
    if (system === 'pcecd' || system === 'segacd') {
      const ram = await store.sram(game.id);
      check(ram?.length === (system === 'pcecd' ? 2048 : 8192) && ram[0] === 1, system + ' backup RAM');
      if (system === 'pcecd') check(ram[1] === 0 && ram[2] === 0x42, 'CD sector read or Run failed');
    }
    const pixel = (x: number, y: number) => {
      const ctx = new OffscreenCanvas(1, 1).getContext('2d')!;
      ctx.drawImage(shot, -x, -y);
      return ctx.getImageData(0, 0, 1, 1).data;
    };
    if (system === 'n3ds') {
      const touch = pixel(40, 240);
      check(touch[0]! > 200 && touch[1]! > 200 && touch[2]! < 32, '3DS touch did not reach lower screen');
      check(pixel(0, 0)[0]! > 200, '3DS B button did not switch the upper screen');
    }
    if (system === 'wii') {
      const rgb = pixel(0, 0);
      check(rgb[0]! > 220 && rgb[1]! > 220 && rgb[2]! > 220, 'Wii pad did not switch XFB colour');
    }
    if (system === 'ws') {
      check(pixel(0, 0)[0]! < 32, 'WonderSwan A did not switch to night');
      check(detect('test.wsc', rom) === 'ws', 'WonderSwan Color extension not identified');
    }
    if (system === 'vb') {
      const rgb = pixel(192, 112);
      check(rgb[0]! > 200 && rgb[1]! < 32, 'Virtual Boy A did not change brightness');
      check(detect('test.vboy', rom) === 'vb', 'Virtual Boy extension not identified');
    }
    if (system === 'neogeo') {
      const rgb = pixel(160, 112);
      const card = await store.sram(game.id);
      check(rgb[1]! > rgb[0]!, 'Neo Geo A did not change colour');
      check(card?.length === 2048 && card[0] === 1, 'Neo Geo memory card did not persist');
    }
    if (system === 'lynx') {
      const rgb = pixel(0, 0);
      check(rgb[0]! > rgb[2]! && pixel(80, 51)[1]! > 200, 'Lynx A button or centre sprite lost');
      check(detect('test.o', rom) === 'lynx', 'BS93 homebrew not identified');
    }
    if (system === 'sg1000' || system === 'mars' || system === 'a7800' || system === 'a2600') {
      const rgb = system === 'mars' ? pixel(160, 90) : pixel(0, Math.floor(height / 2));
      check(rgb[1]! > rgb[0]!, system + ' button did not switch the palette');
    }
    if (system === 'segacd' || system === 'pcecd') {
      const rgb = system === 'segacd' ? pixel(155, 106) : pixel(0, 0);
      check(rgb[0]! > rgb[2]!, system + ' pad did not switch the palette');
    }
    shot.close();
    const next = await openSession(saved, speaker);
    try {
      check(next.session.resumed, system + ' restarted on load');
      await drive(next.session, 150);
      check(await next.session.loadSlot(), system + ' failed to restore a slot');
      await drive(next.session, 100);
      check(await next.session.leave() && !next.said.failed.length, system + ' failed after restore');
      if (system === 'pcecd' || system === 'segacd') {
        check((await store.sram(game.id))?.[0] === 1, system + ' cold booted after loading a slot');
      }
    } finally {
      next.done();
    }
  } finally {
    speaker.close();
    await store.remove(game.id);
  }
}

async function pcEngine(sgx = false): Promise<void> {
  const rom = huCard(sgx);
  check(detect('empty.pce', new Uint8Array()) === null, 'empty HuCard accepted');
  const prefixed = new Uint8Array(512 + rom.length);
  prefixed.set(rom, 512);
  const { game } = await store.add(new File([prefixed], sgx ? 'diagnostic.SGX' : 'diagnostic.PCE'));
  check(game.system === (sgx ? 'sgx' : 'pce'), 'HuCard selected the wrong console');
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
    if (sgx) check(ram[2] === 0x42, 'SuperGrafx RAM pages alias');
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

async function gameCube(): Promise<void> {
  const iso = images.gameCube();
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

async function ps2(): Promise<void> {
  const elf = images.ps2();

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

async function psp(): Promise<void> {
  const iso = images.psp();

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

async function xbox(): Promise<void> {
  const xbe = images.xbox();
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

async function dreamcast(): Promise<void> {
  const iso = images.dreamcast();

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

async function retroMetadata(): Promise<void> {
  const game = catalogEntry('pce', 'FDE08D6D');
  check(game?.title === '1943 Kai (Japan)' && game.studio === 'Capcom' && game.players === 2, 'missing PC Engine metadata');
  const cart = huCard();
  const header = new Uint8Array(512);
  const a = await store.add(new File([cart], 'plain.pce'));
  const b = await store.add(new File([header, cart], 'backup.pce'));
  try {
    check(a.game.crc && a.game.crc === b.game.crc && a.game.id !== b.game.id, 'HuCard prefix changed lookup or identity');
  } finally {
    await store.remove(a.game.id);
    await store.remove(b.game.id);
  }

  const iso = images.saturn();
  const text = new TextEncoder();
  iso.set(text.encode('MK-81307  '), 0x20);
  iso.set(text.encode('CD-3/4  '), 0x38);
  iso.set(text.encode('U         '), 0x40);
  const track = new Uint8Array(32 * 2352);
  track.fill(0xff, 1, 11);
  track[15] = 1;
  track.set(iso.subarray(0, 2048), 16);
  track[16 + 0x40] = 69; // E
  for (const [file, region] of [[new File([iso], 'dump.iso'), 'USA'], [new File([track], 'raw.bin'), 'Europe']] as const) {
    const { game } = await store.add(file);
    try {
      check(game.metadata?.title === `Panzer Dragoon Saga (${region}) (Disc 3)`, 'Saturn IP.BIN lookup failed');
      check((await store.game(game.id))?.metadata?.title === game.metadata.title, 'Saturn metadata lost after import');
    } finally {
      await store.remove(game.id);
    }
  }
}

async function saturn(): Promise<void> {
  const iso = images.saturn();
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

async function playStation(): Promise<void> {
  const iso = images.playStation();
  const pvd = 16 * 2048;
  const dir = 17 * 2048;
  const other = iso.slice();
  other.fill(0, pvd + 8, pvd + 19);
  check(detect('other.iso', other) === null, 'non-PlayStation ISO accepted');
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

async function nintendo64(): Promise<void> {
  const rom = images.n64();
  const words = new DataView(rom.buffer);
  for (const [magic, ext] of [[0x40123780, 'n64'], [0x37804012, 'v64'], [0x80371240, 'Z64']] as const) {
    words.setUint32(0, magic);
    check(detect('test.' + ext, rom) === 'n64', 'Nintendo 64 byte order rejected');
  }
  check(detect('wrong.n64', new Uint8Array(4096)) === null, 'invalid N64 header accepted');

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

async function dsCartridge(): Promise<void> {
  const rom = images.ds();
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
  const { handheld, sgb, bios, a, b, bsx, pack } = images.nintendoAdapters();
  const cart = images.snes();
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
    await call({ kind: 'open', system: 'nes', rom: images.cartridge(), sram: new Uint8Array(8192), state: null });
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
  const { game } = await store.add(new File([images.cartridge(0x6b)], 'manual.nes'));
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
  const { game } = await store.add(new File([images.cartridge()], 'persistence.nes'));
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
  const { game } = await store.add(new File([images.cartridge(0x52)], 'slot.nes'));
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
  const { game } = await store.add(new File([images.cartridge(0x33)], 'startup.nes'));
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
  const { game } = await store.add(new File([images.cartridge(0x31)], 'profiles.nes'));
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
    await store.add(new File([images.cartridge(0x44)], 'launch.nes'));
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
    ['HuCard copier headers and Saturn region and disc metadata', retroMetadata],
    ['MBC3 clock advances once on Quick Resume', checkMbc3Clock],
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
    ['SG-1000 controller, slot and Quick Resume', () => resumeDiagnostic('sg1000', 'backdrop.SG', images.sg1000(), 256, 192)],
    ['Atari 2600 cartridge, slot and Quick Resume', () => resumeDiagnostic('a2600', 'stripes.A26', images.atari2600(), 160, 192)],
    ['SuperGrafx RAM mapping, Run, slot and Quick Resume', () => pcEngine(true)],
    ['PC Engine HuCard, Run, SRAM, slot and Quick Resume', pcEngine],
    ['Nintendo DS import, two screens, touch, slot and resume', dsCartridge],
    ['SNES, Super Game Boy, Sufami Turbo and Satellaview import and resume', nintendoAdapters],
    ['Game Boy SRAM and Quick Resume', () => cartridgeResume('gb')],
    ['Game Boy Color SRAM and Quick Resume', () => cartridgeResume('gbc')],
    ['Game Boy Advance SRAM and Quick Resume', () => cartridgeResume('gba')],
    ['Mega Drive SRAM and Quick Resume', () => cartridgeResume('md')],
    ['Sega CD slot and Quick Resume', () => resumeDiagnostic('segacd', 'test.SCD', segacd(), 320, 224)],
    ['Sega 32X slot and Quick Resume', () => resumeDiagnostic('mars', 'test.32X', mars(), 320, 224)],
    ['PC Engine CD slot and Quick Resume', () => resumeDiagnostic('pcecd', 'test.PCECD', pcecd(), 256, 240)],
    ['Neo Geo slot and Quick Resume', () => resumeDiagnostic('neogeo', 'test.NEO', neogeo(), 320, 224)],
    ['Atari 7800 slot and Quick Resume', () => resumeDiagnostic('a7800', 'test.A78', a7800(), 320, 240)],
    ['Atari Lynx slot and Quick Resume', () => resumeDiagnostic('lynx', 'test.LYX', lynx(), 160, 102)],
    ['WonderSwan slot and Quick Resume', () => resumeDiagnostic('ws', 'test.WS', ws(), 224, 144)],
    ['Virtual Boy slot and Quick Resume', () => resumeDiagnostic('vb', 'test.VB', vb(), 384, 224)],
    ['Nintendo 3DS slot and Quick Resume', () => resumeDiagnostic('n3ds', 'test.3DSX', n3ds(), 400, 480)],
    ['Wii slot and Quick Resume', () => resumeDiagnostic('wii', 'test.DOL', wii(), 320, 240)],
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
