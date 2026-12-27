// agent-hardware inside unkernel: the `agent-hardware` command the guest runs, and where each device goes.
//
// Every device is agent-hardware's own USB device (agent-hardware-usb compiled to wasm) on the guest's USB host
// controller, kwusb: the guest enumerates it from its descriptors, as a real computer would. unkernel's kernel has no
// USB class drivers (no usbhid, uvcvideo, snd-usb-audio, usb-storage or cdc-acm), so what a device does also goes to
// unkernel's paravirtual device for it, fed by agent-hardware's code: key strokes and pointer motion to kwinput
// (/dev/input), the camera's pattern to kwcam (/dev/video0), the microphone's sound to kwsnd's capture and the
// speaker's recording from its playback (/dev/dsp), the serial port and the GPS receiver's sentences to kwserial
// (/dev/ttyACM0 and 1), and the USB stick's medium to kwblk (/dev/wda).

import type {
  BlockDevice,
  CameraFormat,
  CameraSource,
  HostCommandContext,
  HostCommandResult,
  KernelHandle,
  SoundChunk,
  SoundSink,
  SoundSource,
} from 'unkernel';
import { SerialLine } from './serial.ts';
import { usbBackend } from './usb.ts';
import type { Device, Microphone } from './wasm/agent_hardware_wasm.js';
import type * as Wasm from './wasm/agent_hardware_wasm.js';

export interface CoreError {
  code: string;
  message: string;
  disposition: { retry: 'safe' | 'unsafe' };
  fix?: string;
  details?: unknown;
}

/** The one JSON object every command prints, as the CLI's (core's Envelope). */
export interface Envelope {
  version: string;
  ok: boolean;
  command: string;
  data?: unknown;
  error?: CoreError;
}

class Failure extends Error {
  readonly error: CoreError;
  constructor(error: CoreError) {
    super(error.message);
    this.error = error;
  }
}

const fail = (code: string, message: string, fix?: string) =>
  new Failure({ code, message, disposition: { retry: 'safe' }, ...(fix ? { fix } : {}) });

const isCoreError = (v: unknown): v is CoreError =>
  typeof v === 'object' && v !== null && 'code' in v && 'message' in v && 'disposition' in v;

/** A wasm error carries core's Error as JSON (agent-hardware-wasm's js_error). */
function coreError(e: unknown): CoreError {
  if (e instanceof Failure) return e.error;
  const message = e instanceof Error ? e.message : String(e);
  try {
    const parsed: unknown = JSON.parse(message);
    if (isCoreError(parsed)) return parsed;
  } catch {
    // Not core's: a fault of the page.
  }
  return { code: 'INTERNAL', message, disposition: { retry: 'unsafe' } };
}

/** The medium of the one USB stick: kwblk takes its disks at boot. */
const STORAGE_MIB = 16;
/** unkernel's root hub has at most 8 ports (USB_MAX_PORTS). */
const USB_PORTS = 8;
const SERIAL_PORT = 0;
const GPS_PORT = 1;

/** Where a kind shows up in the guest, besides lsusb. */
const NODES: Record<string, { nodes: string[]; via: string }> = {
  keyboard: { nodes: ['/dev/input/event0'], via: 'kwinput keyboard' },
  mouse: { nodes: ['/dev/input/event1'], via: 'kwinput mouse' },
  touchscreen: { nodes: ['/dev/input/event2'], via: 'kwinput tablet (one contact)' },
  pen: { nodes: ['/dev/input/event2'], via: 'kwinput tablet (tip as BTN_LEFT)' },
  camera: { nodes: ['/dev/video0'], via: 'kwcam (V4L2)' },
  microphone: { nodes: ['/dev/dsp', '/dev/snd/pcmC0D0c'], via: 'kwsnd capture' },
  speaker: { nodes: ['/dev/dsp', '/dev/snd/pcmC0D0p'], via: 'kwsnd playback' },
  storage: { nodes: ['/dev/wda'], via: 'kwblk, the stick’s medium' },
  serial: { nodes: [`/dev/ttyACM${SERIAL_PORT}`], via: 'kwserial' },
  gps: { nodes: [`/dev/ttyACM${GPS_PORT}`], via: 'kwserial, NMEA each second' },
};

/** Kinds whose unkernel device there is one of (by id prefix). */
const ONE_EACH = new Set(['kbd', 'disk', 'serial', 'gps', 'cam', 'mic', 'spk']);

