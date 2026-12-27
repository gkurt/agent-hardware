// Where everything sits in the scene, in scene units. The viewBox is 1440 × 776. The computer's body spans x 482..958
// and y 150..546, and its screen is 400 × 250 at (38, 36) inside it.
//
// The devices are grouped by what they are for, and drawn at roughly their sizes beside one another: what the computer
// senses with is on its head, sight and sound are to its left, paper, storage and identity to its right, and what
// hands hold is in front of it.
//
// Each device's graphic draws from 0,0 to its `size`, and `at` places it. The computer reaches a cord out to every
// device that has an `arm`. The cord leaves from behind the body at `from`, heading `dir`, passes any `via` points and
// arrives at the device's `port` (in the graphic's coordinates), heading the port's `dir`. Keep cords from crossing
// each other or a device, and keep each device's box and label clear of every other's.

export type Point = readonly [number, number];
export type Dir = 'up' | 'down' | 'left' | 'right' | Point;
/** The colour a plugged-in device takes: sun for what hands hold, sky for sight and sound, mint for boards, lilac for the rest. */
export type Tone = 'sun' | 'sky' | 'mint' | 'lilac';

export interface Placement {
  at: Point;
  size: Point;
  tone: Tone;
  /** Where its name goes: on a side of its box, or at a point in the graphic's coordinates. */
  label: 'above' | 'below' | 'right' | Point;
  port?: { at: Point; dir: Dir };
  arm?: { from: Point; dir: Dir; via?: Point[] };
}

export const viewBox = '0 0 1440 776';

/** The computer: where its body is, and the middle of each eye inside it. */
export const computer = {
  at: [482, 150],
  size: [476, 396],
  eyes: [
    [182, 348],
    [294, 348],
  ],
} as const satisfies { at: Point; size: Point; eyes: Point[] };

const onComputer = (x: number, y: number): Point => [computer.at[0] + x, computer.at[1] + y];

