// Run the persistence cases against the app's own modules in a clean Chromium profile.
// SOL_BROWSER overrides the executable used by the Pages smoke test as well.
import { existsSync } from 'node:fs';
import { delimiter, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';
import { createServer } from 'vite';
import type { run } from './persistence-cases.ts';

const macChrome = '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome';
const name = process.env.SOL_BROWSER ?? (process.platform === 'darwin' && existsSync(macChrome) ? macChrome : 'chromium');
const executablePath = existsSync(name) ? name : (process.env.PATH ?? '').split(delimiter)
  .map(dir => join(dir, name)).find(path => existsSync(path));
if (!executablePath) throw new Error(`Browser not found: ${name}. Set SOL_BROWSER to its path.`);
const server = await createServer({
  configFile: fileURLToPath(new URL('../vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0 },
  logLevel: 'warn',
});
try {
  await server.listen();
  const browser = await chromium.launch({
    executablePath,
    args: ['--ozone-platform=headless', '--use-angle=swiftshader', '--enable-unsafe-swiftshader',
      '--mute-audio', '--autoplay-policy=no-user-gesture-required'],
  });
  try {
    const page = await browser.newPage();
    page.on('pageerror', error => console.error(error));
    await page.goto(new URL('tools/browser-test.html', server.resolvedUrls!.local[0]!).href);
    const result = await page.evaluate(async (url): ReturnType<typeof run> => {
      const suite = await import(url);
      return Promise.race([
        suite.run(),
        new Promise<never>((_, reject) => setTimeout(() => reject(new Error('Browser tests timed out')), 90_000)),
      ]);
    }, '/tools/persistence-cases.ts');
    for (const test of result.cases) console.log(`${test.result === 'passed' ? 'PASS' : 'FAIL'} ${test.name}: ${test.result}`);
    if (!result.ok) process.exitCode = 1;
  } finally {
    await browser.close();
  }
} finally {
  await server.close();
}
