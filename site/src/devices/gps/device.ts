import { $, sleep, tween } from '#demo/dom.ts';
import { show, toast } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

const gps: Device = {
  kind: 'gps',
  id: 'gps1',
  name: 'GPS receiver',
  blurb: 'An NMEA receiver that drives a route at a set speed, or loses its fix.',
  os: { tty_nodes: ['/dev/ttyACM1'], driver: 'cdc_acm' },
  app: 'map',
  onPlug: () => toast('Location: GPS receiver', 1600),
  onUnplug: () => {
    $('#gpsLed').classList.remove('lit');
    $('#gpsDot').style.opacity = '1';
  },
  commands: [
    {
      line: 'position gps1 48.8584,2.2945 48.8606,2.3376 --speed 12',
      run: async () => {
        show('map', 'maps');
        $('#gpsLed').classList.add('lit');
        const route = $<SVGPathElement>('#route');
        const dot = $('#gpsDot');
        dot.style.opacity = '1';
        const length = route.getTotalLength();
        await tween(2200, (k) => {
          const p = route.getPointAtLength(k * length);
          dot.setAttribute('cx', String(p.x));
          dot.setAttribute('cy', String(p.y));
          $('#gpsTxt').textContent = `${(48.8584 + 0.0022 * k).toFixed(4)}, ${(2.2945 + 0.0431 * k).toFixed(4)} · 12 m/s`;
        });
        return {
          route: [
            [48.8584, 2.2945],
            [48.8606, 2.3376],
          ],
          speed_mps: 12,
        };
      },
    },
    {
      line: 'position gps1 --lost',
      run: async () => {
        show('map', 'maps');
        $('#gpsLed').classList.remove('lit');
        $('#gpsTxt').textContent = 'Searching for GPS…';
        $('#gpsDot').style.opacity = '0.2';
        await sleep(500);
        return { fix: false };
      },
    },
  ],
};

export default gps;
