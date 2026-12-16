// The session: which devices are plugged in, and what plugging one in or out does to the scene. The computer reaches
// its cord out or draws it back, and the device turns to its colours or goes pale. The console (console.ts) runs these
// as commands and prints their replies; the intro video (src/video/) runs them from its script.

import { extend, portOf, retract } from './arms.ts';
import { $, sleep } from './dom.ts';
import { lookAt, wow } from './face.ts';
import { close, idle } from './screen.ts';
import * as timeline from './timeline.ts';
import type { Data, Device } from './types.ts';

export const plugged = new Set<Device>();

export const graphic = (d: Device) => $(`#d-${CSS.escape(d.kind)}`);
export const describe = (d: Device) => ({ id: d.id, kind: d.kind, via: d.via ?? 'usb' });

/** Fits a label's pill to its text. */
export function fit(label: Element) {
  const box = $<SVGTextElement>('text', label).getBBox();
  const pill = $('rect', label);
  pill.setAttribute('x', String(box.x - 9));
  pill.setAttribute('width', String(box.width + 18));
}

/** Draws the device as plugged in or not: in its colours or pale, and labelled with its id or its kind. */
function turn(d: Device, on: boolean) {
  const g = graphic(d);
  // `shift` lets the colours turn over a moment; see Scene.astro
  g.classList.add('shift');
  setTimeout(() => g.classList.remove('shift'), 450);
  g.classList.toggle('on', on);
  const label = $('.label', g);
  $('text', label).textContent = on ? d.id : d.kind;
  fit(label);
}

export async function plug(d: Device): Promise<Data> {
  timeline.byAgent(d.id, 'plug', [d.kind]);
  plugged.add(d);
  idle(false);
  // the computer looks at the device, reaches its cord out to it, and the device comes to life
  const port = portOf(d.kind);
  if (port) lookAt(port, 1500);
  wow(900);
  await extend(d.kind);
  turn(d, true);
  await sleep(350);
  // the OS binds a driver to a USB device, and its Bluetooth stack discovers a peripheral in range
  if (d.via === 'bluetooth') timeline.byOs(d.id, 'discovered', false, true);
  else timeline.byOs(d.id, 'bound', null, d.os['driver'] ?? 'usbhid');
  await d.onPlug?.();
  return { ...describe(d), name: `agent-hardware ${d.kind}`, os: d.os };
}

export async function unplug(d: Device): Promise<Data> {
  // unplugging an adapter unplugs the peripherals in its range too, as the CLI's does
  const dependents = [...plugged].filter((p) => p.needs === d.kind);
  await Promise.all(dependents.map((p) => unplug(p)));
  timeline.byAgent(d.id, 'unplug', []);
  plugged.delete(d);
  turn(d, false);
  d.onUnplug?.();
  close(d.app);
  idle(plugged.size === 0);
  await retract(d.kind);
  await sleep(150);
  return { unplugged: [d.id, ...dependents.map((p) => p.id)] };
}
