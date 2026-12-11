// The intro video's script: what happens, in order. It plays the demo's own scene. The agent's commands are typed on
// the line above it, and each does what it does in the demo, through the same code: `plug` (session.ts) and the
// devices' own commands. Every wait is the page's clock, which clock.ts holds, so a render sees each frame once.

import { $, sleep, tween } from '#demo/dom.ts';
import { lookAt, wow } from '#demo/face.ts';
import { dim, idle, startClock } from '#demo/screen.ts';
import { fit, plug, plugged } from '#demo/session.ts';
import { startStage } from '#demo/stage.ts';
import type { Device } from '#demo/types.ts';
import { devices } from '#devices/index.ts';
import { computer } from '#devices/layout.ts';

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
  /** The computer by itself, as it wakes. */
  computer: { x: 720, y: 292, w: 1150 },
  /** The computer's screen and face, with the keyboard in front of it. */
  keyboard: { x: 720, y: 456, w: 1310 },
  /** The computer and what is on its head. */
  camera: { x: 720, y: 281, w: 1124 },
  /** The monitor beside the computer. */
  display: { x: 566, y: 284, w: 1132 },
  /** Everything. */
  all: { x: 720, y: 390, w: 1572 },
  /** Everything, lower and smaller, under the name and the install command. */
  end: { x: 720, y: 306, w: 1990 },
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

let view: View = views.computer;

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

/** The name and what it is. A render's first frame is this, whole, because that frame is the video's thumbnail. */
async function title() {
  await sleep(1500);
}

/** The computer is asleep among the unplugged devices. It opens its eyes, yawns and looks about. */
async function wake() {
  const face = $('#face');
  const [x, y] = computer.at;
  await sleep(500);
  face.classList.add('waking');
  face.classList.remove('asleep');
  dim(false);
  await sleep(450);
  face.classList.remove('waking');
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

/** The name and the install command, over everything plugged in. The computer looks up at them. */
async function end(hold: number) {
  show('#say', false);
  const moved = move(views.end, 1000);
  await sleep(300);
  show('#mark');
  lookAt([720, -400], 60_000);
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

/** Plays the video from its first frame to its last. */
export async function play(cut: Cut) {
  startStage();
  startClock();
  idle(false);
  dim(true);
  $('#face').classList.add('asleep');
  look(views.computer);
  for (const label of document.querySelectorAll('#scene .label')) fit(label);
  // the video starts with the scene as this left it: nothing fades to it
  for (const animation of document.getAnimations()) if (animation instanceof CSSTransition) animation.finish();

  // The README's own heading is right above the short cut, so that one starts on the scene, with no fade: its first
  // frame is what shows before it plays.
  const stage = $<HTMLElement>('#stage');
  if (cut === 'full') await title();
  else for (const e of [stage, $<HTMLElement>('#title')]) e.style.transition = 'none';
  $('#title').classList.add('off');
  stage.classList.add('on');
  await wake();
  await demo('keyboard', views.keyboard, 600);
  if (cut === 'full') {
    await demo('camera', views.camera, 1000);
    await demo('display', views.display, 700);
  }
  await pileIn();
  await end(cut === 'full' ? 2400 : 2000);
}
