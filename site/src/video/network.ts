// The network video's script: what happens, in order. The agent's commands are typed on the line at the top, and each
// changes the network: the adapter and its cable, the computer's screen, and the network's log. Every wait is the
// page's clock, which clock.ts holds, so a render sees each frame once.

import { $, sleep, svg, tween } from '#demo/dom.ts';
import { lookAt, startFace, tickFace, wow } from '#demo/face.ts';
import type { Point } from '#devices/layout.ts';
import { command, show, type } from './line.ts';

/* ---------- where things are ---------- */

/** The computer's scene units against the frame's pixels: see network.astro. */
const SCALE = 1.25;
const ORIGIN: Point = [482 - 130 / SCALE, 150 - 330 / SCALE];
/** How far `.world.alone` moves the computer, to the middle of the frame. */
const ALONE: Point = [575, 80];

/** A point of the frame, in the computer's scene units, for it to look at. */
function frame([x, y]: Point, alone = false): Point {
  const [dx, dy] = alone ? ALONE : [0, 0];
  return [ORIGIN[0] + (x - dx) / SCALE, ORIGIN[1] + (y - dy) / SCALE];
}

const LONG = 60_000;
/** The title and the name at the end, above the computer. */
const ABOVE = () => frame([960, 140], true);
const LAN: Point = [1400, 560];
const DONGLE: Point = [840, 640];

/* ---------- the screen ---------- */

function screen(id: string, text: string, tone?: 'good' | 'bad') {
  const line = $(id);
  line.textContent = text;
  line.classList.toggle('good', tone === 'good');
  line.classList.toggle('bad', tone === 'bad');
}

/** Types a command on the computer's own terminal, and clears what it said before. */
async function terminal(line: string) {
  screen('#t2', '');
  screen('#t3', '');
  for (let i = 0; i <= line.length; i++) {
    screen('#t1', `$ ${line.slice(0, i)}`);
    await sleep(16);
  }
}

/* ---------- the network's log ---------- */

function log(tag: string, ...parts: string[]) {
  const row = document.createElement('li');
  const chip = document.createElement('span');
  chip.className = `tag ${tag}`;
  chip.textContent = tag;
  row.append(chip);
  for (const part of parts) {
    const span = document.createElement('span');
    span.textContent = part;
    if (part === '→') span.className = 'arrow';
    row.append(span);
  }
  $('#log').append(row);
}

/* ---------- the cable and its packets ---------- */

interface Packet {
  dot: SVGCircleElement;
  born: number;
  /** Away from the computer, or back to it. */
  back: boolean;
  lost: boolean;
}

const packets: Packet[] = [];
/** How long a packet takes along the cable, in ms: longer under `latency=`. */
let travel = 650;

function send(count: number, back: boolean, { gap = 110, lose = 0 } = {}) {
  for (let i = 0; i < count; i++) {
    setTimeout(() => {
      const dot = svg('circle', { r: 11, class: back ? 'packet back' : 'packet' }, $('#packets'));
      packets.push({ dot, born: performance.now(), back, lost: i < lose });
    }, i * gap);
  }
  return sleep((count - 1) * gap + travel);
}

/** Moves every packet along the cable, once a frame. A lost one stops halfway and fades. */
function tickPackets(now: number) {
  const cable = $<SVGPathElement>('#cable');
  const length = cable.getTotalLength();
  for (let i = packets.length - 1; i >= 0; i--) {
    const p = packets[i]!;
    let k = (now - p.born) / travel;
    if (p.lost) {
      p.dot.classList.add('lost');
      p.dot.style.opacity = String(Math.max(0, 1 - Math.max(0, k - 0.5) * 4));
      k = Math.min(k, 0.5);
    }
    if (k >= 1 || (p.lost && p.dot.style.opacity === '0')) {
      p.dot.remove();
      packets.splice(i, 1);
      continue;
    }
    const at = cable.getPointAtLength(length * (p.back ? 1 - k : k));
    p.dot.setAttribute('cx', at.x.toFixed(1));
    p.dot.setAttribute('cy', at.y.toFixed(1));
  }
}

/** Draws a path in, from its start to its end. */
async function drawIn(id: string, ms: number) {
  const path = $<SVGPathElement>(id);
  const length = path.getTotalLength();
  path.style.opacity = '1';
  path.style.strokeDasharray = `${length}`;
  await tween(ms, (k) => (path.style.strokeDashoffset = String(length * (1 - k ** 0.7))));
  path.style.strokeDasharray = '';
}

/* ---------- captions ---------- */

async function caption(text: string) {
  const cap = $<HTMLElement>('#cap');
  if (cap.classList.contains('on')) {
    cap.classList.remove('on');
    await sleep(220);
  }
  cap.textContent = text;
  cap.classList.add('on');
}

/* ---------- the beats ---------- */

async function title() {
  lookAt(ABOVE(), LONG);
  await sleep(2200);
  $('#title').classList.add('off');
  $('#world').classList.remove('alone');
  lookAt(LAN, 1600);
  await sleep(700);
  $('#lan').classList.add('on');
  await sleep(500);
}

