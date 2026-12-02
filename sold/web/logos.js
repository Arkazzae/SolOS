'use strict';

/* Sol logo proposals, shared by the UX mockup (index.html) and the logo board
   (logo.html). Every mark is one to five flat shapes in a 48×48 box:
   var(--accent) for the sun, currentColor for the rest, masks for gaps. Each has
   to work at 44 px in the top bar, at 112 px on the boot screen, in one colour,
   and as SDF shapes from the font atlas. */

// Chosen on 2026-10-28; the rest stay on the board for reference.
const LOGO_CHOSEN = 'pixel';

let logoUid = 0;
const svg48 = body => `<svg viewBox="0 0 48 48" aria-hidden="true">${body}</svg>`;
// Cuts are drawn in black inside a mask, so a gap stays a gap on any background.
function masked(cuts, shape) {
  const id = `sol-cut-${++logoUid}`;
  return `<defs><mask id="${id}"><rect width="48" height="48" fill="#fff"/>${cuts}</mask></defs><g mask="url(#${id})">${shape}</g>`;
}

const PIXEL_SUN = ['..####..', '.######.', '########', '########', '########', '########', '.######.', '..####..'];

const LOGOS = {
  retro: {
    name: 'Słońce retro',
    desc: 'Tarcza słońca pocięta pasami jak zachód słońca z okładek gier lat 80. Jeden kształt w jednym kolorze.',
    svg: () => svg48(masked('<path fill="#000" d="M0 27h48v2.5H0zM0 32.5h48v3.5H0zM0 39h48v4.5H0z"/>',
      '<circle cx="24" cy="24" r="21" fill="var(--accent)"/>')),
  },
  horizon: {
    name: 'Horyzont',
    desc: 'Dotychczasowy znak, wyrównany do pigułek: pół słońca nad horyzontem w kształcie pigułki.',
    svg: () => svg48('<path fill="var(--accent)" d="M9 31a15 15 0 0 1 30 0z"/><rect x="3" y="35" width="42" height="6" rx="3" fill="currentColor"/>'),
  },
  toggle: {
    name: 'Przełącznik',
    desc: 'Pigułka przełącznika z gałką-słońcem w pozycji „włączone”. Mówi to samo co przycisk Xbox: obudź konsolę.',
    svg: () => svg48('<rect x="3" y="12" width="42" height="24" rx="12" fill="none" stroke="currentColor" stroke-width="4"/><circle cx="33" cy="24" r="7.5" fill="var(--accent)"/>'),
  },
  word: {
    name: 'Sam napis',
    desc: 'Bez osobnego znaku: litera o to słońce. Najczytelniejszy w małym rozmiarze, najmniej charakteru na ekranie startowym.',
    word: true,
  },
  dpad: {
    name: 'Krzyżak',
    desc: 'Słońce z czterema promieniami-pigułkami, które czyta się też jak krzyżak pada.',
    svg: () => svg48(`<circle cx="24" cy="24" r="9" fill="var(--accent)"/>
      <rect x="21" y="2" width="6" height="11" rx="3" fill="currentColor"/><rect x="21" y="35" width="6" height="11" rx="3" fill="currentColor"/>
      <rect x="2" y="21" width="11" height="6" rx="3" fill="currentColor"/><rect x="35" y="21" width="11" height="6" rx="3" fill="currentColor"/>`),
  },
  pixel: {
    name: 'Piksel',
    desc: 'Słońce z pikseli 8×8, jak sprite z konsoli 8-bitowej. Retro bez cytowania konkretnej gry.',
    svg: () => svg48(PIXEL_SUN.flatMap((row, r) => [...row].map((c, k) => (c === '#'
      ? `<rect x="${2 + k * 5.5}" y="${2 + r * 5.5}" width="5" height="5" rx=".8" fill="var(--accent)"/>` : ''))).join('')),
  },
  screen: {
    name: 'Ekran',
    desc: 'Słońce wschodzi w zaokrąglonym ekranie telewizora: konsola, która sama budzi telewizor.',
    svg: () => svg48('<rect x="4" y="6" width="40" height="30" rx="9" fill="none" stroke="currentColor" stroke-width="4"/><path fill="var(--accent)" d="M14 32a10 10 0 0 1 20 0z"/><rect x="15" y="40" width="18" height="4" rx="2" fill="currentColor"/>'),
  },
  pause: {
    name: 'Pauza',
    desc: 'Tarcza słońca z wyciętym znakiem pauzy: Quick Resume, gra czeka dokładnie tam, gdzie była.',
    svg: () => svg48(masked('<rect x="15.5" y="13" width="6" height="22" rx="3" fill="#000"/><rect x="26.5" y="13" width="6" height="22" rx="3" fill="#000"/>',
      '<circle cx="24" cy="24" r="21" fill="var(--accent)"/>')),
  },
  orbit: {
    name: 'Orbita',
    desc: 'Słońce i jedna planeta na orbicie: sol jako środek układu, gry krążą wokół niego.',
    svg: () => svg48(`${masked('<circle cx="37.4" cy="10.6" r="7.5" fill="#000"/>', '<circle cx="24" cy="24" r="19" fill="none" stroke="currentColor" stroke-width="3.5"/>')}
      <circle cx="24" cy="24" r="9.5" fill="var(--accent)"/><circle cx="37.4" cy="10.6" r="4.5" fill="currentColor"/>`),
  },
  power: {
    name: 'Zasilanie',
    desc: 'Symbol zasilania, którego okrąg jest słońcem. Uśpij i obudź jednym przyciskiem.',
    svg: () => svg48('<path d="M33.18 12.89A16 16 0 1 1 14.82 12.89" fill="none" stroke="var(--accent)" stroke-width="6" stroke-linecap="round"/><path d="M24 5v16" stroke="currentColor" stroke-width="6" stroke-linecap="round"/>'),
  },
};

// The mark next to the lowercase wordmark, or the wordmark alone.
function brandHtml(logo, cls = '') {
  const L = LOGOS[logo];
  return L.word
    ? `<div class="brand ${cls}"><span>s<i class="wm-o"></i>l</span></div>`
    : `<div class="brand ${cls}">${L.svg()}<span>sol</span></div>`;
}
