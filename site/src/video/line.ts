// The command line every video's agent types on (#now), and what comes and goes over the scene. Every wait is the
// page's clock, which clock.ts holds.

import { $, sleep } from '#demo/dom.ts';

/** How long each character of a command takes to type, in ms. */
const KEY = 18;

/** Shows an element that fades in with `.on`, or hides it. */
export const show = (id: string, on = true) => $<HTMLElement>(id).classList.toggle('on', on);

/** Types a line on the command line, a character at a time. */
export async function type(line: string) {
  const now = $<HTMLElement>('#now');
  const text = $<HTMLElement>('#nowLine');
  now.classList.remove('done');
  now.classList.add('on');
  for (let i = 0; i <= line.length; i++) {
    text.textContent = line.slice(0, i);
    await sleep(KEY);
  }
}

/**
 * The agent types a command, the scene does what it says, and the reply comes back: `ok`, or what `reply` says, such as
 * the id of what it plugged in. Then a rest of `rest` ms.
 */
export async function command(line: string, run: () => Promise<unknown>, rest: number, reply = 'ok') {
  $('#now .reply').textContent = reply;
  await type(`agent-hardware ${line}`);
  await sleep(140);
  await run();
  $('#now').classList.add('done');
  await sleep(rest);
}
