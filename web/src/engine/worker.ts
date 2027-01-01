// The machine's worker: the WebAssembly cores run here, off the page's thread, so that the page stays
// smooth whatever a frame costs. The page tells it when to run frames and with which buttons (the
// Gamepad API is the page's alone); it draws each run's last frame on the page's canvas and sends the
// run's sound straight to the audio worklet.

import wasmUrl from '../../../target/wasm32-unknown-unknown/release/solweb.wasm?url';
import { Machine } from './core.ts';
import type { FromWorker, NetStep, Opened, Request, Saved, SoundChunk, ToWorker } from './protocol.ts';
import { Screen } from './render.ts';

const scope = self as unknown as {
  onmessage: ((event: MessageEvent<ToWorker>) => void) | null;
  postMessage(message: FromWorker, transfer?: Transferable[]): void;
};

/** The module, compiled once; each game gets an instance of its own, with fresh memory. */
const compiled: Promise<WebAssembly.Module> = WebAssembly.compileStreaming(fetch(wasmUrl)).catch(async () =>
  WebAssembly.compile(await (await fetch(wasmUrl)).arrayBuffer()),
);

let screen: Screen | null = null;
let sound: MessagePort | null = null;
let machine: Machine | null = null;
let game: { system: string; rom: Uint8Array | Blob; media?: Record<string, Uint8Array> } | null = null;
/** The cartridge's save last committed by the page, to tell when it changes. */
let keptSram: Uint8Array | null = null;
/** The last snapshot's save, for powering on again after a core's fault or a failed database write. */
let lastSram: Uint8Array | null = null;
/** A run's sound, gathered frame by frame. */
let samples = new Int16Array(16384);

