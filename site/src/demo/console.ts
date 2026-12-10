// The console under the scene: picks a device, lists its commands, runs them one at a time and prints each reply as
// the CLI would, one JSON envelope per command.

import { devices } from '#devices/index.ts';
import { $, sleep } from './dom.ts';
import { close, idle, startClock } from './screen.ts';
import * as timeline from './timeline.ts';
import { tour } from './tour.ts';
import type { Command, Data, Device } from './types.ts';

const VERSION = '0.2.0';
const plugged = new Set<Device>();
let selected: Device = devices[0]!;
let queue = Promise.resolve();
let touring = false;
/** The command line running now, highlighted in the panel. */
let running: string | null = null;

const byKind = new Map(devices.map((d) => [d.kind, d]));
const graphic = (d: Device) => $(`#d-${CSS.escape(d.kind)}`);
const cable = (d: Device) => document.querySelector(`#cables [data-kind="${CSS.escape(d.kind)}"]`);
const lineOf = (c: Command) => (typeof c.line === 'function' ? c.line() : c.line);
const plugLine = (d: Device) => (plugged.has(d) ? `unplug ${d.id}` : (d.plug ?? `plug ${d.kind}`));
const describe = (d: Device) => ({ id: d.id, kind: d.kind, via: 'usb' });

/* ---------- plugging ---------- */

async function plug(d: Device): Promise<Data> {
  timeline.byAgent(d.id, 'plug', [d.kind]);
  plugged.add(d);
  graphic(d).classList.add('on');
  cable(d)?.classList.add('on');
  idle(false);
  await sleep(900);
  timeline.byOs(d.id, 'bound', null, d.os['driver'] ?? 'usbhid');
  await d.onPlug?.();
  return { ...describe(d), name: `agent-hardware ${d.kind}`, os: d.os };
}

async function unplug(d: Device): Promise<Data> {
  timeline.byAgent(d.id, 'unplug', []);
  plugged.delete(d);
  graphic(d).classList.remove('on');
  cable(d)?.classList.remove('on');
  d.onUnplug?.();
  close(d.app);
  idle(plugged.size === 0);
  await sleep(500);
  return { unplugged: [d.id] };
}

/* ---------- running commands ---------- */

const out = () => $<HTMLDivElement>('#out');

function escape(s: string) {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
}

/** The envelope, with `ok` and the ids picked out. */
function envelope(command: string, data: Data) {
  const json = escape(JSON.stringify({ version: VERSION, ok: true, command, data }));
  return json.replace(/("ok":)(true)/, '$1<i>$2</i>').replace(/"(id|kind|command)":"([^"]*)"/g, '"$1":"<b>$2</b>"');
}

/** Empties the output; commands already queued still print their replies. */
function clearOutput() {
  const term = out();
  const hint = document.createElement('p');
  hint.className = 'hint';
  hint.textContent = 'Cleared.';
  term.replaceChildren(hint);
}

/** Types the command line out, runs it and prints the reply. */
async function exec(line: string, run: () => Promise<Data>) {
  running = line;
  render();
  const term = out();
  term.querySelector('.hint')?.remove();
  const input = document.createElement('div');
  input.className = 'in';
  term.append(input);
  const full = `agent-hardware ${line}`;
  for (let i = 0; i <= full.length; i += 3) {
    input.textContent = full.slice(0, i);
    term.scrollTop = term.scrollHeight;
    await sleep(10);
  }
  input.textContent = full;
  const data = await run();
  const reply = document.createElement('div');
  reply.className = 'env';
  reply.innerHTML = envelope(line.split(' ')[0] ?? line, data);
  term.append(reply);
  while (term.children.length > 30) term.firstElementChild?.remove();
  term.scrollTop = term.scrollHeight;
  running = null;
  render();
}

const togglePlug = (d: Device) => exec(plugLine(d), () => (plugged.has(d) ? unplug(d) : plug(d)));

/** Runs one of the device's commands, plugging it in first if it isn't. */
async function act(d: Device, c: Command) {
  if (!plugged.has(d)) await togglePlug(d);
  const line = lineOf(c);
  const [command = line, , ...args] = line.split(' ');
  timeline.byAgent(d.id, command, args);
  // a command's data is about its device; `get` returns the device itself
  await exec(line, async () => {
    const data = await c.run();
    return 'id' in data ? data : { ...data, device: describe(d) };
  });
}

const globals: Record<string, () => Promise<Data>> = {
  list: async () => ({ devices: [...plugged].map(describe) }),
  timeline: async () => timeline.recent(10),
  stop: async () => {
    const all = [...plugged];
    await Promise.all(all.map((d) => unplug(d)));
    return { stopped: true, unplugged: all.map((d) => d.id) };
  },
};

/** Queues work so commands run one at a time, as a session's daemon runs them. */
function enqueue(work: () => Promise<void>) {
  queue = queue.then(work).catch((e: unknown) => console.error(e));
  return queue;
}

/** Something the visitor did: it stops the tour and runs after whatever is running. */
function user(work: () => Promise<void>) {
  stopTour();
  void enqueue(work);
}

/* ---------- the panel ---------- */

function select(d: Device) {
  selected = d;
  for (const other of devices) graphic(other).classList.toggle('sel', other === d);
  render();
}

function render() {
  const d = selected;
  $('#devName').textContent = d.name;
  const state = $('#devState');
  state.textContent = plugged.has(d) ? `plugged in · ${d.id}` : 'unplugged';
  state.classList.toggle('on', plugged.has(d));
  $('#devBlurb').textContent = d.blurb;

  const box = $<HTMLDivElement>('#cmds');
  box.replaceChildren();
  const add = (text: string, onClick: () => void, plug = false) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.textContent = text;
    b.classList.toggle('plug', plug);
    b.classList.toggle('running', text === running);
    b.addEventListener('click', onClick);
    box.append(b);
  };
  add(plugLine(d), () => user(() => togglePlug(d)), true);
  for (const c of d.commands) add(lineOf(c), () => user(() => act(d, c)));
}

/** Clicking a device selects it, and plugs it in if it isn't. */
function pick(d: Device) {
  select(d);
  if (!plugged.has(d)) user(() => togglePlug(d));
}

/* ---------- the tour ---------- */

async function playTour() {
  touring = true;
  const button = $('#tour');
  button.textContent = '■ Stop the tour';
  button.classList.add('playing');
  for (const step of tour) {
    if (!touring) break;
    if (step.global) {
      const run = globals[step.global];
      if (run) await enqueue(() => exec(step.global ?? '', run));
    } else {
      const d = byKind.get(step.kind);
      const c = d?.commands[step.command];
      if (!d || !c) continue;
      select(d);
      await enqueue(() => act(d, c));
    }
    await sleep(400);
  }
  stopTour();
}

function stopTour() {
  touring = false;
  const button = $('#tour');
  button.textContent = '▶ Play the tour';
  button.classList.remove('playing');
}

export function start() {
  startClock();
  idle(true);
  for (const d of devices) {
    const g = graphic(d);
    g.addEventListener('click', () => pick(d));
    g.addEventListener('keydown', (e) => {
      if (e.key !== 'Enter' && e.key !== ' ') return;
      e.preventDefault();
      pick(d);
    });
  }
  for (const b of document.querySelectorAll<HTMLButtonElement>('[data-global]')) {
    const name = b.dataset['global'] ?? '';
    const run = globals[name];
    if (run) b.addEventListener('click', () => user(() => exec(name, run)));
  }
  $('#clear').addEventListener('click', clearOutput);
  $('#tour').addEventListener('click', () => (touring ? stopTour() : void playTour()));
  select(selected);
}
