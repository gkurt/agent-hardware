import { $, flash, sleep, svg } from '#demo/dom.ts';
import { show, toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

const MAX = 10;

function line(text: string, tone?: 'mute' | 'acc') {
  const g = $('#termLines');
  if (g.children.length >= MAX) g.firstElementChild?.remove();
  [...g.children].forEach((t, i) => t.setAttribute('y', String(70 + i * 17)));
  const cls = tone === 'mute' ? 'txt m' : tone === 'acc' ? 'txt acc' : 'txt';
  svg('text', { class: cls, x: 28, y: 70 + g.children.length * 17 }, g).textContent = text;
}

const serial: Device = {
  kind: 'serial',
  id: 'serial1',
  name: 'Serial port',
  blurb: 'A USB serial port the agent reads and answers, like a modem or a board.',
  os: { tty_nodes: ['/dev/ttyACM0'], driver: 'cdc_acm' },
  app: 'term',
  onPlug: () => toast('/dev/ttyACM0 ready', 1600),
  commands: [
    {
      line: 'expect serial1 "AT\\r"',
      run: async () => {
        show('term', 'modem-tool');
        line('$ modem-tool /dev/ttyACM0', 'mute');
        await sleep(400);
        line('> AT');
        flash($('#txLed'), 200);
        await sleep(300);
        return { text: 'AT\r', bytes: 3 };
      },
    },
    {
      line: 'send serial1 "OK\\r\\n"',
      run: async () => {
        show('term', 'modem-tool');
        flash($('#rxLed'), 200);
        await sleep(200);
        line('< OK', 'acc');
        line('modem ready', 'mute');
        byOs('serial1', 'line.dtr', false, true);
        return { sent: 4 };
      },
    },
  ],
};

export default serial;
