import { $, flash, sleep, tween } from '#demo/dom.ts';
import { show } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

let climb = 0;
let trigger = 0;

const ship = () => ($('#ship').style.transform = `translateY(${-climb}px)`);

function setTrigger(to: number, ms: number) {
  const from = trigger;
  trigger = to;
  const bar = $('#rtBar');
  return tween(ms, (k) => {
    const h = from + (to - from) * k;
    bar.setAttribute('height', String(h));
    bar.setAttribute('y', String(220 - h));
  });
}

/** Lets go of everything: what `release` does, and what unplugging leaves. */
async function release() {
  $('#padStick').style.transform = '';
  $('#padRT').classList.remove('lit-stroke');
  climb = 0;
  ship();
  await setTrigger(0, 300);
}

const gamepad: Device = {
  kind: 'gamepad',
  id: 'pad1',
  name: 'Gamepad',
  blurb: 'A pad with sticks, triggers and buttons, as games read them; or a DualSense, Switch Pro or Xbox controller, with its own driver.',
  os: { event_nodes: ['/dev/input/event10'], js_nodes: ['/dev/input/js0'] },
  app: 'game',
  onUnplug: () => void release(),
  commands: [
    {
      line: 'stick pad1 left 0 1',
      run: async () => {
        show('game', 'game');
        $('#padStick').style.transform = 'translateY(-4px)';
        climb = Math.min(70, climb + 70);
        ship();
        await sleep(600);
        return {};
      },
    },
    {
      line: 'press pad1 a',
      run: async () => {
        show('game', 'game');
        flash($('#padA'), 200);
        const burst = $('#burst');
        burst.setAttribute('cy', String(162 - climb));
        burst.animate(
          [
            { r: '4px', opacity: 1 },
            { r: '40px', opacity: 0 },
          ],
          { duration: 600, easing: 'ease-out' },
        );
        await sleep(500);
        return {};
      },
    },
    {
      line: 'trigger pad1 rt 0.5',
      run: async () => {
        show('game', 'game');
        $('#padRT').classList.add('lit-stroke');
        await setTrigger(75, 400);
        return {};
      },
    },
    {
      line: 'release pad1',
      run: async () => {
        await release();
        await sleep(200);
        return {};
      },
    },
  ],
};

export default gamepad;
