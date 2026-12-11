// Takes the picture of the Open Graph card: `bun run --cwd site og` writes public/og.png.
//
// The card is a page that only the dev server has (src/og/card.astro). This starts a dev server, opens the card in a
// headless browser (browser.ts) at 1200 × 630 and in the light palette, and saves what the browser shows.

import { writeFile } from 'node:fs/promises';
import path from 'node:path';
import { dev } from 'astro';
import { findBrowser, openPage } from './browser.ts';

const WIDTH = 1200;
const HEIGHT = 630;
const site = path.resolve(import.meta.dirname, '..');
const out = path.join(site, 'public', 'og.png');

/** Opens `url` in a headless browser, and returns what it shows as a PNG. */
async function photograph(browser: string, url: string): Promise<Buffer> {
  const { send, close } = await openPage(browser, WIDTH, HEIGHT);
  try {
    await send('Page.navigate', { url });
    // the card's own script sets `settled`, once it has drawn what plugging the devices in does
    const loaded = `new Promise((done) => (document.readyState === 'complete' ? done() : addEventListener('load', done)))`;
    const ready = await send('Runtime.evaluate', {
      expression: `${loaded}.then(() => document.fonts.ready).then(() => settled)`,
      awaitPromise: true,
    });
    if (ready['exceptionDetails']) throw new Error(`the card did not settle: ${JSON.stringify(ready['exceptionDetails'])}`);
    const shot = await send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width: WIDTH, height: HEIGHT, scale: 1 } });
    return Buffer.from(String(shot['data']), 'base64');
  } finally {
    await close();
  }
}

const browser = findBrowser();
if (!browser) {
  console.error('No Chrome, Chromium or Edge found. Set CHROME_PATH to one.');
  process.exit(1);
}

const server = await dev({ root: site, logLevel: 'warn', devToolbar: { enabled: false } });
try {
  // the site's base, then the card's route (astro.config.ts)
  const url = `http://localhost:${server.address.port}/agent-hardware/og`;
  const page = await fetch(url);
  if (!page.ok) throw new Error(`${url} answered ${page.status}`);
  await writeFile(out, await photograph(browser, url));
  console.log(`Wrote ${path.relative(process.cwd(), out)}`);
} finally {
  await server.stop();
}
