import { $, sleep } from '#demo/dom.ts';
import { currentApp, show, toast } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

const format = { sample_rate: 48000, channels: 1 };
let amplitude = 0;
let frame = 0;

/** Draws the waveform each frame while the voice memo is open. */
function listen() {
  cancelAnimationFrame(frame);
  const wave = $('#wave');
  const step = (t: number) => {
    let d = '';
    for (let x = 0; x <= 340; x += 2) {
      const y = 150 - amplitude * Math.sin(x / 7 + t / 90) * Math.sin((x / 340) * Math.PI);
      d += `${x > 0 ? 'L' : 'M'}${30 + x} ${y.toFixed(1)}`;
    }
    wave.setAttribute('d', d);
    if (currentApp() === 'voice') frame = requestAnimationFrame(step);
  };
  frame = requestAnimationFrame(step);
}

const microphone: Device = {
  kind: 'microphone',
  id: 'mic1',
  name: 'Microphone',
  blurb: 'A USB microphone that apps hear playing a file, a tone or silence.',
  os: { card: 'hw:3', driver: 'snd-usb-audio' },
  app: 'voice',
  onPlug: () => toast('New input · mic1'),
  commands: [
    {
      line: 'feed mic1 tone:440',
      run: async () => {
        show('voice', 'voice memo');
        amplitude = 36;
        listen();
        $('#voiceTxt').textContent = 'input: mic1 · 440 Hz';
        const ring = $('#micRing');
        ring.style.opacity = '1';
        ring.animate(
          [
            { r: '14px', opacity: 1 },
            { r: '26px', opacity: 0 },
          ],
          { duration: 900, iterations: 3 },
        ).onfinish = () => (ring.style.opacity = '0');
        await sleep(900);
        return { feeding: 'tone:440', ...format };
      },
    },
    {
      line: 'feed mic1 silence',
      run: async () => {
        show('voice', 'voice memo');
        amplitude = 0.5;
        listen();
        $('#voiceTxt').textContent = 'input: mic1 · silence';
        await sleep(400);
        return { feeding: 'silence', ...format };
      },
    },
  ],
};

export default microphone;
