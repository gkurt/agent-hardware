// The gamepads video's script: what happens, in order. The first pad plugs in large, then moves up to its row while
// three more plug in quickly; three of them become other models; then the four race on the computer's screen. Each
// cord follows its pad as it moves. Every wait is the page's clock, which clock.ts holds, so a render sees each frame
// once.

import { $, sleep, tween } from '#demo/dom.ts';
import { lookAt, startFace, tickFace, wow } from '#demo/face.ts';
import { computer, type Point } from '#devices/layout.ts';
import { command } from './line.ts';
import { AT, model, ROWS, SCALE } from './models.ts';

/** How far a car goes for each press, in the screen's units: six presses take it from the start to the line. */
const STEP = 48;
const START = 34;

/** A point of the frame, in the computer's scene units, for it to look at. */
const look = ([x, y]: Point): Point => [computer.at[0] + (x - AT[0]) / SCALE, computer.at[1] + (y - AT[1]) / SCALE];

const slot = (n: number) => $<HTMLElement>(`.slot[data-n="${n}"]`);

/* ---------- the cords ---------- */

/** How far each cord has reached out to its pad, from 0 to 1. */
const reach = new Map<number, number>();
/** Whether the first pad is still the large one (#hero), not yet in its row. */
let large = true;

/** The pad a cord goes to. */
const target = (n: number) => (n === 1 && large ? $('#hero .pad') : slot(n).querySelector('.pad')!);

/** Where the cords leave from: behind the computer's right side, a little apart. */
const from = (n: number): Point => [AT[0] + 476 * SCALE - 50, AT[1] + 396 * SCALE * 0.55 + (n - 2.5) * 18];

/** Draws every cord out to its pad as the pad is now, once a frame. */
function tickCords() {
  for (const [n, k] of reach) {
    const pad = target(n).getBoundingClientRect();
    const [sx, sy] = from(n);
    const tx = pad.left + pad.width * 0.08;
    const ty = pad.top + pad.height * 0.42;
    const ex = sx + (tx - sx) * k;
    const ey = sy + (ty - sy) * k;
    const bend = Math.max(40, (ex - sx) * 0.45);
    const d = `M${sx} ${sy} C${sx + bend} ${sy} ${ex - bend} ${ey} ${ex} ${ey}`;
    for (const path of $(`.cord[data-n="${n}"]`).querySelectorAll('path')) path.setAttribute('d', d);
  }
}

/* ---------- the pads ---------- */

/** Shows a model in a slot: its drawing, its badge, its name, and its colour, which its car takes too. */
function show(n: number, id: string, pad: string) {
  const m = model(id);
  const s = slot(n);
  s.querySelector('.pad use')!.setAttribute('href', `#pad-${m.id}`);
  s.querySelector('.badge use')!.setAttribute('href', `#pad-badge-${m.family}`);
  s.querySelector('b')!.textContent = m.name;
  s.querySelector('span')!.textContent = `${pad} · ${m.vendor}`;
  for (const e of [s, $(`.cord[data-n="${n}"]`), $(`.car[data-n="${n}"]`)]) {
    (e as HTMLElement).style.setProperty('--tone', `var(--${m.tone})`);
    (e as HTMLElement).style.setProperty('--cord', `var(--${m.tone})`);
  }
}

/** Plugs a pad into a slot: its cord reaches out, and it pops in. The first one pops in large. */
async function plug(n: number, id: string, pad: string) {
  show(n, id, pad);
  $<SVGGElement>(`.cord[data-n="${n}"]`).style.opacity = '1';
  reach.set(n, 0);
  await tween(n === 1 ? 380 : 260, (k) => reach.set(n, 1 - (1 - k) ** 3));
  const shown = n === 1 && large ? $<HTMLElement>('#hero') : slot(n);
  shown.style.opacity = '1';
  shown.querySelector('.pad')!.animate([{ scale: '0.7' }, { scale: '1.06' }, { scale: '1' }], { duration: 380, easing: 'ease-out' });
}

/** The large first pad moves into its row: its name fades, and its drawing shrinks onto the row's. */
async function settle() {
  const hero = $<HTMLElement>('#hero');
  const big = hero.querySelector('.pad')!.getBoundingClientRect();
  const row = slot(1).querySelector('.pad')!.getBoundingClientRect();
  const scale = row.width / big.width;
  // the drawing's middle onto the row's, about the hero's own top left
  const box = hero.getBoundingClientRect();
  const dx = row.left - box.left - (big.left - box.left) * scale;
  const dy = row.top - box.top - (big.top - box.top) * scale;
  hero.style.transformOrigin = '0 0';
  $<HTMLElement>('#hero .hero-name').style.opacity = '0';
  const ease = (k: number) => (k < 0.5 ? 4 * k ** 3 : 1 - (-2 * k + 2) ** 3 / 2);
  await tween(600, (k) => {
    const e = ease(k);
    hero.style.transform = `translate(${dx * e}px, ${dy * e}px) scale(${1 + (scale - 1) * e})`;
  });
  slot(1).style.opacity = '1';
  hero.style.opacity = '0';
  large = false;
}

