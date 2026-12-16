// The console under the scene: picks a device, lists its commands, runs them one at a time and prints each reply as
// the CLI would, one JSON envelope per command. The line above the scene shows the command as it is typed.

import { devices } from '#devices/index.ts';
import { $, sleep } from './dom.ts';
import { idle, startClock } from './screen.ts';
import { describe, fit, graphic, plug, plugged, unplug } from './session.ts';
import { reveal, startStage } from './stage.ts';
import * as timeline from './timeline.ts';
import { tour } from './tour.ts';
import type { Command, Data, Device } from './types.ts';

const VERSION = '0.2.0';
/** The tour's pace, in ms: each character of a command as it is typed, and the rests after a plug and after a command. */
const TOUR = { key: 14, afterPlug: 500, afterCommand: 1000 };
let selected: Device = devices[0]!;
let queue = Promise.resolve();
let touring = false;
/** Goes up when a tour starts and when one stops, so a tour that was stopped can tell, even after another began. */
let tourNo = 0;
/** The command line running now, highlighted in the panel. */
let running: string | null = null;

const byKind = new Map(devices.map((d) => [d.kind, d]));
const lineOf = (c: Command) => (typeof c.line === 'function' ? c.line() : c.line);
const plugLine = (d: Device) => (plugged.has(d) ? `unplug ${d.id}` : (d.plug ?? `plug ${d.kind}`));

/* ---------- running commands ---------- */

const out = () => $<HTMLDivElement>('#out');

function escape(s: string) {
  return s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
}

/** The reply as the output shows it: the envelope on one faint line, which opens to all of it with `ok` and the ids picked out. */
function reply(command: string, data: Data) {
  const json = JSON.stringify({ version: VERSION, ok: true, command, data });
  const box = document.createElement('details');
  box.className = 'env';
  const line = document.createElement('summary');
  const peek = document.createElement('span');
  peek.textContent = json;
  line.append(peek);
  const whole = document.createElement('div');
  whole.innerHTML = escape(json)
    .replace(/("ok":)(true)/, '$1<i>$2</i>')
    .replace(/"(id|kind|command)":"([^"]*)"/g, '"$1":"<b>$2</b>"');
  box.append(line, whole);
  // opened at the foot of the output, the envelope would run off the bottom
  box.addEventListener('toggle', () => {
    const term = out();
    const over = box.getBoundingClientRect().bottom - term.getBoundingClientRect().bottom;
    if (box.open && over > 0) term.scrollTop += over;
  });
  return box;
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
  const now = $<HTMLElement>('#now');
  const nowLine = $<HTMLElement>('#nowLine');
  now.classList.remove('done');
  now.classList.add('busy');
  const full = `agent-hardware ${line}`;
  // the tour types a character at a time, slowly enough to read; a visitor's own command is typed almost at once
  for (let i = 0; i < full.length; i += touring ? 1 : 3) {
    input.textContent = nowLine.textContent = full.slice(0, i);
    term.scrollTop = term.scrollHeight;
    await sleep(touring ? TOUR.key : 10);
  }
  input.textContent = nowLine.textContent = full;
  const data = await run();
  now.classList.replace('busy', 'done');
  term.append(reply(line.split(' ')[0] ?? line, data));
  while (term.children.length > 30) term.firstElementChild?.remove();
  term.scrollTop = term.scrollHeight;
  running = null;
  render();
}

/** Plugs the device in or unplugs it. A device that needs another, such as a BLE peripheral its adapter, gets it first. */
async function togglePlug(d: Device) {
  const needed = !plugged.has(d) && d.needs ? byKind.get(d.needs) : undefined;
  if (needed && !plugged.has(needed)) await togglePlug(needed);
  await exec(plugLine(d), () => (plugged.has(d) ? unplug(d) : plug(d)));
}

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

/** `stop`: unplugs every device at once. */
async function stop(): Promise<Data> {
  const all = [...plugged];
  await Promise.all(all.map((d) => unplug(d)));
  return { stopped: true, unplugged: all.map((d) => d.id) };
}

const globals: Record<string, () => Promise<Data>> = {
  list: async () => ({ devices: [...plugged].map(describe) }),
  timeline: async () => timeline.recent(10),
  stop,
};

/** Runs `stop` if anything is plugged in: the unplug-all button, and how a tour begins and how it is stopped. */
async function unplugAll() {
  if (plugged.size > 0) await exec('stop', stop);
}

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
  reveal(graphic(d));
  render();
}

function render() {
  const d = selected;
  $('#devName').textContent = d.name;
  const state = $('#devState');
  state.textContent = plugged.has(d) ? `plugged in · ${d.id}` : 'unplugged';
  state.classList.toggle('on', plugged.has(d));
  $('#devBlurb').textContent = d.blurb;
  $<HTMLButtonElement>('#unplugAll').disabled = plugged.size === 0;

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
  const mine = ++tourNo;
  touring = true;
  $('#tour').classList.add('playing');
  // a tour starts with nothing plugged in, whatever the visitor left
  await enqueue(unplugAll);
  for (const step of tour) {
    if (mine !== tourNo) return;
    if (step.global) {
      const run = globals[step.global];
      if (run) await enqueue(() => exec(step.global ?? '', run));
    } else {
      const d = byKind.get(step.kind);
      const c = d?.commands[step.command];
      if (!d || !c) continue;
      select(d);
      // the tour plugs a device in as a step of its own, and rests before the device's first command
      if (!plugged.has(d)) {
        await enqueue(() => togglePlug(d));
        await sleep(TOUR.afterPlug);
        if (mine !== tourNo) return;
      }
      await enqueue(() => act(d, c));
    }
    await sleep(TOUR.afterCommand);
  }
  if (mine === tourNo) stopTour();
}

/** Ends the tour where it is. The command that is running still finishes. */
function stopTour() {
  touring = false;
  tourNo++;
  $('#tour').classList.remove('playing');
}

export function start() {
  startStage();
  startClock();
  idle(true);
  // the pills were drawn for a typical monospace font; fit them to this one
  void document.fonts.ready.then(() => document.querySelectorAll('#scene .label').forEach(fit));
  for (const d of devices) {
    const g = graphic(d);
    g.addEventListener('click', () => pick(d));
    g.addEventListener('keydown', (e) => {
      if (e.key !== 'Enter' && e.key !== ' ') return;
      e.preventDefault();
      pick(d);
    });
  }
  // clicking a cord unplugs its device, if it is still plugged in when the click's turn comes
  for (const arm of document.querySelectorAll<SVGGElement>('#arms .arm')) {
    const d = byKind.get(arm.dataset['kind'] ?? '');
    if (!d) continue;
    arm.addEventListener('click', () => {
      if (!plugged.has(d)) return;
      select(d);
      user(async () => {
        if (plugged.has(d)) await togglePlug(d);
      });
    });
  }
  for (const b of document.querySelectorAll<HTMLButtonElement>('[data-global]')) {
    const name = b.dataset['global'] ?? '';
    const run = globals[name];
    if (run) b.addEventListener('click', () => user(() => exec(name, run)));
  }
  $('#clear').addEventListener('click', clearOutput);
  // stopping the tour leaves nothing plugged in, as its end does
  $('#tour').addEventListener('click', () => (touring ? user(unplugAll) : void playTour()));
  $('#unplugAll').addEventListener('click', () => user(unplugAll));
  select(selected);
}
