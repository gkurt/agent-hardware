import { $, sleep } from '#demo/dom.ts';
import { show } from '#demo/screen.ts';
import { byOs } from '#demo/timeline.ts';
import type { Device } from '#demo/types.ts';

function ask() {
  show('browser', 'example.com');
  const msg = $('#browserMsg');
  msg.textContent = 'Sign in with a passkey';
  msg.classList.remove('acc');
}

/** The site asks, the key blinks, and the agent's `approve` answers in its place. */
async function approve(deny: boolean) {
  ask();
  const msg = $('#browserMsg');
  const led = $('#keyLed');
  msg.textContent = 'Touch your security key';
  led.classList.add('lit', 'blink');
  byOs('key1', 'waiting_for_touch', false, true);
  await sleep(1100);
  led.classList.remove('lit', 'blink');
  byOs('key1', 'waiting_for_touch', true, false);
  msg.textContent = deny ? '✕ The request was not allowed' : '✓ Signed in';
  msg.classList.toggle('acc', deny);
  await sleep(300);
  return { approved: !deny, request: 'get_assertion' };
}

const securityKey: Device = {
  kind: 'security-key',
  id: 'key1',
  name: 'Security key',
  blurb: 'A FIDO2 key for passkeys; the agent approves or denies each touch.',
  plug: 'plug security-key --presence manual',
  os: { hidraw_nodes: ['/dev/hidraw3'] },
  app: 'browser',
  onPlug: ask,
  commands: [
    { line: 'approve key1', run: () => approve(false) },
    { line: 'approve key1 --deny', run: () => approve(true) },
  ],
};

export default securityKey;
