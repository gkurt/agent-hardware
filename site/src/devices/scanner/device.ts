import { $, sleep, tween } from '#demo/dom.ts';
import { toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

let jammed = false;
let loaded = 0;
let scans: { id: number; source: string; format: string; color_mode: string; resolution: number[]; pages: number; state: string }[] = [];

/** The light: steady while ready, blinking in the accent colour while the feeder is jammed. */
function light() {
  const led = $('#scnLed');
  led.classList.toggle('ink', !jammed);
  led.classList.toggle('acc', jammed);
  led.classList.toggle('blink', jammed);
}

/** Sweeps the scan light along the glass, once a page. */
async function sweep(pages: number) {
  const bar = $('#scnBar');
  bar.style.opacity = '1';
  for (let page = 0; page < pages; page++) {
    await tween(650, (k) => {
      bar.style.transform = `translateX(${k * 76}px)`;
    });
  }
  bar.style.opacity = '0';
  bar.style.transform = 'translateX(0)';
}

const scanner: Device = {
  kind: 'scanner',
  id: 'scan1',
  name: 'Scanner',
  blurb: 'An eSCL scanner over USB: the agent loads the pages, apps scan them, and the agent reads back what they got.',
  os: { driver: 'ipp-usb + sane-airscan (Windows: WIA)', escl: '/eSCL/ScannerCapabilities' },
  onPlug: () => {
    light();
    toast('Scanner added');
  },
  onUnplug: () => {
    jammed = false;
    loaded = 0;
    scans = [];
    light();
  },
  commands: [
    {
      // The agent stacks two pages in the feeder.
      line: 'load scan1 ./invoice.pdf --adf',
      run: async () => {
        loaded = 2;
        toast('Scanner: 2 pages in the feeder', 1600);
        await sleep(500);
        return { observed: { adf: 'loaded', feeder: { pages: loaded, next: { source: './invoice.pdf#1', inches: [8.5, 11] } } } };
      },
    },
    {
      // An app scans the feeder: each page goes out as the app asked for it. A jammed or empty feeder refuses the
      // scan (eSCL's 409), so nothing is added.
      line: 'scans scan1 --out ./scanned',
      run: async () => {
        toast('Scan: scanning from the feeder');
        if (jammed || loaded === 0) {
          await sleep(500);
          toast(jammed ? 'Scan: the feeder is jammed' : 'Scan: the feeder is empty', 1600);
        } else {
          await sweep(loaded);
          const id = scans.length + 1;
          scans.push({
            id,
            source: 'feeder',
            format: 'application/pdf',
            color_mode: 'RGB24',
            resolution: [300, 300],
            pages: loaded,
            state: 'completed',
          });
          byOs('scan1', 'scans', id - 1, id);
          toast(`Scan: ${loaded} pages saved`, 1600);
          loaded = 0;
        }
        return {
          scans: scans.map((s) => ({ ...s, files: Array.from({ length: s.pages }, (_, n) => `scan-${s.id}-page-${n + 1}.pdf`) })),
          saved_to: './scanned',
        };
      },
    },
    {
      line: () => (jammed ? 'scanner scan1 ready' : 'scanner scan1 jam'),
      run: async () => {
        jammed = !jammed;
        light();
        toast(jammed ? 'Scanner: paper jam' : 'Scanner ready', 1600);
        await sleep(500);
        return {
          observed: { adf: jammed ? 'jammed' : loaded > 0 ? 'loaded' : 'empty', message: jammed ? 'Document feeder jammed' : 'Ready' },
        };
      },
    },
  ],
};

export default scanner;
