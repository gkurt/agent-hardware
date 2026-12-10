// Where each peripheral floats around the laptop, in scene units. The scene's viewBox is 1320 × 480 from (-160, 40);
// the laptop's lid spans x 286..714 and y 76..354, its base x 248..752 and y 354..374.
//
// `at` places the device's graphic, whose own coordinates start at 0,0. A cable leaves the graphic at `from` (in its
// coordinates) and runs in straight segments, `H x` (across to x) or `V y` (up or down to y), to an end hidden behind
// the laptop; its corners are rounded. Keep cables from crossing each other or a device. Devices without a cable plug
// straight into the laptop, sit on it, or are wireless.

export interface Placement {
  at: [number, number];
  cable?: { from: [number, number]; route: string };
}

export const viewBox = '-160 40 1320 480';

export const layout: Record<string, Placement> = {
  // left
  display: { at: [-150, 60], cable: { from: [190, 64], route: 'H320' } },
  speaker: { at: [70, 150], cable: { from: [56, 50], route: 'H320' } },
  microphone: { at: [150, 230], cable: { from: [42, 116], route: 'H300' } },
  headset: { at: [-20, 234], cable: { from: [66, 88], route: 'V376 H250 V368' } },
  'security-key': { at: [186, 357] },
  sensors: { at: [160, 396], cable: { from: [74, 22], route: 'H280 V368' } },
  printer: { at: [-130, 330], cable: { from: [130, 56], route: 'H262 V368' } },
  gamepad: { at: [-130, 430], cable: { from: [130, 32], route: 'H310 V368' } },
  // on and under the laptop
  camera: { at: [470, 50] },
  touchscreen: { at: [0, 0] },
  keyboard: { at: [330, 404], cable: { from: [170, 0], route: 'V368' } },
  // right
  gps: { at: [800, 84], cable: { from: [0, 36], route: 'H700' } },
  serial: { at: [790, 170], cable: { from: [-10, 30], route: 'H700' } },
  battery: { at: [990, 100], cable: { from: [0, 26], route: 'H950 V260 H700' } },
  smartcard: { at: [990, 250], cable: { from: [0, 62], route: 'H700' } },
  scanner: { at: [840, 345], cable: { from: [0, 14], route: 'H810 V340 H700' } },
  storage: { at: [742, 357] },
  midi: { at: [830, 340], cable: { from: [0, 8], route: 'H700' } },
  mouse: { at: [720, 408], cable: { from: [22, 0], route: 'V368' } },
  pen: { at: [990, 430] },
};

const RADIUS = 14;

/** The cable's path: its route's straight segments, with rounded corners. */
export function cablePath({ at, cable }: Placement) {
  if (!cable) return null;
  const points: [number, number][] = [[at[0] + cable.from[0], at[1] + cable.from[1]]];
  for (const [, axis, value] of cable.route.matchAll(/([HV])\s*(-?\d+(?:\.\d+)?)/g)) {
    const [x, y] = points.at(-1)!;
    points.push(axis === 'H' ? [Number(value), y] : [x, Number(value)]);
  }
  const [first, ...rest] = points;
  let d = `M${first![0]} ${first![1]}`;
  rest.forEach((p, i) => {
    const next = rest[i + 1];
    if (!next) {
      d += ` L${p[0]} ${p[1]}`;
      return;
    }
    // stop short of the corner, then curve round it into the next segment
    const prev = points[i]!;
    const r = Math.min(RADIUS, Math.hypot(p[0] - prev[0], p[1] - prev[1]) / 2, Math.hypot(next[0] - p[0], next[1] - p[1]) / 2);
    const toward = (a: [number, number], b: [number, number], k: number) => {
      const len = Math.max(Math.hypot(b[0] - a[0], b[1] - a[1]), 1e-9);
      return [a[0] + ((b[0] - a[0]) / len) * k, a[1] + ((b[1] - a[1]) / len) * k];
    };
    const [bx, by] = toward(p, prev, r);
    const [ax, ay] = toward(p, next, r);
    d += ` L${bx} ${by} Q${p[0]} ${p[1]} ${ax} ${ay}`;
  });
  return d;
}
