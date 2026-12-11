// Takes the picture of the Open Graph card: `bun run --cwd site og` writes public/og.png.
//
// The card is a page that only the dev server has (src/og/card.astro). This starts a dev server, opens the card in a
// headless Chrome, Chromium or Edge at 1200 × 630 and in the light palette, and saves what the browser shows. The
// browser is the one CHROME_PATH names, else the first found where this OS installs them.

import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { dev } from 'astro';

const WIDTH = 1200;
const HEIGHT = 630;
const site = path.resolve(import.meta.dirname, '..');
const out = path.join(site, 'public', 'og.png');

/** The browser to use: the same ones the probe looks for, in the same places (agent-hardware-probe's browser.rs). */
function findBrowser(): string | undefined {
  const named = process.env['CHROME_PATH'];
  if (named) return named;
  const env = (name: string) => process.env[name] ?? '';
  let candidates: string[];
  if (process.platform === 'win32') {
    const exes = ['Google/Chrome/Application/chrome.exe', 'Chromium/Application/chrome.exe', 'Microsoft/Edge/Application/msedge.exe'];
    const roots = [env('ProgramFiles'), env('ProgramFiles(x86)'), env('LOCALAPPDATA')].filter((root) => root !== '');
    candidates = roots.flatMap((root) => exes.map((exe) => path.join(root, exe)));
  } else if (process.platform === 'darwin') {
    const apps = [
      'Google Chrome.app/Contents/MacOS/Google Chrome',
      'Chromium.app/Contents/MacOS/Chromium',
      'Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
    ];
    candidates = apps.map((app) => path.join('/Applications', app));
  } else {
    const names = ['google-chrome', 'google-chrome-stable', 'chromium', 'chromium-browser', 'microsoft-edge'];
    candidates = names.flatMap((name) =>
      env('PATH')
        .split(path.delimiter)
        .map((dir) => path.join(dir, name)),
    );
  }
  return candidates.find((candidate) => existsSync(candidate));
}

interface Reply {
  id?: number;
  result?: Record<string, unknown>;
  error?: { message: string };
}

/** Opens a DevTools connection to a page, and returns the function that sends it a command and gives the result. */
async function devtools(url: string) {
  const socket = new WebSocket(url);
  await new Promise<void>((resolve, reject) => {
    socket.addEventListener('open', () => resolve());
    socket.addEventListener('error', () => reject(new Error(`could not connect to the browser at ${url}`)));
  });
  const waiting = new Map<number, (reply: Reply) => void>();
  socket.addEventListener('message', (e) => {
    const reply: Reply = JSON.parse(String(e.data));
    if (reply.id === undefined) return;
    waiting.get(reply.id)?.(reply);
    waiting.delete(reply.id);
  });
  let last = 0;
  return (method: string, params: object = {}) =>
    new Promise<Record<string, unknown>>((resolve, reject) => {
      const id = ++last;
      waiting.set(id, (reply) => (reply.error ? reject(new Error(`${method}: ${reply.error.message}`)) : resolve(reply.result ?? {})));
      socket.send(JSON.stringify({ id, method, params }));
    });
}

/** Opens `url` in a headless browser with a throwaway profile, and returns what it shows as a PNG. */
async function photograph(browser: string, url: string): Promise<Buffer> {
  const profile = await mkdtemp(path.join(tmpdir(), 'agent-hardware-og-'));
  const flags = [
    '--headless',
    '--remote-debugging-port=0',
    `--user-data-dir=${profile}`,
    '--no-first-run',
    '--disable-extensions',
    '--hide-scrollbars',
  ];
  const chrome = spawn(browser, [...flags, 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
  try {
    // the browser says on stderr which port its DevTools took
    const port = await new Promise<string>((resolve, reject) => {
      let said = '';
      const giveUp = setTimeout(() => reject(new Error(`${browser} did not say where its DevTools are:\n${said}`)), 30_000);
      chrome.stderr.on('data', (chunk: Buffer) => {
        said += chunk.toString();
        const found = /DevTools listening on ws:\/\/[^:]+:(\d+)\//.exec(said)?.[1];
        if (!found) return;
        clearTimeout(giveUp);
        resolve(found);
      });
      chrome.on('error', reject);
      chrome.on('exit', () => reject(new Error(`${browser} exited before its DevTools were ready:\n${said}`)));
    });
    const pages: { type: string; webSocketDebuggerUrl: string }[] = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
    const page = pages.find((p) => p.type === 'page');
    if (!page) throw new Error('the browser has no page open');
    const send = await devtools(page.webSocketDebuggerUrl);

    await send('Emulation.setDeviceMetricsOverride', { width: WIDTH, height: HEIGHT, deviceScaleFactor: 1, mobile: false });
    // the card is in the light palette whatever this machine's theme is
    await send('Emulation.setEmulatedMedia', { features: [{ name: 'prefers-color-scheme', value: 'light' }] });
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
    chrome.kill();
    // the profile's files stay locked until the browser has gone
    await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 }).catch(() => {});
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
