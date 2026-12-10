import { $, flash, sleep } from '#demo/dom.ts';
import { hidePointer, pointerAt, pointerShown, pointerTo, ripple } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';
import { openNotes } from '#devices/keyboard/device.ts';

const mouse: Device = {
  kind: 'mouse',
  id: 'mouse1',
  name: 'Mouse',
  blurb: 'Relative moves, clicks and the wheel, from a USB mouse.',
  os: { event_nodes: ['/dev/input/event8'], driver: 'usbhid' },
  onPlug: () => pointerTo(200, 130),
  onUnplug: hidePointer,
  commands: [
    {
      line: 'move mouse1 120 -40',
      run: async () => {
        if (!pointerShown()) pointerTo(150, 150);
        await sleep(30);
        const [x, y] = pointerAt();
        const nx = x + 72 > 370 ? 120 : x + 72;
        pointerTo(nx, Math.max(60, y - 24));
        await sleep(650);
        return {};
      },
    },
    {
      line: 'click mouse1 left',
      run: async () => {
        if (!pointerShown()) {
          pointerTo(200, 130);
          await sleep(400);
        }
        flash($('#mouseL'), 180);
        const [x, y] = pointerAt();
        ripple(x, y, 14);
        await sleep(350);
        return {};
      },
    },
    {
      line: 'scroll mouse1 3',
      run: async () => {
        openNotes();
        for (let i = 0; i < 3; i++) {
          $('#wheel').animate([{ transform: 'translateY(0)' }, { transform: 'translateY(3px)' }], { duration: 160 });
          await sleep(170);
        }
        $('#notesMore').animate([{ transform: 'translateY(0)' }, { transform: 'translateY(-40px)' }, { transform: 'translateY(0)' }], {
          duration: 1400,
          easing: 'ease-in-out',
        });
        await sleep(700);
        return {};
      },
    },
  ],
};

export default mouse;
