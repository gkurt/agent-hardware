// The stage the scene is on: one clock for the cords and the face, and, where the scene is wider than the window,
// which part of it shows.

import { startArms, tickArms } from './arms.ts';
import { $ } from './dom.ts';
import { startFace, tickFace } from './face.ts';

const stage = () => $<HTMLDivElement>('#stage');

/** Brings an element of the scene into view, when the stage is scrolled sideways and it is not all showing. */
export function reveal(e: Element) {
  const box = stage();
  if (box.scrollWidth <= box.clientWidth) return;
  const frame = box.getBoundingClientRect();
  const rect = e.getBoundingClientRect();
  if (rect.left >= frame.left + 8 && rect.right <= frame.right - 8) return;
  const middle = rect.left + rect.width / 2 - frame.left + box.scrollLeft;
  box.scrollTo({ left: middle - box.clientWidth / 2, behavior: 'smooth' });
}

export function startStage() {
  startArms();
  startFace();

  // a narrow window opens on the computer, in the middle of the scene
  const box = stage();
  box.scrollLeft = (box.scrollWidth - box.clientWidth) / 2;

  // nothing moves while the scene is off screen
  let showing = true;
  new IntersectionObserver((entries) => (showing = entries.some((e) => e.isIntersecting))).observe(box);
  const frame = (now: number) => {
    if (showing) {
      tickArms(now);
      tickFace(now);
    }
    requestAnimationFrame(frame);
  };
  requestAnimationFrame(frame);
}
