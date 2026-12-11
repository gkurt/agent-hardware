// The video's clock: the page's own clocks, taken over so that the video can be rendered a frame at a time.
//
// The scene moves by several clocks. The demo's code uses timers, animation frames and `performance.now()`. Its
// styles use CSS transitions and animations, and some commands call `element.animate()`. A render has to hold all of
// them still while a frame is saved, and a browser has no one switch for that: headless Chrome's virtual time holds
// the timers, but lets animation frames and CSS animations run on. So this replaces the timers, the animation frames,
// `performance.now()` and `Date` with ones that read `now` below, and it moves every animation of the document by
// hand. Nothing moves until `advance` says how far.
//
// `Math.random()` is replaced too, so that the computer blinks and looks around the same way in every render.

/** The time of day the video starts at: the clock in the computer's menu bar reads 09:41. */
const EPOCH = new Date(2026, 0, 1, 9, 41).getTime();

interface Timer {
  at: number;
  /** How often it runs again, for an interval. */
  every: number | null;
  run: () => void;
}

/** Milliseconds since the video began. */
let now = 0;
let lastId = 0;
const timers = new Map<number, Timer>();
let frames = new Map<number, FrameRequestCallback>();
/** When each animation began, by this clock. */
const born = new WeakMap<Animation, number>();

/** The browser's own animation frames: `settle` waits for one. */
const realFrame = window.requestAnimationFrame.bind(window);
const realNow = performance.now.bind(performance);

export const time = () => now;

/**
 * Waits for a task of its own, so that everything waiting on a promise has run. A step of the video's script goes on
 * from a timer through promises, and may set a timer that is due in the same frame.
 */
const channel = new MessageChannel();
let turned: (() => void) | undefined;
channel.port1.addEventListener('message', () => turned?.());
channel.port1.start();
const turn = () =>
  new Promise<void>((resolve) => {
    turned = resolve;
    channel.port2.postMessage(null);
  });

function timer(every: boolean) {
  return (handler: TimerHandler, ms?: number, ...args: unknown[]) => {
    if (typeof handler !== 'function') throw new TypeError('the video clock runs functions, not strings of code');
    const wait = Math.max(0, ms ?? 0);
    const id = ++lastId;
    // an interval of no length would never let the clock past it
    timers.set(id, { at: now + wait, every: every ? Math.max(1, wait) : null, run: () => void handler(...args) });
    return id;
  };
}

/** A small seeded generator (mulberry32), in place of `Math.random()`. */
function seeded(seed: number) {
  let a = seed;
  return () => {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** Takes the page's clocks over. Call it before anything reads them: at the top of the page's script. */
export function takeOver() {
  const clear = (id?: number) => void timers.delete(id ?? 0);
  Object.assign(window, {
    setTimeout: timer(false),
    setInterval: timer(true),
    clearTimeout: clear,
    clearInterval: clear,
    requestAnimationFrame: (run: FrameRequestCallback) => {
      const id = ++lastId;
      frames.set(id, run);
      return id;
    },
    cancelAnimationFrame: (id: number) => void frames.delete(id),
  });
  performance.now = () => now;
  Math.random = seeded(20);

  const RealDate = Date;
  /** `Date`, with the video's time as the present. */
  class VideoDate extends RealDate {
    constructor(...args: unknown[]) {
      // @ts-expect-error -- Date's constructor takes several shapes of arguments, and this passes them all on
      super(...(args.length === 0 ? [EPOCH + now] : args));
    }
    static override now() {
      return EPOCH + now;
    }
  }
  Object.assign(window, { Date: VideoDate });
}

/** Holds each of the document's animations at where this clock says it is, and ends the ones that are over. */
function seek() {
  for (const animation of document.getAnimations()) {
    let since = born.get(animation);
    if (since === undefined) {
      since = now;
      born.set(animation, since);
      animation.pause();
    }
    const at = now - since;
    const end = animation.effect?.getComputedTiming().endTime;
    // one that never ends reports Infinity, and `finish` throws on it
    if (typeof end === 'number' && Number.isFinite(end) && at >= end) animation.finish();
    else animation.currentTime = at;
  }
}

/** Moves the clock on by `ms`: runs the timers that come due, in order, then one animation frame, then the animations. */
export async function advance(ms: number) {
  const to = now + ms;
  for (;;) {
    let next: [number, Timer] | undefined;
    for (const entry of timers) if (entry[1].at <= to && (!next || entry[1].at < next[1].at)) next = entry;
    if (!next) break;
    const [id, due] = next;
    now = Math.max(now, due.at);
    if (due.every === null) timers.delete(id);
    else due.at += due.every;
    due.run();
    await turn();
    // an animation the timer began is as old as the timer, not as old as the frame
    seek();
  }
  now = to;
  const due = frames;
  frames = new Map();
  for (const run of due.values()) run(now);
  await turn();
  seek();
}

/**
 * Waits until the browser has drawn what `advance` left. An animation that ended tells its listeners in the browser's
 * next frame (a ripple removes itself then), so a picture taken sooner would show it still there.
 */
export const settle = () => new Promise<void>((resolve) => realFrame(() => realFrame(() => resolve())));

/** Runs the clock at the speed of the browser's own, to watch the video in a page. */
export function run() {
  let last = realNow();
  const frame = () => {
    const present = realNow();
    // a tab that was in the background comes back a long time later; carry on from where it was
    const passed = Math.min(present - last, 100);
    last = present;
    void advance(passed).then(() => realFrame(frame));
  };
  realFrame(frame);
}