export const layout: Record<string, Placement> = {
  // on its head: what it senses with, and the boards
  battery: {
    at: [436, 50],
    size: [120, 60],
    tone: 'mint',
    label: 'above',
    port: { at: [55, 58], dir: 'up' },
    arm: { from: [500, 186], dir: 'up' },
  },
  sensors: {
    at: [588, 58],
    size: [66, 48],
    tone: 'mint',
    label: 'above',
    port: { at: [33, 46], dir: 'up' },
    arm: { from: [621, 176], dir: 'up' },
  },
  camera: {
    at: onComputer(196, -38),
    size: [84, 40],
    tone: 'sky',
    label: 'above',
    port: { at: [82, 15], dir: 'left' },
    arm: { from: [786, 176], dir: 'up' },
  },
  gps: {
    at: [786, 54],
    size: [76, 46],
    tone: 'mint',
    label: 'above',
    port: { at: [38, 44], dir: 'up' },
    arm: { from: [824, 176], dir: 'up' },
  },
  serial: {
    at: [894, 46],
    size: [124, 84],
    tone: 'mint',
    label: 'above',
    port: { at: [62, 82], dir: 'up' },
    arm: { from: [948, 190], dir: 'up' },
  },
  touchscreen: { at: computer.at, size: computer.size, tone: 'sun', label: [72, 332] },

  // to its left: sight and sound. The speaker's cord and the headset's share the lane under the display.
  speaker: {
    at: [44, 90],
    size: [86, 140],
    tone: 'sky',
    label: 'above',
    port: { at: [43, 138], dir: 'up' },
    arm: {
      from: [500, 312],
      dir: 'left',
      via: [
        [330, 314],
        [170, 312],
      ],
    },
  },
  display: {
    at: [160, 62],
    size: [250, 202],
    tone: 'sky',
    label: 'below',
    port: { at: [248, 100], dir: 'left' },
    arm: { from: [500, 210], dir: 'left' },
  },
  headset: {
    at: [30, 362],
    size: [116, 130],
    tone: 'sky',
    label: 'below',
    port: { at: [113, 86], dir: 'left' },
    arm: { from: [500, 340], dir: 'left', via: [[330, 340]] },
  },
  microphone: {
    at: [340, 366],
    size: [60, 150],
    tone: 'sky',
    label: 'below',
    port: { at: [55, 141], dir: 'left' },
    arm: { from: [500, 440], dir: 'left' },
  },

  // in front of it: what hands hold. The gamepad's cord runs over the MIDI keyboard.
  gamepad: {
    at: [44, 628],
    size: [150, 100],
    tone: 'sun',
    label: 'below',
    port: { at: [75, 12], dir: 'down' },
    arm: {
      from: [514, 520],
      dir: 'down',
      via: [
        [400, 592],
        [215, 590],
      ],
    },
  },
  midi: {
    at: [244, 632],
    size: [236, 84],
    tone: 'sky',
    label: 'below',
    port: { at: [216, 2], dir: 'down' },
    arm: { from: [566, 524], dir: 'down' },
  },
  keyboard: {
    at: [555, 628],
    size: [330, 104],
    tone: 'sun',
    label: 'below',
    port: { at: [165, 2], dir: 'down' },
    arm: { from: [708, 524], dir: 'down' },
  },
  mouse: {
    at: [912, 632],
    size: [56, 90],
    tone: 'sun',
    label: 'below',
    port: { at: [28, 2], dir: 'down' },
    arm: { from: [884, 524], dir: 'down' },
  },
  pen: {
    at: [1052, 644],
    size: [150, 64],
    tone: 'sun',
    label: 'below',
    // the pen lies at 20°, and the cord holds it by its tail
    port: { at: [5.5, 6.7], dir: [0.94, 0.342] },
    arm: { from: [930, 512], dir: [0.62, 0.78] },
  },

  // to its right: paper, storage, the network, identity and Bluetooth. The scanner's cord runs over the card reader.
  printer: {
    at: [1196, 64],
    size: [220, 160],
    tone: 'lilac',
    label: 'below',
    port: { at: [2, 90], dir: 'right' },
    arm: { from: [940, 214], dir: 'right' },
  },
  storage: {
    at: [1004, 236],
    size: [64, 26],
    tone: 'lilac',
    label: 'right',
    port: { at: [6, 13], dir: 'right' },
    arm: { from: [940, 249], dir: 'right' },
  },
  network: {
    at: [1004, 278],
    size: [84, 28],
    tone: 'lilac',
    label: 'right',
    port: { at: [6, 14], dir: 'right' },
    arm: { from: [940, 292], dir: 'right' },
  },
  'security-key': {
    at: [1004, 322],
    size: [60, 24],
    tone: 'lilac',
    label: 'right',
    port: { at: [5, 12], dir: 'right' },
    arm: { from: [940, 334], dir: 'right' },
  },
  // the Bluetooth adapter is the last of the sticks. The heart-rate monitor in its range has no cord: it is out to the
  // right, its waves facing the adapter.
  bluetooth: {
    at: [1004, 362],
    size: [62, 26],
    tone: 'lilac',
    label: 'right',
    port: { at: [6, 13], dir: 'right' },
    arm: { from: [940, 375], dir: 'right' },
  },
  ble: { at: [1270, 318], size: [96, 44], tone: 'lilac', label: 'right' },
  scanner: {
    at: [1200, 506],
    size: [216, 86],
    tone: 'lilac',
    label: 'below',
    port: { at: [60, 4], dir: 'down' },
    arm: { from: [940, 410], dir: 'right' },
  },
  smartcard: {
    at: [1040, 440],
    size: [92, 96],
    tone: 'lilac',
    label: 'below',
    port: { at: [2, 74], dir: 'right' },
    arm: { from: [940, 512], dir: 'right' },
  },
  // in the corner under the scanner: its cord runs between the card reader's label and the pen
  printer3d: {
    at: [1286, 632],
    size: [120, 112],
    tone: 'lilac',
    label: 'below',
    port: { at: [2, 100], dir: 'right' },
    arm: {
      from: [936, 526],
      dir: [0.86, 0.5],
      via: [
        [1036, 592],
        [1190, 634],
      ],
    },
  },
};

/** Where the label's text starts, in the graphic's coordinates, and which end of the text that is. */
export function labelAt({ size: [w, h], label }: Placement): { x: number; y: number; anchor: 'middle' | 'start' } {
  if (label === 'above') return { x: w / 2, y: -15, anchor: 'middle' };
  if (label === 'below') return { x: w / 2, y: h + 25, anchor: 'middle' };
  if (label === 'right') return { x: w + 16, y: h / 2 + 4.5, anchor: 'start' };
  return { x: label[0], y: label[1], anchor: 'middle' };
}

const unit = (d: Dir): Point => {
  if (d === 'up') return [0, -1];
  if (d === 'down') return [0, 1];
  if (d === 'left') return [-1, 0];
  if (d === 'right') return [1, 0];
  return d;
};

/** A cord's course: the points it passes, and the way it heads as it leaves the first and reaches the last. */
export interface Course {
  knots: Point[];
  out: Point;
  into: Point;
}

export function course({ at, port, arm }: Placement): Course | null {
  if (!port || !arm) return null;
  return {
    knots: [arm.from, ...(arm.via ?? []), [at[0] + port.at[0], at[1] + port.at[1]]],
    out: unit(arm.dir),
    into: unit(port.dir),
  };
}
