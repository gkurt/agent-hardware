// Small DOM helpers for the demo scene.

const NS = 'http://www.w3.org/2000/svg';

/** The one element matching `selector`; the scene is static markup, so a miss is a bug. */
// oxlint-disable-next-line typescript/no-unnecessary-type-parameters -- the caller names the element type, as querySelector's does
export function $<T extends Element = SVGGraphicsElement>(selector: string, root: ParentNode = document): T {
  const found = root.querySelector<T>(selector);
  if (!found) throw new Error(`demo: nothing matches ${selector}`);
  return found;
}

/** Creates an SVG element with attributes, appended to `parent`. */
export function svg<K extends keyof SVGElementTagNameMap>(
  tag: K,
  attrs: Record<string, string | number>,
  parent: Element,
): SVGElementTagNameMap[K] {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, String(v));
  parent.append(e);
  return e;
}

export const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

let reduced: MediaQueryList | undefined;

/** Whether the visitor asked for less motion. */
export const calm = () => (reduced ??= matchMedia('(prefers-reduced-motion: reduce)')).matches;

/** Lights an LED or button in the accent colour for a moment. */
export function flash(e: Element, ms = 160) {
  e.classList.add('lit');
  setTimeout(() => e.classList.remove('lit'), ms);
}

/** Runs `step(k)` with k going from 0 to 1 over `ms`, once per frame. */
export function tween(ms: number, step: (k: number) => void) {
  return new Promise<void>((resolve) => {
    const start = performance.now();
    const frame = (now: number) => {
      const k = Math.min(1, (now - start) / ms);
      step(k);
      if (k < 1) requestAnimationFrame(frame);
      else resolve();
    };
    requestAnimationFrame(frame);
  });
}
