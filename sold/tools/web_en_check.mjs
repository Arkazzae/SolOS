// Says which of the WebUI's Polish texts have no English in sold/web/en.js: every T('...'), onScreen('...', '...') and
// plural(n, '...') in sold/web/webui.js, the tables of names it passes through T(), and what sold/src/web answers.
//
//   node sold/tools/web_en_check.mjs      # exit 1 when any is missing
import { readFileSync, readdirSync } from 'node:fs';
import { resolve } from 'node:path';
import vm from 'node:vm';

const root = resolve(import.meta.dirname, '..');
const read = p => readFileSync(resolve(root, p), 'utf-8');
const ctx = {};
vm.runInNewContext(`${read('web/en.js')}; this.EN_WEB = EN_WEB; this.STARTS = EN_WEB_STARTS;`, ctx);
const js = read('web/webui.js');
const lit = "'((?:[^'\\\\]|\\\\.)*)'";
const texts = new Set();
const add = t => texts.add(t.replace(/\\'/g, "'"));
for (const m of js.matchAll(new RegExp(`\\bT\\(${lit}`, 'g'))) add(m[1]);
for (const m of js.matchAll(new RegExp(`onScreen\\(${lit},\\s*${lit}`, 'g'))) { add(m[1]); add(m[2]); }
for (const m of js.matchAll(new RegExp(`plural\\([^,]+, ${lit}, ${lit}, ${lit}\\)`, 'g'))) { add(m[1]); add(m[3]); }
// Names kept in tables, drawn through T(name).
for (const name of ['HOW_SAYS', 'SET_SECS', 'PAGES', 'CHANNELS', 'FIELD_NAMES']) {
  const rest = js.slice(js.indexOf(`const ${name} =`));
  const body = rest.slice(0, rest.search(/[}\]];\n/));
  const skip = /^(sd|history|trophy|cards|folder|upload|cpu|gear|pulse|wifi|cloud|pad|tv|power|chmura|ra|pady|system|zasilanie|teraz|karta|dziennik|osiagniecia|dane|pliki|wgraj|zasoby|konsola|RetroAchievements|System)$/;
  for (const m of body.matchAll(new RegExp(lit, 'g'))) if (!skip.test(m[1]) && !/[%°]/.test(m[1]) && m[1].length > 1) add(m[1]);
}
for (const m of js.matchAll(new RegExp(`input\\('[^']+', '[^']+', ${lit}`, 'g'))) add(m[1]);
for (const m of js.matchAll(/\['t', 'Tytuł'\][^\n]*?\]\.map/g)) for (const k of m[0].matchAll(/, '([^']+)'\]/g)) add(k[1]);
for (const m of js.matchAll(/\['(?:wake|sleep|input)', '([^']+)', '([^']*)'\]/g)) { add(m[1]); if (m[2]) add(m[2]); }
// What the console answers (shown through said() and T(why)); mcp.rs answers the assistant, in English.
const dir = 'src/web';
const rust = [read('src/web.rs'), ...readdirSync(resolve(root, dir)).filter(f => f !== 'mcp.rs').map(f => read(`${dir}/${f}`))].join('\n');
for (const m of rust.matchAll(/(?:locked\(|why: |Err\(\(\d+, |or\(\(\d+, |failed\(stream, \d+, |ok_or\(\(\d+, )"([^"{]+)"/g)) add(m[1]);
const has = t => ctx.EN_WEB[t] !== undefined || ctx.STARTS.some(([pl]) => t.startsWith(pl));
// A text with no letters of a language (a name, a number) needs no English.
const names = new Set(['none', 'name', 'crc', 'named', 'disc', 'cart', 'chosen', 'libretro-database']);
const missing = [...texts].filter(t => /[a-ząćęłńóśźż]/i.test(t) && !names.has(t) && !has(t));
for (const t of missing) console.log(JSON.stringify(t));
if (missing.length) { console.error(`${missing.length} of ${texts.size} texts have no English`); process.exit(1); }
console.log(`all ${texts.size} texts have English`);
