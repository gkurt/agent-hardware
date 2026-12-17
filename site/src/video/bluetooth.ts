// The Bluetooth video's script: `plug bluetooth`, the cord goes out to the adapter, its radio comes on, and each device
// plugs in within its range and talks to it over the air. Every wait is the page's clock, which clock.ts holds, so a
// render sees each frame once.

import { $, sleep, svg, tween } from '#demo/dom.ts';
import { command } from './line.ts';

/** How long a packet takes between the adapter and a device, in ms. */
const TRAVEL = 700;
/** How long one of the adapter's waves lasts, how far it gets, and half of the angle it spans. */
const WAVE = { life: 1900, reach: 640, half: (38 * Math.PI) / 180 };

interface Packet {
  dot: SVGCircleElement;
  link: SVGLineElement;
  born: number;
  /** Towards the adapter, or away from it. */
  back: boolean;
}
const packets: Packet[] = [];
const waves: { arc: SVGPathElement; born: number }[] = [];
/** The links of the devices that are plugged in. */
const linked: SVGLineElement[] = [];

/** Moves every packet along its link and every wave out from the radio, once a frame. */
function tick(now: number) {
  for (let i = packets.length - 1; i >= 0; i--) {
    const p = packets[i]!;
    const k = (now - p.born) / TRAVEL;
    if (k >= 1) {
      p.dot.remove();
      packets.splice(i, 1);
      continue;
    }
    const { x1, y1, x2, y2 } = p.link;
    const along = p.back ? 1 - k : k;
    p.dot.setAttribute('cx', (x1.baseVal.value + (x2.baseVal.value - x1.baseVal.value) * along).toFixed(1));
    p.dot.setAttribute('cy', (y1.baseVal.value + (y2.baseVal.value - y1.baseVal.value) * along).toFixed(1));
  }
  // every link starts at the adapter's radio, and so does every wave
  const radio = $<SVGLineElement>('.link');
  const x = radio.x1.baseVal.value;
  const y = radio.y1.baseVal.value;
  for (let i = waves.length - 1; i >= 0; i--) {
    const w = waves[i]!;
    const k = (now - w.born) / WAVE.life;
    if (k >= 1) {
      w.arc.remove();
      waves.splice(i, 1);
      continue;
    }
    // an arc that faces away from the cord, and fades as it grows
    const r = 30 + WAVE.reach * k;
    const dx = (r * Math.cos(WAVE.half)).toFixed(1);
    const dy = r * Math.sin(WAVE.half);
    w.arc.setAttribute('d', `M${x} ${y} m${dx} ${(-dy).toFixed(1)} a${r.toFixed(1)} ${r.toFixed(1)} 0 0 1 0 ${(2 * dy).toFixed(1)}`);
    w.arc.style.opacity = (0.55 * (1 - k) ** 1.4).toFixed(3);
  }
  requestAnimationFrame(tick);
}

const wave = () => waves.push({ arc: svg('path', { class: 'wave' }, $('#waves')), born: performance.now() });

function send(link: SVGLineElement, back: boolean) {
  const dot = svg('circle', { r: 11, class: back ? 'packet back' : 'packet' }, $('#packets'));
  packets.push({ dot, link, born: performance.now(), back });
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

/** Plays the video from its first frame to its last. */
export async function play() {
  requestAnimationFrame(tick);
  await sleep(700);
  await command(
    'plug bluetooth',
    async () => {
      $('#adapter').classList.add('on');
      await Promise.all([drawIn('#cableEdge', 600), drawIn('#cable', 600)]);
      $('#led').classList.add('on');
    },
    250,
    'bt1',
  );
  // the radio is on from here: a wave every so often, and a packet to or from each device in turn
  wave();
  setInterval(wave, 760);
  let n = 0;
  setInterval(() => {
    const link = linked[n % Math.max(1, linked.length)];
    if (link) send(link, Math.floor(n / linked.length) % 2 === 1);
    n++;
  }, 170);

  for (const device of document.querySelectorAll<HTMLElement>('.dev')) {
    const id = device.dataset['id'] ?? '';
    await command(
      device.dataset['line'] ?? '',
      async () => {
        device.classList.add('on');
        await sleep(300);
        const link = $<SVGLineElement>(`.link[data-id="${id}"]`);
        link.classList.add('on');
        linked.push(link);
      },
      250,
      id,
    );
  }
  // the last scene stays a while, so that a player that loops does not start again at once
  await sleep(5600);
}
