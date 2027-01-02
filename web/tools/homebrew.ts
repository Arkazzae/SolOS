// Original, self-contained programs. Each one can run from a separate
// console folder on the card or as an individual browser import.
import type { SystemId } from '../src/engine/systems.ts';
import { huCard } from './hucard.ts';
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

export function homebrew(): [system: SystemId, extension: string, image: Uint8Array<ArrayBuffer>][] {
  return [
    ['sg1000', 'sg', images.sg1000()],
    ['segacd', 'scd', segacd()],
    ['mars', '32x', mars()],
    ['pcecd', 'pcecd', pcecd()],
    ['neogeo', 'neo', neogeo()],
    ['a7800', 'a78', a7800()],
    ['lynx', 'lyx', lynx()],
    ['ws', 'ws', ws()],
    ['vb', 'vb', vb()],
    ['n3ds', '3dsx', n3ds()],
    ['wii', 'dol', wii()],
    ['sgx', 'sgx', huCard(true)],
    ['a2600', 'a26', images.atari2600()],
  ];
}
