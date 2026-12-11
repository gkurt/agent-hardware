// The computer's cords. It reaches one out to each device as it is plugged in, like an arm, and draws it back when the
// device is unplugged. A cord is a smooth curve along its course in layout.ts, drawn as far as it has reached, with
// the plug at its end. While they are out the cords sway a little.

import { type Course, course, layout, type Point } from '#devices/layout.ts';
import { calm, sleep } from './dom.ts';

type Vec = [number, number];

/** How far a cord's curve moves from side to side as it sways, in scene units. */
const SWAY = 5;
/** How many straight pieces draw each stretch of curve between two of the course's points. */
const STEPS = 18;

interface Arm {
  root: SVGGElement;
  paths: SVGPathElement[];
  tip: SVGGElement;
  course: Course;
  /** Its reach now, 0 (drawn back) to 1 (plugged in), and the move it is making. */
  reach: number;
  move: { from: number; to: number; started: number; ms: number } | null;
  /** Where in the sway's cycle this cord is. */
  phase: number;
  /** Whether it needs drawing again though it is not moving. */
  stale: boolean;
}

const arms = new Map<string, Arm>();

const length = (a: Point, b: Point) => Math.hypot(b[0] - a[0], b[1] - a[1]);

/** The curve through the course's points, as a line of points: Hermite curves, leaving and arriving the way the course says. */
function trace({ knots, out, into }: Course, bend: (i: number) => number): Vec[] {
  const last = knots.length - 1;
  const tangent = (i: number): Vec => {
    const at = knots[i]!;
    if (i === 0) return [out[0] * length(at, knots[1]!) * 1.2, out[1] * length(at, knots[1]!) * 1.2];
    if (i === last) return [into[0] * length(knots[i - 1]!, at) * 1.2, into[1] * length(knots[i - 1]!, at) * 1.2];
    return [(knots[i + 1]![0] - knots[i - 1]![0]) / 2, (knots[i + 1]![1] - knots[i - 1]![1]) / 2];
  };
  const points: Vec[] = [[knots[0]![0], knots[0]![1]]];
  for (let i = 0; i < last; i++) {
    const a = knots[i]!;
    const b = knots[i + 1]!;
    const ta = tangent(i);
    const tb = tangent(i + 1);
    // the sway pushes the curve's two handles sideways, across the line from a to b
    const chord = Math.max(length(a, b), 1e-6);
    const across: Vec = [-(b[1] - a[1]) / chord, (b[0] - a[0]) / chord];
    // a short stretch sways less
    const share = Math.min(1, chord / 140);
    const h1: Vec = [a[0] + ta[0] / 3 + across[0] * bend(i * 2) * share, a[1] + ta[1] / 3 + across[1] * bend(i * 2) * share];
    const h2: Vec = [b[0] - tb[0] / 3 + across[0] * bend(i * 2 + 1) * share, b[1] - tb[1] / 3 + across[1] * bend(i * 2 + 1) * share];
    for (let s = 1; s <= STEPS; s++) {
      const t = s / STEPS;
      const u = 1 - t;
      points.push([
        u * u * u * a[0] + 3 * u * u * t * h1[0] + 3 * u * t * t * h2[0] + t * t * t * b[0],
        u * u * u * a[1] + 3 * u * u * t * h1[1] + 3 * u * t * t * h2[1] + t * t * t * b[1],
      ]);
    }
  }
  return points;
}

/**
 * A cord as it is drawn: its path as far as it has reached, 0 (drawn back) to 1 (plugged in), and the transform that
 * puts the plug at its end. `bend` is the sway. A still picture of the scene (Scene.astro's `plugged`) leaves it out.
 */
