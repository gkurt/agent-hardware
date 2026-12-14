// The gamepads the gamepads video plugs in: the generic pad, and each `--model`. What each model is comes from
// skills/agent-hardware/references/devices.md, under "Gamepad".

/** Whose controller it is, by how it marks its face buttons. */
export type Family = 'hid' | 'xbox' | 'nintendo' | 'playstation';

export interface Model {
  /** The `--model` value, or `generic` for a plain `plug gamepad`; also its drawing's id in Pads.astro. */
  id: string;
  name: string;
  family: Family;
  /** Who makes it, as the badge beside it says; the generic pad's is the class it is. */
  vendor: string;
  tone: 'sun' | 'sky' | 'mint' | 'lilac';
}

export const models: Model[] = [
  { id: 'generic', name: 'Gamepad', family: 'hid', vendor: 'USB HID', tone: 'sun' },
  { id: 'dualsense', name: 'DualSense', family: 'playstation', vendor: 'PlayStation', tone: 'sky' },
  { id: 'dualshock4', name: 'DualShock 4', family: 'playstation', vendor: 'PlayStation', tone: 'sky' },
  { id: 'xbox-series', name: 'Xbox Series', family: 'xbox', vendor: 'Xbox', tone: 'mint' },
  { id: 'xbox-elite2', name: 'Xbox Elite 2', family: 'xbox', vendor: 'Xbox', tone: 'mint' },
  { id: 'xbox360', name: 'Xbox 360', family: 'xbox', vendor: 'Xbox', tone: 'mint' },
  { id: 'switch-pro', name: 'Switch Pro', family: 'nintendo', vendor: 'Nintendo', tone: 'lilac' },
];

export function model(id: string): Model {
  const m = models.find((m) => m.id === id);
  if (!m) throw new Error(`video: there is no gamepad ${id}`);
  return m;
}

/* ---------- where the gamepads video puts things, in the frame's pixels ---------- */

/** The computer is drawn this many times its size, with its top left here. */
export const SCALE = 1.3;
export const AT = [90, 300] as const;
/** The middle of each pad's row. */
export const ROWS = [262, 447, 632, 817];
/** The top of each lane of the race, in the screen's own 400 × 250. */
export const LANES = [62, 106, 150, 194];
