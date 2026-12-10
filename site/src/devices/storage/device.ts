import { $, flash, sleep, svg } from '#demo/dom.ts';
import { show, toast } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

const files: [string, number][] = [
  ['invoice.pdf', 48213],
  ['photo.jpg', 233871],
  ['notes.txt', 1290],
  ['report.csv', 9022],
];

const storage: Device = {
  kind: 'storage',
  id: 'disk1',
  name: 'USB stick',
  blurb: 'A mass-storage device made from a folder, mounted by the OS.',
  plug: 'plug storage --from ./fixtures',
  os: { block: '/dev/sdb', driver: 'usb-storage' },
  app: 'files',
  onPlug: () => toast('FIXTURES mounted'),
  commands: [
    {
      line: 'files disk1',
      run: async () => {
        show('files', 'FIXTURES');
        flash($('#diskLed'), 300);
        const rows = $('#fileRows');
        rows.replaceChildren();
        files.forEach(([name, bytes], i) => {
          const y = 76 + i * 28;
          svg('rect', { class: 'ln thin', x: 30, y: y - 12, width: 11, height: 14, rx: 1.5 }, rows);
          svg('text', { class: 'txt big', x: 52, y }, rows).textContent = name;
          svg('text', { class: 'txt m', x: 370, y, 'text-anchor': 'end' }, rows).textContent = `${(bytes / 1024).toFixed(1)} KB`;
          svg('line', { class: 'ln thin soft', x1: 28, y1: y + 9, x2: 372, y2: y + 9 }, rows);
        });
        await sleep(400);
        return { files: files.map(([path, bytes]) => ({ path, bytes })) };
      },
    },
  ],
};

export default storage;
