import { $, sleep, svg } from '#demo/dom.ts';
import { currentApp, show, sx, sy } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

const pen: Device = {
  kind: 'pen',
  id: 'pen1',
  name: 'Pen',
  blurb: 'A stylus with pressure, tilt and hover, as drawing apps read it.',
  os: { event_nodes: ['/dev/input/event11'], driver: 'hid-generic' },
  app: 'sketch',
  commands: [
    {
      line: 'swipe pen1 0.2,0.3 0.8,0.6 --pressure 0.7',
      run: async () => {
        const ink = $('#ink');
        if (currentApp() !== 'sketch') {
          show('sketch', 'sketch');
          ink.replaceChildren();
        }
        // each stroke a little lower, wrapping back up
        const offset = (ink.children.length * 18) % 72;
        const tip = $('#penTip');
        tip.style.opacity = '1';
        const stroke = svg('path', { class: 'ln', d: '', 'stroke-width': 3 }, ink);
        let d = '';
        for (let i = 0; i <= 40; i++) {
          const t = i / 40;
          const x = sx(0.2 + 0.6 * t);
          const y = sy(0.3 + 0.3 * t) + Math.sin(t * Math.PI * 3) * 16 + offset - 20;
          d += `${i > 0 ? 'L' : 'M'}${x.toFixed(1)} ${y.toFixed(1)}`;
          stroke.setAttribute('d', d);
          tip.setAttribute('transform', `translate(${x} ${y})`);
          await sleep(18);
        }
        await sleep(200);
        tip.style.opacity = '0';
        return {};
      },
    },
  ],
};

export default pen;
