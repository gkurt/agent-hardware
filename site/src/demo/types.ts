export type Data = Record<string, unknown>;

/** One command a device offers, as the agent would type it after `agent-hardware`. */
export interface Command {
  /** The command line; a function when it depends on state (`record spk1` / `record spk1 --stop`). */
  line: string | (() => string);
  /** Animates the scene and returns the envelope's `data`. */
  run: () => Promise<Data>;
}

/** The screen apps; a device that owns one closes it when unplugged. */
export type AppName =
  | 'notes'
  | 'game'
  | 'photo'
  | 'sketch'
  | 'camera'
  | 'voice'
  | 'music'
  | 'call'
  | 'synth'
  | 'files'
  | 'term'
  | 'browser'
  | 'map'
  | 'web'
  | 'bluetooth'
  | 'heart';

export interface Device {
  /** The kind, as `plug <kind>` takes it. */
  kind: string;
  /** The id `plug` returns. */
  id: string;
  name: string;
  /** One sentence: what apps see. */
  blurb: string;
  /** The plug command, when it takes options. */
  plug?: string;
  /** How it is made, as `plug` reports it: `usb` unless it says otherwise. */
  via?: 'bluetooth';
  /** The kind it needs plugged in first: a BLE peripheral is in range of a Bluetooth adapter. */
  needs?: string;
  /** What `plug` reports the OS made of it (Linux names). */
  os: Data;
  app?: AppName;
  commands: Command[];
  onPlug?: () => void | Promise<void>;
  onUnplug?: () => void;
}