export function cord(course: Course, reach: number, bend: (i: number) => number = () => 0): { d: string; tip: string } {
  const points = trace(course, bend);

  let total = 0;
  for (let i = 1; i < points.length; i++) total += length(points[i - 1]!, points[i]!);
  let left = total * reach;
  let end = points[0]!;
  let before = points[0]!;
  let d = `M${end[0].toFixed(1)} ${end[1].toFixed(1)}`;
  for (let i = 1; i < points.length && left > 0; i++) {
    const a = points[i - 1]!;
    const b = points[i]!;
    const piece = length(a, b);
    const k = Math.min(1, left / Math.max(piece, 1e-6));
    before = a;
    end = [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k];
    d += `L${end[0].toFixed(1)} ${end[1].toFixed(1)}`;
    left -= piece;
  }

  // plugged in, the plug points the way the port takes it; before that, the way the cord is heading
  const heading = reach >= 1 ? course.into : [end[0] - before[0], end[1] - before[1]];
  const angle = (Math.atan2(heading[1], heading[0]) * 180) / Math.PI;
  return { d, tip: `translate(${end[0].toFixed(1)} ${end[1].toFixed(1)}) rotate(${angle.toFixed(1)})` };
}

/** Draws the cord as far as it has reached, and puts the plug at its end. */
function draw(arm: Arm, now: number) {
  // a cord whips about more while it is still reaching
  const swing = calm() ? 0 : SWAY * (1 + 2.5 * (1 - arm.reach));
  const { d, tip } = cord(arm.course, arm.reach, (i) => swing * Math.sin(now / 650 + arm.phase + i * 1.7));
  for (const path of arm.paths) path.setAttribute('d', d);
  arm.tip.setAttribute('transform', tip);
}

const ease = (k: number) => 1 - (1 - k) ** 3;

/** Moves the cords on: called once a frame while the scene is on screen. */
export function tickArms(now: number) {
  for (const arm of arms.values()) {
    if (arm.move) {
      const k = Math.min(1, (now - arm.move.started) / arm.move.ms);
      arm.reach = arm.move.from + (arm.move.to - arm.move.from) * ease(k);
      if (k >= 1) arm.move = null;
      arm.stale = true;
    }
    const out = arm.reach > 0.001;
    arm.root.style.display = out ? '' : 'none';
    if (!out || (!arm.stale && calm())) continue;
    draw(arm, now);
    arm.stale = false;
  }
}

/** Starts the cord towards `to`; resolves when it is there. It takes longer the further it has to go. */
function reach(kind: string, to: number) {
  const arm = arms.get(kind);
  if (!arm) return Promise.resolve();
  const knots = arm.course.knots;
  let far = 0;
  for (let i = 1; i < knots.length; i++) far += length(knots[i - 1]!, knots[i]!);
  const ms = calm() ? 1 : Math.min(900, 240 + far * 1.1) * (to > 0 ? 1 : 0.6);
  arm.move = { from: arm.reach, to, started: performance.now(), ms };
  // by the clock, not by the frames: the scene may be off screen, where nothing is drawn
  return sleep(ms);
}

/** The computer reaches its cord out to the device and plugs it in. */
export const extend = (kind: string) => reach(kind, 1);

/** The computer draws the device's cord back. */
export const retract = (kind: string) => reach(kind, 0);

/** Where the device's cord ends, in scene units: where the computer looks as it reaches. */
export function portOf(kind: string): Point | null {
  const place = layout[kind];
  if (!place) return null;
  if (!place.port) return [place.at[0] + place.size[0] / 2, place.at[1] + place.size[1] / 2];
  return [place.at[0] + place.port.at[0], place.at[1] + place.port.at[1]];
}

/** Finds each cord the scene drew; they stay hidden until a device is plugged in. */
export function startArms() {
  for (const root of document.querySelectorAll<SVGGElement>('#arms .arm')) {
    const kind = root.dataset['kind'] ?? '';
    const place = layout[kind];
    const tip = root.querySelector<SVGGElement>('.arm-tip');
    const path = place && course(place);
    if (!path || !tip) continue;
    arms.set(kind, {
      root,
      paths: [...root.querySelectorAll('path')],
      tip,
      course: path,
      reach: 0,
      move: null,
      phase: arms.size * 2.4,
      stale: true,
    });
  }
}
