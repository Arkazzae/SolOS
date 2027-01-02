'use strict';

/* Sol WebUI: the page sold web serves on the home network while the console's WebUI screen is open (sold/src/web.rs).
   The mockup's design, final, on the console's own data: a column of tabs, the chosen page beside it,
   and on a phone a bar with the column as a drawer and Teraz as the first screen. Everything shown comes from sold:
   what is not there (no pad, no cloud, no set of achievements, a save with no frame) is said, never made up. Texts are
   Polish here and go through T() to en.js when the console's language is English. */

// ---------- Language and small pieces ----------

const T = (text, ...args) => ((LANG === 'en' && EN_WEB[text]) || text).replace(/\{(\d)\}/g, (_, i) => args[i]);
// A message of the console's, in its language: by its text, or by how it starts.
const said = m => {
  if (LANG !== 'en' || !m) return m;
  if (EN_WEB[m]) return EN_WEB[m];
  const start = EN_WEB_STARTS.find(([pl]) => m.startsWith(pl));
  return start ? start[1] + m.slice(start[0].length) : m;
};
document.documentElement.lang = LANG;
// A handheld's WebUI screen is its own, not the TV's (lang.js).
const ON_HANDHELD = typeof HANDHELD !== 'undefined' && HANDHELD;
const onScreen = (tv, handheld, ...args) => T(ON_HANDHELD ? handheld : tv, ...args);

