import { $, flash, sleep } from '#demo/dom.ts';
import { show, toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

/** The browser loads the page again: what it shows, and in the accent colour when it failed. */
async function load(head: string, line: string, note: string, failed: boolean) {
  show('web', 'api.net1.test');
  $('#webHead').textContent = '';
  $('#webLine').textContent = 'Loading…';
  $('#webNote').textContent = '';
  for (let i = 0; i < 3; i++) {
    flash($('#netAct'), 120);
    await sleep(180);
  }
  $('#webHead').textContent = head;
  $('#webHead').classList.toggle('acc', failed);
  $('#webLine').textContent = line;
  $('#webNote').textContent = note;
}

const network: Device = {
  kind: 'network',
  id: 'net1',
  name: 'Network adapter',
  blurb: 'A USB Ethernet adapter on a network the agent controls: its names, its flows and its faults.',
  os: { interface: 'enx024148ee0001', driver: 'cdc_ncm', addresses: ['198.18.0.2/24'] },
  app: 'web',
  onPlug: () => {
    $('#netLink').classList.add('lit');
    toast('Wired: connected', 1600);
  },
  onUnplug: () => $('#netLink').classList.remove('lit'),
  commands: [
    {
      line: 'network net1 host api',
      run: async () => {
        await load('200 OK', 'api.net1.test → 198.18.0.10', 'the agent’s DNS answered', false);
        byOs('net1', 'dns', null, 'A api.net1.test -> 198.18.0.10');
        return { host: 'api', names: ['api', 'api.net1.test'], addresses: ['198.18.0.10'] };
      },
    },
    {
      line: 'network net1 flow api:443 refuse',
      run: async () => {
        await load('Can’t connect', 'ERR_CONNECTION_REFUSED', 'the agent refused the flow', true);
        byOs('net1', 'flow', null, 'tcp 198.18.0.10:443 (api) refused');
        return { flow: 'api:443', action: 'refuse' };
      },
    },
  ],
};

export default network;
