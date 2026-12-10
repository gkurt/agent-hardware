// The daemon's timeline: what the agent asked for and what the OS did, in order.

import type { Data } from './types.ts';

const start = performance.now();
const entries: Data[] = [];

export const elapsed = () => Math.round(performance.now() - start);

export function byAgent(device: string, command: string, args: string[]) {
  entries.push({ seq: entries.length + 1, ms: elapsed(), device, by: 'agent', command, args });
}

export function byOs(device: string, path: string, from: unknown, to: unknown) {
  entries.push({ seq: entries.length + 1, ms: elapsed(), device, by: 'os', path, from, to });
}

export function recent(n: number) {
  return { entries: entries.slice(-n), next: entries.length + 1, start_unix_ms: Date.now() - elapsed() };
}
