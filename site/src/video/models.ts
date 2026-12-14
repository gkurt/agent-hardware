// The gamepads the gamepads video plugs in, in order: the generic pad, then a model of each kind. What each model is
// comes from skills/agent-hardware/references/devices.md, under "Gamepad".

export interface Model {
  /** The `--model` value, or `generic` for a plain `plug gamepad`; also its drawing's id in Pads.astro. */
  id: string;
  name: string;
  /** What binds it: the Linux driver, or for the generic pad, every OS's own HID driver. */
  driver: string;
  tone: 'sun' | 'sky' | 'mint' | 'lilac';
}

export const models: Model[] = [
  { id: 'generic', name: 'Gamepad', driver: 'HID', tone: 'sun' },
  { id: 'dualsense', name: 'DualSense', driver: 'hid-playstation', tone: 'sky' },
  { id: 'xbox-series', name: 'Xbox Series', driver: 'xpad', tone: 'mint' },
  { id: 'switch-pro', name: 'Switch Pro', driver: 'hid-nintendo', tone: 'lilac' },
];

/** The middle of each pad's row, in the frame's pixels. */
export const rows = [262, 447, 632, 817];
