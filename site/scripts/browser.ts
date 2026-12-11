// A headless browser for the scripts that take pictures of the site's pages (og.ts and video.ts). It is the Chrome,
// Chromium or Edge that CHROME_PATH names, else the first found where this OS installs them. It runs with a throwaway
// profile, and the scripts drive its one page over its DevTools connection.

import { spawn } from 'node:child_process';
import { existsSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';

/** The browser to use: the same ones the probe looks for, in the same places (agent-hardware-probe's browser.rs). */
export function findBrowser(): string | undefined {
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

/** Sends the page a DevTools command, and gives the command's result. */
export type Send = (method: string, params?: object) => Promise<Record<string, unknown>>;

/** Opens a DevTools connection to a page, and returns the function that sends it a command and gives the result. */
async function devtools(url: string): Promise<Send> {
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
  return (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++last;
      waiting.set(id, (reply) => (reply.error ? reject(new Error(`${method}: ${reply.error.message}`)) : resolve(reply.result ?? {})));
      socket.send(JSON.stringify({ id, method, params }));
    });
}

/**
 * Starts `browser` headless with a throwaway profile and one page, `width` × `height`. The page is in the light
 * palette and has motion, whatever this machine's settings are. `close` stops the browser and removes the profile.
 */
export async function openPage(browser: string, width: number, height: number): Promise<{ send: Send; close: () => Promise<void> }> {
  const profile = await mkdtemp(path.join(tmpdir(), 'agent-hardware-site-'));
  const flags = [
    '--headless',
    '--remote-debugging-port=0',
    `--user-data-dir=${profile}`,
    '--no-first-run',
    '--disable-extensions',
    '--hide-scrollbars',
  ];
  const chrome = spawn(browser, [...flags, 'about:blank'], { stdio: ['ignore', 'ignore', 'pipe'] });
  const close = async () => {
    chrome.kill();
    // the profile's files stay locked until the browser has gone
    await rm(profile, { recursive: true, force: true, maxRetries: 10, retryDelay: 200 }).catch(() => {});
  };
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
    await send('Emulation.setDeviceMetricsOverride', { width, height, deviceScaleFactor: 1, mobile: false });
    await send('Emulation.setEmulatedMedia', {
      features: [
        { name: 'prefers-color-scheme', value: 'light' },
        { name: 'prefers-reduced-motion', value: 'no-preference' },
      ],
    });
    return { send, close };
  } catch (e) {
    await close();
    throw e;
  }
}
