// Renders the videos: `bun run --cwd site video` writes video/intro.mp4, public/intro.webp, which the README shows, and
// the announcements video/network.mp4, video/gamepads.mp4 and video/bluetooth.mp4. `bun run --cwd site video readme` (or
// full, network, gamepads, bluetooth) renders one of them.
//
// Each video is a page that only the dev server has (src/video/*.astro), and the page holds its own clock
// (src/video/clock.ts). This starts a dev server and opens the page in a headless Chrome, Chromium or Edge at
// 1920 × 1080. For each frame it moves the page's clock on by one frame's time and saves what the browser shows.
// ffmpeg, which must be on the PATH, makes the file from the frames. So each frame shows the page at exactly that
// frame's time, however long the browser took to draw it.

import { spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdir } from 'node:fs/promises';
import path from 'node:path';
import { dev } from 'astro';
import { findBrowser, openPage, type Send } from './browser.ts';

const WIDTH = 1920;
const HEIGHT = 1080;
const site = path.resolve(import.meta.dirname, '..');

interface Cut {
  /** The page it is a picture of, under the site's base, and the cut it asks that page for. */
  page: string;
  /** The frames a second that are rendered. */
  fps: number;
  /** The file it is written to, from the site's folder. */
  file: string;
  /** What ffmpeg does with the frames after it has read them: its arguments, with a space between each. */
  encode: string;
}

// H.264 as every player and site takes it: 4:2:0, tagged BT.709, and with its index at the front so that it can start
// playing before it has all arrived. These are for posting, so they go to video/, which is not committed.
const H264 =
  '-vf scale=out_color_matrix=bt709:out_range=tv,format=yuv420p -colorspace bt709 -color_primaries bt709 -color_trc bt709 ' +
  '-c:v libx264 -preset slow -crf 17 -movflags +faststart -an';

const cuts: Record<string, Cut> = {
  full: { page: 'video?cut=full', fps: 60, file: 'video/intro.mp4', encode: H264 },
  // GitHub shows a video file from the repository as a link, but plays an animated picture. So the README's is a
  // WebP that loops, at half the size. It is committed, among the site's own files, and the README links to it.
  readme: {
    page: 'video?cut=readme',
    fps: 20,
    file: 'public/intro.webp',
    encode: `-vf scale=${WIDTH / 2}:${HEIGHT / 2}:flags=lanczos -c:v libwebp_anim -lossless 0 -q:v 72 -compression_level 6 -loop 0 -an`,
  },
  // the announcements: v0.5.0's network adapter, the gamepad models, and v0.6.0's Bluetooth
  network: { page: 'video/network', fps: 60, file: 'video/network.mp4', encode: H264 },
  gamepads: { page: 'video/gamepads', fps: 60, file: 'video/gamepads.mp4', encode: H264 },
  bluetooth: { page: 'video/bluetooth', fps: 60, file: 'video/bluetooth.mp4', encode: H264 },
};

/** Runs an expression in the page, waits for what it promises, and gives the value. */
async function evaluate(send: Send, expression: string): Promise<unknown> {
  const reply = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  const thrown = reply['exceptionDetails'];
  if (thrown !== undefined) throw new Error(`the page threw: ${JSON.stringify(thrown)}`);
  const result = reply['result'];
  return typeof result === 'object' && result !== null && 'value' in result ? result.value : undefined;
}

/** Renders one cut into its file. `base` is the site's address on the dev server. */
async function render(browser: string, base: string, cut: Cut) {
  const file = path.join(site, cut.file);
  await mkdir(path.dirname(file), { recursive: true });
  const reading = ['-f', 'image2pipe', '-framerate', String(cut.fps), '-c:v', 'png', '-i', '-'];
  const ffmpeg = spawn('ffmpeg', ['-y', '-loglevel', 'error', ...reading, ...cut.encode.split(' '), file], {
    stdio: ['pipe', 'inherit', 'inherit'],
  });
  const encoded = new Promise<void>((resolve, reject) => {
    ffmpeg.on('error', (e) => reject(new Error(`could not run ffmpeg, which must be on the PATH: ${e.message}`)));
    ffmpeg.on('exit', (code) => (code === 0 ? resolve() : reject(new Error(`ffmpeg exited with ${code}`))));
  });
  // a failure while the frames are still coming is reported by the write that meets it
  encoded.catch(() => {});
  ffmpeg.stdin.on('error', () => {});

  const { send, close } = await openPage(browser, WIDTH, HEIGHT);
  try {
    const url = new URL(cut.page, base);
    url.searchParams.set('render', '');
    await send('Page.navigate', { url: url.href });
    const loaded = `new Promise((done) => (document.readyState === 'complete' ? done() : addEventListener('load', done)))`;
    await evaluate(send, `${loaded}.then(() => ready)`);
    const step = 1000 / cut.fps;
    for (let frame = 0, over = false; ; frame++) {
      // the first frame is the page before its clock has moved
      const shot = await send('Page.captureScreenshot', { format: 'png', optimizeForSpeed: true });
      if (ffmpeg.exitCode !== null) break;
      if (!ffmpeg.stdin.write(Buffer.from(String(shot['data']), 'base64'))) await once(ffmpeg.stdin, 'drain');
      if (frame % cut.fps === 0) process.stdout.write(`\r${cut.file}: ${frame / cut.fps} s`);
      if (over) break;
      over = (await evaluate(send, `video.step(${step})`)) === true;
    }
  } finally {
    await close();
    ffmpeg.stdin.end();
  }
  await encoded;
  console.log(`\rWrote ${path.relative(process.cwd(), file)}`);
}

const asked = process.argv.slice(2);
const unknown = asked.find((name) => !(name in cuts));
if (unknown !== undefined) {
  console.error(`There is no cut called ${unknown}. The cuts are: ${Object.keys(cuts).join(', ')}.`);
  process.exit(1);
}
const browser = findBrowser();
if (!browser) {
  console.error('No Chrome, Chromium or Edge found. Set CHROME_PATH to one.');
  process.exit(1);
}

// Hot reloading is off, so that saving a file while this runs does not reload the page in the middle of the video.
const server = await dev({ root: site, logLevel: 'warn', devToolbar: { enabled: false }, vite: { server: { hmr: false } } });
try {
  const base = `http://localhost:${server.address.port}/agent-hardware/`;
  for (const [name, cut] of Object.entries(cuts)) {
    if (asked.length > 0 && !asked.includes(name)) continue;
    const page = await fetch(new URL(cut.page, base));
    if (!page.ok) throw new Error(`${page.url} answered ${page.status}`);
    await render(browser, base, cut);
  }
} finally {
  await server.stop();
}
