// The computer's face. Its eyes follow the pointer, or look at the device it is reaching for; left alone, they look
// around. It blinks, and its mouth opens while it reaches.

import { computer, type Point } from '#devices/layout.ts';
import { $, calm } from './dom.ts';

/** How far a pupil moves from the middle of its eye, in scene units. */
const TURN = 10.5;
/** How far away something is when the pupils are turned all the way to it. */
const FAR = 150;
/** How long after the pointer last moved the eyes start to look around by themselves. */
const BORED_MS = 4000;

type Vec = [number, number];

let scene: SVGSVGElement;
let face: SVGGElement;
let pupils: SVGGElement[] = [];
const turned: Vec[] = [];

/** The pointer in the window's coordinates, and when it last moved. */
let pointer: Vec | null = null;
let pointerAt = -Infinity;
/** What the computer is looking at instead of the pointer, until a time. */
let attention: { at: Point; until: number } | null = null;
let glance: { at: Point; until: number } = { at: [0, 0], until: 0 };
let nextBlink = 0;
let moodTimer = 0;

/** Has the computer look at a point in the scene for a while, whatever the pointer does. */
export function lookAt(at: Point, ms: number) {
  attention = { at, until: performance.now() + ms };
}

/** Opens its mouth for a while. */
export function wow(ms: number) {
  face.classList.add('wow');
  clearTimeout(moodTimer);
  moodTimer = window.setTimeout(() => face.classList.remove('wow'), ms);
}

/** What the eyes are on now, in scene units. */
function target(now: number): Point | null {
  if (attention && now < attention.until) return attention.at;
  if (pointer && now - pointerAt < BORED_MS) {
    const toScene = scene.getScreenCTM()?.inverse();
    if (!toScene) return null;
    const p = new DOMPoint(pointer[0], pointer[1]).matrixTransform(toScene);
    return [p.x, p.y];
  }
  if (calm()) return null;
  // nothing to watch: look somewhere around itself, a while at a time
  if (now > glance.until) {
    const [x, y] = computer.at;
    const [w, h] = computer.size;
    glance = {
      at: [x + w / 2 + (Math.random() - 0.5) * 900, y + h / 2 + (Math.random() - 0.3) * 500],
      until: now + 1400 + Math.random() * 2200,
    };
  }
  return glance.at;
}

/** Moves the eyes on: called once a frame while the scene is on screen. */
export function tickFace(now: number) {
  const at = target(now);
  pupils.forEach((pupil, i) => {
    const eye = computer.eyes[i]!;
    let goal: Vec = [0, 0];
    if (at) {
      const dx = at[0] - (computer.at[0] + eye[0]);
      const dy = at[1] - (computer.at[1] + eye[1]);
      const far = Math.max(Math.hypot(dx, dy), 1e-6);
      const turn = TURN * Math.min(1, far / FAR);
      goal = [(dx / far) * turn, (dy / far) * turn];
    }
    const from = turned[i] ?? [0, 0];
    const next: Vec = [from[0] + (goal[0] - from[0]) * 0.2, from[1] + (goal[1] - from[1]) * 0.2];
    turned[i] = next;
    pupil.setAttribute('transform', `translate(${next[0].toFixed(2)} ${next[1].toFixed(2)})`);
  });

  if (calm() || now < nextBlink) return;
  if (nextBlink > 0) {
    face.classList.add('blink');
    setTimeout(() => face.classList.remove('blink'), 130);
  }
  nextBlink = now + 1800 + Math.random() * 4200;
}

export function startFace() {
  scene = $<SVGSVGElement>('#scene');
  face = $<SVGGElement>('#face');
  pupils = [...face.querySelectorAll<SVGGElement>('.pupil')];
  window.addEventListener('pointermove', (e) => {
    pointer = [e.clientX, e.clientY];
    pointerAt = performance.now();
  });
  window.addEventListener('pointerdown', (e) => {
    pointer = [e.clientX, e.clientY];
    pointerAt = performance.now();
  });
}
