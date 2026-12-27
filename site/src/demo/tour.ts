// The tour: a run through every device, a command or two each. `command` indexes the device's commands in its
// device.ts; a device is plugged in before its first command.

type Step = { kind: string; command: number; global?: undefined } | { kind?: undefined; command?: undefined; global: 'timeline' | 'stop' };

const steps = (kind: string, ...commands: number[]): Step[] => commands.map((command) => ({ kind, command }));

export const tour: Step[] = [
  ...steps('keyboard', 0, 1),
  ...steps('mouse', 0, 1),
  ...steps('gamepad', 0, 1, 2),
  ...steps('touchscreen', 1),
  ...steps('pen', 0),
  ...steps('camera', 0),
  ...steps('microphone', 0),
  ...steps('speaker', 0, 0),
  ...steps('headset', 0, 1, 0),
  ...steps('storage', 0),
  ...steps('serial', 0, 1),
  ...steps('security-key', 0),
  ...steps('gps', 0),
  ...steps('sensors', 0, 0),
  ...steps('battery', 0),
  ...steps('smartcard', 0, 0),
  ...steps('printer', 0, 1, 0, 1),
  ...steps('midi', 0, 1),
  ...steps('scanner', 0, 1, 2, 1, 2),
  ...steps('printer3d', 0, 1, 0, 1),
  ...steps('network', 0, 1),
  ...steps('bluetooth', 0),
  ...steps('ble', 0, 1),
  ...steps('display', 0),
  { global: 'timeline' },
  { global: 'stop' },
];
