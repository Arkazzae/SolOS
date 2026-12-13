// Exercise the production bundle at its Pages path, including a second launch offline.
import assert from 'node:assert/strict';
import { chromium } from 'playwright-core';
import { preview } from 'vite';

const server = process.env.SOL_TEST_URL ? null : await preview({ preview: { host: '127.0.0.1', port: 0 } });
try {
  const base = new URL(process.env.SOL_TEST_URL ?? server!.resolvedUrls!.local[0]!);
  const browser = await chromium.launch({
    executablePath: process.env.SOL_BROWSER ?? '/usr/bin/chromium',
    args: ['--ozone-platform=headless', '--use-angle=swiftshader', '--enable-unsafe-swiftshader', '--mute-audio'],
  });
  try {
    const page = await browser.newPage();
    const errors: string[] = [];
    page.on('pageerror', e => errors.push(e.message));
    page.on('response', r => { if (!r.ok() && r.status() >= 400) errors.push(r.url()); });
    page.on('websocket', ws => errors.push(ws.url()));
    await page.goto(new URL('?stats&room=ABCDEF', base).href);
    await page.getByRole('button', { name: 'English' }).click();
    await page.locator('input.field').fill('Player');
    await page.locator('.press-a').click();
    await page.getByRole('button', { name: 'Add Orbit demo' }).click();
    const game = page.locator('button[data-game]').filter({ hasText: 'Orbit' });
    await game.waitFor();
    assert.equal(await page.getByText('Join by code').count(), 0);
    await page.waitForFunction(() => !!navigator.serviceWorker.controller);
    assert.equal(await page.evaluate(async () => (await navigator.serviceWorker.ready).scope), base.href);
    await page.context().setOffline(true);
    await page.reload();
    await game.click();
    await page.waitForFunction(() => parseFloat(document.querySelector('.stats')?.textContent ?? '') > 0);
    console.log(base.href, 'Orbit offline', await page.locator('.stats').textContent());
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
} finally {
  await server?.close();
}