async function plugIn() {
  await caption('A USB Ethernet adapter. Its cable leads to a network the agent runs.');
  await command(
    'plug network',
    async () => {
      lookAt(DONGLE, 1500);
      wow(500);
      const dongle = $<SVGGElement>('#dongle');
      dongle.style.opacity = '1';
      dongle.animate([{ transform: 'scale(0.6)' }, { transform: 'scale(1.06)' }, { transform: 'none' }], {
        duration: 400,
        easing: 'ease-out',
      });
      dongle.style.transformOrigin = '836px 640px';
      await drawIn('#usb', 200);
      await Promise.all([drawIn('#cableEdge', 600), drawIn('#cable', 600)]);
      $('#led').classList.add('on');
      // DHCP: discover and request out, offer and ack back
      await send(2, false);
      await send(2, true);
      log('dhcp', 'lease 198.18.0.100');
      $('#tray').classList.add('on');
      screen('#toast', 'Ethernet connected');
      screen('#t1', 'IPv4    198.18.0.100');
      screen('#t2', 'router  198.18.0.1');
    },
    1300,
    'net1',
  );
}

async function hosts() {
  await caption('Its DNS answers the names the agent gives it.');
  await command('network net1 host api', async () => log('dns', 'api', '→', '198.18.0.10'), 300);
  lookAt([700, 330], 2000);
  await terminal('ping api');
  await send(1, false);
  await send(1, true);
  screen('#t2', '64 bytes from 198.18.0.10', 'good');
  await sleep(1100);
}

async function http() {
  await caption('Fake hosts answer HTTP, over real TCP.');
  await command('network net1 http http://api/health --body ok', async () => {}, 300);
  await terminal('curl http://api/health');
  await send(3, false);
  await send(3, true);
  screen('#t2', 'ok', 'good');
  log('http', 'GET /health', '→', '200');
  await sleep(1300);
}

async function slow() {
  await caption('Make the link slow and lossy.');
  await command(
    'network net1 latency=300 loss=2',
    async () => {
      travel = 1500;
      log('link', 'latency 300 ms · loss 2%');
    },
    300,
  );
  await terminal('curl http://api/health');
  screen('#t2', '…');
  // a lost packet is sent again
  await send(2, false, { lose: 1, gap: 240 });
  await send(1, false);
  await send(2, true, { gap: 240 });
  screen('#t2', 'ok', 'good');
  await sleep(900);
}

async function drop() {
  await caption('Decide what each connection meets: allow, refuse or drop.');
  await command(
    'network net1 flow api:443 drop',
    async () => {
      travel = 650;
    },
    300,
  );
  await terminal('curl https://api');
  log('flow', 'tcp api:443', '→', 'drop');
  await send(3, false, { lose: 3, gap: 280 });
  screen('#t2', 'Connection timed out', 'bad');
  wow(500);
  await sleep(1200);
}

async function cable() {
  await caption('Pull the cable, and plug it back.');
  await command(
    'network net1 down',
    async () => {
      $('#cable').classList.add('down');
      $('#led').classList.remove('on');
      $('#tray').classList.remove('on');
      screen('#toast', 'Cable unplugged', 'bad');
      $('#toast').classList.add('bad');
      screen('#t1', '');
      screen('#t2', '');
      screen('#t3', '');
      log('link', 'down');
      wow(600);
    },
    900,
  );
  await command(
    'network net1 up',
    async () => {
      $('#cable').classList.remove('down');
      $('#led').classList.add('on');
      await send(2, false);
      await send(2, true);
      $('#toast').classList.remove('bad');
      $('#tray').classList.add('on');
      screen('#toast', 'Ethernet connected');
      screen('#t1', 'IPv4    198.18.0.100');
      log('link', 'up');
    },
    1200,
  );
}

async function features() {
  $('#cap').classList.remove('on');
  show('#now', false);
  $('#world').classList.add('gone');
  await sleep(500);
  $('#features').classList.add('on');
  await sleep(450);
  for (const chip of document.querySelectorAll('#features li')) {
    chip.classList.add('on');
    await sleep(170);
  }
  await sleep(2600);
}

async function end(hold: number) {
  $('#features').classList.add('off');
  await sleep(300);
  // the computer comes back up by itself, under the name and the install command
  for (const id of ['#lan', '#usb', '#dongle', '#cableEdge', '#cable']) {
    const e = $<HTMLElement>(id);
    e.style.opacity = '0';
    e.classList.remove('on');
  }
  screen('#t1', '');
  screen('#t2', '');
  const world = $('#world');
  world.classList.remove('gone');
  world.classList.add('alone');
  lookAt(ABOVE(), LONG);
  await sleep(700);
  show('#mark');
  await sleep(350);
  const now = $<HTMLElement>('#now');
  $('#nowLine').textContent = '';
  now.classList.remove('done');
  now.classList.add('low', 'on');
  await sleep(250);
  await type('npm install -g agent-hardware');
  show('#where');
  wow(500);
  await sleep(hold);
}

/** Plays the video from its first frame to its last. */
export async function play() {
  startFace();
  const tick = (now: number) => {
    tickFace(now);
    tickPackets(now);
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
  lookAt(ABOVE(), LONG);
  // the video starts with the scene as this left it: nothing fades to it, and the eyes are already on the name
  for (const animation of document.getAnimations()) if (animation instanceof CSSTransition) animation.finish();
  for (let i = 0; i < 30; i++) tickFace(performance.now());

  await title();
  await plugIn();
  await hosts();
  await http();
  await slow();
  await drop();
  await cable();
  await features();
  await end(2600);
}