const $ = sel => document.querySelector(sel);
const esc = s => String(s ?? '').replace(/[&<>"]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[c]);
const nf = new Intl.NumberFormat(LANG === 'en' ? 'en-GB' : 'pl-PL', { maximumFractionDigits: 1 });
const size = kb => (kb >= 1048576 ? `${nf.format(kb / 1048576)} GB` : kb >= 1024 ? `${nf.format(Math.round(kb / 102.4) / 10)} MB` : `${nf.format(Math.round(kb))} KB`);
const bytes = n => size(n / 1024);
// "1 gra, 2 gry, 5 gier", "1 game, 2 games".
const plural = (n, one, few, many) => `${n} ${LANG === 'en' ? T(n === 1 ? one : many)
  : n === 1 ? one : n % 10 >= 2 && n % 10 <= 4 && (n % 100 < 10 || n % 100 >= 20) ? few : many}`;
const gry = n => plural(n, 'gra', 'gry', 'gier');
const dur = s => (s >= 3600 ? T('{0} h {1} min', Math.floor(s / 3600), String(Math.round((s % 3600) / 60)).padStart(2, '0')) : T('{0} min', Math.max(1, Math.round(s / 60))));
const hashOf = s => [...s].reduce((h, c) => (Math.imul(h, 31) + c.charCodeAt(0)) >>> 0, 7);
const query = o => new URLSearchParams(o).toString();
const isBios = name => /^(scph.*\.bin|openbios\.bin|gba_bios\.bin|gbc?_bios\.bin)$/i.test(name);
const isArchive = name => /\.(zip|rar|7z)$/i.test(name);

// ---------- Icons: the TV's set (icons.js) and a few more Phosphor bold ones (MIT) ----------

// Phosphor Icons (MIT), bold, from @phosphor-icons/react 2.1.10.
const PH_WEB = {
  folder: 'M216,68H133.39l-26-29.29a20,20,0,0,0-15-6.71H40A20,20,0,0,0,20,52V200.62A19.41,19.41,0,0,0,39.38,220H216.89A19.13,19.13,0,0,0,236,200.89V88A20,20,0,0,0,216,68ZM44,56H90.61l10.67,12H44ZM212,196H44V92H212Z',
  folderOpen: 'M248.23,112.31A20,20,0,0,0,232,104H220V88a20,20,0,0,0-20-20H132L105.34,48a20.12,20.12,0,0,0-12-4H40A20,20,0,0,0,20,64V208a12,12,0,0,0,12,12H211.1a12,12,0,0,0,11.33-8l28.49-81.47.06-.17A20,20,0,0,0,248.23,112.31ZM92,68l28.8,21.6A12,12,0,0,0,128,92h68v12H69.77a20,20,0,0,0-18.94,13.58L44,137.15V68ZM202.59,196H48.89l23.72-68H226.37Z',
  caretRight: 'M184.49,136.49l-80,80a12,12,0,0,1-17-17L159,128,87.51,56.49a12,12,0,1,1,17-17l80,80A12,12,0,0,1,184.49,136.49Z',
  caretDown: 'M216.49,104.49l-80,80a12,12,0,0,1-17,0l-80-80a12,12,0,0,1,17-17L128,159l71.51-71.52a12,12,0,0,1,17,17Z',
  caretLeft: 'M168.49,199.51a12,12,0,0,1-17,17l-80-80a12,12,0,0,1,0-17l80-80a12,12,0,0,1,17,17L97,128Z',
  arrowRight: 'M224.49,136.49l-72,72a12,12,0,0,1-17-17L187,140H40a12,12,0,0,1,0-24H187L135.51,64.48a12,12,0,0,1,17-17l72,72A12,12,0,0,1,224.49,136.49Z',
  arrowLeft: 'M228,128a12,12,0,0,1-12,12H69l51.52,51.51a12,12,0,0,1-17,17l-72-72a12,12,0,0,1,0-17l72-72a12,12,0,0,1,17,17L69,116H216A12,12,0,0,1,228,128Z',
  laptop: 'M232,156h-4V72a28,28,0,0,0-28-28H56A28,28,0,0,0,28,72v84H24a12,12,0,0,0-12,12v24a28,28,0,0,0,28,28H216a28,28,0,0,0,28-28V168A12,12,0,0,0,232,156ZM52,72a4,4,0,0,1,4-4H200a4,4,0,0,1,4,4v84H52ZM220,192a4,4,0,0,1-4,4H40a4,4,0,0,1-4-4V180H220ZM156,96a12,12,0,0,1-12,12H112a12,12,0,0,1,0-24h32A12,12,0,0,1,156,96Z',
  phone: 'M176,12H80A28,28,0,0,0,52,40V216a28,28,0,0,0,28,28h96a28,28,0,0,0,28-28V40A28,28,0,0,0,176,12ZM76,76H180V180H76Zm4-40h96a4,4,0,0,1,4,4V52H76V40A4,4,0,0,1,80,36Zm96,184H80a4,4,0,0,1-4-4V204H180v12A4,4,0,0,1,176,220Z',
  sort: 'M120.49,167.51a12,12,0,0,1,0,17l-32,32a12,12,0,0,1-17,0l-32-32a12,12,0,1,1,17-17L68,179V48a12,12,0,0,1,24,0V179l11.51-11.52A12,12,0,0,1,120.49,167.51Zm96-96-32-32a12,12,0,0,0-17,0l-32,32a12,12,0,0,0,17,17L164,77V208a12,12,0,0,0,24,0V77l11.51,11.52a12,12,0,0,0,17-17Z',
  clock: 'M128,20A108,108,0,1,0,236,128,108.12,108.12,0,0,0,128,20Zm0,192a84,84,0,1,1,84-84A84.09,84.09,0,0,1,128,212Zm68-84a12,12,0,0,1-12,12H128a12,12,0,0,1-12-12V72a12,12,0,0,1,24,0v44h44A12,12,0,0,1,196,128Z',
  hdds: 'M208,36H48A20,20,0,0,0,28,56V200a20,20,0,0,0,20,20H208a20,20,0,0,0,20-20V56A20,20,0,0,0,208,36Zm-4,24v56H52V60ZM52,196V140H204v56ZM160,88a16,16,0,1,1,16,16A16,16,0,0,1,160,88Zm32,80a16,16,0,1,1-16-16A16,16,0,0,1,192,168Z',
  arrowDown: 'M208.49,152.49l-72,72a12,12,0,0,1-17,0l-72-72a12,12,0,0,1,17-17L116,187V40a12,12,0,0,1,24,0V187l51.51-51.52a12,12,0,0,1,17,17Z',
  arrowUp: 'M208.49,120.49a12,12,0,0,1-17,0L140,69V216a12,12,0,0,1-24,0V69L64.49,120.49a12,12,0,0,1-17-17l72-72a12,12,0,0,1,17,0l72,72A12,12,0,0,1,208.49,120.49Z',
  cpu: 'M156,88H100a12,12,0,0,0-12,12v56a12,12,0,0,0,12,12h56a12,12,0,0,0,12-12V100A12,12,0,0,0,156,88Zm-12,56H112V112h32Zm88-4H220V116h12a12,12,0,0,0,0-24H220V56a20,20,0,0,0-20-20H164V24a12,12,0,0,0-24,0V36H116V24a12,12,0,0,0-24,0V36H56A20,20,0,0,0,36,56V92H24a12,12,0,0,0,0,24H36v24H24a12,12,0,0,0,0,24H36v36a20,20,0,0,0,20,20H92v12a12,12,0,0,0,24,0V220h24v12a12,12,0,0,0,24,0V220h36a20,20,0,0,0,20-20V164h12a12,12,0,0,0,0-24Zm-36,56H60V60H196Z',
  thermo: 'M212,52a32,32,0,1,0,32,32A32,32,0,0,0,212,52Zm0,40a8,8,0,1,1,8-8A8,8,0,0,1,212,92ZM160,56A52,52,0,0,0,56,56v94.69a64,64,0,1,0,104,0ZM108,228a40,40,0,0,1-30.91-65.39A12,12,0,0,0,80,154.78V56a28,28,0,0,1,56,0v98.77a12,12,0,0,0,2.77,7.68A40,40,0,0,1,108,228Zm24-40a24,24,0,1,1-36-20.78V92a12,12,0,0,1,24,0v75.22A24,24,0,0,1,132,188Z',
  memory: 'M232,52H24A20,20,0,0,0,4,72V200a12,12,0,0,0,24,0V188H48v12a12,12,0,0,0,24,0V188H92v12a12,12,0,0,0,24,0V188h24v12a12,12,0,0,0,24,0V188h20v12a12,12,0,0,0,24,0V188h20v12a12,12,0,0,0,24,0V72A20,20,0,0,0,232,52ZM28,76H228v88H28Zm92,64V100a12,12,0,0,0-12-12H56a12,12,0,0,0-12,12v40a12,12,0,0,0,12,12h52A12,12,0,0,0,120,140ZM96,128H68V112H96Zm52,24h52a12,12,0,0,0,12-12V100a12,12,0,0,0-12-12H148a12,12,0,0,0-12,12v40A12,12,0,0,0,148,152Zm12-40h28v16H160Z',
  folderPlus: 'M216,68H133.39l-26-29.29a20,20,0,0,0-15-6.71H40A20,20,0,0,0,20,52V200.62A19.41,19.41,0,0,0,39.38,220H216.89A19.13,19.13,0,0,0,236,200.89V88A20,20,0,0,0,216,68ZM90.61,56l10.67,12H44V56ZM212,196H44V92H212Zm-72-76v12h12a12,12,0,0,1,0,24H140v12a12,12,0,0,1-24,0V156H104a12,12,0,0,1,0-24h12V120a12,12,0,0,1,24,0Z',
  pencil: 'M230.14,70.54,185.46,25.85a20,20,0,0,0-28.29,0L33.86,149.17A19.85,19.85,0,0,0,28,163.31V208a20,20,0,0,0,20,20H92.69a19.86,19.86,0,0,0,14.14-5.86L230.14,98.82a20,20,0,0,0,0-28.28ZM91,204H52V165l84-84,39,39ZM192,103,153,64l18.34-18.34,39,39Z',
  arrowsLR: 'M216.49,184.49l-32,32a12,12,0,0,1-17-17L179,188H48a12,12,0,0,1,0-24H179l-11.52-11.51a12,12,0,0,1,17-17l32,32A12,12,0,0,1,216.49,184.49Zm-145-64a12,12,0,0,0,17-17L77,92H208a12,12,0,0,0,0-24H77L88.49,56.49a12,12,0,0,0-17-17l-32,32a12,12,0,0,0,0,17Z',
  listIcon: 'M228,128a12,12,0,0,1-12,12H40a12,12,0,0,1,0-24H216A12,12,0,0,1,228,128ZM40,76H216a12,12,0,0,0,0-24H40a12,12,0,0,0,0,24ZM216,180H40a12,12,0,0,0,0,24H216a12,12,0,0,0,0-24Z',
  dots: 'M144,128a16,16,0,1,1-16-16A16,16,0,0,1,144,128ZM60,112a16,16,0,1,0,16,16A16,16,0,0,0,60,112Zm136,0a16,16,0,1,0,16,16A16,16,0,0,0,196,112Z',
  checks: 'M79.51,144.49a12,12,0,1,1,17-17L112,143l47.51-47.52a12,12,0,0,1,17,17l-56,56a12,12,0,0,1-17,0ZM228,48V208a20,20,0,0,1-20,20H48a20,20,0,0,1-20-20V48A20,20,0,0,1,48,28H208A20,20,0,0,1,228,48Zm-24,4H52V204H204Z',
  pulse: 'M244,128a12,12,0,0,1-12,12H207.42l-36.69,73.37A12,12,0,0,1,160,220h-.6a12,12,0,0,1-10.61-7.72L95,71.15,66.92,133A12,12,0,0,1,56,140H24a12,12,0,0,1,0-24H48.27L85.08,35a12,12,0,0,1,22.13.7l54.28,142.46,27.78-55.56A12,12,0,0,1,200,116h32A12,12,0,0,1,244,128Z',
};
for (const [k, d] of Object.entries(PH_WEB)) ICON[k] = ph(d);

// ---------- Talking to the console ----------

let V;
let ALL = [];
let BY_ID = new Map();
// What pages asked of the console, by what they asked; dropped when it may have changed.
const CACHE = new Map();
const ASKING = new Set();

let misses = 0;
async function api(path, opts = {}, poll = false) {
  let r;
  try {
    r = await fetch(path, { credentials: 'same-origin', ...opts });
  } catch {
    // A poll may miss a beat (the Wi-Fi shares its radio with the pad); anything else means the console is gone.
    if (!poll || ++misses >= 3) { V.gone = true; render(); }
    throw new Error('gone');
  }
  misses = 0;
  const body = await r.json().catch(() => ({}));
  if (r.status === 401 && path !== '/api/login') { V.login = true; render(); }
  if (r.status === 429) { V.blocked = true; render(); }
  if (!r.ok) throw new Error(said(body.error) || T('Błąd {0}', r.status));
  return body;
}
const post = (path, fields = {}) => api(path, { method: 'POST', headers: { 'Content-Type': 'application/x-www-form-urlencoded' }, body: new URLSearchParams(fields) });

// What a page needs and has not got: asked once, the page drawn again when it comes; null until then.
function ask(key, url) {
  if (CACHE.has(key)) return CACHE.get(key);
  if (!ASKING.has(key)) {
    ASKING.add(key);
    api(url).then(v => CACHE.set(key, v)).catch(() => CACHE.set(key, { error: true })).finally(() => { ASKING.delete(key); render(); });
  }
  return null;
}
const forget = prefix => { for (const k of CACHE.keys()) if (k.startsWith(prefix)) CACHE.delete(k); };

// The console's state: every game with a stable id, its facts by the short names the page draws with.
function absorb(S) {
  const fresh = new Set(S.events.filter(e => e.kind === 'added').map(e => e.file));
  ALL = S.games.map(g => ({ ...g, id: hashOf(`${g.dir}/${g.file}`).toString(36), t: g.title, kb: g.size / 1024, y: g.year, dev: g.developer, pub: g.publisher, g: g.genre, p: g.players, isNew: fresh.has(g.file) }));
  BY_ID = new Map(ALL.map(g => [g.id, g]));
  V.S = S;
  V.at = Date.now();
}
async function load() {
  const S = await api('/api/state');
  absorb(S);
  Object.assign(V, { login: false, gone: false, blocked: false });
  render();
}
const lib = () => ALL;
const byId = id => BY_ID.get(id) ?? null;
// A moment of this server's own clock (its seconds since the screen opened) on the browser's.
const clockOf = at => new Date(V.at - (V.S.up - at) * 1000).toLocaleTimeString(LANG, { hour: '2-digit', minute: '2-digit' });
const sysOf = id => SYSTEMS.find(s => s.id === id);
const SYSTEMS = activeConsoles().map(c => ({ ...c }));

function dl(url) {
  const a = document.createElement('a');
  a.href = url;
  a.download = '';
  document.body.append(a);
  a.click();
  a.remove();
}
// A download that needs more than a request line can hold (the console reads 16 KB of header): the fields go in a
// form, which the browser answers by saving the file. A hidden frame takes the page the form would load, so it never
// replaces this one.
function dlForm(url, fields) {
  let frame = document.getElementById('dl-frame');
  if (!frame) {
    frame = document.createElement('iframe');
    frame.id = frame.name = 'dl-frame';
    frame.hidden = true;
    document.body.append(frame);
  }
  const form = document.createElement('form');
  Object.assign(form, { method: 'post', action: url, target: 'dl-frame', hidden: true });
  for (const [name, value] of Object.entries(fields)) {
    const input = document.createElement('input');
    Object.assign(input, { type: 'hidden', name, value });
    form.append(input);
  }
  document.body.append(form);
  form.submit();
  form.remove();
}
function toast(text, icon = 'check') {
  document.querySelector('.toast')?.remove();
  const t = document.createElement('div');
  t.className = 'toast';
  t.innerHTML = `${ICON[icon]}<span>${esc(text)}</span>`;
  document.body.append(t);
  setTimeout(() => t.remove(), 3200);
}
const fail = err => { if (err.message !== 'gone') toast(err.message, 'warn'); };
// On the console the page is plain HTTP, where the browser has no clipboard API.
function copyText(s) {
  if (navigator.clipboard && window.isSecureContext) return navigator.clipboard.writeText(s);
  const a = document.createElement('textarea');
  a.value = s;
  document.body.append(a);
  a.select();
  document.execCommand('copy');
  a.remove();
  return Promise.resolve();
}

// ---------- Long tasks: box art, the games known again, the cloud, RetroAchievements ----------

const JOB_DONE = {
  covers: j => { const [, got = 0, none = 0] = j.said.split(' '); return T('Okładki: nowych {0}, bez okładki w libretro {1}', got, none); },
  games: j => { const [, found = 0, unknown = 0] = j.said.split(' '); return T('Karta przeszukana: rozpoznanych {0}, nierozpoznanych {1}', found, unknown); },
  sync: () => T('Zapisy wysłane do chmury'),
  rafetch: j => { const [, sets = 0] = j.said.split(' '); return T('Zestawy pobrane: gier z zestawem {0}', sets); },
  rasend: j => { const [, sent = 0] = j.said.split(' '); return T('Wysłano odblokowań: {0}', sent); },
};
async function jobStart(kind) {
  try {
    await post('/api/job', { kind });
    V.job = { kind, running: true, i: 0, n: 0 };
    render();
    jobPoll();
  } catch (err) { fail(err); }
}
async function jobPoll() {
  try {
    V.job = await api('/api/job', {}, true);
  } catch { setTimeout(jobPoll, 1500); return; }
  if (V.job.running) { render(); setTimeout(jobPoll, 700); return; }
  const j = V.job;
  V.job = null;
  forget('ra');
  if (j.failed) toast(said(j.said) || T('Konsola nie dokończyła zadania'), 'warn');
  else toast(JOB_DONE[j.kind]?.(j) ?? T('Gotowe'), 'check');
  load().catch(() => {});
}
const jobPct = () => (V.job && V.job.n ? Math.round(V.job.i / V.job.n * 100) : 0);
const jobBusy = kind => V.job?.running && V.job.kind === kind;
const jobButton = (kind, icon, label) => (jobBusy(kind)
  ? `<span class="q-st">${jobPct()} %<span class="meter"><i style="width:${jobPct()}%"></i></span></span>`
  : `<button class="btn btn-s" data-job="${kind}"${V.job?.running ? ' disabled' : ''}>${ICON[icon]}${label}</button>`);

// ---------- Small pieces of the page ----------

const con = (s, cls = '') => `<img class="con${cls ? ` ${cls}` : ''}" src="img/${s.id}.webp" alt="" loading="lazy">`;
const coverUrl = g => `/api/cover?${query({ dir: g.dir, file: g.file, v: g.cover })}`;
const cover = (g, cls = '') => (g.cover
  ? `<span class="cover ${cls}"><img src="${coverUrl(g)}" alt="" loading="lazy" onerror="this.parentNode.classList.add('no-art');this.remove()"><span class="fallback">${esc(g.t)}</span></span>`
  : `<span class="cover no-art ${cls}"><span class="fallback">${esc(g.t)}</span></span>`);

// Prefer a whole multiple, then half scale. On narrow screens even half a GameCube frame may not fit.
function screen(g, slot, w = 320, h = 240, fluid = false, frame = true) {
  const box = `--sw:${fluid ? '100%' : `${w}px`};--sh:${h}px`;
  if (!frame) return `<span class="screen is-blank" style="${box}">${T('Klatka powstanie przy wyjściu z gry')}</span>`;
  return `<span class="screen" style="${box}"><img src="/api/frame?${query({ dir: g.dir, file: g.file, slot })}" alt="" onload="fitFrame(this)" onerror="this.parentNode.classList.add('is-blank');this.remove()"><span class="scale"></span></span>`;
}
function fitFrame(img) {
  const box = img.parentNode;
  const k = Math.min(box.clientWidth / img.naturalWidth, box.clientHeight / img.naturalHeight);
  const s = k >= 1 ? Math.floor(k) : k > 0 && k < 0.5 ? k : 0.5;
  img.style.setProperty('--fw', `${img.naturalWidth * s}px`);
  img.style.setProperty('--fh', `${img.naturalHeight * s}px`);
  const scale = s < 0.5 ? `${Math.round(s * 100)}%` : s === 0.5 ? '½×' : `${s}×`;
  box.querySelector('.scale').textContent = `${scale} · ${img.naturalWidth}×${img.naturalHeight}`;
}

// A file's console as its extension says: for the card's ghost blocks while it is on its way. An archive or a disc
// image goes by what is in it, which is known once it is there.
function guessSys(name) {
  const low = name.toLowerCase();
  if (isArchive(name) || /\.(iso|img|mdf|bin|chd|rvz)$/.test(low)) return null;
  return SYSTEMS.find(s => low.endsWith(`.${s.exts[0]}`)) ?? SYSTEMS.find(s => s.exts.some(x => low.endsWith(`.${x}`))) ?? null;
}

const armed = key => V.armed === key;
const armText = (key, plain) => (armed(key) ? T('Na pewno? Kliknij jeszcze raz') : plain);

// ---------- The upload queue ----------

// Files from this page, one at a time as the console writes them to the card.
function queueStatus(f) {
  if (f.state === 'up') return `<span class="q-st">${T('{0} · wgrywam {1} %', size(f.kb), Math.round(f.p * 100))}<span class="meter"><i style="width:${Math.round(f.p * 100)}%"></i></span></span>`;
  if (f.state === 'wait') return `<span class="q-st">${T('{0} · w kolejce', size(f.kb))}</span>`;
  if (f.state === 'err') return `<span class="q-st err">${ICON.close}${esc(f.err)}</span>`;
  const r = f.res;
  if (r.to === 'console') {
    const how = { wyborze: 'Wybrano ręcznie', archiwum: 'Rozpoznano po zawartości archiwum', zawartości: 'Rozpoznano po zawartości pliku' }[r.how] ?? 'Rozpoznano po rozszerzeniu';
    return `<span class="q-st ok">${ICON.check}${T(how)}: ${esc(r.title)} · ${esc(sysOf(r.sys)?.name ?? r.sys)}</span>`;
  }
  if (r.to === 'part') return `<span class="q-st ok">${ICON.check}${T('Dalsza część archiwum · obok jego pierwszej części')}</span>`;
  if (r.to === 'track') return `<span class="q-st ok">${ICON.check}${T('Ścieżka płyty PlayStation · obok jej pliku .cue')}</span>`;
  // Gone from unsorted/: a disc's .cue that came after took it as its track.
  if (!V.S.unsorted.some(u => u.file === f.name)) return `<span class="q-st ok">${ICON.check}${T('Ścieżka płyty · obok jej pliku .cue')}</span>`;
  return `<span class="q-st warn">${ICON.warn}${T('Nie rozpoznano. Czeka w unsorted/ na wybór konsoli.')}</span>`;
}
const queueDest = f => {
  if (f.state !== 'done') return '';
  const dir = f.res.to === 'unsorted' ? 'unsorted' : f.res.to === 'track' ? (sysOf('ps1') ? 'ps1' : '') : f.res.sys;
  return dir ? `<span class="dest">${ICON.arrowRight}${esc(dir)}/</span>` : '';
};
function queueRows(dest = false) {
  if (!V.queue.length) return '';
  return `<div class="list queue">${V.queue.map((f, i) => {
    const g = f.state === 'done' && f.res.to === 'console' ? ALL.find(x => x.sys === f.res.sys && x.file === f.name) : null;
    const ic = g?.cover ? `<span class="q-ic"><img src="${coverUrl(g)}" alt="" onerror="this.remove()"></span>` : `<span class="q-ic">${ICON.file}</span>`;
    return `<div class="row${f.state === 'err' ? ' is-refused' : ''}" data-q="${i}">${ic}<div class="row-t"><span class="q-name">${esc(f.name)}</span>${queueStatus(f)}</div>${dest ? queueDest(f) : ''}</div>`;
  }).join('')}</div>`;
}
const queueSummary = () => {
  const q = V.queue;
  const left = q.filter(f => f.state === 'up' || f.state === 'wait');
  return { left: left.length, total: q.length, cur: q.find(f => f.state === 'up'), done: q.length - left.length };
};
function dropZone(compact = false) {
  const big = phone.matches ? (compact ? T('Wybierz więcej plików') : T('Wybierz pliki z telefonu')) : compact ? T('Upuść więcej plików albo kliknij') : T('Przeciągnij gry tutaj');
  return `<label class="drop${compact ? ' is-compact' : ''}" for="files" data-drop>${ICON.upload}<b>${big}</b>
    <p>${phone.matches ? '' : T('albo kliknij, żeby wybrać pliki. ')}${T('Konsola rozpozna każdą grę i odłoży ją do folderu jej konsoli.')}</p>
    <small>${T('ROM-y, także w archiwach .zip, .rar i .7z, obrazy płyt PlayStation (.chd, .cue z .bin, .iso, .img, .pbp), PS2 (.iso, .chd, .elf), PSP (.iso), Xbox (.iso, .xiso, .xbe), Sega Saturn (.iso, .bin, .chd), GameCube (.gcm, .rvz, .iso), Dreamcast (.chd), Sega CD (.scd, .iso, .bin, .img), PC Engine CD (.pcecd, .iso) i kartridże PICO-8 (.p8.png). Programy homebrew dla 3DS i Wii wgraj jako .3dsx i .dol. Gry Nintendo DS (.nds, .srl) wgraj bez archiwum. Do gier Sufami Turbo i Satellaview dołącz odpowiednio sufami.rom lub bsx.rom.')}</small></label>`;
}
// Only the queue's own rows change while a file goes, so a choice in progress elsewhere on the page stays.
function drawProgress(f) {
  const i = V.queue.indexOf(f);
  const row = document.querySelector(`[data-q="${i}"] .q-st`);
  if (row) row.outerHTML = queueStatus(f);
  document.querySelectorAll('[data-live="up"]').forEach(el => { el.innerHTML = sideUp(); });
  document.querySelectorAll('[data-live="now-up"]').forEach(el => { el.innerHTML = nowUp(); });
}
function addFiles(files) {
  // A new batch when nothing is on its way: the TV counts "1 of N" within it.
  if (!V.queue.some(f => f.state === 'up' || f.state === 'wait')) V.batch = V.queue.length;
  for (const file of files) V.queue.push({ file, name: file.name, kb: file.size / 1024, state: 'wait', p: 0 });
  // On Karta they stay in view: Teraz beside the table lists them and the bar grows their ghost blocks.
  if (V.page === 'karta' && !phone.matches) { if (V.path) go(''); else render(); } else if (V.page !== 'wgraj') go('wgraj'); else render();
  pump();
}
// One file at a time, as the console writes them to the card; the state again after the last.
function pump() {
  if (V.queue.some(f => f.state === 'up')) return;
  const f = V.queue.find(x => x.state === 'wait');
  if (!f) { load().catch(() => {}); return; }
  if (isBios(f.name)) {
    Object.assign(f, { state: 'err', err: T('To BIOS, a Sol go nie potrzebuje: plik nie trafił na kartę.') });
    render();
    pump();
    return;
  }
  Object.assign(f, { state: 'up', p: 0 });
  render();
  const i = V.queue.indexOf(f) - V.batch + 1;
  const n = V.queue.length - V.batch;
  const x = new XMLHttpRequest();
  x.open('PUT', `/api/upload?${query({ name: f.name, i, n })}`);
  x.upload.onprogress = ev => { if (ev.lengthComputable) { f.p = ev.loaded / ev.total; drawProgress(f); } };
  x.onload = () => {
    let body = {};
    try { body = JSON.parse(x.responseText); } catch { /* not JSON: the status says it */ }
    if (x.status === 200) Object.assign(f, { state: 'done', res: body });
    else Object.assign(f, { state: 'err', err: said(body.error) || T('Błąd {0}', x.status) });
    if (x.status === 401) V.login = true;
    load().catch(() => {}).finally(pump);
  };
  x.onerror = () => { Object.assign(f, { state: 'err', err: T('Połączenie z konsolą przerwane') }); render(); pump(); };
  x.send(f.file);
}

// A system update: straight into the console's other slot as it goes; then it restarts.
function sendUpdate(file) {
  V.update = { name: file.name, p: 0 };
  render();
  const x = new XMLHttpRequest();
  x.open('PUT', '/api/update');
  x.upload.onprogress = ev => { if (ev.lengthComputable) { V.update.p = ev.loaded / ev.total; render(); } };
  x.onload = () => {
    let body = {};
    try { body = JSON.parse(x.responseText); } catch { /* not JSON: the status says it */ }
    if (x.status === 200) V.update.version = body.version || T('nowy system');
    else V.update.err = said(body.error) || T('Błąd {0}', x.status);
    render();
  };
  x.onerror = () => { V.update.err = T('Połączenie z konsolą przerwane'); render(); };
  x.send(file);
}

// ---------- Things waiting on the owner ----------

const pickOptions = () => `<option value="">${T('Wybierz konsolę')}</option>${SYSTEMS.map(s => `<option value="${s.id}">${s.name}</option>`).join('')}`;

function waitingRows() {
  const rows = [];
  for (const f of V.S.unsorted) {
    rows.push(`<div class="row"><span class="row-ic is-accent">${ICON.warn}</span><div class="row-t"><b>${T('{0} czeka w unsorted/', esc(f.file))}</b>
      <span>${T('Konsola nie poznała pliku po rozszerzeniu. Wybierz konsolę, a plik trafi do jej folderu.')}</span></div>
      <div class="row-btns"><select class="select" data-place="${esc(f.file)}" aria-label="${T('Konsola dla {0}', esc(f.file))}">${pickOptions()}</select></div></div>`);
  }
  const check = lib().filter(g => g.how === 'none' || g.how === 'name').length;
  if (check) rows.push(`<div class="row"><span class="row-ic is-accent">${ICON.search}</span><div class="row-t"><b>${plural(check, 'gra czeka', 'gry czekają', 'gier czeka')} ${T('na sprawdzenie')}</b>
      <span>${T('Spoza baz albo rozpoznane tylko po nazwie pliku. Wybierz, która to gra, a dostanie tytuł, rok i okładkę.')}</span></div>
      <div class="row-btns"><a class="btn btn-s" href="${href('dane')}">${T('Sprawdź')}</a></div></div>`);
  const w = V.S.cloud ? V.S.cloudWait : 0;
  if (w) {
    const titles = lib().filter(g => g.wait).slice(0, 2).map(g => esc(g.t)).join(', ');
    rows.push(`<div class="row"><span class="row-ic is-accent">${ICON.cloudUp}</span><div class="row-t"><b>${plural(w, 'zapis nie jest', 'zapisy nie są', 'zapisów nie jest')} ${T('jeszcze w chmurze')}</b>
      <span>${titles}. ${T('Wi-Fi jest teraz włączone, więc można je wysłać od razu.')}</span></div>
      <div class="row-btns">${jobButton('sync', 'cloudUp', T('Wyślij teraz'))}</div></div>`);
  }
  if (V.S.ra && V.S.raWait) rows.push(`<div class="row"><span class="row-ic is-accent">${ICON.trophy}</span><div class="row-t"><b>${plural(V.S.raWait, 'odblokowanie czeka', 'odblokowania czekają', 'odblokowań czeka')} ${T('na RetroAchievements')}</b>
      <span>${T('Zdobyte bez sieci. Pójdą przy najbliższym połączeniu albo teraz.')}</span></div>
      <div class="row-btns">${jobButton('rasend', 'trophy', T('Wyślij'))}</div></div>`);
  if (mcpWaiting()) rows.push(`<div class="row"><span class="row-ic is-accent">${ICON.plug}</span><div class="row-t"><b>${T('Zmiany do zatwierdzenia ({0})', mcpWaiting())}</b></div><div class="row-btns"><a class="btn btn-s" href="${href('dane')}">${T('Sprawdź')}</a></div></div>`);
  return rows;
}

// ---------- A game: head, tabs, saves, achievements, facts ----------

const gameParams = g => ({ dir: g.dir, file: g.file });
const saveCount = g => (g.qr ? 1 : 0) + (g.sram ? 1 : 0) + g.states;
const experimentalCore = g => [
  'ps2', 'psp', 'xbox', 'sg1000', 'sgx', 'a2600', 'segacd', 'pcecd', 'mars',
  'neogeo', 'a7800', 'lynx', 'ws', 'vb', 'n3ds', 'wii',
].includes(g.sys);
const sharedStorage = g => g.sys === 'gamecube' || g.sys === 'psp';
const raOf = g => (V.S.ra && !experimentalCore(g) ? raOverview()?.games.find(x => x.dir === g.dir && x.file === g.file) ?? null : null);
const raOverview = () => (V.S.ra ? ask('ra:overview', '/api/ra/overview') : null);
const raHistory = () => (V.S.ra ? ask('ra:history', '/api/ra/history') : null);

function gameHead(g) {
  const flags = [g.qr && `<span class="flag">${ICON.pause}Quick Resume</span>`, g.isNew && `<span class="new-tag">${T('Nowa')}</span>`].filter(Boolean).join('');
  const meta = [sysOf(g.sys).name, g.y, g.dev].filter(Boolean).join(' · ');
  return `<div class="g-head">${cover(g)}<div class="g-title"><h1>${esc(g.t)}</h1><p class="g-meta">${esc(meta)}</p>
    ${experimentalCore(g) ? `<p class="g-meta">${T('Eksperymentalna obsługa gier na {0}. Nie wszystkie gry działają poprawnie.', sysOf(g.sys).short)}</p>` : ''}
    ${g.sys === 'n3ds' ? `<p class="g-meta">${T('Przytrzymaj LT i użyj krzyżaka, aby poruszać rysikiem. RT dotyka dolnego ekranu.')}</p>` : ''}
    ${g.sys === 'nds' ? `<p class="g-meta">${T('Poruszaj rysikiem gałkami lub przytrzymaj LT i użyj krzyżaka. Naciśnij RT, aby dotknąć ekranu.')}</p>` : ''}
    ${g.sys === 'gamecube' ? `<p class="g-meta">${T('Obsługa GameCube jest eksperymentalna. Szybkość zależy od gry i urządzenia. Niektóre gry mogą działać wolno lub się nie uruchomić.')}</p>` : ''}
    ${g.sys === 'dc' ? `<p class="g-meta">${T('Obsługa Dreamcasta jest eksperymentalna. Gry mogą zwalniać lub się nie uruchomić.')}</p>` : ''}
    ${flags ? `<div class="g-flags">${flags}</div>` : ''}
    <div class="g-actions"><button class="btn btn-s" data-fav="${g.id}" aria-pressed="${!!g.fav}">${g.fav ? ICON.star : ICON.starLine}${T('Galeria Sław')}</button>
      <button class="btn btn-s" data-hide="${g.id}" aria-pressed="${!!g.hidden}">${ICON.eyeOff}${g.hidden ? T('Ukryta na konsoli') : T('Ukryj na konsoli')}</button></div></div></div>`;
}

function gameTabs(g) {
  const r = raOf(g);
  const ach = r ? `${r.got}/${r.total}` : '';
  const tabs = [['zapisy', T('Zapisy'), saveCount(g) || ''], ['osiagniecia', T('Osiągnięcia'), ach], ['informacje', T('Informacje'), '']];
  return `<div class="capsule g-tabs" role="tablist">${tabs.map(([id, name, n]) =>
    `<button class="tab${V.tab === id ? ' is-on' : ''}" role="tab" aria-selected="${V.tab === id}" data-tab="${id}">${name}${n !== '' ? ` <span class="n">${n}</span>` : ''}</button>`).join('')}</div>`;
}

const saveLine = (ic, text) => `<span class="save-line">${ICON[ic]}${text}</span>`;
const cloudLine = wait => (!V.S.cloud ? '' : wait ? `<span class="save-line"><span class="g-accent">${ICON.cloudUp}</span>${T('Czeka na chmurę')}</span>` : saveLine('cloud', T('W chmurze')));
const saveUrl = (g, slot) => `/api/save?${query({ ...gameParams(g), slot })}`;
const delSave = (g, slot) => `<button class="btn btn-s btn-danger" data-del-save="${g.id}|${esc(slot)}">${ICON.trash}${armText(`save:${g.id}:${slot}`, T('Usuń'))}</button>`;

function savesHtml(g, narrow = false) {
  const s = ask(`saves:${g.id}`, `/api/saves?${query(gameParams(g))}`);
  if (!s) return `<div class="empty">${T('Czytam zapisy…')}</div>`;
  const sharedCard = sharedStorage(g);
  const dc = g.sys === 'dc';
  const ps2 = g.sys === 'ps2';
  const xbox = g.sys === 'xbox';
  const note = dc ? T('Każda gra ma własną kartę VMU. Wczytanie stanu lub Quick Resume przywraca zawartość karty z chwili zapisu, nawet jeśli później wgrasz inną kartę.')
    : ps2 ? T('Każda gra ma własną kartę pamięci PS2 (.ps2). Wczytanie stanu lub Quick Resume przywraca zawartość karty z chwili zapisu.')
    : xbox ? T('Każda gra ma własną partycję E: na dysku konsoli Xbox. Wczytanie stanu lub Quick Resume przywraca zawartość partycji z chwili zapisu.') : '';
  const storageNote = note ? `<p class="note">${note}</p>` : '';
  const hasSram = !sharedCard && s.sram;
  const shared = g.sys === 'psp' ? `<div class="list"><div class="row"><span class="row-ic">${ICON.save}</span>
    <div class="row-t"><b>Memory Stick</b><span>${T('Gry PSP w tym profilu korzystają ze wspólnej karty Memory Stick. Każda gra ma osobne stany i Quick Resume.')}</span></div>
    ${V.S.pspStick ? `<div class="row-btns"><a class="btn btn-s" href="/api/fs/get?root=zapisy&amp;paths=psp" download>${ICON.download}${T('Pobierz dane PSP (.tar)')}</a></div>` : ''}</div></div>` : g.sys === 'gamecube' ? `<div class="list"><div class="row"><span class="row-ic">${ICON.save}</span>
    <div class="row-t"><b>${T('Karta pamięci GameCube')}</b><span>${T('Gry GameCube w tym profilu korzystają ze wspólnej karty pamięci. Pełna kopia zapasowa obejmuje kartę. Synchronizacja gier jej nie obejmuje.')}</span></div>
    ${V.S.gamecubeCard ? `<div class="row-btns"><a class="btn btn-s" href="/api/fs/get?root=zapisy&amp;paths=gamecube/card-a.raw" download>${ICON.download}${T('Pobierz kartę (.raw)')}</a></div>` : ''}</div></div>` : '';
  const upload = `<button class="btn btn-s" data-save-up="${g.id}|">${ICON.upload}${sharedCard ? T('Wgraj stan lub Quick Resume') : dc ? T('Wgraj kartę (.vmu), stan lub Quick Resume') : T('Wgraj zapis z komputera')}</button>`;
  if (!s.qr && !hasSram && !s.states?.length) return `${shared}${storageNote}<div class="empty">${sharedCard ? T('Ta gra nie ma jeszcze stanów ani Quick Resume.') : T('Ta gra nie ma jeszcze zapisów. Quick Resume zapisze ją sam, gdy z niej wyjdziesz, a stany zapiszesz w menu gry.')}
    <div class="row-btns" style="justify-content:center;margin-top:16px">${upload}</div></div>`;
  const qr = s.qr ? `<div class="save-qr">${screen(g, 'qr', 320, 240, narrow, s.qr.frame)}<div class="row-t"><h3>Quick Resume</h3>
      ${s.qr.played ? saveLine('clock', T('Grano {0}', dur(s.qr.played))) : ''}${saveLine('pause', T('Na karcie'))}${cloudLine(s.qr.wait)}
      <div class="row-btns"><button class="btn btn-s" data-dl="${esc(saveUrl(g, 'qr'))}">${ICON.download}${T('Pobierz')}</button>${delSave(g, 'qr')}</div></div></div>` : '';
  const card = g.sys === 'ps1' || dc || ps2;
  const medium = dc ? T('Karta VMU') : ps2 ? T('Karta pamięci PS2') : xbox ? T('Partycja E:') : card ? T('karta pamięci PlayStation') : T('bateria kartridża');
  const hint = dc ? T('Wgraj obraz karty VMU (.vmu) o rozmiarze 131 072 bajtów.')
    : ps2 ? T('Wgraj obraz karty PS2 (.ps2) o rozmiarze 8 650 752 bajtów.')
    : xbox ? T('Pliki zapisane na partycji E: przez tę grę.') : T('Ten sam plik, który gra zapisuje sama. Działa także w trybie hardcore.');
  const sram = hasSram ? `<section><div class="sec-h"><h2>${T('Zapis z gry')}</h2><p>${medium}</p></div>
      <div class="list"><div class="row"><span class="row-ic">${ICON.save}</span><div class="row-t"><b>${xbox ? T('Dane gry · {0}', bytes(s.sram.size)) : card ? T('Karta pamięci · {0}', bytes(s.sram.size)) : T('Zapis z kartridża · {0}', bytes(s.sram.size))}</b>
      <span>${hint}</span></div>
      <div class="row-btns"><button class="btn btn-s" data-dl="${esc(saveUrl(g, 'sram'))}">${ICON.download}${dc ? T('Pobierz kartę (.vmu)') : T('Pobierz')}</button><button class="btn btn-s" data-save-up="${g.id}|sram">${ICON.upload}${T('Zastąp')}</button>${delSave(g, 'sram')}</div></div></div></section>` : '';
  const states = s.states?.length ? `<section><div class="sec-h"><h2>${T('Stany')}</h2><p>${T('zapisane w menu gry')}</p></div><div class="states">${s.states.map(st => { const n = esc(st.slot.slice(6)); return `<div class="state">${screen(g, st.slot, 320, 240, true, st.frame)}
      <div class="state-t"><div><b>${T('Stan {0}', n)}</b>${st.played ? `<span>${T('Grano {0}', dur(st.played))}</span>` : ''}</div>${V.S.cloud && st.wait ? `<span class="wait-tag">${ICON.cloudUp}${T('chmura')}</span>` : ''}</div>
      <div class="row-btns"><button class="btn btn-s" data-dl="${esc(saveUrl(g, st.slot))}">${ICON.download}${T('Pobierz')}</button>${delSave(g, st.slot)}</div></div>`; }).join('')}</div></section>` : '';
  return `<div class="saves">${shared}${storageNote}${qr}${sram}${states}
    <div class="row-btns" style="justify-content:flex-start">${upload}<button class="btn btn-s btn-ghost" data-dl="${esc(saveUrl(g, 'all'))}">${ICON.download}${sharedCard ? T('Stany i Quick Resume (.tar)') : T('Wszystkie zapisy tej gry (.tar)')}</button></div></div>`;
}

function achHtml(g) {
  if (experimentalCore(g)) return `<div class="empty">${T('Sol nie obsługuje jeszcze osiągnięć w grach na {0}.', sysOf(g.sys).short)}</div>`;
  if (g.sys === 'dc') return `<div class="empty">${T('Sol nie obsługuje jeszcze osiągnięć Dreamcasta.')}</div>`;
  if (g.sys === 'gamecube') return `<div class="empty">${T('Sol nie obsługuje jeszcze osiągnięć GameCube.')}</div>`;
  if (!V.S.ra) return `<div class="empty">${T('Zaloguj się do RetroAchievements w ustawieniach konsoli, a tu pojawi się zestaw tej gry.')}
    <div class="row-btns" style="justify-content:center;margin-top:16px"><button class="btn btn-s" data-go-set="ra">${ICON.user}${T('Zaloguj się')}</button></div></div>`;
  const r = ask(`raset:${g.id}`, `/api/ra/set?${query(gameParams(g))}`);
  if (!r) return `<div class="empty">${T('Czytam zestaw…')}</div>`;
  if (r.state === 'unfetched') return `<div class="empty">${T('Zestawu tej gry nie ma jeszcze na karcie. Konsola pobierze je, gdy poprosisz.')}
    <div class="row-btns" style="justify-content:center;margin-top:16px">${jobButton('rafetch', 'download', T('Pobierz zestawy'))}</div></div>`;
  if (r.state !== 'set') return `<div class="empty">${g.sys === 'pico8' ? T('PICO-8 nie ma osiągnięć.') : T('RetroAchievements nie ma zestawu dla tego zrzutu gry. Inna wersja tej samej gry, na przykład z innego regionu, może go mieć.')}</div>`;
  const set = r.list;
  const got = set.filter(a => a.on);
  const pts = got.reduce((n, a) => n + a.points, 0);
  const all = set.reduce((n, a) => n + a.points, 0);
  const shown = set.filter(a => V.achFilter === 'all' || (V.achFilter === 'on' ? a.on : !a.on));
  const f = [['all', T('Wszystkie')], ['on', T('Zdobyte')], ['off', T('Do zdobycia')]];
  return `<div class="ach-sum"><div class="big">${got.length}<small> ${T('z {0}', set.length)}</small></div><div class="sub"><b style="color:var(--text)">${pts}</b> ${T('z {0} pkt · tryb zwykły', all)}</div>
      <div class="meter"><i style="width:${Math.round(got.length / set.length * 100)}%"></i></div>
      <p>${T('Zestaw z retroachievements.org dla tego zrzutu gry. Odblokowujesz je, grając na konsoli; tryb hardcore wybierasz na telewizorze.')}</p></div>
    <div class="chips" style="margin-bottom:12px">${f.map(([id, n]) => `<button class="chip${V.achFilter === id ? ' is-on' : ''}" data-ach="${id}">${n}</button>`).join('')}</div>
    <div class="list ach-list">${shown.map(a => `<div class="row${a.on ? '' : ' is-locked'}"><span class="badge${a.on ? '' : ' is-off'}">${a.on ? ICON.trophy : ICON.lock}</span>
      <div class="row-t"><b>${esc(a.title)}</b><span>${esc(a.description)}</span>${a.on === 2 ? `<span class="wait-tag">${ICON.cloudUp}${T('Zdobyte bez sieci, czeka na wysłanie')}</span>` : ''}</div><span class="pts${a.on ? ' is-on' : ''}">${T('{0} pkt', a.points)}</span></div>`).join('')}</div>`;
}

const HOW_SAYS = { crc: 'po sumie CRC (No-Intro)', named: 'po dokładnej nazwie z No-Intro', disc: 'po numerze płyty (Redump)', cart: 'kartridż PICO-8', name: 'po nazwie pliku', chosen: 'wybrana ręcznie', none: 'nierozpoznana' };

function factsHtml(g) {
  const info = ask(`game:${g.id}`, `/api/game?${query(gameParams(g))}`);
  if (!info) return `<div class="empty">${T('Czytam dane gry…')}</div>`;
  const locale = LANG === 'en' ? 'en' : 'pl';
  const genres = [...new Set(ALL.map(x => x.g).filter(Boolean))].sort((a, b) => a.localeCompare(b, locale));
  const input = (id, field, label, value, more = '') => `<div class="field"><label for="${id}">${T(label)}</label><input id="${id}" data-f="${field}" data-orig="${esc(value)}" value="${esc(value)}"${more}></div>`;
  const artLabel = g.own ? T('Własna okładka') : g.cover ? T('Z paczki okładek') : T('Bez okładki');
  const data = g.how === 'none' ? (g.edited ? T('z nazwy pliku, poprawione tutaj') : T('z nazwy pliku')) : `libretro-database${g.edited ? T(', poprawione tutaj') : ''}`;
  return `<form class="facts-form" id="facts" data-game="${g.id}"><div class="fields">
      ${input('f-t', 'title', 'Tytuł', g.t)}
      <div class="grid-2">${input('f-g', 'genre', 'Gatunek', g.g, ' list="f-genres"')}${input('f-y', 'year', 'Rok', g.y, ' inputmode="numeric" maxlength="4"')}
        ${input('f-p', 'players', 'Gracze', g.p, ' inputmode="numeric" maxlength="2"')}${input('f-dev', 'developer', 'Studio', g.dev)}${input('f-pub', 'publisher', 'Wydawca', g.pub)}</div>
      <datalist id="f-genres">${genres.map(x => `<option value="${esc(x)}">`).join('')}</datalist>
      <div class="field"><label for="f-about">${T('Opis')}</label><textarea id="f-about" data-f="about" data-orig="${esc(info.about)}" rows="5" placeholder="${T('Kilka zdań o grze. Pokażą się na stronie gry na konsoli.')}">${esc(info.about)}</textarea></div>
      <div class="form-foot"><button class="btn btn-danger" type="button" data-del-game="${g.id}">${ICON.trash}${armText(`game:${g.id}`, T('Usuń grę z karty'))}</button>
        <span class="row-btns">${g.edited ? `<button class="btn btn-ghost" type="button" data-facts-reset="${g.id}">${ICON.restart}${T('Dane z bazy')}</button>` : ''}<button class="btn btn-ink">${T('Zapisz')}</button></span></div></div>
    <div class="fields"><div class="field"><label>${T('Okładka')}</label><div class="art-edit">${cover(g)}<div class="art-t"><b>${artLabel}</b>
          <span>${T('PNG albo WebP. Upuść obraz na tę grę albo wybierz plik. Konsola nie nadpisze własnej okładki przy pobieraniu.')}</span>
          <div class="row-btns"><button class="btn btn-s" type="button" data-art-pick="${g.id}">${ICON.upload}${g.cover ? T('Zmień') : T('Wgraj')}</button>${g.own ? `<button class="btn btn-s btn-ghost" type="button" data-art-off="${g.id}">${ICON.restart}${T('Usuń własną')}</button>` : ''}</div></div></div></div>
      <dl class="facts"><dt>${T('Plik')}</dt><dd>${esc(g.file)}</dd><dt>${T('Folder')}</dt><dd>${esc(g.dir)}/</dd><dt>${T('Rozmiar')}</dt><dd>${size(g.kb)}</dd>
        <dt>${T('Rozpoznanie')}</dt><dd>${T(g.sys === 'nds' && g.how === 'name' ? 'po kodzie gry lub nazwie (No-Intro)' : HOW_SAYS[g.how])}${g.how === 'none' || g.how === 'name' ? ` · <a href="${href('dane')}">${T('sprawdź w Danych gier')}</a>` : ''}</dd>
        <dt>${T('Dane')}</dt><dd>${data}</dd></dl></div></form>`;
}

const tabBody = (g, narrow) => ({ zapisy: () => savesHtml(g, narrow), osiagniecia: () => achHtml(g), informacje: () => factsHtml(g) })[V.tab]();

// ---------- Settings (Konsola) ----------

const SET_SECS = [
  ['wifi', 'Sieć Wi-Fi', 'wifi'], ['chmura', 'Zapisy i chmura', 'cloud'], ['ra', 'RetroAchievements', 'trophy'],
  ['pady', 'Pady', 'pad'], ...(ON_HANDHELD ? [] : [['tv', 'Telewizor', 'tv']]), ['system', 'System', 'gear'], ['zasilanie', 'Zasilanie', 'power'],
];
const pads = () => ask('pads', '/api/pads');

function settingsHtml() {
  const S = V.S;
  const cloudRow = S.cloud
    ? `<span class="row-v">${esc(S.cloud.replace(/^https?:\/\//, ''))}</span><button class="btn btn-s" data-cloud-off>${T('Rozłącz')}</button>`
    : '<button class="btn btn-s" data-cloud-form="cf">Cloudflare</button>';
  const err = V.cloudErr ? `<div class="note-err">${ICON.warn}<span>${esc(V.cloudErr)}</span></div>` : '';
  const cloudForm = V.cloudForm ? `<form class="form-box" id="cf"><div class="grid-2"><div class="field"><label for="c-url">${T('Adres chmury')}</label><input id="c-url" placeholder="https://sol.example.workers.dev" required></div>
      <div class="field"><label for="c-token">Token</label><input id="c-token" type="password" autocomplete="off" required></div></div>${err}
      <p>${T('Własna chmura na Twoim koncie Cloudflare: zapisy nie trafiają nigdzie indziej. Konsola sprawdzi adres i token, zanim je zapisze.')}</p>
      <div class="btns"><button class="btn btn-ink">${T('Połącz')}</button><a class="btn" href="https://dash.cloudflare.com/" target="_blank" rel="noopener">${T('Panel Cloudflare')}</a><button class="btn btn-ghost" type="button" data-cloud-form="">${T('Anuluj')}</button></div></form>` : '';
  const raRow = S.ra
    ? `<span class="row-v">${esc(S.ra.user)} · ${T('{0} pkt', S.ra.points)}</span><button class="btn btn-s" data-ra-out>${T('Wyloguj')}</button>`
    : `<button class="btn btn-s" data-ra>${T('Zaloguj się')}</button>`;
  const raErr = V.raErr ? `<div class="note-err">${ICON.warn}<span>${esc(V.raErr)}</span></div>` : '';
  const raForm = V.raForm && !S.ra ? `<form class="form-box" id="ra"><div class="grid-2"><div class="field"><label for="r-user">${T('Login')}</label><input id="r-user" autocomplete="username" required></div>
      <div class="field"><label for="r-pass">${T('Hasło')}</label><input id="r-pass" type="password" autocomplete="current-password" required></div></div>${raErr}
      <p>${T('Hasło idzie prosto do RetroAchievements i nie zostaje na konsoli: karta trzyma tylko token logowania.')}</p>
      <div class="btns"><button class="btn btn-ink">${T('Zaloguj się')}</button><button class="btn btn-ghost" type="button" data-ra>${T('Anuluj')}</button></div></form>` : '';
  const cec = [['wake', 'Włączaj telewizor z konsolą', 'Pad budzi konsolę, a ona telewizor'], ['sleep', 'Usypiaj telewizor z konsolą', ''], ['input', 'Przełączaj wejście HDMI', 'Telewizor sam przechodzi na konsolę']]
    .map(([k, t, d]) => `<div class="row"><div class="row-t"><b>${T(t)}</b>${d ? `<span>${T(d)}</span>` : ''}</div><button class="switch${S.tv[k] ? ' is-on' : ''}" data-cec="${k}" role="switch" aria-checked="${S.tv[k]}" aria-label="${T(t)}"></button></div>`).join('');
  const padList = pads();
  const padRows = padList?.length ? padList.map((p, i) => `<div class="row"><span class="row-ic">${ICON.pad}</span><div class="row-t"><b>${T('Gracz {0}', i + 1)} · ${esc(p.name)}</b><span>${T('Bluetooth · połączony')}</span></div>${p.battery != null ? `<span class="row-v"><span class="g-good">${ICON.bat3}</span> ${p.battery} %</span>` : ''}</div>`).join('')
    : `<div class="row"><span class="row-ic">${ICON.padLine}</span><div class="row-t"><b>${T('Żaden pad nie jest połączony')}</b><span>${T('Pad z kablem działa, ale nie widać go tutaj.')}</span></div></div>`;
  const update = V.update ? `<div class="row"><span class="row-ic">${ICON.file}</span><div class="row-t"><b>${esc(V.update.name)}</b>${V.update.err ? `<span class="q-st err">${esc(V.update.err)}</span>`
    : V.update.version ? `<span class="q-st ok">${S.trial === false ? T('Wgrano {0}. Konsola uruchamia się z nim.', esc(V.update.version)) : T('Wgrano {0}. Konsola uruchamia się z nim na próbę.', esc(V.update.version))}</span>`
    : `<span class="q-st">${T('wgrywam')}<span class="meter"><i style="width:${Math.round(V.update.p * 100)}%"></i></span></span>`}</div></div>` : '';
  return `<div class="set"><div class="set-jump chips" aria-label="${T('Ustawienia')}">${SET_SECS.map(([id, n]) => `<a class="chip${V.setSec === id ? ' is-on' : ''}" href="${href(`konsola/${id}`)}" data-set="${id}">${T(n)}</a>`).join('')}</div>
    <div class="set-body">
      <section class="set-sec" id="set-wifi"><h2>${T('Sieć Wi-Fi')}</h2><p class="sub">${T('Konsola włącza Wi-Fi tylko na czas WebUI, okładek, chmury i aktualizacji, bo radio dzieli z padem.')}</p>
        <div class="list"><div class="row"><span class="row-ic"><span class="g-good">${ICON.wifi}</span></span><div class="row-t"><b>${S.wifi ? esc(S.wifi) : T('Kabel')}</b><span>sol.local${S.address ? ` · ${esc(S.address)}` : ''}</span></div></div>
          <div class="row"><div class="row-t"><span>${onScreen('Sieć zmienisz na telewizorze: Ustawienia, Sieć i aktualizacje. Po zmianie otwórz WebUI w nowej sieci.', 'Sieć zmienisz na konsoli: Ustawienia, Sieć i aktualizacje. Po zmianie otwórz WebUI w nowej sieci.')}</span></div></div></div></section>
      <section class="set-sec" id="set-chmura"><h2>${T('Zapisy i chmura')}</h2><p class="sub">${T('Kopia zapisów poza kartą, wysyłana po każdej grze, gdy jest sieć.')}</p>
        <div class="list"><div class="row"><span class="row-ic">${ICON.cloud}</span><div class="row-t"><b>${T('Chmura')}</b><span>${S.cloud ? (S.cloudWait ? `${plural(S.cloudWait, 'zapis czeka', 'zapisy czekają', 'zapisów czeka')} ${T('na wysłanie')}` : T('Synchronizacja zakończona')) : T('Wyłączona: zapisy są tylko na karcie')}</span></div><div class="row-btns">${cloudRow}</div></div>
          ${S.cloud && S.cloudWait ? `<div class="row"><span class="row-ic is-accent">${ICON.cloudUp}</span><div class="row-t"><b>${T('Wyślij teraz')}</b><span>${T('Bez czekania na następną grę.')}</span></div><div class="row-btns">${jobButton('sync', 'cloudUp', T('Wyślij'))}</div></div>` : ''}
          <div class="row"><span class="row-ic">${ICON.download}</span><div class="row-t"><b>${T('Kopia na ten komputer')}</b><span>${T('Zapisy z gier, Quick Resume i stany w jednym pliku .tar · {0}', bytes(S.savesSize))}</span></div><a class="btn btn-s" href="/api/saves.tar" download>${ICON.download}${T('Pobierz')}</a></div></div>${cloudForm}</section>
      <section class="set-sec" id="set-ra"><h2>RetroAchievements</h2><p class="sub">${onScreen('Osiągnięcia z retroachievements.org. Tryb zwykły albo hardcore wybierasz na telewizorze.', 'Osiągnięcia z retroachievements.org. Tryb zwykły albo hardcore wybierasz na konsoli.')}</p>
        <div class="list"><div class="row"><span class="row-ic">${ICON.user}</span><div class="row-t"><b>${T('Konto')}</b><span>${S.ra ? T('Zalogowano. Punkty z ostatniego połączenia z serwerem.') : T('Niezalogowano')}</span></div><div class="row-btns">${raRow}</div></div>
          ${S.raWait ? `<div class="row"><span class="row-ic is-accent">${ICON.trophy}</span><div class="row-t"><b>${T('Zaległe odblokowania')}</b><span>${plural(S.raWait, 'odblokowanie', 'odblokowania', 'odblokowań')}: ${T('zdobyte bez sieci')}</span></div>${jobButton('rasend', 'trophy', T('Wyślij'))}</div>` : ''}</div>${raForm}</section>
      <section class="set-sec" id="set-pady"><h2>${T('Pady')}</h2><p class="sub">${onScreen('Nowego pada parujesz na telewizorze, w Ustawieniach › Pady: wymaga przycisku na padzie.', 'Nowego pada parujesz na konsoli, w Ustawieniach › Pady: wymaga przycisku na padzie.')}</p>
        <div class="list">${padRows}</div></section>
      ${ON_HANDHELD ? '' : `<section class="set-sec" id="set-tv"><h2>${T('Telewizor (HDMI-CEC)')}</h2><div class="list">${cec}</div></section>`}
      <section class="set-sec" id="set-system"><h2>System</h2>
        <div class="list"><div class="row"><span class="row-ic">${ICON.info}</span><div class="row-t"><b>Sol ${esc(S.version)}</b><span>${esc(S.board)}${S.board ? ' · ' : ''}${T('karta {0}', bytes(S.total))}</span></div></div>
          <div class="row"><span class="row-ic">${ICON.upload}</span><div class="row-t"><b>${T('Aktualizacja z pliku')}</b><span>${S.trial === false
            ? T('Plik sol-update z wydania. Konsola wgra go obok obecnego systemu i uruchomi się z nim. Na tym urządzeniu nie ma jeszcze powrotu do obecnego systemu, gdyby nowy nie wstał.')
            : T('Plik sol-update z wydania. Konsola wgra go obok obecnego systemu i uruchomi się z nim na próbę: jeśli nie wstanie, wróci do obecnego.')}</span></div><button class="btn btn-s" data-update-pick>${ICON.upload}${T('Wgraj aktualizację')}</button></div>${update}</div></section>
      <section class="set-sec" id="set-zasilanie"><h2>${T('Zasilanie')}</h2>
        <div class="list"><div class="row"><span class="row-ic">${ICON.restart}</span><div class="row-t"><b>${T('Uruchom ponownie')}</b><span>${onScreen('Gry z Quick Resume wrócą z karty. Ta strona rozłączy się, a telewizor pokaże nowy kod, gdy otworzysz WebUI.', 'Gry z Quick Resume wrócą z karty. Ta strona rozłączy się, a konsola pokaże nowy kod, gdy otworzysz WebUI.')}</span></div><button class="btn btn-s" data-reboot>${armText('reboot', T('Uruchom ponownie'))}</button></div></div></section>
      <p class="credit">${T('Dane o grach:')} <a href="https://github.com/libretro/libretro-database" target="_blank" rel="noopener">libretro-database</a> (CC BY-SA 4.0).
        ${T('Okładki:')} <a href="https://github.com/libretro-thumbnails" target="_blank" rel="noopener">libretro-thumbnails</a>.</p>
    </div></div>`;
}

// ---------- Karta: the card to scale, the games, the inspector ----------

// What is on its way to each console's folder (the upload queue), in KB.
const incomingKb = () => { const inc = {}; for (const f of V.queue) if (f.state === 'up' || f.state === 'wait') { const s = guessSys(f.name); if (s) inc[s.id] = (inc[s.id] ?? 0) + f.kb; } return inc; };
const consolesWithGames = () => SYSTEMS.filter(s => lib().some(g => g.sys === s.id));

// One bar, of what is used: each console a block of its hue to scale, saves and covers in graphite, so even a
// cartridge console gets a block to click; a label only where it fits, a popover over any block (data-pop). A file on
// its way is a dashed ghost in its console's hue.
function cardBar() {
  const S = V.S;
  const libs = lib();
  const incoming = incomingKb();
  const savesKb = S.savesSize / 1024;
  const coversKb = S.mediaSize / 1024;
  const blocks = libs.reduce((n, g) => n + g.kb, 0) + savesKb + coversKb + Object.values(incoming).reduce((a, b) => a + b, 0);
  const gutter = innerWidth > 1200 ? 48 : innerWidth > 640 ? 24 : 16;
  const side = innerWidth > 1300 ? 248 : innerWidth > 900 ? 72 : 0;
  const barW = document.querySelector('.cardbar')?.clientWidth || Math.min(innerWidth - side, 1600) - 2 * gutter;
  const label = (kb, n, sub) => (kb / Math.max(1, blocks) * barW > 76 ? `<span>${n}<small>${sub}</small></span>` : '');
  const segs = [];
  for (const s of SYSTEMS) {
    const games = libs.filter(g => g.sys === s.id);
    const kb = games.reduce((n, g) => n + g.kb, 0);
    if (games.length) segs.push(`<button class="seg${s.ink ? ' is-ink' : ''}${V.sys === s.id ? ' is-on' : ''}" style="flex:${kb} 0 0;--hue:${s.hue}" data-sys="${s.id}" data-pop="sys:${s.id}" aria-label="${s.name}: ${gry(games.length)}, ${size(kb)}" aria-pressed="${V.sys === s.id}">${label(kb, s.name, `${gry(games.length)} · ${size(kb)}`)}</button>`);
    if (incoming[s.id]) segs.push(`<span class="seg seg-ghost" style="flex:${incoming[s.id]} 0 0;--hue:${s.hue}" tabindex="0" data-pop="ghost:${s.id}" aria-label="${T('W drodze do {0}/: {1}', s.id, size(incoming[s.id]))}">${label(incoming[s.id], `+${size(incoming[s.id])}`, `→ ${s.id}/`)}</span>`);
  }
  if (S.savesSize) segs.push(`<span class="seg is-quiet" style="flex:${savesKb} 0 0" tabindex="0" data-pop="saves" aria-label="${T('Zapisy: {0}', size(savesKb))}">${label(savesKb, T('Zapisy'), size(savesKb))}</span>`);
  if (S.mediaSize) segs.push(`<span class="seg is-quiet" style="flex:${coversKb} 0 0" tabindex="0" data-pop="covers" aria-label="${T('Okładki: {0}', size(coversKb))}">${label(coversKb, T('Okładki'), size(coversKb))}</span>`);
  const html = segs.length ? `<div class="cardbar${V.sys !== 'all' ? ' has-pick' : ''}" role="group" aria-label="${T('Zajęte miejsce na karcie, według konsoli')}">${segs.join('')}</div>` : '';
  return { html, blocks };
}

// What a block's popover says, quietly.
function popHtml(key) {
  const [kind, id] = key.split(':');
  const { blocks } = cardBar();
  const head = (mark, name, kb, sub) => `<div class="pop-h">${mark}<b>${name}</b><span class="pop-kb">${size(kb)}</span></div><p class="pop-sub">${sub}</p>`;
  const facts = rows => `<dl>${rows.map(([t, d]) => `<div><dt>${t}</dt><dd>${d}</dd></div>`).join('')}</dl>`;
  const share = kb => { const p = kb / Math.max(1, blocks) * 100; return p < 0.1 ? T('mniej niż 0,1 %') : `${nf.format(p)} %`; };
  if (kind === 'sys') {
    const s = sysOf(id);
    const games = lib().filter(g => g.sys === id);
    const kb = games.reduce((n, g) => n + g.kb, 0);
    const withSaves = games.filter(saveCount).length;
    const played = games.reduce((n, g) => n + g.played, 0);
    return `${head(con(s), esc(s.name), kb, T('{0} · {1} zajętego miejsca', gry(games.length), share(kb)))}
      ${facts([[T('Średnio na grę'), size(kb / games.length)], [T('Z zapisami'), withSaves ? gry(withSaves) : '—'], [T('Grano'), played ? dur(played) : '—']])}
      <p class="pop-foot">${s.id}/ · ${s.exts.map(e => `.${e}`).join(' ')}</p>`;
  }
  if (kind === 'ghost') {
    const s = sysOf(id);
    const files = V.queue.filter(f => (f.state === 'up' || f.state === 'wait') && guessSys(f.name)?.id === id);
    const kb = files.reduce((n, f) => n + f.kb, 0);
    return `${head(con(s, 'is-ghost'), T('W drodze do {0}/', s.id), kb, T('{0} w kolejce na kartę', plural(files.length, 'plik', 'pliki', 'plików')))}
      ${facts(files.map(f => [esc(f.name), f.state === 'up' ? `${Math.round(f.p * 100)} %` : T('czeka')]))}`;
  }
  if (kind === 'saves') {
    const all = lib();
    const w = V.S.cloud ? V.S.cloudWait : 0;
    return `${head(`<span class="pop-ic">${ICON.save}</span>`, T('Zapisy'), V.S.savesSize / 1024, T('osobno od gier, w /data/users/…/saves'))}
      ${facts([['Quick Resume', gry(all.filter(x => x.qr).length)], [T('Zapisy z gier'), gry(all.filter(x => x.sram).length)],
        [T('Stany'), all.reduce((n, x) => n + x.states, 0)], [T('Chmura'), V.S.cloud ? (w ? plural(w, 'czeka', 'czekają', 'czeka') : T('wszystkie wysłane')) : T('wyłączona')]])}`;
  }
  return `${head(`<span class="pop-ic">${ICON.cards}</span>`, T('Okładki'), V.S.mediaSize / 1024, T('paczki konsol, które mają gry'))}
    <p class="pop-foot">${consolesWithGames().map(s => s.short).join(' · ')}</p>`;
}

// On a phone the bar is only a picture of the card, its blocks too thin to tap: the consoles are a row of chips.
const sysRow = () => (lib().length ? `<div class="sys-row" role="group" aria-label="${T('Konsola')}"><button class="chip${V.sys === 'all' ? ' is-on' : ''}" data-sys="all">${T('Wszystkie')} <span class="n">${lib().length}</span></button>${consolesWithGames().map(s =>
  `<button class="chip${V.sys === s.id ? ' is-on' : ''}" data-sys="${s.id}">${con(s)}${s.short} <span class="n">${lib().filter(g => g.sys === s.id).length}</span></button>`).join('')}</div>` : '');

function mCard() {
  const S = V.S;
  const { html } = cardBar();
  const used = S.total - S.free;
  const ps1 = lib().filter(g => g.sys === 'ps1');
  const fits = ps1.length ? Math.floor(S.free / (ps1.reduce((n, g) => n + g.size, 0) / ps1.length)) : 0;
  const tail = !lib().length ? T('pusta karta: wgraj gry, a pasek się zapełni') : fits ? T('zmieści się jeszcze około {0} płyt PlayStation', fits) : '';
  return `<section class="m-card"><div class="m-card-head"><h1>${T('Karta')} <small>${bytes(S.total)}</small></h1>
      <p><b>${T('{0} wolne', bytes(S.free))}</b> · ${T('zajęte {0}', bytes(used))}${tail ? `<span class="m-tail"> · ${tail}</span>` : ''}</p></div>
    ${html}${sysRow()}</section>`;
}

function libFiltered() {
  const q = V.q.toLowerCase();
  return lib().filter(g => (V.sys === 'all' || g.sys === V.sys) && (!q || g.t.toLowerCase().includes(q)) && (V.showHidden || !g.hidden));
}
const openGame = () => (V.page === 'karta' && V.path.startsWith('gra/') ? byId(V.path.slice(4)) : null);
const qrGames = () => lib().filter(g => g.qr).sort((a, b) => b.played - a.played).slice(0, 6);

function mRows() {
  const locale = LANG === 'en' ? 'en' : 'pl';
  const raPct = g => { const r = raOf(g); return r ? r.got / r.total : -1; };
  const sorters = {
    t: (a, b) => a.t.localeCompare(b.t, locale), sys: (a, b) => a.sys.localeCompare(b.sys) || a.t.localeCompare(b.t, locale), kb: (a, b) => a.kb - b.kb,
    played: (a, b) => a.played - b.played, saves: (a, b) => saveCount(a) - saveCount(b), ach: (a, b) => raPct(a) - raPct(b),
  };
  const list = libFiltered().sort((a, b) => sorters[V.sort.by](a, b) * V.sort.dir);
  const sel = openGame()?.id ?? null;
  const th = (by, n, cls = '') => `<th class="${cls}${V.sort.by === by ? ' is-sort' : ''}"${V.sort.by === by ? ` aria-sort="${V.sort.dir > 0 ? 'ascending' : 'descending'}"` : ''}><button data-sort="${by}">${n}${V.sort.by === by ? (V.sort.dir > 0 ? ICON.arrowUp : ICON.arrowDown) : ICON.sort}</button></th>`;
  const none = '<span class="none">—</span>';
  const rows = list.map(g => {
    const r = raOf(g);
    const saves = [g.qr && `<span class="tiny" title="Quick Resume">${ICON.pause}</span>`, g.sram && `<span class="tiny" title="${T('Zapis z gry')}">${ICON.save}</span>`, g.states && `<span class="tiny">${plural(g.states, 'stan', 'stany', 'stanów')}</span>`].filter(Boolean).join(' ');
    return `<tr class="${sel === g.id ? 'is-on' : ''}${g.hidden ? ' is-hidden' : ''}" data-row="${g.id}"><td>${cover(g)}</td>
      <td class="t"><span><em>${esc(g.t)}</em>${g.fav ? ICON.star : ''}${g.hidden ? ICON.eyeOff : ''}${g.isNew ? `<span class="new-tag">${T('Nowa')}</span>` : ''}</span></td>
      <td class="c-sys"><span class="sys" title="${sysOf(g.sys).name}">${con(sysOf(g.sys))}${sysOf(g.sys).short}</span></td><td class="num">${size(g.kb)}</td><td class="num c-played">${g.played ? dur(g.played) : none}</td>
      <td class="c-saves">${saves || none}</td><td class="num c-ach">${r ? `<span class="${r.got ? '' : 'none'}">${r.got}/${r.total}</span>` : none}</td></tr>`;
  }).join('');
  return `<div class="m-tools"><label class="search">${ICON.search}<input id="q" placeholder="${T('Szukaj gry')}" value="${esc(V.q)}" aria-label="${T('Szukaj gry')}"></label>
      <button class="chip${V.showHidden ? ' is-on' : ''}" data-show-hidden aria-pressed="${V.showHidden}">${ICON.eyeOff}${T('Pokaż ukryte')}</button>
      ${V.sys !== 'all' ? `<button class="chip is-on chip-x" data-sys="all" aria-label="${T('Pokaż wszystkie konsole')}">${con(sysOf(V.sys))}${sysOf(V.sys).name}${ICON.close}</button>` : ''}<label class="m-sort"><span class="sr">${T('Sortuj')}</span><select class="select" data-sort-by>${[['t', 'Tytuł'], ['sys', 'Konsola'], ['kb', 'Rozmiar'], ['played', 'Grano'], ['saves', 'Zapisy'], ['ach', 'Osiągnięcia']].map(([k, n]) => `<option value="${k}"${V.sort.by === k ? ' selected' : ''}>${T(n)}</option>`).join('')}</select></label><span class="count">${gry(list.length)}</span></div>
    ${rows ? `<table class="games by-${V.sort.by}"><thead><tr><th><span class="sr">${T('Okładka')}</span></th>${th('t', T('Tytuł'))}${th('sys', T('Konsola'), 'c-sys')}${th('kb', T('Rozmiar'), 'num')}${th('played', T('Grano'), 'num c-played')}${th('saves', T('Zapisy'), 'c-saves')}${th('ach', T('Osiągnięcia'), 'num c-ach')}</tr></thead><tbody>${rows}</tbody></table>`
      : lib().length ? `<div class="empty">${T('Żadna gra nie pasuje do wyszukiwania.')}</div>` : dropZone()}`;
}

function batteryRow(p, i) {
  return `<div class="row"><span class="row-ic">${ICON.pad}</span><div class="row-t"><b>${T('Gracz {0}', i + 1)}</b><span>${esc(p.name)}</span></div>${p.battery != null ? `<span class="row-v"><span class="g-good">${ICON.bat3}</span> ${p.battery} %</span>` : ''}</div>`;
}
function browserRows() {
  return V.S.browsers.map(b => `<div class="row"><span class="row-ic">${ICON[/iPhone|Android/.test(b.name) ? 'phone' : 'laptop']}</span><div class="row-t"><b>${esc(b.name)}${b.me ? T(' · ta') : ''}</b><span>${T('w WebUI od {0}', clockOf(b.at))}</span></div></div>`).join('');
}
const tvSince = () => onScreen('ekran WebUI na TV od {0}', 'ekran WebUI na konsoli od {0}', clockOf(0));

// Beside the table: the chosen game, or what is happening now.
function mInspector() {
  const g = openGame();
  if (g) {
    return `<div class="insp-top"><span class="sub insp-sys">${con(sysOf(g.sys))}${sysOf(g.sys).name} · ${esc(g.dir)}/</span><a class="icon-btn" href="${href(phone.matches ? V.back ?? 'karta' : '')}" aria-label="${phone.matches ? T('Wstecz') : T('Zamknij')}">${phone.matches ? ICON.caretLeft : ICON.close}</a></div>${gameHead(g)}${gameTabs(g)}${tabBody(g, true)}`;
  }
  const rows = waitingRows();
  const qs = queueSummary();
  const qr = qrGames();
  const list = pads();
  return `<div class="insp-top"><h2>${T('Teraz')}</h2><span class="sub" style="font-size:13px">${tvSince()}</span></div>
    ${qs.total && qs.left ? `<section><div class="sec-h"><h2>${T('Wgrywanie')}</h2><p>${T('{0} z {1} gotowe', qs.done, qs.total)}</p></div>${queueRows()}</section>` : qs.total ? `<section><div class="sec-h"><h2>${T('Wgrane')}</h2><p>${T('w tej sesji')}</p></div>${queueRows()}</section>` : ''}
    ${rows.length ? `<section><div class="sec-h"><h2>${T('Czeka na Ciebie')}</h2></div><div class="list">${rows.join('')}</div></section>` : ''}
    ${qr.length ? `<section><div class="sec-h"><h2>Quick Resume</h2></div><div class="insp-qr">${qr.map(g => `<a class="qr" href="${href(`gra/${g.id}`)}" style="text-decoration:none">${screen(g, 'qr', 188, 141)}<span class="qr-cap"><b>${esc(g.t)}</b><span>${dur(g.played)}</span></span></a>`).join('')}</div></section>` : ''}
    <section><div class="sec-h"><h2>${T('Konsola')}</h2></div><div class="list">${(list ?? []).map(batteryRow).join('')}${browserRows()}</div></section>`;
}

function kartaHtml() {
  const g = openGame();
  return `${mCard()}<div class="m-body"><section class="m-table">${mRows()}</section><aside class="m-insp${g ? ' is-game' : ''}" aria-label="${g ? T('Gra') : T('Teraz')}">${mInspector()}</aside></div>`;
}

// ---------- Dziennik: the days of play ----------

// A game's file name without its folder and extension, as the activity log and its saves know it.
const stemOf = file => { const n = file.split('/').pop(); const i = n.lastIndexOf('.'); return i > 0 ? n.slice(0, i) : n; };
const gameOf = (sys, stem) => ALL.find(g => g.sys === sys && stemOf(g.file) === stem) ?? null;

function dayName(date) {
  const a = new Date(); a.setHours(0, 0, 0, 0);
  const d = new Date(date); d.setHours(0, 0, 0, 0);
  const ago = Math.round((a - d) / 86400000);
  if (ago === 0) return T('Dziś');
  if (ago === 1) return T('Wczoraj');
  if (ago < 7) return new Intl.DateTimeFormat(LANG, { weekday: 'long' }).format(d);
  return new Intl.DateTimeFormat(LANG, { day: 'numeric', month: 'long' }).format(d);
}
const longDate = date => new Intl.DateTimeFormat(LANG, { weekday: 'long', day: 'numeric', month: 'long' }).format(date);
const hhmm = date => date.toLocaleTimeString(LANG, { hour: '2-digit', minute: '2-digit' });

function playEntry(e) {
  const g = gameOf(e.sys, e.stem);
  const head = `<b>${esc(g ? g.t : e.stem)}</b><span>${T('{0} · grano {1}', esc(sysOf(e.sys)?.name ?? e.sys), dur(e.secs))}</span>`;
  const time = `<time>${e.end ? hhmm(new Date(e.end * 1000)) : ''}</time>`;
  const subs = (e.unlocks ?? []).map(h => `<span>${ICON.trophy}${esc(h.title)}</span>`).join('');
  if (g) return `<a class="entry" href="${href(`gra/${g.id}`)}" style="color:inherit;text-decoration:none">${time}${cover(g)}<div class="e-t">${head}${subs ? `<div class="e-sub">${subs}</div>` : ''}</div><span class="dim">${ICON.caretRight}</span></a>`;
  return `<div class="entry">${time}<span class="e-ic">${ICON.pad}</span><div class="e-t">${head}</div><span></span></div>`;
}
function noteEntry(e) {
  const t = clockOf(e.at);
  if (e.kind === 'client') return `<div class="entry"><time>${t}</time><span class="e-ic">${ICON[/iPhone|Android/.test(e.file) ? 'phone' : 'laptop']}</span><div class="e-t"><b>${T('Weszła przeglądarka: {0}', esc(e.file))}</b><span>${T('kodem z ekranu konsoli')}</span></div><span></span></div>`;
  const g = e.kind === 'added' ? ALL.find(x => x.file === e.file && x.sys === e.sys) : null;
  const title = g ? g.t : e.file;
  const sub = `${sysOf(e.sys)?.name ?? ''}`;
  if (e.kind === 'added' && g) return `<a class="entry" href="${href(`gra/${g.id}`)}" style="color:inherit;text-decoration:none"><time>${t}</time>${cover(g)}<div class="e-t"><b>${T('Dodano {0}', esc(title))}</b><span>${sub}</span></div><span class="dim">${ICON.caretRight}</span></a>`;
  return `<div class="entry"><time>${t}</time><span class="e-ic">${ICON[e.kind === 'removed' ? 'trash' : 'upload']}</span><div class="e-t"><b>${e.kind === 'removed' ? T('Usunięto {0}', esc(title)) : T('Dodano {0}', esc(title))}</b><span>${sub}</span></div><span></span></div>`;
}

// Each unlock under the session it was earned in: the first of that game to end after it, with room for time in its
// menus, which a session's seconds do not count. Those outside any session stay under Osiągnięcia.
function placeUnlocks(sessions) {
  const hist = raHistory();
  for (const h of Array.isArray(hist) ? [...hist].reverse() : []) {
    const g = h.when && ALL.find(x => x.dir === h.dir && x.file === h.file);
    if (!g) continue;
    const stem = stemOf(g.file);
    const e = sessions.filter(s => s.sys === g.sys && s.stem === stem && s.end >= h.when && s.end - h.when <= s.secs + 1800).sort((a, b) => a.end - b.end)[0];
    if (e) (e.unlocks ??= []).push(h);
  }
}

function dziennikHtml() {
  const log = ask('log', '/api/activity');
  const total = lib().reduce((n, g) => n + g.played, 0);
  const n = lib().filter(g => g.played).length;
  const lead = total ? `${T('W co i ile grano, dzień po dniu.')} ${T('Razem {0} w {1}.', dur(total), plural(n, 'grze', 'grach', 'grach'))}` : T('Zacznie się od pierwszej gry: w co i ile grano, dzień po dniu.');
  const head = `<div class="page-head"><div><h1>${T('Dziennik')}</h1><p class="sub">${lead}</p></div></div>`;
  if (!log) return `<div class="page">${head}<div class="empty">${T('Czytam dziennik…')}</div></div>`;
  // Sessions newest first: a day each by the browser's clock, those whose end the board's clock could not tell apart.
  const days = new Map();
  const undated = [];
  const sessions = [];
  for (const [end, secs, sys, stem] of Array.isArray(log) ? [...log].reverse() : []) {
    const e = { end, secs, sys, stem };
    if (!end) { undated.push(e); continue; }
    sessions.push(e);
    const key = new Date(end * 1000).toDateString();
    if (!days.has(key)) days.set(key, []);
    days.get(key).push(e);
  }
  placeUnlocks(sessions);
  const notes = [...V.S.events].reverse();
  const today = new Date().toDateString();
  if (notes.length && !days.has(today)) days.set(today, []);
  const keys = [...days.keys()].sort((a, b) => new Date(b) - new Date(a));
  const shown = V.logAll ? keys : keys.slice(0, 14);
  const dayHtml = key => {
    const items = days.get(key);
    const played = items.reduce((n2, e) => n2 + e.secs, 0);
    const date = new Date(key);
    const name = dayName(date);
    const small = [name === T('Dziś') || name === T('Wczoraj') ? longDate(date) : '', played ? T('grano {0}', dur(played)) : ''].filter(Boolean).join(' · ');
    const rows = [...(key === today ? notes.map(noteEntry) : []), ...items.map(playEntry)].join('');
    return `<div class="day"><h2>${name} <small>${small}</small></h2><div class="list">${rows}</div></div>`;
  };
  const body = keys.length || undated.length
    ? `${shown.map(dayHtml).join('')}${undated.length ? `<div class="day"><h2>${T('Bez daty')} <small>${T('zegar konsoli nie był wtedy ustawiony')}</small></h2><div class="list">${undated.slice(0, 40).map(playEntry).join('')}</div></div>` : ''}${keys.length > shown.length ? `<button class="more" data-log-all>${T('Starsze wpisy')}</button>` : ''}`
    : dropZone();
  return `<div class="page">${head}<section class="d-log" aria-label="${T('Dni')}">${body}</section></div>`;
}

// ---------- Wgraj: the queue, and what comes back to this computer ----------

function wgrajHtml() {
  const qs = queueSummary();
  return `<div class="page"><div class="page-head"><div><h1>${T('Wgraj gry')}</h1><p class="sub">${T('Pliki trafiają na kartę jeden po drugim, a konsola odkłada każdy do folderu jego konsoli. Można je też upuścić na dowolną stronę WebUI.')}</p></div>
      ${qs.total ? `<p class="page-note">${qs.left ? T('Wgrywanie: {0} z {1}', qs.done + 1, qs.total) : T('{0} z {1} gotowe', qs.done, qs.total)}</p>` : ''}</div>
    ${dropZone(V.queue.length > 0)}${queueRows(true)}
    <section><div class="sec-h"><h2>${T('Z konsoli na ten komputer')}</h2><p>${T('zapisy do pobrania')}</p></div><div class="list"><div class="row"><span class="row-ic">${ICON.save}</span><div class="row-t"><b>${T('Wszystkie zapisy')}</b><span>${T('Zapisy z gier, Quick Resume i stany · jeden plik .tar · {0}', bytes(V.S.savesSize))}</span></div><a class="btn btn-s" href="/api/saves.tar" download>${ICON.download}${T('Pobierz')}</a></div></div></section></div>`;
}

const konsolaHtml = () => `<div class="page"><div class="page-head"><div><h1>${T('Konsola')}</h1><p class="sub">${T('Ustawienia, które łatwiej wpisać na komputerze niż padem.')}</p></div></div>${settingsHtml()}</div>`;

// ---------- Osiągnięcia: RetroAchievements over the whole card ----------

const unlockedWhen = t => { if (!t) return T('bez daty'); const d = new Date(t * 1000); return `${dayName(d).toLowerCase()}, ${hhmm(d)}`; };
const achRow = (accent, t, sub, right) => `<div class="row"><span class="row-ic${accent ? ' is-accent' : ''}">${ICON.trophy}</span><div class="row-t"><b>${t}</b><span>${sub}</span></div>${right}</div>`;

function osiagnieciaHtml() {
  const head = `<div class="page-head"><div><h1>${T('Osiągnięcia')}</h1><p class="sub">${onScreen('Z retroachievements.org, za gry na tej konsoli. Odblokowujesz je, grając; tryb zwykły albo hardcore wybierasz na telewizorze.', 'Z retroachievements.org, za gry na tej konsoli. Odblokowujesz je, grając; tryb zwykły albo hardcore wybierasz na konsoli.')}</p></div></div>`;
  if (!V.S.ra) return `<div class="page">${head}<div class="empty">${T('Zaloguj się do RetroAchievements, a tu zobaczysz postęp we wszystkich grach z karty.')}
      <div class="row-btns" style="justify-content:center;margin-top:16px"><button class="btn btn-s" data-go-set="ra">${ICON.user}${T('Zaloguj się')}</button></div></div></div>`;
  const o = raOverview();
  if (!o) return `<div class="page">${head}<div class="empty">${T('Czytam zestawy…')}</div></div>`;
  const locale = LANG === 'en' ? 'en' : 'pl';
  const sets = (o.games ?? []).map(r => ({ r, g: ALL.find(x => x.dir === r.dir && x.file === r.file) })).filter(x => x.g);
  const got = sets.reduce((n, x) => n + x.r.got, 0);
  const all = sets.reduce((n, x) => n + x.r.total, 0);
  const started = sets.filter(x => x.r.got);
  const pend = (o.pending ?? []).map(p => ({ p, g: ALL.find(x => x.dir === p.dir && x.file === p.file) }));
  const hist = raHistory();
  const recent = (Array.isArray(hist) ? hist : []).slice(0, 6).map(h => ({ h, g: ALL.find(x => x.dir === h.dir && x.file === h.file) })).filter(x => x.g);
  const list = (V.achGames === 'all' ? sets : started).slice().sort((a, b) => b.r.got / b.r.total - a.r.got / a.r.total || a.g.t.localeCompare(b.g.t, locale));
  const rows = list.map(({ g, r }) => `<a class="g-row" href="${href(`gra/${g.id}/osiagniecia`)}">${cover(g)}<span class="row-t"><b>${esc(g.t)}</b><span class="g-sys">${con(sysOf(g.sys))}${sysOf(g.sys).short}</span></span>
      <span class="g-prog"><span class="meter"><i style="width:${Math.round(r.got / r.total * 100)}%"></i></span><span>${T('{0} z {1}', r.got, r.total)}</span></span>
      <span class="pts${r.got ? ' is-on' : ''}">${T('{0} pkt', r.points)}</span></a>`).join('');
  const chips = [['tok', `${T('Rozpoczęte')} ${started.length}`], ['all', `${T('Wszystkie z zestawem')} ${sets.length}`]]
    .map(([id, n]) => `<button class="chip${V.achGames === id ? ' is-on' : ''}" data-ach-games="${id}">${n}</button>`).join('');
  const fetch = o.unfetched ? `<section><div class="list"><div class="row"><span class="row-ic">${ICON.download}</span><div class="row-t"><b>${T('Zestawy do pobrania')}</b><span>${T('{0} bez pobranego zestawu. Konsola sprawdzi je na retroachievements.org.', gry(o.unfetched))}</span></div>${jobButton('rafetch', 'download', T('Pobierz zestawy'))}</div></div></section>` : '';
  return `<div class="page">${head}
    <div class="ach-sum"><div class="big">${got}<small> ${T('z {0}', all)}</small></div><div class="sub"><b style="color:var(--text)">${esc(V.S.ra.user)}</b> · ${T('{0} pkt na koncie · tryb zwykły', V.S.ra.points)}</div>
      <div class="meter"><i style="width:${Math.round(got / Math.max(1, all) * 100)}%"></i></div>
      <p>${T('{0} z karty ma zestaw na RetroAchievements, {1} z nich już rozpoczęto.', gry(sets.length), started.length)} <a href="${href('konsola/ra')}">${T('Konto zmienisz w ustawieniach konsoli')}</a>.</p></div>
    ${pend.length ? `<section><div class="sec-h"><h2>${T('Czeka na wysłanie')}</h2><div class="row-btns">${jobButton('rasend', 'cloudUp', T('Wyślij teraz'))}</div></div>
      <div class="list">${pend.map(({ p, g }) => achRow(true, esc(p.title), `${esc(g?.t ?? '')} · ${T('zdobyte bez sieci, pójdzie przy najbliższym połączeniu')}`, `<span class="pts is-on">${T('{0} pkt', p.points)}</span>`)).join('')}</div></section>` : ''}
    ${recent.length ? `<section><div class="sec-h"><h2>${T('Ostatnio zdobyte')}</h2></div><div class="list">${recent.map(({ h, g }) => achRow(false, esc(h.title), `${esc(g.t)} · ${unlockedWhen(h.when)}`, `<span class="pts is-on">${T('{0} pkt', h.points)}</span>`)).join('')}</div></section>` : ''}
    ${fetch}
    <section><div class="sec-h"><h2>${T('Gry')}</h2><div class="chips">${chips}</div></div>
      ${rows ? `<div class="list">${rows}</div>` : `<div class="empty">${T('Jeszcze nic nie zdobyto. Zestaw każdej gry jest w jej Osiągnięciach.')}</div>`}
      ${o.noSet ? `<p class="note">${T('{0} bez zestawu dla swojego zrzutu (PICO-8 nie ma osiągnięć wcale). Inna wersja tej samej gry, na przykład z innego regionu, może go mieć.', gry(o.noSet))}</p>` : ''}</section></div>`;
}

// ---------- Dane gier: what the console knows of each game, and what to fix ----------

function matchPanel(g) {
  const hits = V.matchHits;
  return `<div class="match"><label class="search">${ICON.search}<input id="m-q" value="${esc(V.matchQ)}" placeholder="${T('Tytuł gry')}" aria-label="${T('Szukaj w bazie gier')}"></label>
    ${hits === null ? `<p class="note">${T('Szukam w bazie…')}</p>` : hits.length ? `<div class="match-hits">${hits.map((h, i) => `<button class="match-hit" data-match-pick="${g.id}|${i}"><b>${esc(h.name)}</b><span>${esc([h.year, h.developer].filter(Boolean).join(' · '))}</span></button>`).join('')}</div>`
      : `<p class="note">${T('Nic w bazie {0} nie pasuje do „{1}”.', sysOf(g.sys).name, esc(V.matchQ))}</p>`}
    <div class="row-btns" style="justify-content:flex-start">${g.how !== 'none' ? `<button class="btn btn-s" data-match-not="${g.id}">${T('To nie gra z bazy')}</button>` : ''}<button class="btn btn-s btn-ghost" data-match="">${T('Zamknij')}</button></div></div>`;
}
const dataRow = (g, why, btns) => `<div class="g-item"><div class="g-row">${cover(g)}<span class="row-t"><b>${esc(g.t)}</b><span>${con(sysOf(g.sys))}${sysOf(g.sys).short} · ${esc(g.file)}</span></span>
  <span class="g-why">${why}</span><span class="row-btns">${btns}</span></div>${V.match === g.id ? matchPanel(g) : ''}</div>`;

let matchT = 0;
function matchSearch(g) {
  clearTimeout(matchT);
  V.matchHits = null;
  matchT = setTimeout(async () => {
    try { V.matchHits = await api(`/api/find?${query({ sys: g.sys, q: V.matchQ })}`); } catch { V.matchHits = []; }
    render();
  }, 250);
}
async function matchSet(g, name, say_) {
  V.match = null;
  try { await post('/api/match', { ...gameParams(g), name }); toast(say_, 'check'); } catch (err) { fail(err); }
  forget('game:');
  load().catch(() => {});
}

function daneHtml() {
  const games = lib();
  const by = how => games.filter(g => g.how === how);
  const known = games.filter(g => g.how !== 'none');
  const withArt = games.filter(g => g.cover).length;
  const ownArt = games.filter(g => g.own).length;
  const withAbout = games.filter(g => g.about).length;
  const check = games.filter(g => g.how === 'none' || g.how === 'name');
  const sum = (big, of, label, rest) => `<div><span class="big">${big}<small> ${T('z {0}', of)}</small></span><b>${label}</b><span class="meter"><i style="width:${Math.round(big / Math.max(1, of) * 100)}%"></i></span><span class="sub">${rest}</span></div>`;
  const ask_ = g => `<button class="btn btn-s${V.match === g.id ? ' is-here' : ''}" data-match="${g.id}">${ICON.search}${T('Która to gra?')}</button>`;
  const art = g => (g.cover ? '' : `<button class="btn btn-s" data-art-pick="${g.id}">${ICON.upload}${T('Okładka')}</button>`);
  return `<div class="page"><div class="page-head"><div><h1>${T('Dane gier')}</h1><p class="sub">${T('Tytuł, rok, studio, okładka i opis każdej gry. Konsola bierze je z baz w systemie, bez internetu; tu wybierasz grę, której nie rozpoznała, a okładki pobiera, gdy jest sieć.')}</p></div></div>
    <div class="data-sum">
      ${sum(known.length, games.length, T('rozpoznanych gier'), T('{0} po pliku gry, {1} po nazwie, {2} wybrane ręcznie', by('crc').length + by('named').length + by('disc').length + by('cart').length, by('name').length, by('chosen').length))}
      ${sum(withArt, games.length, T('z okładką'), ownArt ? T('własnych {0}, reszta z paczek i libretro-thumbnails', ownArt) : T('z paczek okładek w chmurze, potem z libretro-thumbnails'))}
      ${sum(withAbout, games.length, T('z opisem'), T('baza ma opisy głównie dla PlayStation'))}</div>
    ${mcpHtml()}
    <section><div class="sec-h"><h2>${T('Do sprawdzenia')}</h2><p>${check.length ? T('gry spoza baz i rozpoznane tylko po nazwie pliku') : ''}</p></div>
      ${check.length ? `<div class="list">${check.map(g => (g.how === 'none'
        ? dataRow(g, `<span class="g-flag">${ICON.warn}${T('Nie ma jej w bazie')}</span>`, `${ask_(g)}${art(g)}`)
        : dataRow(g, T('Rozpoznana tylko po nazwie pliku'), `<button class="btn btn-s" data-match-ok="${g.id}">${ICON.check}${T('Zgadza się')}</button>${ask_(g)}`))).join('')}</div>`
      : `<div class="empty">${T('Każda gra z karty jest rozpoznana po swoim pliku albo wybrana ręcznie.')}</div>`}</section>
    ${by('chosen').length ? `<section><div class="sec-h"><h2>${T('Wybrane ręcznie')}</h2><p>${T('konsola trzyma wybór w /data/matches')}</p></div>
      <div class="list">${by('chosen').map(g => dataRow(g, g.name ? T('Wybrana z bazy') : T('Spoza bazy, tytuł z pliku'), `<button class="btn btn-s btn-ghost" data-match-auto="${g.id}">${ICON.restart}${T('Rozpoznawaj automatycznie')}</button>`)).join('')}</div></section>` : ''}
    <section><div class="sec-h"><h2>${T('Okładki i opisy')}</h2></div><div class="list">
      <div class="row"><span class="row-ic">${ICON.download}</span><div class="row-t"><b>${T('Pobierz brakujące')}</b><span>${T('Najpierw paczki okładek z Twojej chmury, potem libretro-thumbnails. Gry spoza baz zostaną bez okładki.')}</span></div>
        <div class="row-btns">${jobButton('covers', 'download', T('Pobierz'))}</div></div>
      <div class="row"><span class="row-ic">${ICON.upload}</span><div class="row-t"><b>${T('Własne okładki')}${ownArt ? ` · ${ownArt}` : ''}</b><span>${phone.matches ? T('Wybierz obrazy PNG lub WebP nazwane jak pliki gier. Konsola ich nie nadpisze.') : T('Upuść na tę stronę albo wybierz obrazy PNG lub WebP nazwane jak pliki gier. Konsola ich nie nadpisze.')}</span></div>
        <div class="row-btns"><button class="btn btn-s" data-art-pick="">${ICON.upload}${T('Wybierz obrazy')}</button></div></div>
      <div class="row"><span class="row-ic">${ICON.sd}</span><div class="row-t"><b>${T('Przeszukaj ponownie')}</b><span>${T('Gdy gry są na karcie, a konsola ich nie widzi.')}</span></div>
        <div class="row-btns">${jobButton('games', 'restart', T('Przeszukaj'))}</div></div></div></section></div>`;
}

// Game metadata changes submitted over MCP.
const mcpWaiting = () => V.S?.mcpWait ?? 0;
const mcpState = () => ask('mcp', '/api/mcp');
const maskToken = t => (t ? `${t.slice(0, 8)}••••••••${t.slice(-4)}` : '');
const mcpUrl = () => `http://${location.host}/mcp`;
const mcpAdd = t => `{"mcpServers":{"sol":{"type":"http","url":"${mcpUrl()}","headers":{"Authorization":"Bearer ${t}"}}}}`;
const FIELD_NAMES = { title: 'Tytuł', year: 'Rok', developer: 'Studio', publisher: 'Wydawca', genre: 'Gatunek', players: 'Gracze', about: 'Opis' };
function changeLabel(e) {
  if (e.kind === 'match') return e.detail === '-' ? T('{0}: spoza bazy', e.file) : T('{0} to {1}', e.file, e.detail);
  if (e.kind === 'cover') return T('Nowa okładka: {0}', e.file);
  if (e.detail.title) return T('Tytuł: {0}', e.detail.title);
  if (e.detail.about) return T('Opis dopisany: {0}', e.file);
  return T('Poprawione: {0}', Object.keys(e.detail).map(k => T(FIELD_NAMES[k])).join(', '));
}

function mcpHtml() {
  const m = mcpState();
  if (!m) return '';
  const wait = m.log.filter(e => e.state === 'wait');
  const done = m.log.filter(e => e.state === 'done');
  const status = !m.on ? '' : m.client ? `<span class="heat is-ok">${ICON.check}${T('Połączono: {0}', esc(m.client))}</span>` : T('Czeka na połączenie');
  const head = `<div class="row"><span class="row-ic">${ICON.plug}</span><div class="row-t"><b>${T('Serwer MCP')}</b><span>${m.on ? onScreen('Działa, dopóki ekran WebUI jest otwarty na telewizorze.', 'Działa, dopóki ekran WebUI jest otwarty na konsoli.') : T('Udostępnia metadane gier klientom z tokenem dostępu.')}</span></div>
    <button class="switch${m.on ? ' is-on' : ''}" data-mcp role="switch" aria-checked="${m.on}" aria-label="${T('Serwer MCP')}"></button></div>`;
  const settings = !m.on ? '' : `
    <div class="row"><div class="row-t"><b>${T('Adres')}</b><span class="mono">${esc(mcpUrl())}</span></div><div class="row-btns"><button class="btn btn-s" data-copy="${esc(mcpUrl())}">${T('Kopiuj')}</button></div></div>
    <div class="row"><div class="row-t"><b>Token</b><span class="mono">${esc(maskToken(m.token))}</span></div><div class="row-btns"><button class="btn btn-s" data-copy="${esc(m.token)}">${T('Kopiuj')}</button><button class="btn btn-s btn-ghost" data-mcp-do="token">${T('Nowy token')}</button></div></div>
    <div class="row"><div class="row-t"><b>${T('Zapisywanie zmian')}</b><span>${m.wait ? T('Zmiana czeka, aż ją zatwierdzisz.') : T('Zmiany zapisują się od razu. Możesz je cofnąć w historii.')}</span></div>
      <div class="capsule mcp-mode" role="group" aria-label="${T('Zapisywanie zmian')}">${[['auto', T('Od razu'), !m.wait], ['wait', T('Do akceptacji'), m.wait]].map(([id, n, on]) => `<button class="tab${on ? ' is-on' : ''}" data-mcp-do="${id}" aria-pressed="${on}">${n}</button>`).join('')}</div></div>`;
  const guide = !m.on ? '' : `<div class="mcp-cmd"><code>${esc(mcpAdd(maskToken(m.token)))}</code><button class="btn btn-s" data-copy="${esc(mcpAdd(m.token))}">${T('Kopiuj')}</button></div>
    <p class="note">${T('Klient może przeglądać listę gier i bazę konsoli oraz zgłaszać zmiany metadanych, w tym okładek. Dostęp obejmuje nazwy plików gier i ich metadane.')}</p>`;
  const says = { done: T('zapisane'), wait: T('czeka'), undone: T('cofnięte'), rejected: T('odrzucone') };
  const btn = e => (e.state === 'done' ? `<button class="btn btn-s btn-ghost" data-mcp-do="undo" data-mcp-id="${esc(e.id)}">${ICON.restart}${T('Cofnij')}</button>`
    : e.state === 'wait' ? `<button class="btn btn-s" data-mcp-do="apply" data-mcp-id="${esc(e.id)}">${ICON.check}${T('Zatwierdź')}</button><button class="btn btn-s btn-ghost" data-mcp-do="reject" data-mcp-id="${esc(e.id)}">${T('Odrzuć')}</button>` : '');
  const row = e => { const g = ALL.find(x => x.dir === e.dir && x.file === e.file); return `<div class="g-item"><div class="g-row${e.state === 'undone' || e.state === 'rejected' ? ' is-undone' : ''}">${g ? cover(g) : `<span class="cover no-art"></span>`}<span class="row-t"><b>${esc(changeLabel(e))}</b><span>${g ? con(sysOf(g.sys)) : ''}${esc(e.why)}</span></span><span class="g-why">${says[e.state]}</span><span class="row-btns">${btn(e)}</span></div></div>`; };
  const log = m.log.length ? `<section><div class="sec-h"><h2>${T('Historia zmian')}</h2><div class="row-btns">${wait.length ? `<button class="btn btn-s" data-mcp-do="apply-all">${ICON.check}${T('Zatwierdź wszystkie')}</button>` : ''}${done.length ? `<button class="btn btn-s btn-ghost" data-mcp-do="undo-all">${ICON.restart}${T('Cofnij wszystko')}</button>` : ''}</div></div>
    <div class="list">${[...m.log].reverse().map(row).join('')}</div></section>` : '';
  return `<section><div class="sec-h"><h2>${T('Dostęp do metadanych')}</h2><p>${status}</p></div><div class="list">${head}${settings}</div>${guide}</section>${log}`;
}
// The switches and answers; each comes back as the whole state.
async function mcpDo(what, id) {
  try {
    const m = await post('/api/mcp', id ? { do: what, id } : { do: what });
    CACHE.set('mcp', m);
    if (what === 'token') toast(T('Utworzono nowy token. Klient musi połączyć się ponownie.'), 'check');
    await load();
  } catch (err) {
    fail(err);
    // Part of "undo all" may have gone through.
    forget('mcp');
    render();
  }
}
// Refresh the change log and games while the integration is enabled.
let mcpSeen = '';
setInterval(async () => {
  if (!V || !V.S || !ready() || (V.page !== 'dane' && !V.S.mcpOn)) return;
  try {
    const m = await api('/api/mcp', {}, true);
    const now = JSON.stringify(m);
    if (now !== mcpSeen) { const first = !mcpSeen; mcpSeen = now; CACHE.set('mcp', m); if (!first) await load(); else if (V.page === 'dane') render(); }
  } catch { /* the next one */ }
}, 2000);

// ---------- Pliki: the card's files and the saves ----------

const fsParts = () => { const [root = 'karta', ...rest] = V.path ? V.path.split('/') : []; return { root: root === 'zapisy' ? 'zapisy' : 'karta', rest }; };
const fsAsk = (root, rest) => ask(`fs:${root}:${rest.join('/')}`, `/api/fs?${query({ root, path: rest.join('/') })}`);
const fsHref = (root, rest) => href(`pliki/${[root, ...rest].join('/')}`);
const consoleFolder = name => SYSTEMS.find(s => s.folders.includes(name.toLowerCase())) ?? null;
const fsCanAny = n => n.del || n.move;
// Whether a console's folder takes a file: by its extensions, archives for cartridges only.
const folderTakes = (folder, name) => {
  const s = consoleFolder(folder);
  if (!s) return false;
  const low = name.toLowerCase();
  return isArchive(name) ? !['nds', 'ps1', 'ps2', 'psp', 'xbox', 'saturn', 'gamecube', 'dc', 'segacd', 'pcecd'].includes(s.id) : s.exts.some(x => low.endsWith(`.${x}`)) || (s.id === 'ps1' && low.endsWith('.bin'));
};
const fsGame = (root, rest, name) => (root === 'karta' && rest.length === 1 && consoleFolder(rest[0]) ? ALL.find(g => g.dir === rest[0] && (g.file === name || g.file.startsWith(`${name}/`))) ?? null : null);
const whenOf = t => { if (t < 1600000000) return ''; const d = new Date(t * 1000); return `${new Intl.DateTimeFormat(LANG, { day: 'numeric', month: 'short' }).format(d)}${d.toDateString() === new Date().toDateString() ? `, ${hhmm(d)}` : ''}`; };

function fsRow(root, rest, n, sel) {
  const g = fsGame(root, rest, n.name);
  const console = root === 'karta' && !rest.length && n.dir ? consoleFolder(n.name) : null;
  const path = [root, ...rest, n.name].map(encodeURIComponent).join('/');
  const ic = g ? cover(g) : n.dir ? ICON.folder : ICON.file;
  const sub = g && stemOf(n.name) !== g.t ? `<small>${esc(g.t)}</small>` : console ? `<small>${console.name}</small>` : '';
  const key = esc(n.name);
  const name = V.fsRen === n.name
    ? `<span class="f-ren"><input id="fs-name" value="${esc(n.name)}" aria-label="${T('Nowa nazwa')}"><button class="btn btn-s btn-ink" data-f-ren-save>${T('Zapisz')}</button><button class="btn btn-s btn-ghost" data-f-ren="">${T('Anuluj')}</button></span>`
    : n.dir ? `<a class="f-open" href="${fsHref(root, [...rest, n.name])}">${esc(n.name)}/</a>${sub}` : `<span class="f-file">${esc(n.name)}</span>${sub}`;
  const when = n.dir ? plural(n.count, 'plik', 'pliki', 'plików') : whenOf(n.time);
  const act = [`<button class="icon-btn" data-f-dl="${key}" title="${n.dir ? T('Pobierz jako .tar') : T('Pobierz')}" aria-label="${T('Pobierz {0}', key)}">${ICON.download}</button>`,
    n.ren ? `<button class="icon-btn" data-f-ren="${key}" title="${T('Zmień nazwę')}" aria-label="${T('Zmień nazwę {0}', key)}">${ICON.pencil}</button>` : '',
    n.del ? `<button class="icon-btn" data-f-one="${key}" title="${T('Usuń')}" aria-label="${T('Usuń {0}', key)}">${ICON.trash}</button>` : ''].join('');
  const why = n.why ? T(n.why) : '';
  return `<div class="f-row${sel ? ' is-sel' : ''}" data-f-row="${key}" data-f-path="${esc(path)}"><label class="chk" title="${why ? esc(why) : T('Zaznacz')}"><input type="checkbox" data-f-sel="${key}"${sel ? ' checked' : ''}${fsCanAny(n) ? '' : ' disabled'} aria-label="${T('Zaznacz {0}', key)}"></label>
    <span class="f-ic">${ic}</span><span class="f-name">${name}${why && !console ? `<span class="f-lock" title="${esc(why)}">${ICON.lock}${esc(why)}</span>` : ''}</span>
    <span class="f-size">${bytes(n.size)}</span><span class="f-when">${when}</span><span class="f-act">${act}</span><button class="icon-btn f-more" data-f-sheet="${key}" aria-label="${T('Więcej: {0}', key)}">${ICON.dots}</button></div>`;
}

function plikiHtml() {
  const { root, rest } = fsParts();
  const list = fsAsk(root, rest);
  const card = root === 'karta';
  const head = `<div class="page-head"><div><h1>${T('Pliki')}</h1><p class="sub">${T('Karta tak, jak widzi ją komputer: folder każdej konsoli, unsorted/ i media/. Zapisy leżą osobno, w części karty, którą zarządza konsola. To, co konsola pisze sama, jest tu tylko do pobrania.')}</p></div></div>`;
  const savedGames = lib().filter(saveCount).length;
  const roots = `<div class="f-roots"><a class="f-root${card ? ' is-on' : ''}" href="${fsHref('karta', [])}">${ICON.sd}<span><b>${T('Karta SOL')}</b><small>${T('{0} zajęte · {1} wolne', bytes(V.S.total - V.S.free), bytes(V.S.free))}</small></span></a>
      <a class="f-root${card ? '' : ' is-on'}" href="${fsHref('zapisy', [])}">${ICON.save}<span><b>${T('Zapisy')}</b><small>${gry(savedGames)} · ${T('/data na karcie')}${V.S.cloud ? T(', kopia w chmurze') : ''}</small></span></a></div>`;
  if (!list) return `<div class="page">${head}${roots}<div class="empty">${T('Czytam folder…')}</div></div>`;
  if (list.error) return `<div class="page">${head}${roots}<div class="empty">${T('Nie ma takiego folderu.')} <a href="${fsHref(root, [])}">${T('Wróć')}</a></div></div>`;
  const q = V.fsQ.toLowerCase();
  const locale = LANG === 'en' ? 'en' : 'pl';
  const items = list.items.filter(k => !q || k.name.toLowerCase().includes(q)).sort((a, b) => (b.dir ? 1 : 0) - (a.dir ? 1 : 0) || a.name.localeCompare(b.name, locale));
  const sel = items.filter(k => V.fsSel.has(k.name));
  const selKb = sel.reduce((a, k) => a + k.size, 0);
  const crumbs = [T(card ? 'Karta SOL' : 'Zapisy'), ...rest].map((p, i, all) => (i === all.length - 1 ? `<b>${esc(p)}</b>` : `<a href="${fsHref(root, rest.slice(0, i))}">${esc(p)}</a>`)).join('<span class="f-sep">/</span>');
  const top = fsAsk('karta', []);
  const moving = sel.filter(k => k.move);
  const targets = (top?.items ?? []).filter(k => k.dir && consoleFolder(k.name) && !(rest.length === 1 && rest[0] === k.name) && moving.every(m => folderTakes(k.name, m.name)));
  const moveOptions = `<option value="">${T('Przenieś do…')}</option>${targets.map(k => `<option value="${esc(k.name)}">${esc(k.name)}/</option>`).join('')}`;
  const bar = !sel.length ? '' : V.fsAsk
    ? `<div class="f-bar is-ask"><span>${card ? T('Usunąć z karty') : T('Usunąć z konsoli i z chmury')} ${plural(sel.length, 'element', 'elementy', 'elementów')} (${bytes(selKb)})? ${T('Tego nie da się cofnąć.')}${card && sel.some(k => fsGame(root, rest, k.name)) ? ` ${T('Zapisy gier zostaną.')}` : ''}</span>
        <span class="row-btns"><button class="btn btn-s btn-danger" data-f-del>${ICON.trash}${T('Usuń')}</button><button class="btn btn-s btn-ghost" data-f-ask="">${T('Anuluj')}</button></span></div>`
    : `<div class="f-bar"><span>${T('Zaznaczono {0} · {1}', sel.length, bytes(selKb))}</span><span class="row-btns"><button class="btn btn-s" data-f-dl-sel>${ICON.download}${sel.length > 1 || sel[0].dir ? T('Pobierz jako .tar') : T('Pobierz')}</button>
        ${card && sel.some(k => k.move) ? `<select class="select" data-f-move aria-label="${T('Przenieś do folderu')}">${moveOptions}</select>` : ''}
        ${sel.some(k => k.del) ? `<button class="btn btn-s btn-danger" data-f-ask="1">${ICON.trash}${T('Usuń')}</button>` : ''}<button class="btn btn-s btn-ghost" data-f-none>${T('Odznacz')}</button></span></div>`;
  const rows = items.map(k => fsRow(root, rest, k, V.fsSel.has(k.name))).join('');
  const make = V.fsNew ? `<div class="f-row is-new"><span></span><span class="f-ic">${ICON.folder}</span><span class="f-name"><span class="f-ren"><input id="fs-new" placeholder="${T('Nazwa folderu')}" aria-label="${T('Nazwa nowego folderu')}"><button class="btn btn-s btn-ink" data-f-mk>${T('Utwórz')}</button><button class="btn btn-s btn-ghost" data-f-new="">${T('Anuluj')}</button></span></span><span></span><span></span><span></span></div>` : '';
  const canMake = card && !rest.some(p => p.replace(/[. ]+$/, '').toLowerCase() === 'media');
  return `<div class="page">${head}${roots}
    <section><div class="f-tools"><nav class="crumbs" aria-label="${T('Folder')}">${crumbs}</nav><span class="f-tools-r">
      <label class="search">${ICON.search}<input id="fs-q" value="${esc(V.fsQ)}" placeholder="${T('Szukaj w folderze')}" aria-label="${T('Szukaj w folderze')}"></label>
      ${canMake ? `<button class="btn btn-s" data-f-new="1">${ICON.folderPlus}${T('Nowy folder')}</button><button class="btn btn-s" data-pick-files>${ICON.upload}${T('Wgraj pliki')}</button>` : ''}<button class="btn btn-s f-pick${V.fsPick ? ' is-here' : ''}" data-f-pick>${ICON.checks}${V.fsPick ? T('Gotowe') : T('Zaznacz')}</button></span></div>
      ${bar}
      <div class="f-list${V.fsPick ? ' is-picking' : ''}"><div class="f-row f-head"><label class="chk"><input type="checkbox" data-f-all${items.length && sel.length === items.filter(fsCanAny).length && sel.length ? ' checked' : ''} aria-label="${T('Zaznacz wszystko')}"></label><span></span><span>${T('Nazwa')}</span><span class="f-size">${T('Rozmiar')}</span><span class="f-when">${card ? T('Zmieniono') : T('Zapisano')}</span><span></span></div>
        ${make}${rows || `<div class="f-empty">${q ? T('Nic w tym folderze nie pasuje do wyszukiwania.') : card ? (phone.matches ? T('Pusty folder. Wgraj tu pliki przyciskiem.') : T('Pusty folder. Upuść tu pliki albo wgraj je przyciskiem.')) : T('Pusty folder.')}</div>`}</div>
      <p class="note">${card ? T('Pliki gier konsola rozpoznaje po rozszerzeniu, więc grę przenosi się tylko do folderu konsoli, która je czyta. Usunięta gra znika z biblioteki, a jej zapisy zostają.') : rest[0] === 'psp' ? T('Dane karty Memory Stick możesz tutaj pobrać. W zapisach gry można wgrać stany i Quick Resume.') : rest[0] === 'gamecube' ? T('Wspólną kartę GameCube (.raw) możesz tutaj pobrać. W zapisach gry można wgrać stany i Quick Resume.') : T('Zapis usunięty tutaj znika z konsoli, a z chmury przy następnym wysłaniu. Pobrane pliki da się wgrać z powrotem w zapisach gry.')}</p></section></div>`;
}

const fsPathOf = name => { const { root, rest } = fsParts(); return { root, path: [...rest, name].join('/') }; };
function fsItem(name) { const { root, rest } = fsParts(); return fsAsk(root, rest)?.items.find(k => k.name === name) ?? null; }
async function fsDo(what, fields, ok) {
  try {
    await post(`/api/fs/${what}`, fields);
    if (ok) toast(ok, 'check');
    forget('fs:');
    await load();
    return true;
  } catch (err) { fail(err); forget('fs:'); render(); return false; }
}
function fsDownload(names) {
  const { root, rest } = fsParts();
  const paths = names.map(n => [...rest, n].join('/'));
  // One name fits the address of a GET; a selection of a few hundred does not.
  if (paths.length === 1) dl(`/api/fs/get?${query({ root, paths: paths[0] })}`);
  else dlForm('/api/fs/get', { root, paths: paths.join('\n') });
}
async function fsDelete(names) {
  let done = 0;
  for (const n of names) { if (await fsDo('delete', fsPathOf(n))) done++; }
  V.fsSel = new Set(); V.fsAsk = false; V.fsPick = false;
  render();
  if (done) toast(T('Usunięto {0}', plural(done, 'element', 'elementy', 'elementów')), 'trash');
}
async function fsMove(names, to) {
  let done = 0;
  for (const n of names) { if (await fsDo('move', { ...fsPathOf(n), to })) done++; }
  V.fsSel = new Set(); V.fsPick = false;
  render();
  if (done) toast(T('Przeniesiono do {0}/', to), 'folder');
}
async function fsRename() {
  const name = $('#fs-name')?.value.trim();
  const from = V.fsRen;
  if (!name || name === from) { V.fsRen = null; render(); return; }
  if (await fsDo('rename', { ...fsPathOf(from), name }, T('{0} to teraz {1}', from, name))) { V.fsRen = null; render(); }
}
async function fsMkdir() {
  const name = $('#fs-new')?.value.trim();
  if (!name) { toast(T('Wpisz nazwę folderu'), 'warn'); return; }
  const { root, rest } = fsParts();
  if (await fsDo('mkdir', { root, path: rest.join('/'), name }, T('Folder {0}/ jest na karcie', name))) { V.fsNew = false; render(); }
}

// ---------- Zasoby: the processor, the memory and the heat, live ----------

// A sample a second, from sold: the page draws what it was sent and asks again.
const RES_N = 120;
const heat = t => (t >= 80 ? ['is-hot', 'warn', T('dławienie')] : t >= 70 ? ['is-warm', 'warn', T('gorąco')] : ['is-ok', 'check', T('w normie')]);
const CHANNELS = {
  cpu: { name: 'Procesor', fmt: v => `${Math.round(v)} %`, tick: v => `${v} %`, span: 10, range: () => [0, 100, [0, 50, 100]] },
  temp: { name: 'Temperatura', fmt: v => `${nf.format(Math.round(v * 10) / 10)} °C`, tick: v => `${v}°`, span: 2, range: () => [30, 90, [30, 50, 70]], limit: () => (V.stats?.throttled != null ? 80 : null) },
  ram: { name: 'Pamięć', fmt: v => `${Math.round(v)} MB`, tick: v => `${v}`, span: 20, range: () => { const t = V.stats?.totalMb || 512; return [0, t, [0, Math.round(t / 2), t]]; } },
};
const yOf = (k, v) => { const [lo, hi] = CHANNELS[k].range(); return (100 - (Math.min(hi, Math.max(lo, v)) - lo) / (hi - lo) * 100).toFixed(2); };
const series = k => (V.stats?.[k] ?? []).map(v => v ?? 0);
const linePath = k => { const s = series(k); return s.map((v, i) => `${i ? 'L' : 'M'}${RES_N - s.length + i} ${yOf(k, v)}`).join(''); };
const areaPath = k => { const s = series(k); return s.length ? `${linePath(k)}L${RES_N - 1} 100L${RES_N - s.length} 100Z` : ''; };
function sparkPath(k) {
  const v = series(k).slice(-12);
  if (!v.length) return { d: '', y: 15 };
  const lo = Math.min(...v), hi = Math.max(lo + CHANNELS[k].span, Math.max(...v));
  const y = x => (27 - (x - lo) / (hi - lo) * 24).toFixed(2);
  return { d: v.map((x, i) => `${i ? 'L' : 'M'}${(3 + i * 58 / 11).toFixed(1)} ${y(x)}`).join(''), y: y(v.at(-1)) };
}
const lastOf = k => series(k).at(-1) ?? 0;
const uptime = () => { const s = V.stats?.uptime ?? 0; return T('{0} h {1} min', Math.floor(s / 3600), String(Math.floor(s % 3600 / 60)).padStart(2, '0')); };
const hasTemp = () => (V.stats?.temp ?? []).some(v => v != null);
const procRows = () => {
  const s = V.stats;
  const named = s.procs.map(([n, c, m]) => [n, n === 'solui' ? onScreen('interfejs na telewizorze, ekran WebUI', 'interfejs na konsoli, ekran WebUI') : T('WebUI, karta, chmura'), c, m]);
  const cpu = Math.max(0.1, lastOf('cpu') - named.reduce((a, x) => a + x[2], 0));
  const mb = Math.max(0, lastOf('ram') - named.reduce((a, x) => a + x[3], 0));
  return [...named, ['system', T('jądro, Wi-Fi, bufory plików'), cpu, mb]].map(([n, d, c, m]) => `<tr><td><b>${esc(n)}</b><span>${d}</span></td><td class="num">${nf.format(Math.round(c * 10) / 10)} %</td><td class="num">${Math.round(m)} MB</td></tr>`).join('');
};
const coreCount = () => V.stats?.cores.length ?? 0;
const cpuSub = () => `${plural(coreCount(), 'rdzeń', 'rdzenie', 'rdzeni')}${V.stats?.mhz ? ` · ${V.stats.mhz} MHz` : ''}`;
const ramSub = () => { const t = V.stats?.totalMb ?? 0; return T('z {0} MB · {1} MB wolne', t, Math.round(t - lastOf('ram'))); };
const tempSub = () => { const t = lastOf('temp'); const [cls, ic, word] = heat(t); return `<span class="heat ${cls}">${ICON[ic]}${word}</span>${V.stats?.throttled != null ? ` · ${T('dławienie od 80 °C')}` : ''}`; };
const powerState = () => {
  const f = V.stats?.throttled;
  if (f == null) return null;
  const now = f & 0xf;
  const ever = f >> 16 & 0xf;
  if (!now && !ever) return ['is-ok', 'check', T('W normie'), T('bez spadków napięcia i dławienia od startu')];
  const low = (f & 0x1) || (f >> 16 & 0x1);
  return now ? ['is-hot', 'warn', low ? T('Za niskie napięcie') : T('Dławienie'), T('teraz: sprawdź zasilacz i kabel')] : ['is-warm', 'warn', T('Uwaga'), low ? T('od startu zdarzyły się spadki napięcia') : T('od startu zdarzało się dławienie')];
};

function resTile(k, label, value, sub) {
  const s = sparkPath(k);
  return `<div class="res-tile"><span class="res-l">${label}</span><span class="res-v" data-res="${k}-v">${value}</span>
    <span class="res-s" data-res="${k}-s">${sub}</span>
    <svg class="spark" viewBox="0 0 64 30" aria-hidden="true"><path data-res-spark="${k}" d="${s.d}"/><circle data-res-dot="${k}" cx="61" cy="${s.y}" r="4"/></svg></div>`;
}
function resChart(k) {
  const c = CHANNELS[k];
  const [, , ticks] = c.range();
  const limit = c.limit?.();
  const grid = ticks.map(t => `<line x1="0" x2="${RES_N - 1}" y1="${yOf(k, t)}" y2="${yOf(k, t)}"/>`).join('');
  const line = limit ? `<line class="ch-limit" x1="0" x2="${RES_N - 1}" y1="${yOf(k, limit)}" y2="${yOf(k, limit)}"/>` : '';
  return `<figure class="chart"><figcaption><b>${T(c.name)}</b><span data-res="${k}-now">${c.fmt(lastOf(k))}</span></figcaption>
    <div class="ch-plot" tabindex="0" data-chart="${k}" aria-label="${T('{0}, ostatnie 2 minuty', T(c.name))}">
      ${ticks.map(t => `<span class="ch-y" style="top:${yOf(k, t)}%">${c.tick(t)}</span>`).join('')}
      ${limit ? `<span class="ch-lim" style="top:${yOf(k, limit)}%">${limit} °C · ${T('dławienie')}</span>` : ''}
      <svg viewBox="0 0 ${RES_N - 1} 100" preserveAspectRatio="none" aria-hidden="true"><g class="ch-grid">${grid}</g>${line}
        <path class="ch-area" data-res-area="${k}" d="${areaPath(k)}"/><path class="ch-line" data-res-line="${k}" d="${linePath(k)}"/></svg>
      <span class="ch-x" hidden></span><span class="ch-tip" hidden><b></b><span></span></span></div>
    <div class="ch-t"><span>${T('−2 min')}</span><span>${T('−1 min')}</span><span>${T('teraz')}</span></div></figure>`;
}
function sampleRows() {
  const cpu = series('cpu'), temp = series('temp'), ram = series('ram');
  return Array.from({ length: Math.min(12, Math.ceil(cpu.length / 10)) }, (_, n) => cpu.length - 1 - n * 10).filter(i => i >= 0).map(i => `<tr><td>${i === cpu.length - 1 ? T('teraz') : T('−{0} s', (cpu.length - 1 - i))}</td><td class="num">${CHANNELS.cpu.fmt(cpu[i])}</td>${hasTemp() ? `<td class="num">${CHANNELS.temp.fmt(temp[i])}</td>` : ''}<td class="num">${CHANNELS.ram.fmt(ram[i])}</td></tr>`).join('');
}

function zasobyHtml() {
  const head = `<div class="page-head"><div><h1>${T('Zasoby')}</h1><p class="sub">${T('Procesor, pamięć i temperatura konsoli, co sekundę, dopóki ta strona jest otwarta. Przy otwartym WebUI żadna gra nie działa: pracuje tylko interfejs i usługi konsoli.')}</p></div></div>`;
  if (!V.stats?.cpu.length) return `<div class="page">${head}<div class="empty">${T('Czytam dane konsoli…')}</div></div>`;
  const power = powerState();
  const temp = hasTemp();
  return `<div class="page">${head}
    <div class="res-kpi">
      ${resTile('cpu', `${ICON.cpu}${T('Procesor')}`, CHANNELS.cpu.fmt(lastOf('cpu')), cpuSub())}
      ${resTile('ram', `${ICON.memory}${T('Pamięć')}`, CHANNELS.ram.fmt(lastOf('ram')), ramSub())}
      ${temp ? resTile('temp', `${ICON.thermo}${T('Temperatura')}`, CHANNELS.temp.fmt(lastOf('temp')), tempSub()) : ''}
      ${power ? `<div class="res-tile"><span class="res-l">${ICON.bolt}${T('Zasilanie')}</span><span class="res-v" data-res="power-v">${power[2]}</span>
        <span class="res-s"><span data-res="power-s"><span class="heat ${power[0]}">${ICON[power[1]]}${power[3]}</span></span> · ${T('działa od')} <span data-res="up">${uptime()}</span></span></div>` : ''}</div>
    <section><div class="sec-h"><h2>${T('Ostatnie 2 minuty')}</h2><p>${phone.matches ? T('dotknij wykresu, żeby odczytać wartość') : T('najedź na wykres, żeby odczytać wartość')}</p></div>
      <div class="res-charts">${resChart('cpu')}${temp ? resChart('temp') : ''}${resChart('ram')}</div>
      <details class="res-table"><summary>${T('Wartości co 10 sekund')}</summary><table class="tbl"><thead><tr><th>${T('Kiedy')}</th><th class="num">${T('Procesor')}</th>${temp ? `<th class="num">${T('Temperatura')}</th>` : ''}<th class="num">${T('Pamięć')}</th></tr></thead><tbody data-res="samples">${sampleRows()}</tbody></table></details></section>
    <div class="res-two">
      <section><div class="sec-h"><h2>${T('Rdzenie')}</h2><p data-res="mhz">${V.stats.mhz ? `${V.stats.mhz} MHz` : ''}</p></div><div class="list">${V.stats.cores.map((v, i) => `<div class="row res-core"><span class="row-t"><b>${T('Rdzeń {0}', i + 1)}</b></span>
        <span class="meter"><i data-res-core="${i}" style="width:${Math.round(v)}%"></i></span><span class="num" data-res="core${i}">${Math.round(v)} %</span></div>`).join('')}</div></section>
      <section><div class="sec-h"><h2>${T('Procesy')}</h2><p>${T('bez gry: tylko interfejs i usługi')}</p></div>
        <table class="tbl res-procs"><thead><tr><th>${T('Proces')}</th><th class="num">${T('Procesor')}</th><th class="num">${T('Pamięć')}</th></tr></thead><tbody data-res="procs">${procRows()}</tbody></table></section></div></div>`;
}

// Every sample: the numbers and lines in place (not render(), which would take the hover and the focus away).
let resHover = null;
function resLive() {
  const s = V.stats;
  if (!s?.cpu.length) return;
  const line = `${hasTemp() ? `${Math.round(lastOf('temp'))} °C · ` : ''}${Math.round(lastOf('cpu'))} %`;
  document.querySelectorAll('[data-live="res"]').forEach(el => { el.textContent = line; });
  if (V.page !== 'zasoby') return;
  const set = (k, html) => { const el = document.querySelector(`[data-res="${k}"]`); if (el) el.innerHTML = html; };
  set('cpu-v', CHANNELS.cpu.fmt(lastOf('cpu'))); set('cpu-s', cpuSub());
  set('ram-v', CHANNELS.ram.fmt(lastOf('ram'))); set('ram-s', ramSub());
  if (hasTemp()) { set('temp-v', CHANNELS.temp.fmt(lastOf('temp'))); set('temp-s', tempSub()); }
  const power = powerState();
  if (power) { set('power-v', power[2]); set('power-s', `<span class="heat ${power[0]}">${ICON[power[1]]}${power[3]}</span>`); }
  set('up', uptime()); set('mhz', s.mhz ? `${s.mhz} MHz` : ''); set('procs', procRows()); set('samples', sampleRows());
  for (const k of Object.keys(CHANNELS)) {
    set(`${k}-now`, CHANNELS[k].fmt(lastOf(k)));
    const sp = sparkPath(k);
    document.querySelector(`[data-res-spark="${k}"]`)?.setAttribute('d', sp.d);
    document.querySelector(`[data-res-dot="${k}"]`)?.setAttribute('cy', sp.y);
    document.querySelector(`[data-res-line="${k}"]`)?.setAttribute('d', linePath(k));
    document.querySelector(`[data-res-area="${k}"]`)?.setAttribute('d', areaPath(k));
  }
  s.cores.forEach((v, i) => { set(`core${i}`, `${Math.round(v)} %`); const b = document.querySelector(`[data-res-core="${i}"]`); if (b) b.style.width = `${Math.round(v)}%`; });
  if (resHover) chartPoint(resHover.el, resHover.i);
}
// Once a second on Zasoby; rarely elsewhere, for the column's line (and to notice the console is gone).
async function statsPoll() {
  if (V.S && !V.login && !V.gone) {
    try {
      const first = !V.stats?.cpu.length;
      V.stats = await api('/api/stats', {}, true);
      if (first && V.page === 'zasoby') render(); else resLive();
    } catch { /* api said what it had to */ }
  }
  setTimeout(statsPoll, V.page === 'zasoby' && !document.hidden ? 1000 : 5000);
}

// The crosshair and the one tooltip: the sample nearest the pointer, or moved with the arrow keys.
function chartPoint(el, i) {
  const k = el.dataset.chart;
  const s = series(k);
  i = Math.max(0, Math.min(RES_N - 1, i));
  resHover = { el, i };
  const x = el.querySelector('.ch-x'), tip = el.querySelector('.ch-tip');
  const at = i - (RES_N - s.length);
  const left = `${i / (RES_N - 1) * 100}%`;
  x.hidden = false; tip.hidden = false;
  x.style.left = left;
  tip.style.left = left;
  tip.classList.toggle('is-left', i > RES_N * 0.6);
  tip.querySelector('b').textContent = at >= 0 ? CHANNELS[k].fmt(s[at]) : '—';
  tip.querySelector('span').textContent = i === RES_N - 1 ? T('teraz') : T('{0} s temu', RES_N - 1 - i);
}
function chartOff(el) { el.querySelector('.ch-x').hidden = true; el.querySelector('.ch-tip').hidden = true; resHover = null; }
document.addEventListener('pointermove', e => {
  const el = e.target.closest?.('[data-chart]');
  if (!el) { if (resHover && document.activeElement !== resHover.el) chartOff(resHover.el); return; }
  const r = el.getBoundingClientRect();
  chartPoint(el, Math.round((e.clientX - r.left) / r.width * (RES_N - 1)));
});
document.addEventListener('pointerdown', e => {
  if (e.pointerType !== 'touch') return;
  const el = e.target.closest?.('[data-chart]');
  if (el) { const r = el.getBoundingClientRect(); chartPoint(el, Math.round((e.clientX - r.left) / r.width * (RES_N - 1))); } else if (resHover) chartOff(resHover.el);
});
document.addEventListener('pointercancel', () => { if (resHover) chartOff(resHover.el); });
document.addEventListener('focusin', e => { const el = e.target.closest?.('[data-chart]'); if (el && el.matches(':focus-visible')) chartPoint(el, RES_N - 1); });
document.addEventListener('focusout', e => { const el = e.target.closest?.('[data-chart]'); if (el) chartOff(el); });
document.addEventListener('keydown', e => {
  const el = e.target.closest?.('[data-chart]');
  if (!el || !resHover || (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight')) return;
  e.preventDefault();
  chartPoint(el, resHover.i + (e.key === 'ArrowLeft' ? -1 : 1) * (e.shiftKey ? 10 : 1));
});

// ---------- Teraz: a phone's first screen ----------

function nowUp() {
  const qs = queueSummary();
  const p = (qs.done + (qs.cur?.p ?? 0)) / Math.max(1, qs.total);
  return `<span class="now-up-t"><b>${qs.left ? T('Wgrywanie {0} z {1}', Math.min(qs.done + 1, qs.total), qs.total) : T('Wgrane {0} z {1}', qs.done, qs.total)}</b><span>${Math.round(p * 100)} %</span></span>
    <span class="meter"><i style="width:${Math.round(p * 100)}%"></i></span><small>${qs.cur ? esc(qs.cur.name) : qs.left ? T('w kolejce') : T('wszystkie już na karcie')}</small>`;
}
const resLine = () => { const s = V.stats; if (!s?.cpu.length) return ''; return `${hasTemp() ? `${Math.round(lastOf('temp'))} °C · ` : ''}${Math.round(lastOf('cpu'))} %`; };

function terazHtml() {
  const qs = queueSummary();
  const rows = waitingRows();
  const qr = qrGames();
  const list = pads();
  const pad = list?.[0];
  const S = V.S;
  const blocks = SYSTEMS.map(s => { const kb = lib().filter(g => g.sys === s.id).reduce((n, g) => n + g.kb, 0); return kb ? `<i style="flex:${kb} 0 0;--hue:${s.hue}"></i>` : ''; }).join('');
  return `<div class="page now"><div class="now-status" aria-label="${T('Stan konsoli')}">
      <span title="Wi-Fi: ${esc(S.wifi ?? '')}"><span class="g-good">${ICON.wifi}</span>sol.local</span>
      ${pad ? `<span title="${esc(pad.name)}">${ICON.pad}${pad.battery != null ? `<span class="g-good">${ICON.bat3}</span>${pad.battery} %` : ''}</span>` : ''}
      <span>${ICON.thermo}<span data-live="res">${resLine()}</span></span></div>
    ${qs.total ? `<a class="now-up" href="${href('wgraj')}" data-live="now-up">${nowUp()}</a>` : ''}
    ${lib().length ? '' : dropZone()}
    ${rows.length ? `<section><div class="sec-h"><h2>${T('Czeka na Ciebie')}</h2></div><div class="list">${rows.join('')}</div></section>` : ''}
    ${qr.length ? `<section><div class="sec-h"><h2>Quick Resume</h2></div><div class="insp-qr">${qr.map(g => `<a class="qr" href="${href(`gra/${g.id}`)}" style="text-decoration:none">${screen(g, 'qr', 188, 141)}<span class="qr-cap"><b>${esc(g.t)}</b><span>${ICON.pause}${dur(g.played)}</span></span></a>`).join('')}</div></section>` : ''}
    <section><div class="sec-h"><h2>${T('Karta')}</h2></div><a class="now-card" href="${href('karta')}"><span class="now-up-t"><b>${T('{0} wolne', bytes(S.free))}</b><span>${gry(lib().length)}</span></span>
      <span class="mini-bar" aria-hidden="true">${blocks}<i class="is-free" style="flex:${S.free / 1024} 0 0"></i></span></a></section>
    <section><div class="sec-h"><h2>${T('Podłączone')}</h2><p>${tvSince()}</p></div><div class="list">${(list ?? []).map(batteryRow).join('')}${browserRows()}</div></section></div>`;
}

// ---------- The drawer, and a file's actions on a phone ----------

function drawerSet(on, focus = true) {
  if (V.drawer === on) return;
  V.drawer = on;
  document.body.classList.toggle('drawer-open', on);
  document.querySelector('.main')?.toggleAttribute('inert', on);
  document.querySelector('.mbar-menu')?.setAttribute('aria-expanded', on);
  if (focus) document.querySelector(on ? '.side .nav-item.is-on' : '.mbar-menu')?.focus();
}

// A sheet from the bottom, kept apart from the page's redraws.
let bsEl = null;
function sheetHide() { if (!bsEl) return; bsEl.remove(); bsEl = null; document.body.classList.remove('bs-open'); }
function sheetFile(name) {
  const n = fsItem(name);
  if (!n) return;
  sheetHide();
  const { root, rest } = fsParts();
  const key = esc(n.name);
  const g = fsGame(root, rest, n.name);
  const top = fsAsk('karta', []);
  const targets = (top?.items ?? []).filter(k => k.dir && consoleFolder(k.name) && !(rest.length === 1 && rest[0] === k.name) && folderTakes(k.name, n.name));
  const item = (ic, label, attrs, cls = '') => `<button class="bs-item${cls}" ${attrs}>${ICON[ic]}<span>${label}</span></button>`;
  const meta = [bytes(n.size), n.dir ? plural(n.count, 'plik', 'pliki', 'plików') : whenOf(n.time)].filter(Boolean).join(' · ');
  const why = n.why ? T(n.why) : '';
  bsEl = document.createElement('div');
  bsEl.className = 'bs-wrap';
  bsEl.innerHTML = `<button class="bs-scrim" data-bs-close aria-label="${T('Zamknij')}"></button><div class="bs" role="dialog" aria-modal="true" aria-label="${key}">
    <div class="bs-h"><b>${key}</b><span>${meta}</span>${why ? `<span class="bs-why">${ICON.lock}${esc(why)}</span>` : ''}</div>
    <div class="bs-list">
      ${g && !n.dir ? `<a class="bs-item" href="${href(`gra/${g.id}`)}">${ICON.caretRight}<span>${T('Otwórz grę')}</span></a>` : ''}
      ${item('download', n.dir ? T('Pobierz jako .tar') : T('Pobierz'), `data-f-dl="${key}"`)}
      ${n.ren ? item('pencil', T('Zmień nazwę'), `data-f-ren="${key}"`) : ''}
      ${n.move && root === 'karta' ? `<label class="bs-item">${ICON.arrowsLR}<span>${T('Przenieś do…')}</span><select data-f-move-one="${key}" aria-label="${T('Przenieś do folderu')}"><option value="">${T('Wybierz folder')}</option>${targets.map(k => `<option value="${esc(k.name)}">${esc(k.name)}/</option>`).join('')}</select></label>` : ''}
      ${fsCanAny(n) ? item('checks', T('Zaznacz'), `data-f-pick-one="${key}"`) : ''}
      ${n.del ? item('trash', T('Usuń'), `data-f-one="${key}"`, ' is-danger') : ''}
    </div><button class="btn bs-cancel" data-bs-close>${T('Anuluj')}</button></div>`;
  document.body.append(bsEl);
  document.body.classList.add('bs-open');
}

// ---------- The shell: the column of tabs, the page beside it ----------

const PAGES = {
  teraz: ['Teraz', 'pulse', terazHtml],
  karta: ['Karta', 'sd', kartaHtml], dziennik: ['Dziennik', 'history', dziennikHtml], osiagniecia: ['Osiągnięcia', 'trophy', osiagnieciaHtml],
  dane: ['Dane gier', 'cards', daneHtml], pliki: ['Pliki', 'folder', plikiHtml], wgraj: ['Wgraj', 'upload', wgrajHtml], zasoby: ['Zasoby', 'cpu', zasobyHtml],
  konsola: ['Konsola', 'gear', konsolaHtml],
};
const TABS = ['zapisy', 'osiagniecia', 'informacje'];

// A link to a page: Karta is the page's own address on a computer, Teraz on a phone; a game beside its table is
// #gra/ID; the others #dziennik, #wgraj, #konsola/wifi. The path is plain text (route() decodes the address), so every
// segment is encoded here: a name from the address bar or the card cannot leave the attribute it is written into.
const href = path => (path ? `#${String(path).split('/').map(encodeURIComponent).join('/')}` : location.pathname);
const isPage = id => Object.prototype.hasOwnProperty.call(PAGES, id);
const KARTA = () => (phone.matches ? 'karta' : '');
const pageHref = id => href(id === (phone.matches ? 'teraz' : 'karta') ? '' : id);

function sideUp() {
  const qs = queueSummary();
  if (!qs.left) return '';
  const p = (qs.done + (qs.cur?.p ?? 0)) / qs.total;
  return `${T('{0} z {1}', qs.done + 1, qs.total)}${qs.cur ? ` · ${Math.round(qs.cur.p * 100)} %` : ''}<span class="meter"><i style="width:${Math.round(p * 100)}%"></i></span>`;
}

// The console's state at the foot of the column: the TV's status pill, glyphs lightly tinted by state.
function sideStatus() {
  const S = V.S;
  const w = S.cloud ? S.cloudWait : 0;
  const pad = pads()?.[0];
  const cloud = !S.cloud ? `${ICON.cloudOff}<span class="st">${T('Bez chmury')}</span>`
    : w ? `<span class="g-accent">${ICON.cloudUp}</span><span class="st">${plural(w, 'zapis czeka', 'zapisy czekają', 'zapisów czeka')}</span>` : `${ICON.cloud}<span class="st">${T('Zapisy w chmurze')}</span>`;
  return `<div class="side-status" aria-label="${T('Stan konsoli')}">
    <span title="Wi-Fi: ${esc(S.wifi ?? '')}${S.address ? ` · ${esc(S.address)}` : ''}"><span class="g-good">${ICON.wifi}</span><span class="st">sol.local</span></span>
    ${pad ? `<span title="${esc(pad.name)}"><span class="g-good">${ICON.bat3}</span><span class="st">${pad.battery != null ? T('Pad · {0} %', pad.battery) : T('Pad')}</span></span>` : ''}
    <span title="${T('Chmura')}">${cloud}</span>
    <span title="${onScreen('Strona działa, dopóki ekran WebUI na telewizorze jest otwarty', 'Strona działa, dopóki ekran WebUI na konsoli jest otwarty')}">${ICON.tv}<span class="st">${onScreen('Na TV od {0}', 'Otwarte od {0}', clockOf(0))}</span></span>
  </div>`;
}

function shell() {
  const S = V.S;
  const toCheck = lib().filter(g => g.how === 'none' || g.how === 'name').length;
  const log = CACHE.get('log');
  const today = new Date().toDateString();
  const playedToday = Array.isArray(log) ? log.filter(([end]) => end && new Date(end * 1000).toDateString() === today).reduce((n, [, secs]) => n + secs, 0) : 0;
  const nav = Object.entries(PAGES).filter(([id]) => id !== 'teraz' || phone.matches).map(([id, [name, ic]]) => {
    const on = V.page === id;
    const sub = id === 'karta' ? (lib().length ? gry(lib().length) : T('pusta karta')) : id === 'dziennik' && playedToday ? T('dziś {0}', dur(playedToday))
      : id === 'osiagniecia' ? (S.ra ? T('{0} pkt', S.ra.points) : T('nie zalogowano')) : id === 'dane' && toCheck ? T('{0} do sprawdzenia', toCheck)
      : id === 'pliki' ? T('{0} wolne', bytes(S.free)) : id === 'teraz' && waitingRows().length ? T('{0} czeka na Ciebie', waitingRows().length) : '';
    const small = id === 'wgraj' ? `<small data-live="up">${sideUp()}</small>` : id === 'zasoby' ? `<small data-live="res">${resLine()}</small>`
      : sub ? `<small>${sub}</small>` : '';
    const subs = id === 'konsola' && on ? `<div class="side-sub">${SET_SECS.map(([sid, n, sic]) => `<a href="${href(`konsola/${sid}`)}" data-set="${sid}" class="${V.setSec === sid ? 'is-on' : ''}" title="${T(n)}">${ICON[sic]}<span>${T(n)}</span></a>`).join('')}</div>` : '';
    return `<a class="nav-item${on ? ' is-on' : ''}" href="${pageHref(id)}"${on ? ' aria-current="page"' : ''} title="${T(name)}">${ICON[ic]}<span class="nav-t"><b>${T(name)}</b>${small}</span></a>${subs}`;
  }).join('');
  return `<header class="mbar"><button class="icon-btn mbar-menu" data-drawer aria-label="${T('Menu')}" aria-controls="side" aria-expanded="${V.drawer}">${ICON.listIcon}</button>
    <h1 class="mbar-t">${T(PAGES[V.page][0])}</h1><button class="icon-btn mbar-up" data-pick-files aria-label="${T('Wgraj gry')}">${ICON.upload}</button></header>
  <div class="shell"><aside class="side" id="side"><button class="icon-btn side-x" data-drawer-close aria-label="${T('Zamknij menu')}">${ICON.close}</button>
    <a class="brand-wrap" href="${href('')}" aria-label="sol, WebUI">${brandHtml(LOGO_CHOSEN)}<small>WebUI</small></a>
    <nav class="side-nav" aria-label="${T('Strony')}">${nav}</nav>
    <button class="btn btn-ink side-pick" data-pick-files title="${T('Wgraj gry')}">${ICON.upload}<span class="lbl">${T('Wgraj gry')}</span></button>
    ${sideStatus()}
  </aside><button class="scrim" data-drawer-close tabindex="-1" aria-label="${T('Zamknij menu')}"></button><main class="main"${V.drawer ? ' inert' : ''}>${PAGES[V.page][2]()}</main></div>`;
}

// ---------- Gates: before the page ----------

function loginGate() {
  const wrong = !!V.err;
  return `<div class="gate"><div class="gate-card">${brandHtml(LOGO_CHOSEN)}<h1>${onScreen('Wpisz kod z telewizora', 'Wpisz kod z ekranu konsoli')}</h1>
    <p>${onScreen('Telewizor pokazuje go na ekranie WebUI, pod kodem QR. Kod QR zeskanowany telefonem wpuszcza bez wpisywania.', 'Konsola pokazuje go na ekranie WebUI, pod kodem QR. Kod QR zeskanowany telefonem wpuszcza bez wpisywania.')}</p>
    <form class="code${wrong ? ' is-err' : ''}" id="login">${[0, 1, 2, 3].map(i => `<input inputmode="numeric" autocomplete="one-time-code" maxlength="1" aria-label="${T('Cyfra {0}', i + 1)}" data-digit="${i}">`).join('')}</form>
    ${wrong ? `<p class="gate-err">${ICON.warn}${esc(V.err)}</p>` : ''}
    <div><button class="btn btn-ink" type="submit" form="login">${T('Wejdź')}</button></div>
    <div class="gate-tv">${ICON.tv}<span>${onScreen('Nie widzisz kodu? Otwórz ekran WebUI na konsoli. Strona działa, dopóki ten ekran jest otwarty.', 'Nie widzisz kodu? Otwórz ekran WebUI na konsoli. Strona działa, dopóki ten ekran jest otwarty.')}</span></div></div></div>`;
}
const GATES = {
  wait: () => '<div class="gate"></div>',
  login: loginGate,
  blocked: () => `<div class="gate"><div class="gate-card">${brandHtml(LOGO_CHOSEN)}<h1>${T('Za dużo prób')}</h1>
    <p>${onScreen('Konsola nie przyjmie już kodu z tej sesji. Zamknij ekran WebUI na telewizorze i otwórz go ponownie: pokaże nowy kod.', 'Konsola nie przyjmie już kodu z tej sesji. Zamknij ekran WebUI na konsoli i otwórz go ponownie: pokaże nowy kod.')}</p>
    <div class="gate-tv">${ICON.tv}<span>${T('To zabezpieczenie przed zgadywaniem kodu przez kogoś innego w tej sieci.')}</span></div></div></div>`,
  gone: () => `<div class="gate"><div class="gate-card">${brandHtml(LOGO_CHOSEN)}<h1>${T('WebUI jest zamknięte')}</h1>
    <p>${onScreen('Konsola nie odpowiada: ekran WebUI na telewizorze został zamknięty albo konsola zmieniła sieć. Otwórz go ponownie i odśwież tę stronę.', 'Konsola nie odpowiada: ekran WebUI na konsoli został zamknięty albo konsola zmieniła sieć. Otwórz go ponownie i odśwież tę stronę.')}</p>
    <div><button class="btn btn-ink" data-reload>${ICON.restart}${T('Odśwież')}</button></div></div></div>`,
};

// ---------- Render, route ----------

const SCROLLERS = ['.m-insp', '.sys-row', '.set-jump', '.g-tabs', '.crumbs', '.side'];
let lastKey = '';

function render() {
  if (!V) return;
  const gate = V.gone ? 'gone' : V.blocked ? 'blocked' : V.login ? 'login' : !V.S ? 'wait' : null;
  // Keep what was typed and where the caret was across a redraw.
  const keep = {};
  document.querySelectorAll('#app input[id], #app textarea[id], #app select[id]').forEach(el => { keep[el.id] = el.value; });
  const act = document.activeElement;
  const focus = act?.id ? { id: act.id, s: act.selectionStart, e: act.selectionEnd } : null;
  popHide();
  const key = `${gate}|${V.page}|${V.path}`;
  const same = key === lastKey;
  lastKey = key;
  const kept = same ? SCROLLERS.map(s => [s, document.querySelector(s)]).filter(([, el]) => el).map(([s, el]) => [s, el.scrollLeft, el.scrollTop]) : [];
  $('#app').innerHTML = gate ? GATES[gate]() : shell();
  for (const [s, l, t] of kept) { const el = document.querySelector(s); if (el) { el.scrollLeft = l; el.scrollTop = t; } }
  if (!same) document.querySelector('.m-insp.is-game')?.classList.add('is-enter');
  // A form that was saved shows what was saved; one on another game or page starts as it is.
  if (same && !V.fresh) for (const [id, v] of Object.entries(keep)) { const el = document.getElementById(id); if (el && id !== 'q') el.value = v; }
  V.fresh = false;
  if (focus) { const el = document.getElementById(focus.id); if (el) { el.focus(); try { el.setSelectionRange(focus.s, focus.e); } catch { /* not a text field */ } } }
  if (gate === 'login' && !same) document.querySelector('[data-digit="0"]')?.focus();
  document.title = gate || !V.S ? 'Sol WebUI' : `${T(PAGES[V.page][0])} · Sol WebUI`;
}

function route() {
  let raw;
  try { raw = decodeURIComponent(location.hash.slice(1)); } catch { raw = location.hash.slice(1); }
  drawerSet(false, false);
  sheetHide();
  // On a computer Karta is the page's own address and an old #karta becomes it; on a phone Karta keeps #karta.
  const karta = raw === 'karta' || raw.startsWith('karta/');
  if (karta) { raw = raw.slice(6); if (raw || !phone.matches) history.replaceState(null, '', href(raw)); }
  const [page, ...rest] = raw.split('/');
  const other = isPage(page) && page !== 'karta' && (page !== 'teraz' || phone.matches);
  const next = other ? page : page === 'gra' || karta || !phone.matches ? 'karta' : 'teraz';
  const changed = next !== V.page;
  const path = other ? rest.join('/') : page === 'gra' ? `gra/${rest[0]}` : '';
  // Where a game's sheet goes back to on a phone: the page it was opened from, which is one of the pages.
  if (path.startsWith('gra/') && !V.path.startsWith('gra/')) V.back = V.page === 'teraz' || !isPage(V.page) ? '' : V.path ? `${V.page}/${V.path}` : V.page;
  V.page = next;
  if (page === 'gra' && TABS.includes(rest[1])) V.tab = rest[1];
  if (path !== V.path) Object.assign(V, { achFilter: 'all', fsSel: new Set(), fsQ: '', fsRen: null, fsAsk: false, fsNew: false, fsPick: false, armed: null });
  V.path = path;
  // Pages read afresh when they are opened.
  if (changed) { if (next === 'dziennik') { forget('log'); forget('ra:history'); } if (next === 'pliki') forget('fs:'); if (next === 'osiagniecia' || next === 'karta') forget('ra:'); if (next === 'teraz' || next === 'konsola') forget('pads'); }
  if (path.startsWith('gra/')) forget(`saves:${path.slice(4)}`);
  render();
  if (V.page === 'konsola') {
    const sec = SET_SECS.find(([id]) => id === path)?.[0];
    if (sec) { V.setSec = sec; markSet(); document.getElementById(`set-${sec}`)?.scrollIntoView({ block: 'start' }); }
    else if (changed) { V.setSec = SET_SECS[0][0]; markSet(); window.scrollTo(0, 0); }
  } else if (changed) window.scrollTo(0, 0);
}
function go(path) { history.pushState(null, '', href(path)); route(); }

// ---------- Events ----------

async function setFlag(g, what, on) {
  await post(`/api/${what}`, { ...gameParams(g), on: on ? '1' : '0' });
}

document.addEventListener('click', async e => {
  const t = e.target.closest('button, a, [data-row], [data-f-sel], [data-f-all], [data-f-row]');
  if (!t) return;
  if (e.target.closest('.chk') && e.target.tagName !== 'INPUT') return;
  const d = t.dataset;
  // A button that asks to be pressed twice forgets once anything else is pressed.
  const arms = d.delSave || d.delGame || 'reboot' in d;
  if (!arms) V.armed = null;
  if ('drawer' in d) { drawerSet(!V.drawer); return; }
  if ('drawerClose' in d) { drawerSet(false); return; }
  if (V.drawer && t.closest('.side')) drawerSet(false, false);
  if (t.closest('.bs') || 'bsClose' in d) sheetHide();
  const to = t.tagName === 'A' && !t.target && !d.set && !d.goSet && !t.hasAttribute('download') && !e.metaKey && !e.ctrlKey && !e.shiftKey ? t.getAttribute('href') : null;
  if (to === location.pathname || to?.startsWith('#')) { e.preventDefault(); history.pushState(null, '', to); route(); return; }
  if ('pickFiles' in d) $('#files').click();
  else if ('reload' in d) location.reload();
  else if (d.sys) { V.sys = V.sys === d.sys ? 'all' : d.sys; render(); }
  else if (d.row) go(`gra/${d.row}`);
  else if (d.tab) { V.tab = d.tab; V.achFilter = 'all'; render(); }
  else if (d.ach) { V.achFilter = d.ach; render(); }
  else if (d.sort) { V.sort = { by: d.sort, dir: V.sort.by === d.sort ? -V.sort.dir : d.sort === 't' || d.sort === 'sys' ? 1 : -1 }; render(); }
  else if ('showHidden' in d) { V.showHidden = !V.showHidden; render(); }
  else if (d.fav) {
    const g = byId(d.fav);
    try { await setFlag(g, 'fav', !g.fav); g.fav = !g.fav; render(); toast(g.fav ? T('{0} w Galerii Sław na konsoli', g.t) : T('{0} poza Galerią Sław', g.t), g.fav ? 'star' : 'starLine'); } catch (err) { fail(err); }
  }
  else if (d.hide) {
    const g = byId(d.hide);
    try { await setFlag(g, 'hide', !g.hidden); g.hidden = !g.hidden; render(); toast(g.hidden ? T('Ukryta w bibliotece na telewizorze; plik zostaje na karcie') : T('Znowu widać ją na telewizorze'), g.hidden ? 'eyeOff' : 'eye'); } catch (err) { fail(err); }
  }
  else if (d.dl) dl(d.dl);
  else if (d.delSave) {
    const [id, slot] = d.delSave.split('|');
    const key = `save:${id}:${slot}`;
    if (!armed(key)) { V.armed = key; render(); return; }
    V.armed = null;
    const g = byId(id);
    try { await post('/api/save/delete', { ...gameParams(g), slot }); toast(V.S.cloud ? T('Usunięto. Z chmury zniknie przy następnym wysłaniu.') : T('Usunięto z karty'), 'trash'); forget(`saves:${id}`); await load(); } catch (err) { fail(err); }
  }
  else if (d.saveUp !== undefined) { const [id, slot] = d.saveUp.split('|'); V.saveFor = { id, slot }; $('#save-file').click(); }
  else if (d.delGame) {
    const key = `game:${d.delGame}`;
    if (!armed(key)) { V.armed = key; render(); return; }
    V.armed = null;
    const g = byId(d.delGame);
    try { await post('/api/delete', gameParams(g)); go(KARTA()); toast(T('{0} usunięta z karty. Jej zapisy zostały.', g.t), 'trash'); await load(); } catch (err) { fail(err); }
  }
  else if (d.job) jobStart(d.job);
  else if (d.achGames) { V.achGames = d.achGames; render(); }
  else if (d.factsReset) { const g = byId(d.factsReset); try { await post('/api/game/edit', { ...gameParams(g), reset: '1' }); forget(`game:${g.id}`); V.fresh = true; toast(T('Znów dane z bazy'), 'restart'); await load(); } catch (err) { fail(err); } }
  else if ('mcp' in d) mcpDo(mcpState()?.on ? 'off' : 'on');
  else if (d.mcpDo) mcpDo(d.mcpDo, d.mcpId);
  else if (d.copy) copyText(d.copy).then(() => toast(T('Skopiowano'), 'check'));
  else if (d.artPick !== undefined) { V.artFor = d.artPick === '' ? null : d.artPick; $('#art-file').click(); }
  else if (d.artOff) { const g = byId(d.artOff); try { await post('/api/cover/remove', gameParams(g)); toast(T('{0}: bez własnej okładki', g.t), 'restart'); await load(); setTimeout(() => load().catch(() => {}), 2500); } catch (err) { fail(err); } }
  else if (d.fSheet) sheetFile(d.fSheet);
  else if ('fPick' in d) { V.fsPick = !V.fsPick; if (!V.fsPick) { V.fsSel = new Set(); V.fsAsk = false; } render(); }
  else if (d.fPickOne) { V.fsPick = true; V.fsSel = new Set([d.fPickOne]); V.fsAsk = false; render(); }
  else if (d.fRow) {
    if (!phone.matches || V.fsRen === d.fRow) return;
    const n = fsItem(d.fRow);
    if (!n) return;
    if (V.fsPick) { if (fsCanAny(n)) { if (V.fsSel.has(n.name)) V.fsSel.delete(n.name); else V.fsSel.add(n.name); V.fsAsk = false; render(); } }
    else if (n.dir) { const { root, rest } = fsParts(); go(`pliki/${[root, ...rest, n.name].join('/')}`); }
    else sheetFile(n.name);
  }
  else if ('fAll' in d) { const { root, rest } = fsParts(); const all = (fsAsk(root, rest)?.items ?? []).filter(fsCanAny); V.fsSel = V.fsSel.size === all.length ? new Set() : new Set(all.map(k => k.name)); V.fsAsk = false; render(); }
  else if (d.fSel) { if (V.fsSel.has(d.fSel)) V.fsSel.delete(d.fSel); else V.fsSel.add(d.fSel); V.fsAsk = false; render(); }
  else if ('fNone' in d) { V.fsSel = new Set(); V.fsAsk = false; render(); }
  else if (d.fAsk !== undefined) { V.fsAsk = !!d.fAsk; if (!V.fsAsk && phone.matches && !V.fsPick) V.fsSel = new Set(); render(); }
  else if (d.fOne) { V.fsSel = new Set([d.fOne]); V.fsAsk = true; render(); }
  else if ('fDel' in d) fsDelete([...V.fsSel].filter(n => fsItem(n)?.del));
  else if (d.fDl) fsDownload([d.fDl]);
  else if ('fDlSel' in d) fsDownload([...V.fsSel]);
  else if (d.fRen !== undefined) { V.fsRen = d.fRen || null; render(); const el = document.getElementById('fs-name'); if (el) { el.focus(); el.setSelectionRange(0, el.value.replace(/\.p8\.png$|\.[^.]+$/i, '').length); } }
  else if ('fRenSave' in d) fsRename();
  else if (d.fNew !== undefined) { V.fsNew = !!d.fNew; render(); document.getElementById('fs-new')?.focus(); }
  else if ('fMk' in d) fsMkdir();
  else if (d.match !== undefined) {
    const g = d.match === '' ? null : byId(d.match);
    V.match = d.match === '' || V.match === g?.id ? null : g.id;
    V.matchQ = g ? g.file.split('/').pop().replace(/\.[^.]+$/, '').replace(/[_-]+/g, ' ').replace(/ \(.*$/, '') : '';
    if (V.match) matchSearch(g);
    render();
    document.getElementById('m-q')?.focus();
  }
  else if (d.matchPick) { const [id, i] = d.matchPick.split('|'); const g = byId(id); const h = V.matchHits[+i]; matchSet(g, h.name, T('{0} to teraz {1}: tytuł, rok, studio i okładka z bazy', g.t, h.name)); }
  else if (d.matchNot) { const g = byId(d.matchNot); matchSet(g, '-', T('Zostaje tytuł z nazwy pliku, bez okładki i opisu z bazy')); }
  else if (d.matchOk) { const g = byId(d.matchOk); matchSet(g, g.name, T('{0} zostaje, konsola zapamięta wybór', g.t)); }
  else if (d.matchAuto) { const g = byId(d.matchAuto); matchSet(g, '', T('{0}: konsola znów rozpoznaje ją sama', g.t)); }
  else if ('logAll' in d) { V.logAll = true; render(); }
  else if (d.goSet) { e.preventDefault(); go(`konsola/${d.goSet}`); }
  // A section of the settings: scrolled to when the page is open, the address following without a jump.
  else if (d.set) { e.preventDefault(); if (V.page !== 'konsola') go(`konsola/${d.set}`); else { V.setSec = d.set; markSet(); spyLock = Date.now() + 900; history.replaceState(null, '', href(`konsola/${d.set}`)); document.getElementById(`set-${d.set}`)?.scrollIntoView({ behavior: 'smooth', block: 'start' }); } }
  else if (d.cloudForm !== undefined) { V.cloudForm = d.cloudForm || null; V.cloudErr = ''; render(); }
  else if ('cloudOff' in d) { try { await post('/api/cloud/unlink'); await load(); } catch (err) { fail(err); } }
  else if ('ra' in d) { V.raForm = !V.raForm; V.raErr = ''; render(); }
  else if ('raOut' in d) { try { await post('/api/ra/logout'); forget('ra'); await load(); } catch (err) { fail(err); } }
  else if (d.cec) { const on = !V.S.tv[d.cec]; try { await post('/api/setting', { key: `tv.${d.cec}`, on: on ? '1' : '0' }); V.S.tv[d.cec] = on; render(); } catch (err) { fail(err); } }
  else if ('updatePick' in d) $('#update-file').click();
  else if ('reboot' in d) {
    if (!armed('reboot')) { V.armed = 'reboot'; render(); return; }
    V.armed = null;
    await post('/api/reboot').catch(() => {});
    V.gone = true;
    render();
  }
});

document.addEventListener('submit', async e => {
  e.preventDefault();
  if (e.target.id === 'login') {
    const code = [...e.target.querySelectorAll('[data-digit]')].map(i => i.value).join('');
    await signIn(code);
  } else if (e.target.id === 'facts') {
    const g = byId(e.target.dataset.game);
    const fields = {};
    for (const el of e.target.querySelectorAll('[data-f]')) if (el.value !== el.dataset.orig) fields[el.dataset.f] = el.value;
    if (!Object.keys(fields).length) { toast(T('Bez zmian'), 'check'); return; }
    try {
      await post('/api/game/edit', { ...gameParams(g), ...fields });
      forget(`game:${g.id}`);
      V.fresh = true;
      toast(T('Zapisano'), 'check');
      await load();
    } catch (err) { fail(err); }
  } else if (e.target.id === 'cf') {
    const btn = e.target.querySelector('.btn-ink');
    btn.disabled = true;
    btn.textContent = T('Sprawdzam…');
    try {
      await post('/api/cloud', { url: $('#c-url').value, token: $('#c-token').value });
      Object.assign(V, { cloudForm: null, cloudErr: '' });
      toast(T('Chmura połączona'), 'cloud');
      await load();
    } catch (err) { V.cloudErr = err.message; render(); }
  } else if (e.target.id === 'ra') {
    const btn = e.target.querySelector('.btn-ink');
    btn.disabled = true;
    btn.textContent = T('Loguję…');
    try {
      await post('/api/ra', { user: $('#r-user').value, password: $('#r-pass').value });
      Object.assign(V, { raForm: false, raErr: '' });
      forget('ra');
      await load();
      toast(T('Zalogowano jako {0}', V.S.ra?.user ?? ''), 'trophy');
    } catch (err) { V.raErr = err.message; render(); }
  }
});

async function signIn(code) {
  try {
    await post('/api/login', { code });
    V.err = '';
    V.login = false;
    await load();
  } catch (err) {
    if (err.message === 'gone') return;
    V.err = err.message;
    render();
    document.querySelector('[data-digit="0"]')?.focus();
  }
}

document.addEventListener('input', e => {
  if (e.target.dataset.digit !== undefined) {
    const i = +e.target.dataset.digit;
    e.target.value = e.target.value.replace(/\D/g, '').slice(-1);
    if (e.target.value && i < 3) document.querySelector(`[data-digit="${i + 1}"]`)?.focus();
    if (i === 3 && e.target.value) {
      const all = [...document.querySelectorAll('[data-digit]')].map(x => x.value).join('');
      if (all.length === 4) signIn(all);
    }
    return;
  }
  if (e.target.id === 'm-q') { V.matchQ = e.target.value; matchSearch(byId(V.match)); render(); return; }
  if (e.target.id === 'fs-q') { V.fsQ = e.target.value; V.fsSel = new Set(); render(); return; }
  if (e.target.id !== 'q') return;
  V.q = e.target.value;
  render();
});

document.addEventListener('keydown', e => {
  if (e.key === 'Escape') { if (bsEl) sheetHide(); else if (V.drawer) drawerSet(false); }
  if (e.target.dataset?.digit !== undefined && e.key === 'Backspace' && !e.target.value) {
    const i = +e.target.dataset.digit;
    if (i > 0) { const prev = document.querySelector(`[data-digit="${i - 1}"]`); prev.value = ''; prev.focus(); e.preventDefault(); }
  }
  if (e.target.id === 'fs-name') { if (e.key === 'Enter') fsRename(); if (e.key === 'Escape') { V.fsRen = null; render(); } }
  if (e.target.id === 'fs-new') { if (e.key === 'Enter') fsMkdir(); if (e.key === 'Escape') { V.fsNew = false; render(); } }
});

document.addEventListener('paste', e => {
  if (e.target.dataset?.digit === undefined) return;
  const code = (e.clipboardData?.getData('text') ?? '').replace(/\D/g, '').slice(0, 4);
  if (code.length !== 4) return;
  e.preventDefault();
  signIn(code);
});

document.addEventListener('change', async e => {
  const d = e.target.dataset;
  if (d.sortBy !== undefined) { const by = e.target.value; V.sort = { by, dir: by === 't' || by === 'sys' ? 1 : -1 }; render(); return; }
  if ((d.fMove !== undefined || d.fMoveOne) && e.target.value) {
    const to = e.target.value;
    const names = d.fMoveOne ? [d.fMoveOne] : [...V.fsSel].filter(n => fsItem(n)?.move);
    sheetHide();
    fsMove(names, to);
    return;
  }
  if (d.place && e.target.value) {
    const name = d.place;
    try {
      const res = await post('/api/move', { file: name, sys: e.target.value });
      const f = V.queue.find(x => x.name === name);
      if (f) f.res = res;
      toast(T('{0} jest w {1}/', name, e.target.value), 'folder');
      await load();
    } catch (err) { fail(err); }
    return;
  }
  if (e.target.id === 'files') { const rest = takeCovers([...e.target.files], null); if (rest.length) addFiles(rest); e.target.value = ''; }
  if (e.target.id === 'art-file') { takeCovers([...e.target.files], V.artFor == null ? null : byId(V.artFor), true); V.artFor = null; e.target.value = ''; }
  if (e.target.id === 'update-file' && e.target.files[0]) { sendUpdate(e.target.files[0]); e.target.value = ''; }
  if (e.target.id === 'save-file' && e.target.files[0]) {
    const file = e.target.files[0];
    e.target.value = '';
    const { id } = V.saveFor;
    let slot = V.saveFor.slot;
    const g = byId(id);
    const vmu = g.sys === 'dc' && (slot === 'sram' || file.name === 'sram' || /\.vmu$/i.test(file.name));
    // Downloads use "Game (state-1)" while the saves folder contains just "state-1".
    const prefix = `${stemOf(g.file)} (`;
    const name = file.name.startsWith(prefix) && file.name.endsWith(')') ? file.name.slice(prefix.length, -1) : file.name;
    if (g.sys === 'ps2' || g.sys === 'xbox') {
      if (!slot && /^(sram|qr|state-\d+)$/.test(name)) slot = name;
      if (g.sys === 'ps2' && (slot === 'sram' || /\.(ps2|srm|sav)$/i.test(file.name))) {
        if (file.size !== 16384 * 528) {
          toast(T('Wgraj obraz karty PS2 (.ps2) o rozmiarze 8 650 752 bajtów.'), 'warn');
          return;
        }
        slot = 'sram';
      }
    } else if (sharedStorage(g) || (g.sys === 'dc' && !vmu)) {
      slot = name;
      if (!/^(qr|state-\d+)$/.test(slot)) {
        toast(T('Wybierz stan pobrany dla tej gry albo plik o nazwie qr lub state-1.'), 'warn');
        return;
      }
    }
    try {
      await api(`/api/save?${query({ ...gameParams(g), slot, name: file.name })}`, { method: 'PUT', body: file });
      forget(`saves:${id}`);
      toast(T('Zapis wgrany'), 'save');
      await load();
    } catch (err) { fail(err); }
  }
});

// ---------- Files dragged over the page; one's own covers ----------

// A picture for a game: its own cover, at <console's folder>/media/boxart/<the game's file name>.png or .webp, the only
// two the console reads. A picture dropped on a game, or chosen for one, is that game's; several at once go by name,
// each to the game whose file it is named after. A .p8.png is a cartridge.
const isArt = name => /\.(png|webp|jpe?g)$/i.test(name) && !/\.p8\.png$/i.test(name);
const baseOf = name => name.split('/').pop().replace(/\.[^.]+$/, '').toLowerCase();
// Takes the pictures out of a list of files, sends them, and gives back the rest (the games).
function takeCovers(files, game) {
  const arts = files.filter(f => isArt(f.name));
  if (arts.length) putCovers(arts, game);
  return files.filter(f => !isArt(f.name));
}
async function putCovers(arts, game) {
  const bad = arts.filter(f => /\.jpe?g$/i.test(f.name));
  const good = arts.filter(f => !bad.includes(f));
  let done = 0, last = null;
  const lost = [];
  for (const f of good) {
    const g = game && good.length === 1 ? game : lib().find(x => baseOf(x.file) === baseOf(f.name) || x.t.toLowerCase() === baseOf(f.name));
    if (!g) { lost.push(f.name); continue; }
    try {
      await api(`/api/cover?${query(gameParams(g))}`, { method: 'PUT', body: f });
      done++; last = g;
    } catch (err) { fail(err); }
  }
  await load().catch(() => {});
  if (bad.length) toast(T('Konsola czyta okładki tylko w PNG i WebP. Zapisz JPG w jednym z nich'), 'warn');
  else if (lost.length) toast(T('Nie wiem, czyja to okładka: {0}. Nazwij obraz jak plik gry albo upuść go na grę', lost[0]), 'warn');
  else if (done === 1) toast(T('{0}: własna okładka', last.t), 'check');
  else if (done) toast(T('Własne okładki: {0}', gry(done)), 'check');
}

let dragDepth = 0;
const overlay = () => $('#drop-over');
let dragRow = null;
function dragMark(e) {
  const art = [...(e.dataTransfer?.items ?? [])].some(i => i.kind === 'file' && i.type.startsWith('image/'));
  const row = art ? e.target.closest?.('[data-row]') ?? null : null;
  if (row !== dragRow) { dragRow?.classList.remove('is-drop'); row?.classList.add('is-drop'); dragRow = row; }
  const g = row ? byId(row.dataset.row) : art ? openGame() : null;
  $('#drop-t').textContent = g ? T('Okładka dla: {0}', g.t) : art ? T('Upuść na grę albo nazwij obraz jak jej plik') : T('Upuść, a konsola rozpozna gry');
}
function dragEnd() { dragDepth = 0; overlay().hidden = true; dragRow?.classList.remove('is-drop'); dragRow = null; }
const ready = () => V.S && !V.login && !V.gone && !V.blocked;
window.addEventListener('dragenter', e => {
  if (!ready() || !e.dataTransfer?.types?.includes('Files')) return;
  dragDepth++;
  overlay().classList.toggle('is-quiet', V.page === 'karta');
  overlay().hidden = false;
  dragMark(e);
});
window.addEventListener('dragleave', () => { if (--dragDepth <= 0) dragEnd(); });
window.addEventListener('dragover', e => { if (ready() && e.dataTransfer?.types?.includes('Files')) { e.preventDefault(); dragMark(e); } });
window.addEventListener('drop', e => {
  if (!e.dataTransfer?.files?.length) return;
  e.preventDefault();
  if (!ready()) return;
  const row = e.target.closest?.('[data-row]');
  const rest = takeCovers([...e.dataTransfer.files], row ? byId(row.dataset.row) : openGame());
  dragEnd();
  if (rest.length) addFiles(rest);
});

// ---------- Popover over a block of the card ----------

let popEl = null;
let popFor = null;
let popT = 0;
function popHide() { clearTimeout(popT); popT = 0; popEl?.remove(); popEl = null; popFor = null; }
function popShow(el) {
  popHide();
  popFor = el;
  popEl = document.createElement('div');
  popEl.className = 'pop';
  popEl.setAttribute('role', 'tooltip');
  popEl.innerHTML = popHtml(el.dataset.pop);
  document.body.append(popEl);
  const r = el.getBoundingClientRect();
  const x = Math.min(Math.max(8, r.left + r.width / 2 - popEl.offsetWidth / 2), innerWidth - popEl.offsetWidth - 8);
  const above = r.bottom + 8 + popEl.offsetHeight > innerHeight - 8;
  popEl.style.left = `${x}px`;
  popEl.style.top = `${above ? r.top - popEl.offsetHeight - 8 : r.bottom + 8}px`;
}
const canHover = matchMedia('(hover: hover)');
document.addEventListener('mouseover', e => {
  if (!canHover.matches) return;
  const el = e.target.closest('[data-pop]');
  if (!el) { if (popEl || popT) popHide(); return; }
  if (el === popFor) return;
  if (popEl) { popShow(el); return; }
  clearTimeout(popT);
  popT = setTimeout(() => popShow(el), 150);
});
document.addEventListener('focusin', e => { if (!canHover.matches) return; const el = e.target.closest('[data-pop]'); if (el) popShow(el); });
document.addEventListener('focusout', e => { if (e.target.closest?.('[data-pop]')) popHide(); });
window.addEventListener('scroll', popHide, { passive: true });

// Konsola: the tab's sub-items follow the section in view, except while the page glides to a clicked one.
let spyLock = 0;
function markSet() {
  document.querySelectorAll('.side-sub a, .set-jump a').forEach(a => a.classList.toggle('is-on', a.dataset.set === V.setSec));
  const on = phone.matches && document.querySelector('.set-jump a.is-on');
  if (on) on.parentNode.scrollLeft = on.offsetLeft - on.parentNode.offsetLeft - 16;
}
window.addEventListener('scroll', () => {
  if (!ready() || V.page !== 'konsola' || Date.now() < spyLock) return;
  const secs = [...document.querySelectorAll('.set-sec')];
  if (!secs.length) return;
  const line = (phone.matches ? document.querySelector('.mbar').offsetHeight + 60 : 0) + 48;
  const atEnd = innerHeight + scrollY >= document.documentElement.scrollHeight - 4;
  const cur = atEnd ? secs.at(-1) : secs.filter(x => x.getBoundingClientRect().top <= line + 8).at(-1) ?? secs[0];
  V.setSec = cur.id.slice(4);
  markSet();
}, { passive: true });

let resizeT;
let resizeW = innerWidth;
window.addEventListener('resize', () => { if (innerWidth === resizeW) return; resizeW = innerWidth; clearTimeout(resizeT); resizeT = setTimeout(() => { if (ready() && V.page === 'karta') render(); }, 120); });

// ---------- Start ----------

const phone = matchMedia('(max-width: 900px)');
V = {
  S: null, at: 0, login: false, gone: false, blocked: false, err: '', page: 'karta', path: '', tab: 'zapisy', achFilter: 'all', achGames: 'tok',
  match: null, matchQ: '', matchHits: [], fsSel: new Set(), fsQ: '', fsRen: null, fsAsk: false, fsNew: false, fsPick: false, drawer: false, back: null, artFor: null, saveFor: null,
  sys: 'all', q: '', sort: { by: 't', dir: 1 }, showHidden: true, cloudForm: null, cloudErr: '', raForm: false, raErr: '', setSec: 'wifi', job: null, update: null, armed: null, logAll: false, stats: null,
  queue: [], batch: 0,
};
window.addEventListener('popstate', route);
phone.addEventListener('change', route);
document.getElementById('drop-ic').innerHTML = ICON.upload;
document.getElementById('drop-t').textContent = T('Upuść, a konsola rozpozna gry');
document.getElementById('drop-p').textContent = T('Każda trafi do folderu swojej konsoli.');
route();
statsPoll();
// The pads connect and leave; the column and Teraz follow without drawing anything else again.
setInterval(async () => {
  if (!ready()) return;
  try {
    const now = await api('/api/pads', {}, true);
    if (JSON.stringify(now) !== JSON.stringify(CACHE.get('pads'))) { CACHE.set('pads', now); if (['teraz', 'konsola', 'karta'].includes(V.page)) render(); }
  } catch { /* the next one */ }
}, 15000);
// The QR on the TV carries the code: scanned, the page gets in by itself, and the code leaves the address so a shared
// link does not carry it.
const fromQr = new URLSearchParams(location.search).get('kod');
if (fromQr) history.replaceState(null, '', location.pathname + location.hash);
load().catch(() => { if (V.login && fromQr) signIn(fromQr); });
