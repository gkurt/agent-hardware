// The intro video's script: what happens, in order. It plays the demo's own scene. The agent's commands are typed on
// the line above it, and each does what it does in the demo, through the same code: `plug` (session.ts) and the
// devices' own commands. Every wait is the page's clock, which clock.ts holds, so a render sees each frame once.

import { $, sleep, tween } from '#demo/dom.ts';
import { lookAt, tickFace, wow } from '#demo/face.ts';
import { idle, startClock } from '#demo/screen.ts';
import { fit, plug, plugged } from '#demo/session.ts';
import { startStage } from '#demo/stage.ts';
import type { Device } from '#demo/types.ts';
import { devices } from '#devices/index.ts';
import { computer, type Point } from '#devices/layout.ts';

/** Which video: the whole one, or the short one that loops at the top of the README. */
export type Cut = 'full' | 'readme';

/** How long each character of a command takes to type, in ms. */
const KEY = 18;

/**
 * A part of the scene to look at, in scene units: its middle and its width. The stage is 1920 × 950, which sets the
 * height. The scene is 1440 × 776, with the computer in the middle of it.
 */
interface View {
  x: number;
  y: number;
  w: number;
}
const STAGE = 950 / 1920;

const views = {
  /** Everything, lower and smaller, with room above it for the name. The whole video starts and ends here. */
  named: { x: 720, y: 306, w: 1990 },
  /** The computer by itself, as it looks about. */
  computer: { x: 720, y: 292, w: 1150 },
  /** The computer's screen and face, with the keyboard in front of it. */
  keyboard: { x: 720, y: 456, w: 1310 },
  /** The computer and what is on its head. */
  camera: { x: 720, y: 281, w: 1124 },
  /** The monitor beside the computer. */
  display: { x: 566, y: 284, w: 1132 },
  /** Everything. The short cut stays here: it loops, and a view that jumped back at each loop would jar. */
  all: { x: 720, y: 390, w: 1572 },
} satisfies Record<string, View>;

/** The devices in the order the last of them plug in: once round the computer, from its head. */
const ROUND = [
  'battery',
  'sensors',
  'camera',
  'gps',
  'serial',
  'printer',
  'storage',
  'security-key',
  'smartcard',
  'scanner',
  'pen',
  'mouse',
  'keyboard',
  'midi',
  'gamepad',
  'microphone',
  'headset',
  'display',
  'speaker',
  'touchscreen',
];

const byKind = new Map(devices.map((d) => [d.kind, d]));

function device(kind: string): Device {
  const d = byKind.get(kind);
  if (!d) throw new Error(`video: there is no ${kind}`);
  return d;
}

/* ---------- the view ---------- */

let view: View = views.all;

function look(at: View) {
  view = at;
  const h = at.w * STAGE;
  $('#scene').setAttribute('viewBox', `${(at.x - at.w / 2).toFixed(2)} ${(at.y - h / 2).toFixed(2)} ${at.w.toFixed(2)} ${h.toFixed(2)}`);
}

const ease = (k: number) => (k < 0.5 ? 4 * k ** 3 : 1 - (-2 * k + 2) ** 3 / 2);

/** Moves the view to `to` over `ms`. The width goes by ratio, so that the zoom is even all the way. */
function move(to: View, ms: number) {
  const from = view;
  return tween(ms, (k) => {
    const e = ease(k);
    look({ x: from.x + (to.x - from.x) * e, y: from.y + (to.y - from.y) * e, w: from.w * (to.w / from.w) ** e });
  });
}

/* ---------- the command line ---------- */

const show = (id: string, on = true) => $<HTMLElement>(id).classList.toggle('on', on);

/** Types a line on the command line, a character at a time. */
async function type(line: string) {
  const now = $<HTMLElement>('#now');
  const text = $<HTMLElement>('#nowLine');
  now.classList.remove('done');
  now.classList.add('on');
  for (let i = 0; i <= line.length; i++) {
    text.textContent = line.slice(0, i);
    await sleep(KEY);
  }
}

