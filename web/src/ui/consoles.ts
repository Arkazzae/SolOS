// How the page shows each console: its hue, its epic name, its picture. The same identity as the
// console's own interface; the page names a console by its picture and its name, never by its logo.

import type { SystemId } from '../engine/systems.ts';
import { lang } from '../lib/text.svelte.ts';

interface Identity {
  /** The console's colour: the wave behind the screen, the ground of a drawn cover and of its card. */
  hue: string;
  epic: { en: string; pl: string };
}

const IDENTITY: Readonly<Record<SystemId, Identity>> = {
  nes: {
    hue: '#964944',
    epic: { en: 'The 8-Bit Pioneer', pl: 'Ośmiobitowy Pionier' },
  },
  snes: {
    hue: '#715293',
    epic: { en: 'King of the 16-bit Era', pl: 'Król 16 Bitów' },
  },
  sgb: {
    hue: '#604c8f',
    epic: { en: 'Game Boy on TV', pl: 'Game Boy na telewizorze' },
  },
  md: {
    hue: '#116b98',
    epic: { en: 'Blue Lightning', pl: 'Błękitna Błyskawica' },
  },
  sms: {
    hue: '#9a5a2e',
    epic: { en: 'The Arcade in the Living Room', pl: 'Automat w Salonie' },
  },
  gg: {
    hue: '#3a7627',
    epic: { en: 'The Pocket Rival', pl: 'Kieszonkowy Rywal' },
  },
  gb: {
    hue: '#65690f',
    epic: { en: 'The Green Veteran', pl: 'Zielony Weteran' },
  },
  gbc: {
    hue: '#047270',
    epic: { en: 'Pocket Rainbow', pl: 'Kieszonkowa Tęcza' },
  },
  gba: {
    hue: '#4f5e9f',
    epic: { en: 'Pocket Titan', pl: 'Kieszonkowy Tytan' },
  },
  nds: {
    hue: '#844b80',
    epic: { en: 'Dual Screen', pl: 'Podwójny Ekran' },
  },
  ps2: { hue: '#244b94', epic: { en: 'The Blue Two', pl: 'Niebieska Dwójka' } },
  psp: { hue: '#336789', epic: { en: 'PlayStation in Your Pocket', pl: 'PlayStation w Kieszeni' } },
  xbox: { hue: '#327339', epic: { en: 'The Green X', pl: 'Zielony Iks' } },
  dc: {
    hue: '#a74942',
    epic: { en: 'The Last Sega', pl: 'Ostatnia Sega' },
  },
  gamecube: {
    hue: '#554794',
    epic: { en: 'The Purple Cube', pl: 'Fioletowa Kostka' },
  },
  saturn: {
    hue: '#494f91',
    epic: { en: 'Twin Processors', pl: 'Dwa procesory' },
  },
  ps1: {
    hue: '#576476',
    epic: { en: 'Disc Revolution', pl: 'Rewolucja na Płycie' },
  },
  n64: {
    hue: '#2f7442',
    epic: { en: '64-Bit Power', pl: 'Potęga 64 Bitów' },
  },
  pce: {
    hue: '#216f68',
    epic: { en: 'Pocket Arcade', pl: 'Kieszonkowy Salon Gier' },
  },
  sg1000: {
    hue: '#295c92',
    epic: { en: 'Sega’s first console', pl: 'Pierwsza Sega' },
  },
  sgx: {
    hue: '#365c70',
    epic: { en: 'Dual video chips', pl: 'Dwie warstwy obrazu' },
  },
  a2600: {
    hue: '#91502c',
    epic: { en: 'One stick, one button', pl: 'Joystick i przycisk' },
  },
  segacd: {
    hue: '#365595',
    epic: { en: 'Mega Drive with CD drive', pl: 'Mega Drive z napędem CD' },
  },
  mars: {
    hue: '#774b8b',
    epic: { en: 'Twin SH-2 processors', pl: 'Dwa procesory SH-2' },
  },
  pcecd: {
    hue: '#984031',
    epic: { en: 'Discs for PC Engine', pl: 'Płyty dla PC Engine' },
  },
  neogeo: {
    hue: '#826326',
    epic: { en: 'The arcade at home', pl: 'Salon gier w domu' },
  },
  a7800: {
    hue: '#6c5058',
    epic: { en: 'Twin fire buttons', pl: 'Dwa przyciski akcji' },
  },
  lynx: {
    hue: '#405686',
    epic: { en: 'Atari in colour', pl: 'Kolorowy ekran Atari' },
  },
  ws: {
    hue: '#485c89',
    epic: { en: 'Two directional pads', pl: 'Dwa zestawy kierunków' },
  },
  vb: {
    hue: '#af322b',
    epic: { en: 'Red display', pl: 'Czerwony obraz' },
  },
  n3ds: {
    hue: '#8a3853',
    epic: { en: 'Dual screens', pl: 'Dwa ekrany 3DS' },
  },
  wii: {
    hue: '#306887',
    epic: { en: 'Four controllers', pl: 'Cztery kontrolery' },
  },
  pico8: {
    hue: '#8f4869',
    epic: { en: 'The Fantasy Console', pl: 'Fantazyjna Konsola' },
  },
};

/** The hues of the shelves that are not a console (every game, favourites), and the wave's on
 * Settings and before any game. */
export const HUE_ALL = '#2f6f7a';
export const HUE_FAV = '#9a6a1f';
export const HUE_NONE = '#1f6f7a';

export const hue = (id: SystemId) => IDENTITY[id].hue;
export const epic = (id: SystemId) => IDENTITY[id].epic[lang()];
/** The console's picture (public/platforms, a transparent WebP); 'all' for every game's shelf. */
export const art = (id: SystemId | 'all') => `${import.meta.env.BASE_URL}platforms/${id === 'sgb' ? 'gb' : id}.webp`;
