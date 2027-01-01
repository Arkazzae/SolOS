// The players' buttons: pads through the Gamepad API (its "standard" mapping is the Xbox pad's layout,
// which is how web/core takes them) and the keyboard as the first player's pad. One poll a frame, by
// the page's one loop (ui/pump.ts), for the game and the menus alike.

import { Pad } from './core.ts';
import type { SystemId } from './systems.ts';

/** The keyboard's keys (KeyboardEvent.code) and the pad's buttons they are, in a game. */
const KEYS: Readonly<Record<string, number>> = {
  ArrowUp: Pad.up,
  ArrowDown: Pad.down,
  ArrowLeft: Pad.left,
  ArrowRight: Pad.right,
  KeyZ: Pad.south,
  KeyX: Pad.east,
  KeyA: Pad.west,
  KeyS: Pad.north,
  KeyQ: Pad.l1,
  KeyW: Pad.r1,
  Digit1: Pad.l2,
  Digit3: Pad.r2,
  Enter: Pad.start,
  ShiftLeft: Pad.select,
  ShiftRight: Pad.select,
};

/** The key a player presses for a pad's button in a game, as a key cap says it. */
export function keyFor(bit: number): string {
  const code = Object.keys(KEYS).find((key) => KEYS[key] === bit);
  return code ? code.replace(/^(Key|Digit)/, '').replace(/(Left|Right)$/, '') : '';
}

/** Fast forward while held: Tab, or a pad's RT outside DS, PS1, Saturn, Dreamcast, GameCube and N64 games. */
const FAST_KEY = 'Tab';
/** How far a stick goes before it is a direction. */
const STICK = 0.5;

/** A pad's buttons held, as bits (bit n is button n), with the right stick as C buttons on N64. */
function padBits(pad: Gamepad, n64: boolean, analog: boolean): number {
  let bits = 0;
  pad.buttons.forEach((button, i) => {
    if (i < 17 && (button.pressed || button.value > 0.5)) bits |= 1 << i;
  });
  if (n64) {
    const [, , x = 0, y = 0] = pad.axes;
    if (x < -STICK) bits |= Pad.north;
    if (x > STICK) bits |= Pad.r2;
    if (y < -STICK) bits |= Pad.select;
    if (y > STICK) bits |= Pad.east;
    return bits;
  }
  if (analog) return bits;
  const [x = 0, y = 0] = pad.axes;
  if (x < -STICK) bits |= Pad.left;
  if (x > STICK) bits |= Pad.right;
  if (y < -STICK) bits |= Pad.up;
  if (y > STICK) bits |= Pad.down;
  return bits;
}

const STICK_KEYS: Readonly<Record<string, number>> = {
  KeyI: Pad.up, KeyJ: Pad.left, KeyK: Pad.down, KeyL: Pad.right,
};

/** Signed bytes in the top half of the N64 pad word. Up is positive. */
function n64Stick(axes: readonly number[], keys: number): number {
  const scale = (v: number) => Math.abs(v) < 0.12 ? 0 : Math.round(80 * Math.max(-1, Math.min(1, v)));
  const axis = (positive: number, negative: number, value: number) => keys & (positive | negative)
    ? (keys & positive ? 80 : 0) - (keys & negative ? 80 : 0) : scale(value);
  const x = axis(Pad.right, Pad.left, axes[0] ?? 0);
  const y = axis(Pad.up, Pad.down, -(axes[1] ?? 0));
  return ((x & 255) << 16) | (y << 24);
}

const C_KEYS: Readonly<Record<string, number>> = {
  KeyT: Pad.up, KeyG: Pad.down, KeyR: Pad.left, KeyY: Pad.right,
};

/** GameCube and Dreamcast sticks are centred at 128. Up and right increase the value. */
function analogStick(axes: readonly number[], at: number, keys: number): number {
  const scale = (v: number) => Math.abs(v) < 0.12 ? 128 : Math.round(127.5 * (1 + Math.max(-1, Math.min(1, v))));
  const axis = (plus: number, minus: number, value: number) => scale(keys & (plus | minus)
    ? Number(!!(keys & plus)) - Number(!!(keys & minus)) : value);
  return axis(Pad.right, Pad.left, axes[at] ?? 0) | (axis(Pad.up, Pad.down, -(axes[at + 1] ?? 0)) << 8);
}

export interface Poll {
  analog?: { players: number; axes: number[] };
  sticks?: number[];
  /** Each player's buttons held, including RT on the DS, PS1, Saturn, Dreamcast, GameCube and N64; the keyboard in the first when it plays. */
  pads: number[];
  /** Fast forward held: Tab, or RT on any pad. */
  fast: boolean;
  /** Buttons that went down since the last poll on any pad (not the keyboard): for menus. */
  pressed: number;
  /** Buttons held on any pad (not the keyboard). */
  held: number;
  /** How many pads are connected. */
  connected: number;
}

