// Where each peripheral floats around the laptop, in scene units (the scene's viewBox is 1000 × 460, from y 40).
//
// `at` places the device's graphic, whose own coordinates start at 0,0. A cable runs from `from` (in the graphic's
// coordinates) to `to` (in the scene's), a point hidden behind the laptop; `bend` is which way it leaves the device:
// sideways ('h') or up ('v'). Devices without a cable plug straight into the laptop, sit on it, or are wireless.

export interface Placement {
  at: [number, number];
  cable?: { from: [number, number]; to: [number, number]; bend: 'h' | 'v' };
}

export const layout: Record<string, Placement> = {
  // left
  display: { at: [40, 70], cable: { from: [190, 64], to: [320, 150], bend: 'h' } },
  speaker: { at: [52, 236], cable: { from: [56, 110], to: [320, 330], bend: 'h' } },
  microphone: { at: [150, 250], cable: { from: [42, 116], to: [300, 364], bend: 'h' } },
  'security-key': { at: [186, 357] },
  gamepad: { at: [44, 408], cable: { from: [70, 0], to: [300, 364], bend: 'v' } },
  sensors: { at: [206, 424], cable: { from: [37, 0], to: [300, 366], bend: 'v' } },
  // on the laptop
  camera: { at: [470, 50] },
  touchscreen: { at: [0, 0] },
  keyboard: { at: [330, 404], cable: { from: [170, 0], to: [500, 368], bend: 'v' } },
  // right
  gps: { at: [800, 84], cable: { from: [0, 36], to: [680, 140], bend: 'h' } },
  serial: { at: [800, 160], cable: { from: [-10, 30], to: [680, 200], bend: 'h' } },
  battery: { at: [808, 250], cable: { from: [0, 26], to: [680, 270], bend: 'h' } },
  smartcard: { at: [836, 312], cable: { from: [0, 62], to: [700, 364], bend: 'h' } },
  storage: { at: [742, 357] },
  mouse: { at: [700, 408], cable: { from: [22, 0], to: [690, 368], bend: 'v' } },
  pen: { at: [800, 436] },
};

/** The cable's path: an S-curve from the device to its hidden end. */
export function cablePath({ at, cable }: Placement) {
  if (!cable) return null;
  const [ax, ay] = [at[0] + cable.from[0], at[1] + cable.from[1]];
  const [bx, by] = cable.to;
  const mx = (ax + bx) / 2;
  const my = (ay + by) / 2;
  return cable.bend === 'h' ? `M${ax} ${ay} C${mx} ${ay} ${mx} ${by} ${bx} ${by}` : `M${ax} ${ay} C${ax} ${my} ${bx} ${my} ${bx} ${by}`;
}
