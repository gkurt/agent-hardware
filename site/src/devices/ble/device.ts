import { $, calm, sleep } from '#demo/dom.ts';
import { show } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';
import { listed } from '#devices/bluetooth/device.ts';

const NAME = 'agent-hardware Heart Rate';

/** The monitor sends a value: its waves light, and the app's heart beats with the new rate. */
async function notify(bpm: number) {
  show('heart', 'Workout');
  $('#heartState').textContent = `${NAME} · connected`;
  for (const wave of document.querySelectorAll('#bleWaves path')) wave.classList.add('lit-stroke');
  await sleep(250);
  for (const wave of document.querySelectorAll('#bleWaves path')) wave.classList.remove('lit-stroke');
  $('#heartBpm').textContent = `${bpm} bpm`;
  if (!calm()) {
    $('#heartIcon').animate([{ transform: 'scale(1)' }, { transform: 'scale(1.18)' }, { transform: 'scale(1)' }], {
      duration: 60_000 / bpm,
      iterations: 3,
      transformOrigin: '200px 135px',
    } as KeyframeAnimationOptions);
  }
  await sleep(200);
  // the Heart Rate Measurement's first byte is its flags (0: an 8-bit rate), and the second the rate (GATT 0x2A37)
  return { uuid: '2a37', value: `00${bpm.toString(16).padStart(2, '0')}`, sent: true };
}

const ble: Device = {
  kind: 'ble',
  id: 'ble1',
  name: 'BLE peripheral',
  blurb: 'A Bluetooth LE heart-rate monitor in range of the adapter; apps find it, connect and subscribe.',
  plug: 'plug ble --gatt heart-rate',
  via: 'bluetooth',
  needs: 'bluetooth',
  os: { address: 'C0:41:48:00:00:01', adapter: 'bt1' },
  app: 'heart',
  onPlug: async () => {
    listed(NAME, 'Not connected');
    show('heart', 'Workout');
    $('#heartState').textContent = `${NAME} · connecting…`;
    $('#heartBpm').textContent = '-- bpm';
    await sleep(500);
    $('#heartState').textContent = `${NAME} · connected`;
    listed(NAME, 'Connected');
    byOs('ble1', 'connected', false, true);
  },
  onUnplug: () => listed(NAME, null),
  commands: [
    { line: 'ble ble1 notify 2a37 0048', run: () => notify(72) },
    { line: 'ble ble1 notify 2a37 0096', run: () => notify(150) },
  ],
};

export default ble;
