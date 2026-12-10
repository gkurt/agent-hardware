import { $, sleep, svg } from '#demo/dom.ts';
import { show, toast } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

const MAX = 8;
const NAMES = ['C', 'C#', 'D', 'D#', 'E', 'F', 'F#', 'G', 'G#', 'A', 'A#', 'B'];
const name = (n: number) => `${NAMES[n % 12]}${Math.floor(n / 12) - 1}`;

function line(text: string, tone?: 'mute' | 'acc') {
  const g = $('#synthLines');
  if (g.children.length >= MAX) g.firstElementChild?.remove();
  [...g.children].forEach((t, i) => t.setAttribute('y', String(96 + i * 17)));
  const cls = tone === 'mute' ? 'txt m' : tone === 'acc' ? 'txt acc' : 'txt';
  svg('text', { class: cls, x: 118, y: 96 + g.children.length * 17 }, g).textContent = text;
}

function key(note: number, down: boolean) {
  document.getElementById(`mk${note}`)?.classList.toggle('lit', down);
}

/** One step of a score: its notes light and the synth logs them, then they let go. */
async function step(notes: number[], ms: number) {
  for (const n of notes) {
    key(n, true);
    line(`note-on ${name(n)} 100 channel=1`);
  }
  await sleep(ms);
  for (const n of notes) key(n, false);
}

const midi: Device = {
  kind: 'midi',
  id: 'midi1',
  name: 'MIDI keyboard',
  blurb: 'A USB MIDI interface that DAWs, synths and Web MIDI list as a port, both ways.',
  os: { alsa_rawmidi: 'hw:CARD=MIDI,DEV=0', rawmidi_nodes: ['/dev/snd/midiC3D0'], driver: 'snd-usb-audio' },
  app: 'synth',
  onPlug: () => toast('New MIDI port · agent-hardware MIDI', 1600),
  commands: [
    {
      line: 'play midi1 "C4 E4 G4 C5+E4+G4:600"',
      run: async () => {
        show('synth', 'synth');
        for (const n of [60, 64, 67]) await step([n], 250);
        await step([72, 64, 67], 600);
        return { steps: 4, notes: 6, ms: 1351, port: 1 };
      },
    },
    {
      line: 'expect midi1 "note-on A4"',
      run: async () => {
        show('synth', 'synth');
        // The synth answers on its MIDI output: a note back to the device, which the agent waits for.
        line('→ midi1: note-on A4 90 channel=1', 'acc');
        key(69, true);
        byOs('midi1', 'last', null, 'note-on A4 90 channel=1');
        await sleep(400);
        key(69, false);
        return {
          matched: { type: 'note-on', text: 'note-on A4 90 channel=1', note: 69, name: 'A4', velocity: 90, channel: 1, port: 1 },
          before: [],
          remaining: 0,
        };
      },
    },
  ],
};

export default midi;
