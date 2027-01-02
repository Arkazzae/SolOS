// Small homebrew programs shared by the browser and the native host checks.
// Keep these independent of DOM APIs so Node can prepare a board test.

// SG-1000. Change the TMS9918A backdrop on vertical blank, from red to
// green while button 1 is held. Sound a tone on PSG channel 0.
export function sg1000(): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(8192);
  const write = (value: number, port = 0xbf) => [0x3e, value, 0xd3, port];
  const program = [
    0xf3, 0x31, 0xf0, 0xc3,
    ...write(0x80), ...write(0x81), ...write(8), ...write(0x87),
    ...write(0x8e, 0x7f), ...write(0x0f, 0x7f), ...write(0x92, 0x7f),
  ];
  const loop = program.length;
  rom.set([...program, 0xdb, 0xbf, 0xe6, 0x80, 0x28, 0xfa,
    0xdb, 0xdc, 0xe6, 0x10, 0x3e, 8, 0x20, 2, 0x3e, 2,
    0xd3, 0xbf, ...write(0x87), 0xc3, loop, 0]);
  rom.set([0xed, 0x45], 0x66); // RETN after Pause
  return rom;
}

// NTSC 2600. WSYNC controls the scanline count. The background increments
// each frame and PF1 draws stripes. Fire holds the backdrop green.
export function atari2600(): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(4096).fill(0xea);
  const lines = (n: number) => [0xa2, n, 0x86, 2, 0xca, 0xd0, 0xfb];
  rom.set([
    0xa9, 2, 0x85, 0, 0x85, 1, ...lines(3), 0xa9, 0, 0x85, 0,
    ...lines(37), 0x85, 1, 0xe6, 0x80, 0xe6, 0x80,
    0xa5, 0x80, 0x24, 0x0c, 0x30, 2, 0xa9, 0xca, 0x85, 9, // BIT INPT4, BMI released, COLUBK
    0xa9, 0x4a, 0x85, 8, 0xa9, 0xaa, 0x85, 0x0e,
    0xa9, 4, 0x85, 0x15, 0x85, 0x17, 0x85, 0x19,
    ...lines(192), 0xa9, 2, 0x85, 1, ...lines(30), 0x4c, 0, 0xf0,
  ]);
  rom.set([0, 0xf0, 0, 0xf0], 4092);
  return rom;
}

/** An NROM cartridge with battery-backed RAM that writes `value` at $6000, then loops. */
export function cartridge(value = 0x5a): Uint8Array<ArrayBuffer> {
  const rom = new Uint8Array(16 + 16384);
  rom.set([0x4e, 0x45, 0x53, 0x1a, 1, 0, 2]);
  rom.fill(0xea, 16);
  rom.set([0x78, 0xa9, value, 0x8d, 0, 0x60, 0x4c, 6, 0x80], 16);
  for (const at of [0x3ffa, 0x3ffc, 0x3ffe]) rom.set([0, 0x80], 16 + at);
  return rom;
}

export function segaCartridge(code: number) {
  const rom = new Uint8Array(0x4000);
  rom.set([0x3e, 8, 0x32, 0xfc, 0xff, 0x3e, code, 0x32, 0, 0x80, 0x76]);
  return rom;
}

// Each cartridge increments a byte of its own save exactly once on power-up.
export type CounterSystem = 'gb' | 'gbc' | 'gba' | 'md' | 'pico8';

export function counterCartridge(system: CounterSystem) {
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

export function snes() {
  const cart = new Uint8Array(0x8000);
  cart.set([0xa9, 0x5a, 0x8f, 0, 0, 0x70, 0xdb]);
  cart.set([0x20, 2, 5, 3], 0x7fd5);
  cart[0x7ffd] = 0x80;
  return cart;
}

// Minimal adapter base images and cartridges shared by Chromium and solhost.
// The Sufami Turbo program copies a byte from slot B into slot A's SRAM.
export function nintendoAdapters() {
  const handheld = new Uint8Array(0x8000);
  handheld[0x100] = 0x76;
  handheld[0x146] = 3;
  handheld[0x14b] = 0x33;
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
  return { handheld, sgb, bios, a, b, bsx, pack };
}

// The host's two-colour DS cartridge. ARM9 sets red and blue backdrops, then both CPUs halt.
export function ds() {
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
  return rom;
}

// A cartridge with its own tiny boot program. Set up 320x240 RGBA32 and
// leave a red pixel in RDRAM. The header selects a 32 KiB SRAM board.
export function n64() {
  const rom = new Uint8Array(4096);
  const words = new DataView(rom.buffer);
  words.setUint32(0, 0x80371240);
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
  return rom;
}

// The host's single-file ISO fixture. PSX.EXE loops in place.
export function playStation() {
  const iso = new Uint8Array(20 * 2048);
  const bytes = new DataView(iso.buffer);
  const pvd = 16 * 2048;
  const dir = 17 * 2048;
  const exe = 18 * 2048;
  const text = (offset: number, tag: string) => iso.set(new TextEncoder().encode(tag), offset);
  iso[pvd] = iso[pvd + 6] = 1;
  text(pvd + 1, 'CD001');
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
  return iso;
}

// The Saturn BIOS test disc. Its SH-2 program increments the first byte of backup RAM once per boot.
export function saturn() {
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
  return iso;
}

// A minimal ISO 9660 volume like cores/dreamcast/tests/disc.rs, with an SH-4 idle loop.
export function dreamcast() {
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
  return iso;
}

// A freestanding XBE like cores/xbox/tests/common/mod.rs. Paint the first pixel
// red, stall for one field, then paint it green. Rebooting would show red again.
export function xbox() {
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
  return xbe;
}

// An ISO with a tiny Allegrex program. It increases the first LCD pixel's red
// channel once per vblank so a cold boot cannot pass either restore check.
export function psp() {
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
  return iso;
}

// One ELF32 PT_LOAD segment with a two-instruction MIPS polling loop.
export function ps2() {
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
  return elf;
}

// The self-contained apploader and PowerPC program from host/tests/gamecube.rs.
export function gameCube() {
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
  return iso;
}
