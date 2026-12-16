import { $, flash, sleep, svg } from '#demo/dom.ts';
import { currentApp, show, toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

/** What the settings list: the peripherals in range, by name, and whether the computer is connected to each. */
const found = new Map<string, string>();

export function listed(name: string, state: string | null) {
  if (state === null) found.delete(name);
  else found.set(name, state);
  if (currentApp() === 'bluetooth') settings();
}

function settings() {
  show('bluetooth', 'Settings');
  $('#btState').textContent = found.size > 0 ? `${found.size} found nearby` : 'Scanning…';
  const list = $('#btList');
  list.replaceChildren();
  [...found].forEach(([name, state], i) => {
    const y = 142 + i * 28;
    svg('text', { class: 'txt big', x: 34, y }, list).textContent = name;
    svg('text', { class: 'txt m', x: 366, y, 'text-anchor': 'end' }, list).textContent = state;
    svg('line', { class: 'ln thin soft', x1: 28, y1: y + 10, x2: 372, y2: y + 10 }, list);
  });
}

const bluetooth: Device = {
  kind: 'bluetooth',
  id: 'bt1',
  name: 'Bluetooth adapter',
  blurb: 'A USB Bluetooth adapter the OS’s own stack drives, with peripherals in its range.',
  os: { controllers: ['hci0'], driver: 'btusb' },
  app: 'bluetooth',
  onPlug: async () => {
    toast('Bluetooth on', 1600);
    await sleep(300);
    $('#btLed').classList.add('lit');
    byOs('bt1', 'powered', false, true);
  },
  onUnplug: () => $('#btLed').classList.remove('lit'),
  commands: [
    {
      line: 'get bt1',
      run: async () => {
        settings();
        flash($('#btLed'), 200);
        await sleep(300);
        return {
          id: 'bt1',
          kind: 'bluetooth',
          via: 'usb',
          observed: { powered: true, scanning: true, name: 'my-laptop', discoverable: false },
        };
      },
    },
  ],
};

export default bluetooth;
