// The gamepads video's script: what happens, in order. The agent's commands are typed on the line at the top. The pad
// being played is one <use> of a drawing in Pads.astro, and what a command does to it is set as custom properties on
// its <svg>, which the drawing's parts read. Every wait is the page's clock, which clock.ts holds.

import { $, sleep, tween } from '#demo/dom.ts';
import { command, show, type } from './line.ts';
import { type Model, models } from './models.ts';

const big = () => $<SVGSVGElement>('#big');
const set = (name: string, value: string) => big().style.setProperty(name, value);

function model(id: string): Model {
  const m = models.find((m) => m.id === id);
  if (!m) throw new Error(`video: there is no gamepad ${id}`);
  return m;
}

async function caption(text: string) {
  const cap = $<HTMLElement>('#cap');
  if (cap.classList.contains('on')) {
    cap.classList.remove('on');
    await sleep(220);
  }
  cap.textContent = text;
  cap.classList.add('on');
}

/** Puts a model on the stage: its drawing pops in, and the card says what it is. */
function become(m: Model) {
  $('#bigPad').setAttribute('href', `#pad-${m.id}`);
  big().style.setProperty('--tone', `var(--${m.tone})`);
  $('#info').style.setProperty('--tone', `var(--${m.tone})`);
  big().animate([{ transform: 'scale(0.82)', opacity: 0.3 }, { transform: 'scale(1.04)', opacity: 1 }, { transform: 'none' }], {
    duration: 420,
    easing: 'ease-out',
  });
  $('#name').textContent = m.name;
  $('#flag').textContent = m.id === 'generic' ? 'no --model' : `--model ${m.id}`;
  $('#driver').textContent = m.driver;
  const has = $('#has');
  has.replaceChildren();
  m.has.forEach((thing, i) => {
    const chip = document.createElement('li');
    chip.textContent = thing;
    chip.style.animationDelay = `${120 + i * 70}ms`;
    has.append(chip);
  });
}

/** Turns the pad to `deg` over `ms`, as a gyro rate would. */
let turned = 0;
function turn(deg: number, ms: number) {
  const from = turned;
  turned = deg;
  return tween(ms, (k) => {
    const e = k < 0.5 ? 2 * k * k : 1 - (-2 * k + 2) ** 2 / 2;
    big().style.rotate = `${from + (deg - from) * e}deg`;
  });
}

/* ---------- the beats ---------- */

/** The name over every pad. Then the row goes, and a DualSense plugs in. */
async function title() {
  await sleep(2300);
  $('#title').classList.add('off');
  $('#grid').classList.remove('on');
  await sleep(500);
}

async function dualsense() {
  await caption('It speaks the real controller’s USB protocol, so the OS binds the real driver.');
  await command(
    'plug gamepad --model dualsense',
    async () => {
      become(model('dualsense'));
      $('#stage').classList.add('on');
      $('#info').classList.add('on');
      await sleep(400);
    },
    1500,
    'pad1',
  );
}

async function handle() {
  await caption('Press, push, tilt and swipe, as a player would.');
  await command(
    'press pad1 cross',
    async () => {
      set('--a', 'var(--coral)');
      await sleep(260);
      set('--a', '');
    },
    350,
  );
  await command(
    'stick pad1 left 0 1',
    () =>
      tween(250, (k) => {
        set('--lsy', `${-9 * k}px`);
      }),
    350,
  );
  await command('sensor pad1 gyro 0 0 90', () => turn(-14, 700), 300);
  await command(
    'swipe pad1 0.2,0.5 0.8,0.5',
    async () => {
      set('--finger', '1');
      await tween(500, (k) => set('--fx', `${-20 + 40 * k}px`));
      set('--finger', '0');
    },
    500,
  );
}

async function sent() {
  await caption('And it sees what the game sends back.');
  await command(
    'get pad1',
    async () => {
      set('--lsy', '0px');
      await turn(0, 400);
      $('#seen').classList.add('on');
      set('--bar', '#3d7bff');
      // the rumble: a shake that dies away
      await tween(900, (k) => {
        const amp = 7 * (1 - k);
        big().style.translate = `${Math.sin(k * 60) * amp}px ${Math.cos(k * 47) * amp * 0.5}px`;
      });
      big().style.translate = '';
    },
    1600,
  );
}

async function others() {
  $('#seen').classList.remove('on');
  set('--bar', '');
  await caption('Six controllers, each with its own driver. Or the pad every OS reads.');
  // the DualSense is pad1, so these are pad2 to pad7
  const rest = ['generic', 'xbox360', 'xbox-series', 'xbox-elite2', 'switch-pro', 'dualshock4'];
  for (const [i, id] of rest.entries()) {
    const m = model(id);
    const line = m.id === 'generic' ? 'plug gamepad' : `plug gamepad --model ${m.id}`;
    await command(line, async () => become(m), 1250, `pad${i + 2}`);
  }
}

async function end(hold: number) {
  $('#cap').classList.remove('on');
  $('#stage').classList.remove('on');
  $('#info').classList.remove('on');
  show('#now', false);
  await sleep(350);
  $('#grid').classList.add('on');
  show('#mark');
  await sleep(350);
  const now = $<HTMLElement>('#now');
  $('#nowLine').textContent = '';
  now.classList.remove('done');
  now.classList.add('low', 'on');
  await sleep(250);
  await type('npm install -g agent-hardware');
  show('#where');
  await sleep(hold);
}

/** Plays the video from its first frame to its last. */
export async function play() {
  await title();
  await dualsense();
  await handle();
  await sent();
  await others();
  await end(2600);
}