interface Plugged {
  id: string;
  device: Device;
  usbSlot: number;
  timer?: ReturnType<typeof setTimeout>;
}

interface Recording {
  frames: number;
  peak: number;
  sumSquares: number;
  samples: number;
  rate: number;
}

/** Parsed command line: positionals and `--flag value` / `--switch` options. */
function parseArgs(args: readonly string[], switches: string[]) {
  const positional: string[] = [];
  const flags = new Map<string, string | true>();
  for (let i = 0; i < args.length; i++) {
    const a = args[i] ?? '';
    if (!a.startsWith('--')) {
      positional.push(a);
      continue;
    }
    const [name = '', inline] = a.slice(2).split('=', 2);
    if (inline !== undefined) flags.set(name, inline);
    else if (switches.includes(name)) flags.set(name, true);
    else flags.set(name, args[++i] ?? '');
  }
  const flag = (name: string) => {
    const v = flags.get(name);
    return typeof v === 'string' ? v : undefined;
  };
  return { positional, flags, flag };
}

const point = (s: string | undefined): [number, number] => {
  const [x, y] = (s ?? '').split(',').map(Number);
  if (x === undefined || y === undefined || !Number.isFinite(x) || !Number.isFinite(y) || x < 0 || x > 1 || y < 0 || y > 1)
    throw fail('INVALID_ARGS', `'${s ?? ''}' is not a point x,y in 0..1`);
  return [x, y];
};

const number = (s: string | undefined, what: string): number => {
  const n = Number(s);
  if (s === undefined || s === '' || !Number.isFinite(n)) throw fail('INVALID_ARGS', `${what} '${s ?? ''}' is not a number`);
  return n;
};

/** C-style escapes in `send`'s text: \r, \n, \t, \\, \xHH. */
const unescape = (s: string) =>
  s.replace(/\\(x[0-9a-fA-F]{2}|.)/g, (_, e: string) =>
    e.startsWith('x') ? String.fromCharCode(parseInt(e.slice(1), 16)) : ({ r: '\r', n: '\n', t: '\t', 0: '\0' }[e] ?? e),
  );

/** YUYV 4:2:2 (the camera's frames) as `format` wants them: kwcam offers YUYV, NV12 and I420 (4:2:0, chroma of each
 * pair of lines from the first). */
function convertFrame(yuyv: Uint8Array, out: Uint8Array, format: CameraFormat) {
  const { width: w, height: h } = format;
  if (format.pixelFormat === 'YUYV') {
    out.set(yuyv.subarray(0, out.length));
    return;
  }
  for (let i = 0; i < w * h; i++) out[i] = yuyv[i * 2] ?? 0;
  const planar = format.pixelFormat === 'I420';
  const quarter = (w / 2) * (h / 2);
  for (let y = 0; y < h / 2; y++) {
    for (let x = 0; x < w / 2; x++) {
      const src = (y * 2 * w + x * 2) * 2;
      const u = yuyv[src + 1] ?? 128;
      const v = yuyv[src + 3] ?? 128;
      const at = y * (w / 2) + x;
      if (planar) {
        out[w * h + at] = u;
        out[w * h + quarter + at] = v;
      } else {
        out[w * h + at * 2] = u;
        out[w * h + at * 2 + 1] = v;
      }
    }
  }
}

export class Hardware {
  readonly #wasm: typeof Wasm;
  #vm: KernelHandle | undefined;
  readonly #devices = new Map<string, Plugged>();
  /** The USB stick exists from boot, unplugged: kwblk takes its disks then. */
  readonly #stick: Device;
  readonly #serialLine = new SerialLine();
  readonly #gpsLine = new SerialLine();
  #camera: { pattern: string; frame: number } | undefined;
  #microphone: Microphone | undefined;
  #recording: Recording | undefined;
  #listeners = new Set<() => void>();

  constructor(wasm: typeof Wasm) {
    this.#wasm = wasm;
    this.#stick = new wasm.Device('storage', 'disk1', STORAGE_MIB);
  }

