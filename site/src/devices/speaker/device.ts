import { $, sleep, tween } from '#demo/dom.ts';
import { show, toast } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

let recording = false;
let started = 0;

function stop() {
  recording = false;
  $('#spkRec').style.opacity = '0';
  $('#spkWaves').style.opacity = '0';
}

const speaker: Device = {
  kind: 'speaker',
  id: 'spk1',
  name: 'Speaker',
  blurb: 'An output device that records what apps play, and says whether it was silent.',
  os: { card: 'hw:2', driver: 'snd-usb-audio' },
  app: 'music',
  onPlug: () => toast('New output · spk1'),
  onUnplug: stop,
  commands: [
    {
      line: () => (recording ? 'record spk1 --stop' : 'record spk1'),
      run: async () => {
        if (recording) {
          stop();
          await sleep(300);
          const duration_ms = Math.round(performance.now() - started);
          return { recording: { duration_ms, sample_rate: 48000, channels: 2, peak_dbfs: -3.1, rms_dbfs: -18.6, silent: false } };
        }
        recording = true;
        started = performance.now();
        $('#spkRec').style.opacity = '1';
        $('#spkWaves').style.opacity = '1';
        show('music', 'music');
        const progress = $('#musicProg');
        void tween(2600, (k) => progress.setAttribute('x2', String(120 + 160 * k)));
        await sleep(400);
        return { recording: true };
      },
    },
  ],
};

export default speaker;
