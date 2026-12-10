import { $, sleep } from '#demo/dom.ts';
import { toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

let present = true;

function show(inserted: boolean) {
  present = inserted;
  $('#card').classList.toggle('out', !inserted);
  $('#cardLed').style.opacity = inserted ? '1' : '0.15';
  toast(inserted ? 'Smart card inserted' : 'Smart card removed', 1600);
}

const smartcard: Device = {
  kind: 'smartcard',
  id: 'card1',
  name: 'Smart card reader',
  blurb: 'A CCID reader with a card the agent inserts and removes.',
  os: { reader: 'agent-hardware CCID Reader 00 00', driver: 'pcscd (libccid)' },
  onPlug: () => show(true),
  commands: [
    {
      line: () => `card card1 ${present ? 'remove' : 'insert'}`,
      run: async () => {
        show(!present);
        byOs('card1', 'card_present', !present, present);
        await sleep(700);
        return { card_present: present };
      },
    },
  ],
};

export default smartcard;