  /** What createKernel needs for the devices: each one unkernel offers, and the `agent-hardware` command. */
  kernelOptions() {
    const stick = this.#stick;
    const disk: BlockDevice = {
      size: stick.mediumSize,
      read(off, views) {
        for (const v of views) {
          v.set(stick.readMedium(off, v.length));
          off += v.length;
        }
      },
      write(off, views) {
        for (const v of views) {
          stick.writeMedium(off, v);
          off += v.length;
        }
      },
    };
    const camera: CameraSource = {
      read: (out, format) => {
        const cam = this.#camera;
        if (!cam) return false;
        convertFrame(this.#wasm.cameraFrame(cam.pattern, format.width, format.height, cam.frame++), out, format);
        return true;
      },
    };
    const soundIn: SoundSource = {
      read: (out, rate) => {
        if (!this.#microphone) return 0;
        this.#microphone.fill(out, rate);
        return out.length;
      },
    };
    const sound: SoundSink = { onChunk: (chunk) => this.#played(chunk) };
    return {
      display: { width: 640, height: 480 },
      disks: [disk],
      camera,
      sound,
      soundIn,
      serial: { ports: 2 },
      // Every class: these devices are agent-hardware's, not the browser's, so nothing of them is WebUSB's to keep.
      usb: { ports: USB_PORTS, hiddenClasses: [] },
      commands: { 'agent-hardware': (ctx: HostCommandContext) => this.#command(ctx) },
    };
  }

  attach(vm: KernelHandle) {
    this.#vm = vm;
  }

  /** Called whenever a device is plugged, unplugged or changed. */
  onChange(fn: () => void): () => void {
    this.#listeners.add(fn);
    return () => this.#listeners.delete(fn);
  }

  /** The devices plugged now, as `list` shows them. */
  list(): unknown[] {
    return [...this.#devices.values()].map((p) => this.#describe(p));
  }

  /** The id of the device of each kind plugged now. */
  plugged(): Map<string, string> {
    return new Map([...this.#devices.values()].map((p) => [p.device.kind, p.id]));
  }

  async #command(ctx: HostCommandContext): Promise<HostCommandResult> {
    const env = await this.run(ctx.args);
    await ctx.stdout.getWriter().write(`${JSON.stringify(env, null, 2)}\n`);
    return env.ok ? 0 : 1;
  }

  /** Run one command, as `agent-hardware <args>` would: one envelope, success or failure. */
  async run(args: readonly string[]): Promise<Envelope> {
    const [command = 'help', ...rest] = args;
    const version = this.#wasm.version();
    try {
      const data = await this.#dispatch(command, rest);
      for (const fn of this.#listeners) fn();
      return { version, ok: true, command, data };
    } catch (e) {
      return { version, ok: false, command, error: coreError(e) };
    }
  }

  #slot(id: string | undefined): Plugged {
    const p = this.#devices.get(id ?? '');
    if (!p) throw fail('UNKNOWN_DEVICE', `no device '${id ?? ''}' is plugged`, 'agent-hardware list');
    return p;
  }

  #vmOrFail(): KernelHandle {
    if (!this.#vm) throw fail('BACKEND_UNAVAILABLE', 'the guest is still booting');
    return this.#vm;
  }

  /** The guest's USB host controller and serial ports, which kernelOptions asks for. */
  #buses() {
    const { usb, serial } = this.#vmOrFail();
    if (!usb || !serial) throw fail('BACKEND_UNAVAILABLE', 'the guest was booted without its USB controller or serial ports');
    return { usb, serial };
  }

  #describe(p: Plugged): Record<string, unknown> {
    const d: Record<string, unknown> = JSON.parse(p.device.describe());
    const where = NODES[p.device.kind];
    return {
      ...d,
      via: 'unkernel',
      unkernel: {
        usb_port: p.usbSlot + 1,
        ...(where ?? { nodes: [], via: 'USB only: this kernel has no driver for its class' }),
      },
    };
  }

  /** Apply kwinput ops (agent-hardware-wasm's Device.input) to the guest; whether it took them all. */
  #deliver(opsJson: string): boolean {
    const evdev = this.#vmOrFail().evdev;
    if (!evdev) return false;
    type Op =
      | { op: 'key' | 'button' | 'tabletButton'; code: number; down: boolean }
      | { op: 'move'; dx: number; dy: number }
      | { op: 'moveTo'; x: number; y: number }
      | { op: 'wheel'; clicks: number };
    let all = true;
    const ops: Op[] = JSON.parse(opsJson);
    for (const op of ops) {
      let took: boolean;
      switch (op.op) {
        case 'key':
          took = evdev.key(op.code, op.down);
          break;
        case 'button':
          took = evdev.button(op.code, op.down);
          break;
        case 'tabletButton':
          took = evdev.tabletButton(op.code, op.down);
          break;
        case 'move':
          took = evdev.move(op.dx, op.dy);
          break;
        case 'moveTo':
          took = evdev.moveTo(op.x, op.y);
          break;
        case 'wheel':
          took = evdev.wheel(op.clicks);
          break;
      }
      all &&= took;
    }
    return all;
  }

  /** The result of an input command: the device, and whether a guest program had its /dev/input node open. */
  #input(p: Plugged, ops: string) {
    if (ops === '[]') return { ...this.#describe(p), note: 'only the USB device saw it: unkernel has no device for it' };
    const delivered = this.#deliver(ops);
    return {
      ...this.#describe(p),
      delivered,
      ...(delivered ? {} : { note: 'no guest program has its /dev/input node open, so only the USB device saw it: run evtest' }),
    };
  }

  #played(chunk: SoundChunk) {
    const r = this.#recording;
    if (!r) return;
    const { format, data, frames } = chunk;
    // SOUND_FORMAT_U8 (1) or S16_LE: each sample as -1..1.
    const view = new DataView(data.buffer, data.byteOffset, data.byteLength);
    const samples = frames * format.channels;
    for (let i = 0; i < samples; i++) {
      const s = format.format === 1 ? ((data[i] ?? 128) - 128) / 128 : view.getInt16(i * 2, true) / 32768;
      r.peak = Math.max(r.peak, Math.abs(s));
      r.sumSquares += s * s;
    }
    r.frames += frames;
    r.samples += samples;
    r.rate = format.rate;
  }

  async #dispatch(command: string, args: readonly string[]): Promise<unknown> {
    const { positional, flags, flag } = parseArgs(args, ['all', 'stop', 'lost', 'unplugged', 'plugged']);
    const [first, ...more] = positional;
    switch (command) {
      case 'help':
      case '--help':
        return {
          usage: 'agent-hardware <command> ...',
          commands: [
            'status',
            'plug <kind> [--id ID]',
            'unplug <id> | --all',
            'list',
            'get <id>',
            'type <kbd> <text>',
            'press|hold|release <kbd|mouse|pad|hs> <combo|button>',
            'move <mouse> <dx> <dy>',
            'click <mouse> [button]',
            'scroll <mouse> <notches>',
            'tap <touch> <x,y>',
            'pen <pen> hover|down|up <x,y> [--pressure P]',
            'feed <cam|mic> <bars|color:C|tone[:HZ]|noise|silence>',
            'record <spk> [--stop]',
            'send <serial> <text>',
            'read <serial>',
            'position <gps> <lat,lon>... [--speed M/S] | --lost',
            'sensor <sensors> accel|gyro|magnet|light <values>',
            'battery <bat> <level> [--unplugged|--plugged]',
          ],
          kinds: Object.keys(NODES).concat([
            'gamepad',
            'headset',
            'security-key',
            'sensors',
            'battery',
            'smartcard',
            'printer',
            'midi',
            'scanner',
            'printer3d',
            'network',
            'bluetooth',
            'display',
          ]),
        };
      case 'status':
        return {
          backend: 'unkernel',
          host: 'Linux on WebAssembly in this page (unkernel), busybox userland',
          usb: 'every kind is agent-hardware’s USB device on the guest’s kwusb root hub (lsusb, usbdevices)',
          paravirtual: NODES,
          usb_only: {
            kinds: [
              'gamepad',
              'headset',
              'security-key',
              'sensors',
              'battery',
              'smartcard',
              'printer',
              'scanner',
              'printer3d',
              'midi',
              'network',
              'bluetooth',
              'display',
            ],
            why: 'the guest kernel has no USB class drivers; these have no unkernel device to stand in',
          },
        };
      case 'plug':
        return this.#plug(first, flag('id'));
      case 'unplug':
        if (flags.has('all')) {
          // A Map keeps iterating as entries are deleted.
          for (const id of this.#devices.keys()) await this.#unplug(id);
          return { unplugged: 'all' };
        }
        await this.#unplug(first);
        return { unplugged: first };
      case 'list':
        return { devices: this.list() };
      case 'get':
        return this.#describe(this.#slot(first));
      case 'type': {
        const p = this.#slot(first);
        const text = more.join(' ');
        return { typed: Array.from(text).length, layout: 'us', ...this.#input(p, p.device.typeText(text)) };
      }
      case 'press':
      case 'hold':
      case 'release': {
        const p = this.#slot(first);
        return this.#input(p, p.device.press(more[0] ?? '', command));
      }
      case 'click': {
        const p = this.#slot(first);
        return this.#input(p, p.device.press(more[0] ?? 'left', 'press'));
      }
      case 'move': {
        const p = this.#slot(first);
        const event = { type: 'mouse_move', dx: Math.round(number(more[0], 'dx')), dy: Math.round(number(more[1], 'dy')) };
        return this.#input(p, p.device.input(JSON.stringify(event)));
      }
      case 'scroll': {
        const p = this.#slot(first);
        const event = { type: 'mouse_wheel', dx: 0, dy: Math.round(number(more[0], 'notches')) };
        return this.#input(p, p.device.input(JSON.stringify(event)));
      }
      case 'tap': {
        const p = this.#slot(first);
        const at = point(more[0]);
        const touch = (finger: [number, number] | null) =>
          JSON.stringify({ type: 'touch', points: [finger, ...Array<null>(9).fill(null)] });
        const ops = [...JSON.parse(p.device.input(touch(at))), ...JSON.parse(p.device.input(touch(null)))] as unknown[];
        return this.#input(p, JSON.stringify(ops));
      }
      case 'pen': {
        const p = this.#slot(first);
        const [action, at] = more;
        if (action !== 'hover' && action !== 'down' && action !== 'up')
          throw fail('INVALID_ARGS', `pen takes hover, down or up, not '${action ?? ''}'`);
        const touching = action === 'down';
        const pressure = touching ? number(flag('pressure') ?? '0.5', 'pressure') : 0;
        const event = { type: 'pen', at: point(at), touching, pressure, tilt: [0, 0], barrel: false, eraser: false };
        return this.#input(p, p.device.input(JSON.stringify(event)));
      }
      case 'feed':
        return this.#feed(this.#slot(first), more[0] ?? '');
      case 'record':
        return this.#record(this.#slot(first), flags.has('stop'));
      case 'send': {
        const p = this.#slot(first);
        const line = this.#line(p);
        const bytes = new TextEncoder().encode(unescape(more.join(' ')));
        if (!line.isOpen) throw fail('DEVICE_GONE', `no guest program has ${NODES.serial?.nodes[0]} open`, 'microcom /dev/ttyACM0');
        line.push(bytes);
        return { sent: bytes.length, ...this.#describe(p) };
      }
      case 'read': {
        const p = this.#slot(first);
        const data = this.#line(p).take();
        return { data: new TextDecoder().decode(data), bytes: data.length };
      }
      case 'position': {
        const p = this.#slot(first);
        const points = flags.has('lost') ? [] : positional.slice(1).flatMap((s) => s.split(',').map((n) => number(n, 'coordinate')));
        const speed = flag('speed');
        p.device.position(new Float64Array(points), speed === undefined ? NaN : number(speed, 'speed'));
        return this.#describe(p);
      }
      case 'sensor': {
        const p = this.#slot(first);
        p.device.sensor(more[0] ?? '', more.slice(1));
        return this.#describe(p);
      }
      case 'battery': {
        const p = this.#slot(first);
        const level = more[0] === undefined ? undefined : number(more[0], 'level');
        const plugged = flags.has('unplugged') ? false : flags.has('plugged') ? true : undefined;
        p.device.battery(level, plugged);
        return this.#describe(p);
      }
      default:
        throw fail('INVALID_ARGS', `unknown command '${command}'`, 'agent-hardware help');
    }
  }

  #line(p: Plugged): SerialLine {
    const kind = p.device.kind;
    if (kind !== 'serial' && kind !== 'gps') throw fail('WRONG_KIND', `a ${kind} is not a serial port`);
    return kind === 'serial' ? this.#serialLine : this.#gpsLine;
  }

  async #plug(kindName: string | undefined, id?: string): Promise<unknown> {
    const { usb, serial } = this.#buses();
    if (!kindName) throw fail('INVALID_ARGS', 'plug takes a kind', 'agent-hardware help');
    const prefix = this.#wasm.idPrefix(kindName);
    const plugged = [...this.#devices.values()];
    const sameKind = plugged.filter((p) => this.#wasm.idPrefix(p.device.kind) === prefix);
    // unkernel has one of each paravirtual device: a second device of a kind that has one would find it taken.
    if (sameKind.length > 0 && ONE_EACH.has(prefix))
      throw fail('UNSUPPORTED', `unkernel's guest has one ${kindName} device here, and ${sameKind[0]?.id ?? ''} is it`);
    const newId = id ?? Array.from({ length: 99 }, (_, i) => `${prefix}${i + 1}`).find((c) => !this.#devices.has(c)) ?? '';
    if (this.#devices.has(newId)) throw fail('INVALID_ARGS', `a device '${newId}' is already plugged`);
    const device = prefix === 'disk' ? this.#stick : new this.#wasm.Device(kindName, newId, STORAGE_MIB);
    if (this.#devices.size >= USB_PORTS) {
      const ids = [...this.#devices.keys()].join(', ');
      throw fail(
        'UNSUPPORTED',
        `every port of the guest's USB root hub is taken (unkernel has ${USB_PORTS}): ${ids}`,
        'agent-hardware unplug <id>',
      );
    }
    // Its own speed: unkernel would guess it from the descriptors, and takes a USB 2.0 device with only small
    // interrupt endpoints (a keyboard, a mouse) for high speed.
    const usbSlot = await usb.attach(usbBackend(device), { speed: device.highSpeed ? 'high' : 'full' });
    const p: Plugged = { id: newId, device, usbSlot };
    this.#devices.set(newId, p);
    switch (device.kind) {
      case 'camera':
        this.#camera = { pattern: 'bars', frame: 0 };
        break;
      case 'microphone':
        this.#microphone = new this.#wasm.Microphone('silence');
        break;
      case 'serial':
        serial.attach(this.#serialLine, SERIAL_PORT);
        break;
      case 'gps': {
        const line = this.#gpsLine;
        serial.attach(line, GPS_PORT);
        // A receiver writes an epoch at the top of each second, read or not.
        const tick = () => {
          const sentences = device.nmea();
          if (sentences && line.isOpen) line.replace(new TextEncoder().encode(sentences));
          p.timer = setTimeout(tick, device.tick() ?? 1000);
        };
        tick();
        break;
      }
      case 'sensors': {
        const tick = () => {
          p.timer = setTimeout(tick, device.tick() ?? 100);
        };
        tick();
        break;
      }
    }
    return this.#describe(p);
  }

  async #unplug(id: string | undefined) {
    const p = this.#slot(id);
    const { usb, serial } = this.#buses();
    clearTimeout(p.timer);
    await usb.detach(p.usbSlot);
    switch (p.device.kind) {
      case 'camera':
        this.#camera = undefined;
        break;
      case 'microphone':
        this.#microphone?.free();
        this.#microphone = undefined;
        break;
      case 'speaker':
        this.#recording = undefined;
        break;
      case 'serial':
        await serial.detach(SERIAL_PORT);
        break;
      case 'gps':
        await serial.detach(GPS_PORT);
        break;
    }
    this.#devices.delete(p.id);
    // The stick's medium outlives the plug: kwblk keeps its disk.
    if (p.device !== this.#stick) p.device.free();
  }

  #feed(p: Plugged, source: string) {
    switch (p.device.kind) {
      case 'camera':
        // Check it before the camera streams it: cameraFrame throws for an unknown pattern.
        this.#wasm.cameraFrame(source, 2, 2, 0);
        this.#camera = { pattern: source, frame: 0 };
        return { ...this.#describe(p), source };
      case 'microphone':
        this.#microphone?.play(source);
        return { ...this.#describe(p), source: this.#microphone?.sound };
      default:
        throw fail('WRONG_KIND', `feed takes a camera or microphone, not a ${p.device.kind}`);
    }
  }

  #record(p: Plugged, stop: boolean) {
    if (p.device.kind !== 'speaker') throw fail('WRONG_KIND', `record takes a speaker here, not a ${p.device.kind}`);
    if (!stop) {
      this.#recording = { frames: 0, peak: 0, sumSquares: 0, samples: 0, rate: 0 };
      return { recording: true, ...this.#describe(p) };
    }
    const r = this.#recording;
    if (!r) throw fail('INVALID_ARGS', `${p.id} is not recording`, `agent-hardware record ${p.id}`);
    this.#recording = undefined;
    const dbfs = (level: number) => (level > 0 ? Math.round(20 * Math.log10(level) * 10) / 10 : null);
    return {
      frames: r.frames,
      seconds: r.rate > 0 ? Math.round((r.frames / r.rate) * 100) / 100 : 0,
      rate: r.rate,
      peak_dbfs: dbfs(r.peak),
      rms_dbfs: dbfs(Math.sqrt(r.sumSquares / Math.max(1, r.samples))),
      silent: r.peak < 0.001,
    };
  }
}