/** A pad becomes another model: it turns edge-on, and comes back as the new one. */
async function become(n: number, id: string, pad: string) {
  const turn = (k: number) =>
    slot(n)
      .querySelector<SVGSVGElement>('.pad')!
      .style.setProperty('scale', `${Math.abs(1 - 2 * k)} 1`);
  await tween(140, (k) => turn(k / 2));
  show(n, id, pad);
  await tween(140, (k) => turn(0.5 + k / 2));
}

/** A command that shows at once, for the quick ones: the line, then its reply. */
async function quick(line: string, reply = 'ok') {
  const now = $<HTMLElement>('#now');
  now.querySelector('.reply')!.textContent = reply;
  $('#nowLine').textContent = `agent-hardware ${line}`;
  now.classList.remove('done');
  await sleep(70);
  now.classList.add('done');
}

/* ---------- the race ---------- */

const laps = new Map<number, number>();

/** A pad presses A: the button lights, the pad bumps, and its car moves on a step. */
async function press(n: number) {
  const pad = slot(n).querySelector<SVGSVGElement>('.pad')!;
  pad.style.setProperty('--a', 'var(--coral)');
  pad.animate([{ translate: '0 0' }, { translate: '0 6px' }, { translate: '0 0' }], { duration: 160 });
  const from = START + STEP * (laps.get(n) ?? 0);
  laps.set(n, (laps.get(n) ?? 0) + 1);
  const car = $<SVGGElement>(`.car[data-n="${n}"]`);
  await tween(150, (k) => car.setAttribute('transform', `translate(${from + STEP * k} 0)`));
  pad.style.removeProperty('--a');
}

/* ---------- the beats ---------- */

/** Plays the video from its first frame to its last. */
export async function play() {
  startFace();
  const tick = (now: number) => {
    tickFace(now);
    tickCords();
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
  for (const car of document.querySelectorAll('.car')) car.setAttribute('transform', `translate(${START} 0)`);
  // the video starts as this left it: nothing eases into the first frame
  for (const animation of document.getAnimations()) if (animation instanceof CSSTransition) animation.finish();
  for (let i = 0; i < 30; i++) tickFace(performance.now());

  await sleep(500);
  // the first pad, large
  await command(
    'plug gamepad --model dualsense',
    async () => {
      lookAt(look([1310, 560]), 2000);
      wow(400);
      await plug(1, 'dualsense', 'pad1');
    },
    850,
    'pad1',
  );

  // it moves up to its row, and three more plug in under it
  void settle();
  await sleep(420);
  const more = [
    [2, 'generic', 'pad2'],
    [3, 'xbox-series', 'pad3'],
    [4, 'switch-pro', 'pad4'],
  ] as const;
  for (const [n, id, pad] of more) {
    void quick(id === 'generic' ? 'plug gamepad' : `plug gamepad --model ${id}`, pad);
    lookAt(look([1130, ROWS[n - 1]!]), 600);
    void plug(n, id, pad);
    await sleep(230);
  }
  await sleep(600);

  // some become other models, so that every model shows
  const swaps = [
    [1, 'dualshock4', 'pad5'],
    [3, 'xbox-elite2', 'pad6'],
    [2, 'xbox360', 'pad7'],
  ] as const;
  for (const [n, id, pad] of swaps) {
    void quick(`plug gamepad --model ${id}`, pad);
    void become(n, id, pad);
    await sleep(330);
  }
  await sleep(600);

  // the race
  const ids = new Map([
    [1, 'pad5'],
    [2, 'pad7'],
    [3, 'pad6'],
    [4, 'pad4'],
  ]);
  lookAt(look([400, 520]), 60_000);
  $('#idle').style.opacity = '0';
  $('#race').style.opacity = '1';
  $('#race').animate([{ opacity: 0 }, { opacity: 1 }], { duration: 250 });
  await sleep(300);
  // slot 2 presses fastest, and wins on its sixth press
  for (const n of [2, 4, 1, 3, 2, 4, 2, 1, 3, 2, 4, 1, 2, 3, 4, 2]) {
    void quick(`press ${ids.get(n)} a`);
    void press(n);
    await sleep(210);
  }
  $('#winner').textContent = `${ids.get(2)} wins!`;
  wow(800);
  await sleep(1300);
}
