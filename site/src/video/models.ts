// The gamepads the gamepads video shows: the generic pad, and each `--model`. What each has is in
// skills/agent-hardware/references/devices.md, under "Gamepad".

export interface Model {
  /** The `--model` value, or `generic` for a plain `plug gamepad`; also its drawing's id in Pads.astro. */
  id: string;
  name: string;
  /** What binds it: the Linux driver, or for the generic pad, every OS's own HID driver. */
  driver: string;
  /** What it has beyond the basic buttons. */
  has: string[];
  tone: 'sun' | 'sky' | 'mint' | 'lilac';
}

export const models: Model[] = [
  { id: 'generic', name: 'Gamepad', driver: 'HID', has: ['every OS reads it', 'buttons 17 and up'], tone: 'sun' },
  { id: 'xbox360', name: 'Xbox 360', driver: 'xpad', has: ['XInput on Windows'], tone: 'mint' },
  { id: 'xbox-series', name: 'Xbox Series', driver: 'xpad', has: ['GIP', 'share'], tone: 'mint' },
  { id: 'xbox-elite2', name: 'Xbox Elite 2', driver: 'xpad', has: ['GIP', 'paddles p1 to p4'], tone: 'mint' },
  { id: 'switch-pro', name: 'Switch Pro', driver: 'hid-nintendo', has: ['Capture', 'motion', 'battery'], tone: 'lilac' },
  {
    id: 'dualshock4',
    name: 'DualShock 4',
    driver: 'hid-playstation',
    has: ['touchpad', 'motion', 'lightbar', 'battery'],
    tone: 'sky',
  },
  {
    id: 'dualsense',
    name: 'DualSense',
    driver: 'hid-playstation',
    has: ['touchpad', 'motion', 'lightbar', 'adaptive triggers', 'battery'],
    tone: 'sky',
  },
];
