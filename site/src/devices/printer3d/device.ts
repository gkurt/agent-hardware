import { $, sleep, tween } from '#demo/dom.ts';
import { toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

/** How high the vase is, in the graphic's units. */
const HEIGHT = 42;

let filament = true;
let prints: { id: number; name: string; state: string; layers: number; size_mm: number[] }[] = [];

/** The light: green while ready, blinking in the accent colour while out of filament. */
function light() {
  const led = $('#p3dLed');
  led.classList.toggle('ok', filament);
  led.classList.toggle('acc', !filament);
  led.classList.toggle('blink', !filament);
}

/** The print at `done` of its height, 0 to 1: the vase up to the nozzle, and the nozzle over its layer. */
function grown(done: number) {
  const up = done * HEIGHT;
  const vase = $('#p3dGrown');
  vase.setAttribute('y', String(82 - up));
  vase.setAttribute('height', String(up));
  $('#p3dGantry').style.transform = `translateY(${-up}px)`;
  // back and forth, once each tenth of the way
  $('#p3dHead').style.transform = `translateX(${Math.sin(done * Math.PI * 10) * 12}px)`;
}

const printer3d: Device = {
  kind: 'printer3d',
  id: 'p3d1',
  name: '3D printer',
  blurb: 'A filament printer that speaks Marlin over USB, or takes uploads as a print server: the agent sees what it printed.',
  os: { tty_nodes: ['/dev/ttyACM2'], driver: 'cdc_acm' },
  onPlug: () => {
    light();
    toast('3D printer connected');
  },
  onUnplug: () => {
    filament = true;
    prints = [];
    grown(0);
    light();
  },
  commands: [
    {
      // A slicer prints: `jobs` lists the print as it ended, and saves its G-code and a picture of it.
      line: 'jobs p3d1 --out ./printed',
      run: async () => {
        toast('Slicer: printing');
        const id = prints.length + 1;
        byOs('p3d1', 'prints', id - 1, id);
        await tween(filament ? 2400 : 900, (k) => grown(filament ? k : k * 0.3));
        prints.push({
          id,
          name: 'vase.gcode',
          state: filament ? 'completed' : 'paused',
          layers: filament ? 210 : 63,
          size_mm: [38, 38, filament ? 42 : 12.6],
        });
        toast(filament ? 'Slicer: print finished' : 'Slicer: paused', 1600);
        return {
          jobs: prints.map((p) => ({ ...p, files: [`print-${p.id}.gcode`, `print-${p.id}.png`] })),
          saved_to: './printed',
        };
      },
    },
    {
      line: () => (filament ? 'printer3d p3d1 out-of-filament' : 'printer3d p3d1 ready'),
      run: async () => {
        filament = !filament;
        light();
        // A print that waited for filament goes on once there is some.
        const waiting = filament ? prints.find((p) => p.state === 'paused') : undefined;
        if (waiting) {
          await tween(1600, (k) => grown(0.3 + 0.7 * k));
          Object.assign(waiting, { state: 'completed', layers: 210, size_mm: [38, 38, 42] });
        }
        toast(filament ? '3D printer ready' : '3D printer: empty', 1600);
        await sleep(500);
        return { state: { out_of_filament: !filament }, observed: { state: 'idle', prints: prints.length } };
      },
    },
  ],
};

export default printer3d;