function same(a: Uint8Array | null, b: Uint8Array | null): boolean {
  if (a === null || b === null) return a === b;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

// The synchronous reader is available only in dedicated workers. Cache a window
// for neighbouring reads, keeping the complete disc in IndexedDB.
declare const FileReaderSync: new () => { readAsArrayBuffer(blob: Blob): ArrayBuffer };

function discReader(blob: Blob) {
  const reader = new FileReaderSync();
  let start = 0;
  let cache = new Uint8Array();
  return {
    length: blob.size,
    subarray(from: number, end: number) {
      if (from < start || end > start + cache.length) {
        start = from;
        cache = new Uint8Array(reader.readAsArrayBuffer(blob.slice(start, Math.max(end, start + 512 * 1024))));
      }
      return cache.subarray(from - start, end - start);
    },
  };
}

/** A fresh machine with the game in, its clock set and its save put back. */
async function power(source: NonNullable<typeof game>, sram: Uint8Array | null): Promise<Machine> {
  const next = await Machine.load(await compiled);
  if (source.rom instanceof Blob) {
    if (source.system !== 'gamecube' && source.system !== 'dc') throw new Error('Unexpected disc type');
    if (typeof FileReaderSync === 'function') next.openDisc(source.system, discReader(source.rom));
    else next.openDisc(source.system, new Uint8Array(await source.rom.arrayBuffer()));
  } else {
    next.open(source.system, source.rom, source.media);
  }
  next.setClock();
  if (sram) next.loadSram(sram);
  return next;
}

function draw(m: Machine): void {
  screen?.draw(m.picture(), m.width, m.height, m.pixelAspect);
}

/** Runs the frames asked, draws the last and sends their sound; how many ran. Fast (a budget), it stops
 * before a frame that would not end within the budget, and sends only the last frame's sound: the ring
 * keeps its level and the sound its pitch, what lies between is skipped. */
function run(frames: number, pads: number[], speed: number, budget: number): number {
  const m = machine;
  if (!m) return 0;
  const start = performance.now();
  let length = 0;
  let ran = 0;
  let last = 0;
  while (ran < frames) {
    if (budget > 0 && ran > 0 && performance.now() - start + last > budget) break;
    const frameStart = performance.now();
    // A slow field should not queue several more before a menu or save request.
    if (ran && (game?.system === 'gamecube' || game?.system === 'dc') && performance.now() - start > 16) break;
    m.runFrame(pads);
    last = performance.now() - frameStart;
    ran++;
    const audio = m.audio();
    if (budget > 0) length = 0;
    if (length + audio.length > samples.length) {
      const grown = new Int16Array(Math.max(samples.length * 2, length + audio.length));
      grown.set(samples.subarray(0, length));
      samples = grown;
    }
    samples.set(audio, length);
    length += audio.length;
  }
  draw(m);
  if (sound && length > 0) {
    const chunk: SoundChunk = { samples: samples.slice(0, length), stereo: m.stereo, rate: m.sampleHz * speed };
    sound.postMessage(chunk, [chunk.samples.buffer]);
  }
  return ran;
}

// At most six speculative frames. Audio is released exactly once, after confirmation.
let netFrame = 0;
const predictions = new Map<number, { before: Uint8Array<ArrayBuffer>; audio: Int16Array<ArrayBuffer> }>();

function rewindNet(m: Machine, frame: number): void {
  if (frame === netFrame) return;
  const saved = predictions.get(frame);
  if (!saved) throw new Error('rollback history unavailable');
  m.loadState(saved.before);
  for (const key of predictions.keys()) if (key >= frame) predictions.delete(key);
  netFrame = frame;
}

function runNet(step: NetStep): void {
  const m = machine;
  if (!m) throw new Error('room has no emulator');
  if (step.rewind) rewindNet(m, step.start);
  if (step.start !== netFrame) throw new Error('out of sequence netplay frame');
  const output: Int16Array[] = [];
  for (const [frame, pending] of predictions) {
    if (frame >= step.stable) break;
    output.push(pending.audio);
    predictions.delete(frame);
  }
  for (const pads of step.pads) {
    const before = netFrame >= step.stable ? m.saveState() : null;
    m.runFrame(pads);
    const audio = m.audio().slice();
    if (before) predictions.set(netFrame, { before, audio });
    else output.push(audio);
    netFrame++;
  }
  if (step.pads.length || step.rewind) draw(m);
  if (sound && output.length) {
    const chunk = new Int16Array(output.reduce((sum, audio) => sum + audio.length, 0));
    let offset = 0;
    for (const audio of output) { chunk.set(audio, offset); offset += audio.length; }
    sound.postMessage({ samples: chunk, stereo: m.stereo, rate: m.sampleHz } satisfies SoundChunk, [chunk.buffer]);
  }
}

/** The last frame as a PNG at the console's own size, for the library's card. */
async function shot(m: Machine): Promise<Blob> {
  const canvas = new OffscreenCanvas(m.width, m.height);
  canvas.getContext('2d')!.putImageData(new ImageData(m.picture().slice(), m.width, m.height), 0, 0);
  return canvas.convertToBlob({ type: 'image/png' });
}

async function request(message: Request): Promise<unknown> {
  switch (message.kind) {
    case 'open': {
      machine = null;
      game = { system: message.system, rom: message.rom, media: message.media };
      const m = await power(game, message.sram);
      keptSram = lastSram = message.sram;
      let resumed = false;
      if (message.state) {
        try {
          m.loadState(message.state);
          // The state holds the cartridge's clock as it was: the time now again.
          m.setClock();
          resumed = true;
        } catch (error) {
          console.warn('Quick Resume state did not load:', error);
        }
      }
      machine = m;
      if (resumed) draw(m);
      return { frameHz: m.frameHz, resumed } satisfies Opened;
    }
    case 'snapshot':
      if (!machine) throw new Error('game closed');
      if (message.rewind) rewindNet(machine, message.frame);
      if (netFrame === message.frame) return machine.saveState();
      const state = predictions.get(message.frame);
      if (!state) throw new Error('confirmed snapshot unavailable');
      return state.before;
    case 'save': {
      const m = machine;
      if (!m) return { sram: null, state: null, shot: null } satisfies Saved;
      // A cartridge's clock keeps the time the save was taken beside it.
      m.setClock();
      const sram = m.sram();
      lastSram = sram;
      return {
        sram: sram !== null && !same(sram, keptSram) ? sram : null,
        state: message.state ? m.saveState() : null,
        shot: message.shot ? await shot(m) : null,
      } satisfies Saved;
    }
    case 'load':
      machine?.loadState(message.state);
      machine?.setClock();
      if (machine) draw(machine);
      return null;
    case 'reset': {
      // Power off and on, the cartridge's save kept; after a core's fault too, with the last save.
      if (!game) return null;
      const m = await power(game, machine?.sram() ?? lastSram ?? keptSram);
      machine = m;
      draw(m);
      return null;
    }
    case 'close':
      machine = game = keptSram = lastSram = null;
      return null;
  }
}

/** Messages are handled one after another, a request's awaits included. */
let queue: Promise<void> = Promise.resolve();

scope.onmessage = ({ data: message }) => {
  queue = queue.then(async () => {
    try {
      switch (message.kind) {
        case 'init':
          screen = new Screen(message.canvas, message.shader);
          sound = message.sound;
          return;
        case 'resize':
          screen?.resize(message.width, message.height);
          return;
        case 'shader':
          screen?.setShader(message.shader);
          return;
        case 'sram-kept':
          keptSram = message.sram;
          return;
        case 'net-reset':
          predictions.clear();
          netFrame = message.frame;
          return;
        case 'net-frames':
          runNet(message);
          scope.postMessage({ kind: 'ran', frames: message.fresh });
          return;
        case 'run':
          if (message.analog) machine?.padAxes(message.analog.players, message.analog.axes);
          if (message.touch) machine?.stylus(...message.touch);
          scope.postMessage({ kind: 'ran', frames: run(message.frames, message.pads, message.speed, message.budget) });
          return;
        default:
          try {
            scope.postMessage({ kind: 'reply', id: message.id, ok: true, value: await request(message) });
          } catch (error) {
            scope.postMessage({ kind: 'reply', id: message.id, ok: false, error: String(error) });
          }
      }
    } catch (error) {
      // A core's panic traps the module; the machine cannot go on.
      machine = null;
      scope.postMessage({ kind: 'failed', error: String(error) });
    }
  });
};
