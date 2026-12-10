// One of the guest's kwserial ports (/dev/ttyACM<n>) with the agent at the other end: what the agent sends, the guest
// reads; what the guest writes waits in an inbox for `read`, as agent-hardware's serial port keeps it.

import type { SerialBackend, SerialConfig, SerialInputSignals, SerialOutputSignals } from 'unkernel';

/** What the inbox keeps of unread bytes, as a real port's buffer would overflow. */
const INBOX_MAX = 64 * 1024;

export class SerialLine implements SerialBackend {
  readonly info = { label: 'agent-hardware' };
  #open = false;
  #config: SerialConfig | undefined;
  #rx: Uint8Array[] = [];
  #waiting: ((b: Uint8Array | null) => void) | undefined;
  #inbox: number[] = [];

  /** A guest program has the port open. */
  get isOpen() {
    return this.#open;
  }

  get config() {
    return this.#config;
  }

  async open(config: SerialConfig) {
    this.#open = true;
    this.#config = config;
  }

  async close() {
    this.#open = false;
    this.#rx = [];
    this.#waiting?.(null);
    this.#waiting = undefined;
  }

  read(): Promise<Uint8Array | null> {
    if (!this.#open) return Promise.resolve(null);
    const next = this.#rx.shift();
    if (next) return Promise.resolve(next);
    return new Promise((resolve) => {
      this.#waiting = resolve;
    });
  }

  async write(data: Uint8Array) {
    this.#inbox.push(...data);
    if (this.#inbox.length > INBOX_MAX) this.#inbox.splice(0, this.#inbox.length - INBOX_MAX);
  }

  async setSignals(_signals: SerialOutputSignals) {}

  async getSignals(): Promise<SerialInputSignals> {
    return { clearToSend: true, dataSetReady: true, dataCarrierDetect: true, ringIndicator: false };
  }

  /** Bytes for the guest to read. */
  push(data: Uint8Array) {
    const waiting = this.#waiting;
    this.#waiting = undefined;
    if (waiting) waiting(data);
    else this.#rx.push(data);
  }

  /** Bytes for the guest in place of what it has not read yet: a GPS receiver's newest epoch. */
  replace(data: Uint8Array) {
    this.#rx = [];
    this.push(data);
  }

  /** What the guest wrote since the last take. */
  take(): Uint8Array {
    const out = Uint8Array.from(this.#inbox);
    this.#inbox = [];
    return out;
  }
}
