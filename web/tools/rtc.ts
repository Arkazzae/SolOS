// Use the time from the worker's own save as the reference. Advancing a
// second machine's clock requires no sleeps or changes to the system clock.
import wasmUrl from '../../target/wasm32-unknown-unknown/release/solweb.wasm?url';
import { Machine } from '../src/engine/core.ts';
import { Remote } from '../src/engine/remote.ts';
import type { Saved } from '../src/engine/protocol.ts';

export async function checkMbc3Clock(): Promise<void> {
  const rom = new Uint8Array(0x8000);
  rom.set([0x18, 0xfe], 0x100); // JR -2
  rom[0x143] = 0x80;
  rom[0x147] = 0x0f; // timer and battery, no RAM
  const worker = new Remote({ ran() {}, failed(error) { throw new Error(error); } });
  try {
    await worker.call({ kind: 'open', system: 'gbc', rom, state: null, sram: null });
    const rollback = await worker.call<Uint8Array>({ kind: 'snapshot', frame: 0, rewind: false });
    const { state, sram } = await worker.call<Saved>({ kind: 'save', state: true, shot: false });
    if (!state || sram?.length !== 48) throw new Error('Missing MBC3 save');
    const saved = Number(new DataView(sram.buffer, sram.byteOffset, sram.length).getBigUint64(40, true));
    const later = saved + 3661;
    const game = await Machine.load(await (await fetch(wasmUrl)).arrayBuffer());
    try {
      game.open('gbc', rom);
      game.setClock(later, 3600);
      game.loadSram(sram);
      game.loadState(state);
      game.setClock(later, -3600);
      game.setClock(later + 40, -3600); // periodic save
      const battery = game.sram();
      if (!battery || ![0, 4, 8].every(i => battery[i] === 1)) throw new Error('Incorrect MBC3 resume time');
      game.loadState(rollback);
      game.setClock(later, 0);
      if (game.sram()?.[0] !== 0) throw new Error('Rollback counted wall time');
    } finally {
      game.close();
    }
  } finally {
    worker.terminate();
  }
}
