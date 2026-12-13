// Draws the app icon's files from its two SVGs: `bun run --cwd site icons`.
//
// packaging/icons/icon.svg is the icon, drawn on Apple's grid (its body 824 × 824 in 1024, the rest clear), and
// icon-small.svg is the same for 16 to 32 pixels, where the face and the screen's corners would blur. A headless
// browser (browser.ts) draws each size, and this packs them:
//
//   packaging/icons/AgentHardware.icns   AgentHardware.app's (build-app.sh puts it in Contents/Resources)
//   packaging/icons/agent-hardware.ico   agent-hardware.exe's (crates/agent-hardware/build.rs links it in)
//   site/public/favicon.svg              icon-small.svg, as it is
//   site/public/apple-touch-icon.png     what iOS shows for the site on a home screen
//
// Both containers hold PNGs: Windows reads them in an .ico since Vista, macOS in an .icns since 10.7.

import { copyFile, readFile, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { findBrowser, openPage, type Send } from './browser.ts';

const site = path.resolve(import.meta.dirname, '..');
const icons = path.resolve(site, '..', 'packaging', 'icons');
const large = await readFile(path.join(icons, 'icon.svg'), 'utf8');
const small = await readFile(path.join(icons, 'icon-small.svg'), 'utf8');

/** The icon with only its body in view, for where the OS leaves no margin of its own: Windows and iOS. */
const fill = (svg: string, margin: number) =>
  svg.replace('viewBox="0 0 1024 1024"', `viewBox="${margin} ${margin} ${1024 - 2 * margin} ${1024 - 2 * margin}"`);
const windows = fill(large, 88);

/** Draws `svg` at `size` × `size` pixels on `background` (clear when none), and returns the PNG. */
async function draw(send: Send, svg: string, size: number, background?: string): Promise<Buffer> {
  const image = `data:image/svg+xml;base64,${Buffer.from(svg).toString('base64')}`;
  const html = `<!doctype html><body style="margin:0;background:${background ?? 'transparent'}"><img src="${image}" width="${size}" height="${size}" style="display:block">`;
  await send('Page.navigate', { url: `data:text/html;base64,${Buffer.from(html).toString('base64')}` });
  const drawn = await send('Runtime.evaluate', {
    expression: `new Promise((done) => { const img = document.images[0]; img.complete ? done(img.naturalWidth) : img.addEventListener('load', () => done(img.naturalWidth)); })`,
    awaitPromise: true,
  });
  if (drawn['exceptionDetails']) throw new Error(`the icon did not draw at ${size}: ${JSON.stringify(drawn['exceptionDetails'])}`);
  const shot = await send('Page.captureScreenshot', { format: 'png', clip: { x: 0, y: 0, width: size, height: size, scale: 1 } });
  return Buffer.from(String(shot['data']), 'base64');
}

/** An .ico of PNGs: ICONDIR, then an ICONDIRENTRY each, then the images (Microsoft's "Icons" in the Win32 docs). */
function ico(images: [number, Buffer][]): Buffer {
  const head = Buffer.alloc(6 + 16 * images.length);
  head.writeUInt16LE(0, 0);
  head.writeUInt16LE(1, 2); // 1: icon, 2: cursor
  head.writeUInt16LE(images.length, 4);
  let at = head.length;
  images.forEach(([size, png], i) => {
    const entry = 6 + 16 * i;
    head.writeUInt8(size % 256, entry); // 0 means 256
    head.writeUInt8(size % 256, entry + 1);
    head.writeUInt8(0, entry + 2); // no palette
    head.writeUInt8(0, entry + 3);
    head.writeUInt16LE(1, entry + 4); // planes
    head.writeUInt16LE(32, entry + 6); // bits per pixel
    head.writeUInt32LE(png.length, entry + 8);
    head.writeUInt32LE(at, entry + 12);
    at += png.length;
  });
  return Buffer.concat([head, ...images.map(([, png]) => png)]);
}

/** An .icns: 'icns' and the file's length, then each image as its type, its length with these 8 bytes, and its PNG. */
function icns(images: [string, Buffer][]): Buffer {
  const parts = images.map(([type, png]) => {
    const head = Buffer.alloc(8);
    head.write(type, 0, 'ascii');
    head.writeUInt32BE(8 + png.length, 4);
    return Buffer.concat([head, png]);
  });
  const head = Buffer.alloc(8);
  head.write('icns', 0, 'ascii');
  head.writeUInt32BE(8 + parts.reduce((sum, part) => sum + part.length, 0), 4);
  return Buffer.concat([head, ...parts]);
}

const browser = findBrowser();
if (!browser) {
  console.error('No Chrome, Chromium or Edge found. Set CHROME_PATH to one.');
  process.exit(1);
}

const { send, close } = await openPage(browser, 1024, 1024);
try {
  await send('Emulation.setDefaultBackgroundColorOverride', { color: { r: 0, g: 0, b: 0, a: 0 } });
  // the same drawing goes in both files at some sizes
  const drawn = new Map<string, Buffer>();
  const at = async (svg: string, size: number) => {
    const key = `${size} ${svg}`;
    let png = drawn.get(key);
    if (!png) drawn.set(key, (png = await draw(send, svg, size)));
    return png;
  };

  // Explorer's sizes, at 100 % to 250 % scaling.
  const icoSizes: [number, string][] = [
    [16, small],
    [20, small],
    [24, small],
    [32, small],
    [40, windows],
    [48, windows],
    [64, windows],
    [256, windows],
  ];
  const icoImages: [number, Buffer][] = [];
  for (const [size, svg] of icoSizes) icoImages.push([size, await at(svg, size)]);
  await writeFile(path.join(icons, 'agent-hardware.ico'), ico(icoImages));

  // Each point size at 1x and 2x, as PNG types: icp4 and icp5 are 16 and 32 at 1x, ic11 to ic14 2x. ic04 and ic05,
  // which iconutil writes for 16 and 32, take ARGB, not PNG.
  const icnsTypes: [string, number, string][] = [
    ['icp4', 16, small],
    ['ic11', 32, small],
    ['icp5', 32, small],
    ['ic12', 64, large],
    ['ic07', 128, large],
    ['ic13', 256, large],
    ['ic08', 256, large],
    ['ic14', 512, large],
    ['ic09', 512, large],
    ['ic10', 1024, large],
  ];
  const icnsImages: [string, Buffer][] = [];
  for (const [type, size, svg] of icnsTypes) icnsImages.push([type, await at(svg, size)]);
  await writeFile(path.join(icons, 'AgentHardware.icns'), icns(icnsImages));

  // iOS rounds the corners itself, about as the body's are, and fills what is clear with black; the outline's colour
  // fills it here, so what the rounding leaves of the corners reads as outline.
  await writeFile(path.join(site, 'public', 'apple-touch-icon.png'), await draw(send, fill(large, 100), 180, '#1f1b2e'));
  await copyFile(path.join(icons, 'icon-small.svg'), path.join(site, 'public', 'favicon.svg'));
  console.log(
    'Wrote packaging/icons/AgentHardware.icns, packaging/icons/agent-hardware.ico, site/public/apple-touch-icon.png and site/public/favicon.svg',
  );
} finally {
  await close();
}
