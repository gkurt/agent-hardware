import { $, sleep } from '#demo/dom.ts';
import { close, show, toast } from '#demo/screen.ts';
import type { Device } from '#demo/types.ts';

let inCall = false;
let muted = false;
let ringing = 0;
let started = 0;
let timer = 0;

function draw() {
  $('#hsLed').classList.toggle('lit', inCall);
  $('#hsMute').style.opacity = muted ? '1' : '0';
  $('#callMute').classList.toggle('lit-stroke', muted);
}

function status(text: string) {
  $('#callStatus').textContent = text;
}

/** The live call's status line: its length, and whether it is muted. */
function tick() {
  const s = Math.floor((performance.now() - started) / 1000);
  status(`${muted ? 'muted · ' : ''}in call ${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`);
}

/** The call app rings until the headset goes off hook. */
function ring() {
  clearInterval(ringing);
  status('incoming call…');
  let on = false;
  ringing = window.setInterval(() => {
    on = !on;
    $('#hsLed').classList.toggle('lit', on);
  }, 500);
}

function hangUp() {
  clearInterval(ringing);
  clearInterval(timer);
  ringing = 0;
  inCall = false;
  muted = false;
  draw();
}

const headset: Device = {
  kind: 'headset',
  id: 'hs1',
  name: 'Headset',
  blurb: 'A USB headset: a speaker, a microphone and call buttons in one device, as call apps expect.',
  os: { card: 'hw:4', driver: 'snd-usb-audio, usbhid', form_factor: 'headset' },
  app: 'call',
  onPlug: () => {
    toast('New headset · hs1');
    show('call', 'call');
    ring();
  },
  onUnplug: () => {
    hangUp();
    close('call');
  },
  commands: [
    {
      line: () => (inCall ? 'release hs1 hook' : 'hold hs1 hook'),
      run: async () => {
        show('call', 'call');
        if (inCall) {
          hangUp();
          status('call ended');
          await sleep(300);
          return {};
        }
        clearInterval(ringing);
        ringing = 0;
        inCall = true;
        started = performance.now();
        draw();
        tick();
        timer = window.setInterval(tick, 1000);
        await sleep(300);
        return {};
      },
    },
    {
      line: 'press hs1 mute',
      run: async () => {
        show('call', 'call');
        // A softphone toggles its mute on the button, and lights the headset's mute LED to match.
        if (inCall) {
          muted = !muted;
          tick();
        }
        draw();
        await sleep(300);
        return {};
      },
    },
  ],
};

export default headset;