/** The agent types a command, the scene does what it says, and the reply comes back. Then a rest of `rest` ms. */
async function command(line: string, run: () => Promise<unknown>, rest: number) {
  await type(`agent-hardware ${line}`);
  await sleep(140);
  await run();
  $('#now').classList.add('done');
  await sleep(rest);
}

/** Plugs a device in and runs its first command, while the view moves to it. */
async function demo(kind: string, at: View, rest: number) {
  const d = device(kind);
  const first = d.commands[0];
  if (!first) throw new Error(`video: ${kind} has no command`);
  const moved = move(at, 900);
  await command(d.plug ?? `plug ${d.kind}`, () => plug(d), 350);
  await moved;
  await command(typeof first.line === 'function' ? first.line() : first.line, first.run, rest);
}

/* ---------- the beats ---------- */

/** Where the name is, in scene units: above the scene. The computer looks up at it. */
const NAME: Point = [720, -400];

/**
 * The name and what it is, over the computer among its devices, which looks up at it. A render's first frame is this,
 * whole, because that frame is the video's thumbnail. Then the name leaves, and the view goes in to the computer.
 */
async function title() {
  await sleep(1500);
  $('#title').classList.add('off');
  await move(views.computer, 900);
}

/** The computer looks about at the unplugged devices beside it. */
async function lookAbout() {
  const [x, y] = computer.at;
  wow(420);
  lookAt([x - 300, y + 260], 420);
  await sleep(420);
  lookAt([x + 780, y + 240], 420);
  await sleep(480);
}

/** Every device that is not plugged in yet plugs in, one after another and faster each time. */
async function pileIn() {
  show('#now', false);
  const moved = move(views.all, 1000);
  await sleep(350);
  show('#say');
  const plugs: Promise<unknown>[] = [];
  let gap = 250;
  for (const kind of ROUND) {
    const d = device(kind);
    if (plugged.has(d)) continue;
    plugs.push(plug(d));
    await sleep(gap);
    gap = Math.max(85, gap * 0.87);
  }
  await Promise.all([...plugs, moved]);
  await sleep(700);
}

/** The whole video's end: the name and the install command, over everything plugged in. The computer looks up at them. */
async function end(hold: number) {
  show('#say', false);
  const moved = move(views.named, 1000);
  await sleep(300);
  show('#mark');
  lookAt(NAME, 60_000);
  await sleep(350);
  const now = $<HTMLElement>('#now');
  $('#nowLine').textContent = '';
  now.classList.remove('done');
  now.classList.add('low', 'on');
  await sleep(250);
  await type('npm install -g agent-hardware');
  show('#where');
  wow(500);
  await moved;
  await sleep(hold);
}

/** The short cut's end: the install command, typed where the agent's commands were. The computer looks up at it. */
async function install(hold: number) {
  show('#say', false);
  lookAt(NAME, 60_000);
  await sleep(400);
  await type('npm install -g agent-hardware');
  wow(500);
  await sleep(hold);
}

/** Plays the video from its first frame to its last. */
export async function play(cut: Cut) {
  const full = cut === 'full';
  startStage();
  startClock();
  idle(false);
  look(full ? views.named : views.all);
  // the README's own heading is right above the short cut, so that one has no title
  if (full) lookAt(NAME, 60_000);
  else $('#title').classList.add('off');
  for (const label of document.querySelectorAll('#scene .label')) fit(label);
  // The video starts with the scene as this left it. Nothing fades to it, and the eyes, which turn a little each
  // frame, are already on what they look at.
  for (const animation of document.getAnimations()) if (animation instanceof CSSTransition) animation.finish();
  for (let frame = 0; frame < 30; frame++) tickFace(performance.now());

  if (full) await title();
  else await sleep(400);
  await lookAbout();
  await demo('keyboard', full ? views.keyboard : views.all, 600);
  if (full) {
    await demo('camera', views.camera, 1000);
    await demo('display', views.display, 700);
  }
  await pileIn();
  await (full ? end(2400) : install(2000));
}
