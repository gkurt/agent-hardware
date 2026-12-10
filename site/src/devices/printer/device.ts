import { $, sleep, tween } from '#demo/dom.ts';
import { toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

let paper = true;
let jobs: { id: number; name: string; format: string; pages: number; state: string }[] = [];

/** The light: steady while ready, blinking in the accent colour while out of paper. */
function light() {
  const led = $('#prnLed');
  led.classList.toggle('ink', paper);
  led.classList.toggle('acc', !paper);
  led.classList.toggle('blink', !paper);
}

/** Slides the sheet out of the slot, or back behind the body. */
async function sheet(out: boolean) {
  const move = (k: number) => {
    $('#prnSheet').style.transform = `translateY(${(out ? k : 1 - k) * 14}px)`;
  };
  await tween(out ? 700 : 1, move);
}

const printer: Device = {
  kind: 'printer',
  id: 'prn1',
  name: 'Printer',
  blurb: 'An IPP Everywhere printer over USB: apps print to it, and the agent reads back what they printed.',
  os: { lp_nodes: ['/dev/usb/lp0'], driver: 'usblp' },
  onPlug: () => {
    light();
    toast('Printer added');
  },
  onUnplug: () => {
    paper = true;
    jobs = [];
    void sheet(false);
    light();
  },
  commands: [
    {
      // An app prints: the job lands as `jobs` lists it, and saves it with its pages as PNG.
      line: 'jobs prn1 --out ./printed',
      run: async () => {
        await sheet(false);
        toast('Notes: printing notes.txt');
        await sleep(500);
        const id = jobs.length + 1;
        jobs.push({ id, name: 'notes.txt', format: 'image/urf', pages: 1, state: paper ? 'completed' : 'processing-stopped' });
        byOs('prn1', 'jobs', id - 1, id);
        if (paper) await sheet(true);
        return {
          jobs: jobs.map((j) => ({ ...j, files: [`job-${j.id}.urf`, `job-${j.id}-page-1.png`] })),
          saved_to: './printed',
        };
      },
    },
    {
      line: () => (paper ? 'printer prn1 out-of-paper' : 'printer prn1 ready'),
      run: async () => {
        paper = !paper;
        light();
        // A job the printer held while out of paper prints once paper is back.
        if (paper) {
          for (const j of jobs) if (j.state === 'processing-stopped') j.state = 'completed';
          await sheet(true);
        }
        toast(paper ? 'Printer ready' : 'Printer: out of paper', 1600);
        await sleep(500);
        return {
          observed: {
            state: paper ? 'idle' : 'stopped',
            reasons: paper ? ['none'] : ['media-empty-error', 'media-needed-error'],
            jobs: jobs.length,
          },
        };
      },
    },
  ],
};

export default printer;
