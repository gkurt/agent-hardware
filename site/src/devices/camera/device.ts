import { $, sleep } from '#demo/dom.ts';
import { currentApp, show, toast } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

const format = { width: 640, height: 480, fps: 30 };
let feeding: 'bars' | 'color' | null = null;
let frame = 0;

/** Slides the test pattern along, as the camera's frames arrive. */
function roll() {
  cancelAnimationFrame(frame);
  const step = (t: number) => {
    $('#bars').setAttribute('transform', `translate(${((t / 25) % 370).toFixed(1)} 0)`);
    if (currentApp() === 'camera' && feeding === 'bars') frame = requestAnimationFrame(step);
  };
  frame = requestAnimationFrame(step);
}

const camera: Device = {
  kind: 'camera',
  id: 'cam1',
  name: 'Webcam',
  blurb: 'A UVC webcam playing an image, a clip or a test pattern.',
  os: { video_nodes: ['/dev/video0', '/dev/video1'], driver: 'uvcvideo' },
  app: 'camera',
  onPlug: () => toast('Camera found · 640×480'),
  onUnplug: () => {
    feeding = null;
    $('#camLed').classList.remove('lit');
  },
  commands: [
    {
      line: 'feed cam1 bars',
      run: async () => {
        show('camera', 'camera · cam1');
        feeding = 'bars';
        $('#solid').style.opacity = '0';
        $('#camLed').classList.add('lit');
        roll();
        await sleep(600);
        return { feeding: 'bars', format };
      },
    },
    {
      line: 'feed cam1 color:#00ff80',
      run: async () => {
        show('camera', 'camera · cam1');
        feeding = 'color';
        $('#solid').style.opacity = '1';
        $('#camLed').classList.add('lit');
        await sleep(500);
        return { feeding: 'color:#00ff80', format };
      },
    },
  ],
};

export default camera;
