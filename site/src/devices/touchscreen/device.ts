import { $, sleep, svg } from '#demo/dom.ts';
import { currentApp, finger, ripple, show, sx, sy } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

/** Scrolls whatever the open app shows up and back, as a swipe would. */
function nudge(px: number) {
  const target = currentApp() === 'photo' ? '#photo' : currentApp() === 'notes' ? '#notesMore' : null;
  if (!target) return;
  $(target).animate([{ transform: 'translateY(0)' }, { transform: `translateY(${px}px)` }, { transform: 'translateY(0)' }], {
    duration: 1100,
    easing: 'ease-in-out',
  });
}

const touchscreen: Device = {
  kind: 'touchscreen',
  id: 'touch1',
  name: 'Touchscreen',
  blurb: 'Ten-finger multitouch over the screen: taps, swipes and pinches.',
  os: { event_nodes: ['/dev/input/event9'], driver: 'hid-multitouch' },
  app: 'photo',
  commands: [
    {
      line: 'tap touch1 0.5,0.5',
      run: async () => {
        ripple(sx(0.5), sy(0.5), 22);
        await sleep(120);
        ripple(sx(0.5), sy(0.5), 12);
        await sleep(400);
        return {};
      },
    },
    {
      line: 'pinch touch1 0.5,0.5 --from 0.1 --to 0.4',
      run: async () => {
        show('photo', 'photo.jpg');
        const a = finger(sx(0.5) - 20, sy(0.5));
        const b = finger(sx(0.5) + 20, sy(0.5));
        const opts: KeyframeAnimationOptions = { duration: 800, easing: 'cubic-bezier(.3,0,.2,1)', fill: 'forwards' };
        a.animate([{ transform: 'translateX(0)' }, { transform: 'translateX(-60px)' }], opts);
        b.animate([{ transform: 'translateX(0)' }, { transform: 'translateX(60px)' }], opts);
        $('#photo').classList.add('zoomed');
        await sleep(900);
        a.remove();
        b.remove();
        await sleep(500);
        $('#photo').classList.remove('zoomed');
        return {};
      },
    },
    {
      line: 'swipe touch1 0.5,0.8 0.5,0.2',
      run: async () => {
        const dy = sy(0.2) - sy(0.8);
        const a = finger(sx(0.5), sy(0.8));
        a.animate([{ transform: 'translateY(0)' }, { transform: `translateY(${dy}px)` }], {
          duration: 450,
          easing: 'ease-in',
          fill: 'forwards',
        });
        const trail = svg(
          'path',
          { d: `M${sx(0.5)} ${sy(0.8)} V${sy(0.2)}`, class: 'ln acc-stroke', pathLength: 1, 'stroke-dasharray': 1 },
          $('#fx'),
        );
        trail.animate(
          [
            { strokeDashoffset: 1, opacity: 1 },
            { strokeDashoffset: 0, opacity: 0.8 },
            { strokeDashoffset: 0, opacity: 0 },
          ],
          {
            duration: 900,
          },
        );
        nudge(-60);
        await sleep(900);
        a.remove();
        trail.remove();
        return {};
      },
    },
  ],
};

export default touchscreen;
