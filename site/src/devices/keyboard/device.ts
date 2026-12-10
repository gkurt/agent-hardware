import { $, sleep } from '#demo/dom.ts';
import { setTitle, show, toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

let text = '';
let saved = true;
let caps = false;

const key = (name: string) => document.querySelector(`#d-keyboard [data-key="${CSS.escape(name)}"]`);

async function tap(names: string[], hold = 90) {
  for (const n of names) key(n)?.classList.add('down');
  await sleep(hold);
  for (const n of names) key(n)?.classList.remove('down');
}

function setText(t: string) {
  text = t;
  const line = $<SVGTextElement>('#notesText');
  line.textContent = t;
  $('#notesCaret').setAttribute('x', String(28 + line.getComputedTextLength() + 1));
}

/** Opens notes.txt; the mouse scrolls it too. */
export function openNotes() {
  show('notes', '');
  setTitle(`notes.txt${saved ? '' : ' •'}`);
}

const keyboard: Device = {
  kind: 'keyboard',
  id: 'kbd1',
  name: 'Keyboard',
  blurb: 'Apps get real key events, and the OS sets its LEDs.',
  os: { event_nodes: ['/dev/input/event7'], driver: 'usbhid' },
  app: 'notes',
  onPlug: openNotes,
  onUnplug: () => $('#capsLed').classList.remove('lit'),
  commands: [
    {
      line: 'type kbd1 "hello, world"',
      run: async () => {
        saved = false;
        openNotes();
        for (const ch of 'hello, world') {
          void tap([ch === ' ' ? 'space' : ch], 70);
          setText(text + (caps ? ch.toUpperCase() : ch));
          await sleep(60);
        }
        return { typed: 12, layout: 'us' };
      },
    },
    {
      line: 'press kbd1 ctrl+s',
      run: async () => {
        openNotes();
        await tap(['ctrl', 's'], 260);
        saved = true;
        openNotes();
        toast('Saved notes.txt');
        return {};
      },
    },
    {
      line: 'press kbd1 capslock',
      run: async () => {
        await tap(['capslock'], 160);
        byOs('kbd1', 'leds.caps_lock', caps, !caps);
        caps = !caps;
        $('#capsLed').classList.toggle('lit', caps);
        toast(`Caps Lock ${caps ? 'on' : 'off'}`, 1400);
        return {};
      },
    },
    {
      line: 'get kbd1',
      run: async () => ({
        id: 'kbd1',
        kind: 'keyboard',
        via: 'usb',
        state: { held: [] },
        os: keyboard.os,
        observed: { leds: { num_lock: false, caps_lock: caps, scroll_lock: false } },
      }),
    },
  ],
};

export default keyboard;
