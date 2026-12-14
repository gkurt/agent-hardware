// The network video's script: `plug network`, the cable goes out to the network, and the network answers. Every wait
// is the page's clock, which clock.ts holds, so a render sees each frame once.

import { $, sleep, svg, tween } from '#demo/dom.ts';
import { command } from './line.ts';

/** How long a packet takes along the cable, in ms. */
const TRAVEL = 900;

interface Packet {
  dot: SVGCircleElement;
  born: number;
  /** Away from the computer, or back to it. */
  back: boolean;
}
const packets: Packet[] = [];

/** Moves every packet along the cable, once a frame. */
function tick(now: number) {
  const cable = $<SVGPathElement>('#cable');
  const length = cable.getTotalLength();
  for (let i = packets.length - 1; i >= 0; i--) {
    const p = packets[i]!;
    const k = (now - p.born) / TRAVEL;
    if (k >= 1) {
      p.dot.remove();
      packets.splice(i, 1);
      continue;
    }
    const at = cable.getPointAtLength(length * (p.back ? 1 - k : k));
    p.dot.setAttribute('cx', at.x.toFixed(1));
    p.dot.setAttribute('cy', at.y.toFixed(1));
  }
  requestAnimationFrame(tick);
}

function send(back: boolean) {
  const dot = svg('circle', { r: 12, class: back ? 'packet back' : 'packet' }, $('#packets'));
  packets.push({ dot, born: performance.now(), back });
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
  await sleep(900);
  await command(
    'plug network',
    async () => {
      await Promise.all([drawIn('#cableEdge', 600), drawIn('#cable', 600)]);
      $('#led1').classList.add('on');
    },
    0,
    'net1',
  );
  // traffic both ways from here on, a packet each way every so often
  let n = 0;
  setInterval(() => send(n++ % 2 === 1), 230);
  await sleep(700);
  $('#led2').classList.add('on');
  $('#lease').classList.add('on');
  await sleep(500);
  $('#led3').classList.add('on');
  for (const answer of document.querySelectorAll('.answers li')) {
    answer.classList.add('on');
    await sleep(260);
  }
  await sleep(5400);
}