export class Input {
  /** Whether the keyboard plays: only while a game runs, never while a menu has it. */
  private playing = false;
  system: SystemId | null = null;

  /** RT controls the stylus on DS, C-right on N64, R2 on PlayStation and R on Saturn, Dreamcast and GameCube. */
  private get analogPad(): boolean {
    return this.system === 'gamecube' || this.system === 'dc' || this.system === 'ps2'
      || this.system === 'xbox' || this.system === 'psp';
  }

  private get usesTriggers(): boolean {
    return this.system === 'nds' || this.system === 'n64' || this.system === 'ps1' || this.system === 'saturn' || this.analogPad;
  }

  private cKeys = 0;
  private stickKeys = 0;
  private keys = 0;
  private fastKey = false;
  private before = 0;

  constructor(target: EventTarget = window) {
    target.addEventListener('keydown', (event) => this.down(event as KeyboardEvent));
    target.addEventListener('keyup', (event) => this.up(event as KeyboardEvent));
    target.addEventListener('blur', () => this.release());
  }

  /** The keyboard is the first player's pad, or the menus'. */
  set keyboard(playing: boolean) {
    this.playing = playing;
    if (!playing) this.release();
  }

  get keyboard(): boolean {
    return this.playing;
  }

  /** Lets go of every key, as when a menu takes the keyboard. */
  release(): void {
    this.keys = 0;
    this.cKeys = 0;
    this.stickKeys = 0;
    this.fastKey = false;
  }

  private down(event: KeyboardEvent): void {
    if (!this.playing || event.ctrlKey || event.metaKey || event.altKey) return;
    if (event.code === FAST_KEY) {
      this.fastKey = true;
    } else if ((this.system === 'gamecube' || this.system === 'ps2' || this.system === 'xbox') && C_KEYS[event.code]) {
      this.cKeys |= C_KEYS[event.code]!;
    } else if ((this.system === 'n64' || this.analogPad) && STICK_KEYS[event.code]) {
      this.stickKeys |= STICK_KEYS[event.code]!;
    } else {
      const bit = KEYS[event.code];
      if (bit === undefined || (!this.usesTriggers && (bit === Pad.l2 || bit === Pad.r2))) return;
      this.keys |= bit;
    }
    // Not to the page: not Tab to the next button, nor Enter to a focused one.
    event.preventDefault();
  }

  private up(event: KeyboardEvent): void {
    if (event.code === FAST_KEY) this.fastKey = false;
    this.cKeys &= ~(C_KEYS[event.code] ?? 0);
    this.stickKeys &= ~(STICK_KEYS[event.code] ?? 0);
    const bit = KEYS[event.code];
    if (bit !== undefined) this.keys &= ~bit;
  }

  poll(): Poll {
    const pads = navigator.getGamepads().filter((pad): pad is Gamepad => pad !== null && pad.connected);
    const n64 = this.system === 'n64' && this.playing;
    const analog = this.analogPad && this.playing;
    const held = pads.map((pad) => padBits(pad, n64, analog));
    const any = held.reduce((all, bits) => all | bits, 0);
    const pressed = any & ~this.before;
    this.before = any;
    const mask = this.usesTriggers ? 0xffff : 0xffff & ~Pad.r2;
    const players = [0, 1, 2, 3].map((i) => (held[i] ?? 0) & mask);
    if (this.playing) players[0]! |= this.keys;
    if (analog) {
      // The main stick shares the N64 signed-byte layout. The C stick and analog
      // triggers need a second word. Preserve partial trigger travel on real pads.
      const sticks = players.map((_, i) => (analogStick(pads[i]?.axes ?? [], 0, i === 0 ? this.stickKeys : 0) ^ 0x8080) << 16);
      const axes = players.map((_, i) => {
        const pad = pads[i];
        const trigger = (bit: number, button: number) =>
          i === 0 && (this.keys & bit) ? 255 : Math.round(255 * (pad?.buttons[button]?.value ?? 0));
        return analogStick(pad?.axes ?? [], 2, i === 0 ? this.cKeys : 0)
          | (trigger(Pad.l2, 6) << 16) | (trigger(Pad.r2, 7) << 24);
      });
      return { pads: players, sticks, analog: { players: pads.length, axes }, fast: this.fastKey, pressed, held: any, connected: pads.length };
    }
    if (n64) {
      const sticks = players.map((_, i) => n64Stick(pads[i]?.axes ?? [], i === 0 ? this.stickKeys : 0));
      return { pads: players, sticks, fast: this.fastKey, pressed, held: any, connected: pads.length };
    }
    const fast = (this.playing && this.fastKey) || (!this.usesTriggers && (any & Pad.r2) !== 0);
    return { pads: players, fast, pressed, held: any, connected: pads.length };
  }
}
