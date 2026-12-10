import { $, sleep } from '#demo/dom.ts';
import { dim, rotate } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

let turned = false;
let dark = false;

function reset() {
  turned = false;
  dark = false;
  rotate(false);
  dim(false);
  $('#sensorsTilt').classList.remove('turned');
  $('#lightLed').classList.add('lit');
}

const sensors: Device = {
  kind: 'sensors',
  id: 'sensors1',
  name: 'Sensors',
  blurb: 'An accelerometer and a light sensor: the OS turns and dims the screen.',
  os: { iio: ['iio:device0', 'iio:device1'], driver: 'hid-sensor-hub' },
  onUnplug: reset,
  commands: [
    {
      line: () => `sensor sensors1 accel ${turned ? 'landscape-left' : 'portrait'}`,
      run: async () => {
        turned = !turned;
        $('#sensorsTilt').classList.toggle('turned', turned);
        rotate(turned);
        await sleep(1000);
        return { pose: turned ? 'portrait' : 'landscape-left' };
      },
    },
    {
      line: () => `sensor sensors1 light ${dark ? 30000 : 5}`,
      run: async () => {
        dark = !dark;
        dim(dark);
        $('#lightLed').classList.toggle('lit', !dark);
        await sleep(800);
        return { light_lux: dark ? 5 : 30000 };
      },
    },
  ],
};

export default sensors;
