// The emulation cores' WebAssembly module (web/core), one machine per instance. The page's worker runs
// it, and so does tools/check.ts under Node, to compare it with the native build.

/** The module's functions, as web/core/src/lib.rs exports them. */
interface Exports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  free(ptr: number, len: number): void;
  out(): number;
  out_len(): number;
  attach(key: number, keyLen: number, data: number, len: number): void;
  open(sys: number, sysLen: number, rom: number, romLen: number): number;
  open_gamecube(len: number): number;
  open_ps2(len: number): number;
  open_psp(len: number): number;
  open_xbox(len: number): number;
  open_dc(len: number): number;
  pad_axes(players: number, a: number, b: number, c: number, d: number): void;
  open_ps1(len: number): number;
  open_saturn(len: number): number;
  cd_system(len: number): number;
  open_nds(rom: number, romLen: number): number;
  open_track(rom: number, romLen: number, sega: number): number;
  close(): void;
  run_frame(pad1: number, pad2: number, pad3: number, pad4: number): void;
  stylus(x: number, y: number): void;
  fault(): number;
  width(): number;
  height(): number;
  pixel_aspect(): number;
  frame_hz(): number;
  picture(): number;
  audio(): number;
  audio_len(): number;
  audio_stereo(): number;
  sample_hz(): number;
  save_state(): number;
  save_checkpoint(): number;
  load_state(ptr: number, len: number): number;
  sram(): number;
  load_sram(ptr: number, len: number): void;
  set_clock(utc: number, offset: number): void;
}

/** A pad's buttons: bit n is button n of the browser's standard gamepad, as web/core/src/lib.rs has them,
 * and the guide button (16), which only the page reads. */
export const Pad = {
  south: 1 << 0,
  east: 1 << 1,
  west: 1 << 2,
  north: 1 << 3,
  l1: 1 << 4,
  r1: 1 << 5,
  l2: 1 << 6,
  r2: 1 << 7,
  select: 1 << 8,
  start: 1 << 9,
  l3: 1 << 10,
  r3: 1 << 11,
  up: 1 << 12,
  down: 1 << 13,
  left: 1 << 14,
  right: 1 << 15,
  home: 1 << 16,
} as const;

const utf8 = new TextDecoder();
const encode = new TextEncoder();

export type StreamedSystem = 'ps2' | 'psp' | 'xbox' | 'gamecube' | 'dc';

export function streamed(system?: string): system is StreamedSystem {
  return system === 'ps2' || system === 'psp' || system === 'xbox' || system === 'gamecube' || system === 'dc';
}

// Large images live as Blobs in IndexedDB. When read into an ArrayBuffer,
// the worker should take the buffer instead of receiving a structured clone.
export function largeImage(system: string): boolean {
  return streamed(system) || ['nds', 'ps1', 'saturn', 'segacd', 'pcecd'].includes(system);
}

interface DiscSource {
  length: number;
  subarray(start: number, end: number): Uint8Array;
}

export class Machine {
  private readonly x: Exports;
  private ds = false;

  private disc?: DiscSource;

  private constructor(x: Exports) {
    this.x = x;
  }

  /** A fresh instance of the module, from its compiled form or its bytes. */
  static async load(module: WebAssembly.Module | BufferSource): Promise<Machine> {
    let memory: WebAssembly.Memory | undefined;
    let machine: Machine;
    const imports = {
      sol: {
        fill_random(ptr: number, len: number) {
          crypto.getRandomValues(new Uint8Array(memory!.buffer, ptr >>> 0, len));
        },
        read_disc(offset: number, ptr: number, len: number) {
          // A DVD offset may exceed 32 bits. Only the wasm pointer is 32-bit.
          const from = offset;
          const bytes = machine.disc!.subarray(from, from + len);
          if (bytes.length !== len) throw new RangeError('read past end of disc');
          new Uint8Array(memory!.buffer, ptr >>> 0, len).set(bytes);
        },
        log(ptr: number, len: number) {
          if (memory) console.error(utf8.decode(new Uint8Array(memory.buffer, ptr, len)));
        },
      },
    };
    const instance =
      module instanceof WebAssembly.Module
        ? await WebAssembly.instantiate(module, imports)
        : (await WebAssembly.instantiate(module, imports)).instance;
    const x = instance.exports as unknown as Exports;
    memory = x.memory;
    machine = new Machine(x);
    return machine;
  }

  /** Probe the disc and reuse its boot sector for the offline catalogue. */
  static async probeCd(module: WebAssembly.Module, bytes: Uint8Array) {
    const probe = await Machine.load(module);
    probe.disc = bytes;
    const system = probe.x.cd_system(bytes.length);
    if (system === 1) return { system: 'saturn', products: probe.outText().split('\n').filter(Boolean) } as const;
    return { system: system === 3 ? 'ps2' : system === 2 ? 'dc' : 'ps1' } as const;
  }

  openDisc(system: StreamedSystem, disc: DiscSource): void {
    this.disc = disc;
    this.ds = false;
    const result = this.x[`open_${system}`](disc.length);
    if (result !== 0) throw new Error(this.outText());
  }

