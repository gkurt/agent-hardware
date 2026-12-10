// The unkernel page: boots Linux (unkernel) in this tab with agent-hardware's devices, a terminal on its shell, its
// screen, and a button per device that types that device's demo into the terminal.

import '@xterm/xterm/css/xterm.css';
import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import { checkSupport, createKernel } from 'unkernel';
import { type Demo, demos } from './demos.ts';
import { tools } from './guest.ts';
import { Hardware } from './hardware.ts';
import init, * as wasm from './wasm/agent_hardware_wasm.js';

/** How long the terminal must be quiet, with a prompt showing, before the next line is typed. */
const SETTLE_MS = 500;
const MAX_LINE_MS = 30_000;

function element(root: HTMLElement, selector: string): HTMLElement {
  return typed(root, selector, HTMLElement);
}

function typed<T extends Element>(root: HTMLElement, selector: string, type: new () => T): T {
  const el = root.querySelector(selector);
  if (!(el instanceof type)) throw new Error(`the page has no ${selector}`);
  return el;
}

export async function start(root: HTMLElement) {
  const status = element(root, '[data-status]');
  const say = (text: string) => {
    status.textContent = text;
  };

  const support = await checkSupport();
  if (!support.ok) {
    say(`This browser cannot run unkernel: it needs WebAssembly JSPI (Chrome or Edge 137+, Firefox 153+, Safari 27+).`);
    return;
  }

  say('Loading agent-hardware…');
  await init();
  const hardware = new Hardware(wasm);
  say('Booting Linux…');
  const vm = await createKernel({
    memoryMiB: 512,
    ...hardware.kernelOptions(),
    onProgress: (p) => say(`Booting Linux: ${p.stage}…`),
  });
  hardware.attach(vm);
  for (const [name, body] of Object.entries(tools))
    await vm.exec('sh', ['-c', `cat > /usr/bin/${name} && chmod +x /usr/bin/${name}`], { input: body });

  // The terminal: a login shell on its own pty.
  const term = new Terminal({
    fontFamily: getComputedStyle(root).getPropertyValue('--mono') || 'monospace',
    fontSize: 14,
    cursorBlink: true,
    convertEol: false,
    theme: { background: '#0b0b0d' },
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(element(root, '[data-terminal]'));
  fit.fit();
  const shell = await vm.spawn(undefined, undefined, { cols: term.cols, rows: term.rows });
  let tail = '';
  let lastOutput = 0;
  void shell.output.pipeTo(
    new WritableStream({
      write: (bytes) => {
        term.write(bytes);
        tail = (tail + new TextDecoder().decode(bytes)).slice(-200);
        lastOutput = performance.now();
      },
    }),
  );
  term.onData((data) => void shell.write(data));
  new ResizeObserver(() => {
    fit.fit();
    shell.resize(term.cols, term.rows);
  }).observe(element(root, '[data-terminal]'));

  // The guest's screen: kwfb's /dev/fb0.
  const canvas = typed(root, '[data-screen]', HTMLCanvasElement);
  const ctx = canvas.getContext('2d');
  const draw = () => {
    const frame = vm.frame();
    if (frame && ctx) {
      if (canvas.width !== frame.width) canvas.width = frame.width;
      if (canvas.height !== frame.height) canvas.height = frame.height;
      ctx.putImageData(new ImageData(new Uint8ClampedArray(frame.data), frame.width, frame.height), 0, 0);
    }
    requestAnimationFrame(draw);
  };
  requestAnimationFrame(draw);

  // Lines typed one at a time: each waits for the shell's prompt to come back.
  let queue = Promise.resolve();
  const prompt = () =>
    new Promise<void>((resolve) => {
      const began = performance.now();
      const check = () => {
        const now = performance.now();
        const settled = now - lastOutput > SETTLE_MS && (tail.endsWith('# ') || tail.endsWith('# \x1b[6n'));
        if (settled || now - began > MAX_LINE_MS) resolve();
        else setTimeout(check, 100);
      };
      setTimeout(check, SETTLE_MS);
    });
  const type = (lines: string[]) => {
    queue = queue.then(async () => {
      for (const line of lines) {
        await shell.write(`${line}\n`);
        await prompt();
      }
    });
    return queue;
  };

  // The devices.
  const panel = element(root, '[data-devices]');
  const about = element(root, '[data-about]');
  const plugged = () => hardware.plugged();
  const buttons = new Map<string, HTMLButtonElement>();
  const refresh = () => {
    const now = plugged();
    for (const [kind, button] of buttons) button.setAttribute('aria-pressed', String(now.has(kind)));
  };
  hardware.onChange(refresh);
  const show = (demo: Demo) => {
    about.textContent = demo.about;
  };
  const run = async (demo: Demo) => {
    show(demo);
    const id = plugged().get(demo.kind);
    if (id) return type([`agent-hardware unplug ${id} | grep ok`]);
    // The root hub has 8 ports: make room, as one would pull out a device.
    if (plugged().size >= 8) await type(['agent-hardware unplug --all | grep ok']);
    return type(demo.lines);
  };
  for (const demo of demos) {
    const button = document.createElement('button');
    button.type = 'button';
    button.textContent = demo.label;
    button.setAttribute('aria-pressed', 'false');
    button.addEventListener('click', () => void run(demo));
    button.addEventListener('mouseenter', () => show(demo));
    button.addEventListener('focus', () => show(demo));
    buttons.set(demo.kind, button);
    panel.append(button);
  }

  const tour = typed(root, '[data-tour]', HTMLButtonElement);
  tour.disabled = false;
  tour.addEventListener('click', () => {
    tour.disabled = true;
    void (async () => {
      await type(['clear', 'agent-hardware unplug --all | grep ok', 'lsusb']);
      for (const demo of demos) await run(demo);
      await type(['usbdevices']);
      tour.disabled = false;
    })();
  });

  say('Running. Try agent-hardware help, or a device below.');
  await type(['agent-hardware status | head -12']);
  term.focus();
}
