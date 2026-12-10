import { $, sleep } from '#demo/dom.ts';
import { toast } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

const display: Device = {
  kind: 'display',
  id: 'display1',
  name: 'Monitor',
  blurb: 'A second display that extends the desktop; the agent screenshots it.',
  plug: 'plug display --size 2560x1440',
  os: { connector: 'card1-USB-1', driver: 'gud' },
  onPlug: () => {
    $('#s2').style.opacity = '1';
    toast('Display connected');
  },
  onUnplug: () => ($('#s2').style.opacity = '0'),
  commands: [
    {
      line: 'screenshot display1 --out ./screen.png',
      run: async () => {
        $('#flash2').animate([{ opacity: 0.7 }, { opacity: 0 }], { duration: 400 });
        await sleep(400);
        return { path: './screen.png', width: 2560, height: 1440 };
      },
    },
  ],
};

export default display;
