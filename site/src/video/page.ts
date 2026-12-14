// What every video page does as it loads: it takes the page's clocks over, plays its script, and then either waits for
// scripts/video.ts to step it a frame at a time (`?render`) or plays in the browser.
//
// In a browser it is scaled to the window. `?at=12` starts 12 seconds in, `&hold` stays on that frame, and `?cut=` is
// passed to the script, for a page that has more than one cut.

import { advance, run, settle, takeOver, time } from './clock.ts';

/** One frame of the page's own clock, for running ahead to `?at`. */
const FRAME = 1000 / 60;

/** A video's script: what happens in it, from its first frame to its last. */
export type Play = (cut: string) => Promise<void>;

async function start(load: () => Promise<{ play: Play }>) {
  takeOver();
  // The script loads after the clocks are taken over, because some of the demo's code reads one as it loads.
  const { play } = await load();
  const asked = new URLSearchParams(location.search);
  /** How the script's run has gone: whether it has ended, and what it threw if it failed. */
  const played: { over: boolean; failed?: unknown } = { over: false };
  await document.fonts.ready;
  play(asked.get('cut') ?? '').then(
    () => (played.over = true),
    (e: unknown) => (played.failed = e),
  );
  // the clock takes hold of the animations the page began with, so that the first frame is the video at 0
  await advance(0);

  if (asked.has('render')) {
    // scripts/video.ts moves the clock a frame at a time, and takes a picture after each. `step` answers whether the
    // video is over.
    const step = async (ms: number) => {
      await advance(ms);
      if (played.failed !== undefined) throw played.failed;
      await settle();
      return played.over;
    };
    Object.assign(window, { video: { step } });
    await settle();
    return;
  }

  // In a browser: fit the window, run ahead to where `?at` says, then play.
  const frame = document.querySelector<HTMLElement>('#video');
  const fit = () => frame?.style.setProperty('zoom', String(Math.min(innerWidth / 1920, innerHeight / 1080)));
  fit();
  addEventListener('resize', fit);
  const at = Number(asked.get('at') ?? 0) * 1000;
  while (time() < at && !played.over) await advance(FRAME);
  if (played.failed !== undefined) throw played.failed;
  if (asked.has('hold')) await settle();
  else run();
}

/** Starts the page. scripts/video.ts waits for `ready` before its first step. */
export function startVideo(load: () => Promise<{ play: Play }>) {
  Object.assign(window, { ready: start(load) });
}
