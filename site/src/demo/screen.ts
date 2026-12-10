// The computer's screen: which app is open, notifications, the pointer, touch marks. Coordinates are the screen's own,
// 400 × 250 (see Screen.astro); touch and pen take 0..1 across the whole screen.

import { $, svg } from './dom.ts';
import type { AppName } from './types.ts';

export const W = 400;
export const H = 250;
export const sx = (x: number) => x * W;
export const sy = (y: number) => y * H;

let open: AppName | null = null;
let toastTimer = 0;
let pointer: [number, number] = [200, 130];

export const currentApp = () => open;

/** Opens `app` in the window, closing whichever was open. */
export function show(app: AppName, title: string) {
  $('#idle').style.opacity = '0';
  $('#win').style.opacity = '1';
  $('#winTitle').textContent = title;
  for (const g of document.querySelectorAll<SVGGElement>('#win .app')) g.style.display = g.dataset.app === app ? '' : 'none';
  open = app;
}

export function setTitle(title: string) {
  $('#winTitle').textContent = title;
}

export function close(app?: AppName) {
  if (app && app !== open) return;
  $('#win').style.opacity = '0';
  open = null;
}

/** Shows the idle hint when nothing is plugged in. */
export function idle(on: boolean) {
  $('#idle').style.opacity = on && !open ? '1' : '0';
}

export function toast(text: string, ms = 2200) {
  const t = $('#toast');
  $('#toastTxt').textContent = text;
  t.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => t.classList.remove('show'), ms);
}

export function pointerTo(x: number, y: number) {
  const c = $('#cursor');
  c.style.opacity = '1';
  c.setAttribute('transform', `translate(${x} ${y})`);
  pointer = [x, y];
}

export function hidePointer() {
  $('#cursor').style.opacity = '0';
}

export const pointerAt = () => pointer;
export const pointerShown = () => $('#cursor').style.opacity === '1';

/** An expanding ring, where a click or tap lands. */
export function ripple(x: number, y: number, r = 16) {
  const c = svg('circle', { cx: x, cy: y, r: 2, class: 'ripple' }, $('#fx'));
  c.animate(
    [
      { r: '2px', opacity: 1 },
      { r: `${r}px`, opacity: 0 },
    ],
    { duration: 600, easing: 'ease-out' },
  ).onfinish = () => c.remove();
}

/** A finger on the glass. */
export const finger = (x: number, y: number) => svg('circle', { cx: x, cy: y, r: 5, class: 'acc' }, $('#fx'));

/** Turns the screen's content, as the OS does when the accelerometer says the device was turned. */
export function rotate(on: boolean) {
  $('#screenInner').classList.toggle('rotated', on);
}

export function dim(on: boolean) {
  $('#dim').style.opacity = on ? '0.4' : '0';
}

/** Keeps the menu bar's clock on time. */
export function startClock() {
  const tick = () => ($('#clock').textContent = new Date().toTimeString().slice(0, 5));
  tick();
  setInterval(tick, 10_000);
}