  /** Powers on a game on a console (systems.ts's ids); throws why not. */
  open(system: string, rom: Uint8Array, media: Record<string, Uint8Array> = {}): void {
    for (const [name, data] of Object.entries(media)) {
      this.pass(encode.encode(name), (k, n) => this.pass(data, (p, len) => this.x.attach(k, n, p, len)));
    }
    let result: number;
    if (streamed(system)) return this.openDisc(system, rom);
    this.disc = system === 'ps1' || system === 'saturn' ? rom : undefined;
    if (this.disc) {
      if (system === 'saturn') result = this.x.open_saturn(this.disc.length);
      else result = this.x.open_ps1(this.disc.length);
    } else if (system === 'nds' || system === 'segacd' || system === 'pcecd') {
      // Both entry points consume this allocation even on failure.
      const ptr = this.x.alloc(rom.length);
      new Uint8Array(this.x.memory.buffer, ptr, rom.length).set(rom);
      result = system === 'nds' ? this.x.open_nds(ptr, rom.length)
        : this.x.open_track(ptr, rom.length, Number(system === 'segacd'));
    } else {
      result = this.pass(encode.encode(system), (s, sLen) => this.pass(rom, (r, rLen) => this.x.open(s, sLen, r, rLen)));
    }
    if (result !== 0) throw new Error(this.outText());
    this.ds = system === 'nds' || system === 'n3ds';
  }

  close(): void {
    this.x.close();
    this.disc = undefined;
    this.ds = false;
  }

  /** Coordinates on the DS or 3DS lower screen, or (-1, -1) to lift the pen. */
  stylus(x: number, y: number): void {
    if (this.ds) this.x.stylus(x, y);
  }

  /** Update the C sticks and analog triggers before the next batch of fields. */
  padAxes(players: number, axes: readonly number[]): void {
    this.x.pad_axes(players, axes[0]!, axes[1]!, axes[2]!, axes[3]!);
  }

  /** Runs a frame with each player's buttons held (bits of Pad). */
  runFrame(pads: readonly number[]): void {
    this.x.run_frame(pads[0] ?? 0, pads[1] ?? 0, pads[2] ?? 0, pads[3] ?? 0);
    if (this.x.fault()) throw new Error(this.outText());
  }

  get width(): number {
    return this.x.width();
  }

  get height(): number {
    return this.x.height();
  }

  /** The console's pixels' width over their height, on the screen it was made for. */
  get pixelAspect(): number {
    return this.x.pixel_aspect();
  }

  get frameHz(): number {
    return this.x.frame_hz();
  }

  get sampleHz(): number {
    return this.x.sample_hz();
  }

  get stereo(): boolean {
    return this.x.audio_stereo() === 1;
  }

  /** The last frame as RGBA: a view of the module's memory, good until the next call. */
  picture(): Uint8ClampedArray<ArrayBuffer> {
    const ptr = this.x.picture();
    return new Uint8ClampedArray(this.x.memory.buffer, ptr, this.width * this.height * 4);
  }

  /** The last frame's sound: a view of the module's memory, good until the next call. */
  audio(): Int16Array<ArrayBuffer> {
    const ptr = this.x.audio();
    return new Int16Array(this.x.memory.buffer, ptr, this.x.audio_len());
  }

  /** Raw snapshots for rollback, or a persistent state with cartridge clock metadata. */
  saveState(kind: 'raw' | 'checkpoint' = 'raw'): Uint8Array<ArrayBuffer> {
    const size = kind === 'checkpoint' ? this.x.save_checkpoint() : this.x.save_state();
    if (!size) throw new Error('Empty snapshot');
    return this.outBytes(size);
  }

  /** Puts the machine back as a state has it; throws why not, leaving it as it was. */
  loadState(state: Uint8Array): void {
    if (this.pass(state, (p, len) => this.x.load_state(p, len)) !== 0) throw new Error(this.outText());
  }

  /** The cartridge's own save, or null for a game without one. */
  sram(): Uint8Array<ArrayBuffer> | null {
    const len = this.x.sram();
    return len < 0 ? null : this.outBytes(len);
  }

  loadSram(data: Uint8Array): void {
    this.pass(data, (p, len) => this.x.load_sram(p, len));
    if (this.x.fault()) throw new Error(this.outText());
  }

  /** The time for a cartridge's clock: seconds since 1970 in UTC, and the player's time zone's offset
   * from UTC in seconds. By default the browser's time now. */
  setClock(utc = Math.floor(Date.now() / 1000), offset = -new Date(utc * 1000).getTimezoneOffset() * 60): void {
    this.x.set_clock(utc, offset);
  }

  /** Copies bytes into the module's memory for a call, and gives the room back after. */
  private pass<T>(data: Uint8Array, call: (ptr: number, len: number) => T): T {
    const ptr = this.x.alloc(data.length);
    new Uint8Array(this.x.memory.buffer, ptr, data.length).set(data);
    try {
      return call(ptr, data.length);
    } finally {
      this.x.free(ptr, data.length);
    }
  }

  private outBytes(len: number): Uint8Array<ArrayBuffer> {
    return new Uint8Array(this.x.memory.buffer, this.x.out(), len).slice();
  }

  private outText(): string {
    return utf8.decode(new Uint8Array(this.x.memory.buffer, this.x.out(), this.x.out_len()));
  }
}
