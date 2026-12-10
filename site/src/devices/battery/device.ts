import { $, sleep } from '#demo/dom.ts';
import { toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

let low = false;

/** Shows the charge on the pack and in the menu bar. */
function level(percent: number, charging: boolean) {
  const bars = percent >= 100 ? 4 : percent > 50 ? 3 : percent > 20 ? 2 : percent > 0 ? 1 : 0;
  [...$('#batBars').children].forEach((b, i) => {
    b.classList.toggle('full', i < bars && percent >= 10);
    b.classList.toggle('low', i < bars && percent < 10);
  });
  $('#batBolt').style.opacity = charging ? '1' : '0';
  $('#trayBat').classList.remove('hidden');
  $('#trayBatTxt').textContent = `${percent}%`;
  const fill = $('#trayBatFill');
  fill.setAttribute('width', String(Math.max(1.5, (16 * percent) / 100)));
  fill.classList.toggle('acc', percent < 10);
}

const battery: Device = {
  kind: 'battery',
  id: 'bat1',
  name: 'Battery',
  blurb: 'A UPS-class battery the OS shows in its tray, charging or running low.',
  os: { power_supply: 'hid-0003:1D6B:0104.0007-battery', driver: 'usbhid' },
  onPlug: () => level(100, true),
  onUnplug: () => {
    low = false;
    for (const b of $('#batBars').children) b.classList.remove('full', 'low');
    $('#batBolt').style.opacity = '0';
    $('#trayBat').classList.add('hidden');
  },
  commands: [
    {
      line: () => (low ? 'battery bat1 --plugged' : 'battery bat1 4 --unplugged'),
      run: async () => {
        low = !low;
        byOs('bat1', 'charging', low, !low);
        level(4, !low);
        toast(low ? 'Battery low · 4% left' : 'Charging · 4%', low ? 2600 : 1400);
        await sleep(600);
        return low ? { percent: 4, plugged: false, charging: false, minutes: 6 } : { percent: 4, plugged: true, charging: true };
      },
    },
  ],
};

export default battery;
