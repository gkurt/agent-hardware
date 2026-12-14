// The gamepads video's script: four `plug gamepad`s, each a different controller. Each draws its cord out from the
// icon and its pad pops in. Every wait is the page's clock, which clock.ts holds, so a render sees each frame once.

import { $, sleep, tween } from '#demo/dom.ts';
import { command } from './line.ts';
import { models } from './models.ts';

/** Draws a path in, from its start to its end. */
async function drawIn(path: SVGPathElement, ms: number) {
  const length = path.getTotalLength();
  path.style.strokeDasharray = `${length}`;
  await tween(ms, (k) => (path.style.strokeDashoffset = String(length * (1 - k ** 0.7))));
  path.style.strokeDasharray = '';
}

async function plug(n: number) {
  const cord = $<SVGGElement>(`.cord[data-n="${n}"]`);
  cord.style.opacity = '1';
  await Promise.all([...cord.querySelectorAll('path')].map((path) => drawIn(path, 420)));
  const pad = $<HTMLElement>(`.slot[data-n="${n}"]`);
  pad.style.opacity = '1';
  pad.animate(
    [
      { transform: 'scale(0.7)', opacity: 0 },
      { transform: 'scale(1.05)', opacity: 1 },
      { transform: 'none', opacity: 1 },
    ],
    { duration: 380, easing: 'ease-out' },
  );
  pad.style.transformOrigin = '138px 95px';
}

/** Plays the video from its first frame to its last. */
export async function play() {
  await sleep(800);
  for (const [i, { id }] of models.entries()) {
    const line = id === 'generic' ? 'plug gamepad' : `plug gamepad --model ${id}`;
    await command(line, () => plug(i + 1), 450, `pad${i + 1}`);
  }
  await sleep(2400);
}
