// What a web app sees of agent-hardware's devices, reported to the probe server as JSON
// events. The page only observes and does what a command asks; the runner decides what
// passes. Every event has a `type`; commands are answered with a `done` event.
'use strict';

const $ = (id) => document.getElementById(id);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const round = (x, places = 2) => Math.round(x * 10 ** places) / 10 ** places;

// Events go out in order: each POST starts after the previous one finished.
let sending = Promise.resolve();
const QUIET = new Set(['camera-frame', 'audio-level', 'motion', 'wheel', 'sensor', 'pointer']);
function emit(event) {
  event.t = Math.round(performance.now());
  const body = JSON.stringify(event);
  sending = sending.then(() => fetch('/event', { method: 'POST', headers: { 'content-type': 'application/json' }, body }).catch(() => {}));
  if (!QUIET.has(event.type)) {
    const log = $('events');
    log.textContent = (body + '\n' + log.textContent).slice(0, 6000);
  }
}

// ---- focus: input goes to the focused window only, so every keyboard step checks it ----

function focusState() {
  return { has_focus: document.hasFocus(), visible: document.visibilityState === 'visible' };
}
function showFocus() {
  $('focus').textContent = JSON.stringify(focusState());
}
window.addEventListener('focus', () => (emit({ type: 'focus', ...focusState() }), showFocus()));
window.addEventListener('blur', () => (emit({ type: 'focus', ...focusState() }), showFocus()));
document.addEventListener('visibilitychange', () => (emit({ type: 'focus', ...focusState() }), showFocus()));

// ---- keyboard ----

const mods = (e) => ({ shift: e.shiftKey, ctrl: e.ctrlKey, alt: e.altKey, meta: e.metaKey });
let armPointerLock = null; // the lock options to request on the next key press

function onKey(phase) {
  return (e) => {
    emit({ type: 'key', phase, key: e.key, code: e.code, repeat: e.repeat, ...mods(e), caps_lock: e.getModifierState('CapsLock') });
    // Keep combinations from reaching the browser's own shortcuts.
    if (e.ctrlKey || e.altKey || e.metaKey) e.preventDefault();
    // A key press is a user activation, which pointer lock needs: the runner arms the lock,
    // then presses a key on a virtual keyboard.
    if (phase === 'down' && armPointerLock) {
      const raw = armPointerLock.raw;
      armPointerLock = null;
      e.preventDefault();
      void lockPointer(raw);
    }
  };
}
window.addEventListener('keydown', onKey('down'), true);
window.addEventListener('keyup', onKey('up'), true);
$('text').addEventListener('input', () => emit({ type: 'text', value: $('text').value }));

// ---- mouse: relative motion under pointer lock, so the cursor's position does not matter ----

let motion = { dx: 0, dy: 0 };
let wheel = { dx: 0, dy: 0, count: 0 };
let rawMotion = false;
const timers = {};
// Motion and wheel arrive as many small events; report running totals, at most every 50 ms
// and once after the last, so the final total is always reported.
function later(name, fn) {
  if (!timers[name]) timers[name] = setTimeout(() => ((timers[name] = null), fn()), 50);
}
function showMouse() {
  $('mouse').textContent = JSON.stringify({ locked: !!document.pointerLockElement, raw: rawMotion, motion, wheel });
}

async function lockPointer(raw) {
  if (!raw) {
    rawMotion = false;
    return document.body
      .requestPointerLock()
      .catch((e) => emit({ type: 'pointerlock', locked: false, error: String((e && e.message) || e) }));
  }
  try {
    // Unadjusted movement is the device's own counts, without the OS's acceleration.
    await document.body.requestPointerLock({ unadjustedMovement: true });
    rawMotion = true;
  } catch {
    try {
      await document.body.requestPointerLock();
      rawMotion = false;
    } catch (e) {
      emit({ type: 'pointerlock', locked: false, error: String((e && e.message) || e) });
    }
  }
}
document.addEventListener('pointerlockchange', () => {
  const locked = !!document.pointerLockElement;
  if (locked) motion = { dx: 0, dy: 0 };
  emit({ type: 'pointerlock', locked, raw: rawMotion });
  showMouse();
});
document.addEventListener('mousemove', (e) => {
  if (!document.pointerLockElement) return; // the user's own mouse, outside a test
  motion.dx += e.movementX;
  motion.dy += e.movementY;
  later('motion', () => (emit({ type: 'motion', total_dx: motion.dx, total_dy: motion.dy, raw: rawMotion }), showMouse()));
});
for (const phase of ['down', 'up']) {
  document.addEventListener('mouse' + phase, (e) => {
    emit({ type: 'button', phase, button: e.button, locked: !!document.pointerLockElement });
    if (e.button !== 0) e.preventDefault();
  });
}
document.addEventListener('contextmenu', (e) => e.preventDefault());
document.addEventListener(
  'wheel',
  (e) => {
    e.preventDefault();
    wheel.dx += e.deltaX;
    wheel.dy += e.deltaY;
    wheel.count += 1;
    later(
      'wheel',
      () => (emit({ type: 'wheel', sum_dx: round(wheel.dx), sum_dy: round(wheel.dy), count: wheel.count, mode: e.deltaMode }), showMouse()),
    );
  },
  { passive: false },
);

// ---- gamepad: the API is polled; report each pad whenever anything about it changes ----

let lastPad = {};
function pollPads() {
  for (const gp of typeof navigator.getGamepads === 'function' ? navigator.getGamepads() : []) {
    if (!gp) continue;
    const snap = {
      type: 'gamepad',
      index: gp.index,
      id: gp.id,
      mapping: gp.mapping,
      pressed: gp.buttons.flatMap((b, i) => (b.pressed ? [i] : [])),
      buttons: gp.buttons.map((b) => round(b.value)),
      axes: Array.from(gp.axes, (a) => round(a)),
    };
    const key = JSON.stringify(snap);
    if (lastPad[gp.index] !== key) {
      lastPad[gp.index] = key;
      emit(snap);
      $('pad').textContent = JSON.stringify(snap, null, 1);
    }
  }
}
setInterval(pollPads, 16);
window.addEventListener('gamepadconnected', (e) =>
  emit({ type: 'gamepad-connected', index: e.gamepad.index, id: e.gamepad.id, mapping: e.gamepad.mapping }),
);
window.addEventListener('gamepaddisconnected', (e) => emit({ type: 'gamepad-disconnected', index: e.gamepad.index, id: e.gamepad.id }));

// ---- camera and microphone ----

let media = [];
function stopMedia() {
  for (const m of media) m.stop();
  media = [];
  $('video').srcObject = null;
}

async function listDevices() {
  const list = await navigator.mediaDevices.enumerateDevices();
  emit({ type: 'media-devices', devices: list.map((d) => ({ kind: d.kind, label: d.label })) });
  return list;
}

// Find the input whose label contains one of `match`, waiting for it to appear: a device
// plugged a moment ago can take seconds to reach the browser's list.
async function findInput(kind, match, timeoutMs = 15000) {
  const wanted = (match || []).filter((m) => typeof m === 'string' && m).map((m) => m.toLowerCase());
  if (!wanted.length) throw new Error('no label to match');
  const deadline = performance.now() + timeoutMs;
  let unlocked = false;
  for (;;) {
    const list = await navigator.mediaDevices.enumerateDevices();
    // Labels stay empty until the page has been granted that kind of device once.
    if (!unlocked && list.some((d) => d.kind === kind && !d.label)) {
      const s = await navigator.mediaDevices.getUserMedia(kind === 'videoinput' ? { video: true } : { audio: true });
      s.getTracks().forEach((t) => t.stop());
      unlocked = true;
      continue;
    }
    // Linux cuts a camera's name to 31 bytes (V4L2's `v4l2_capability.card` is 32 with its
    // NUL), so a label may be the start of the name asked for.
    const like = (label, w) => label.includes(w) || (label.length >= 24 && w.startsWith(label));
    const found = list.find((d) => d.kind === kind && wanted.some((w) => like(d.label.toLowerCase(), w)));
    if (found) return found;
    if (performance.now() > deadline) {
      const seen = list.filter((d) => d.kind === kind).map((d) => d.label);
      throw new Error(`no ${kind} labelled like ${JSON.stringify(wanted)}; the browser lists ${JSON.stringify(seen)}`);
    }
    await sleep(250);
  }
}

async function openCamera(cmd) {
  const dev = await findInput('videoinput', cmd.match);
  const stream = await navigator.mediaDevices.getUserMedia({ video: { deviceId: { exact: dev.deviceId } } });
  const video = $('video');
  video.srcObject = stream;
  await video.play();
  const canvas = document.createElement('canvas');
  canvas.width = 32;
  canvas.height = 24;
  const g = canvas.getContext('2d', { willReadFrequently: true });
  const timer = setInterval(() => {
    if (video.readyState < 2) return;
    g.drawImage(video, 0, 0, canvas.width, canvas.height);
    const px = g.getImageData(0, 0, canvas.width, canvas.height).data;
    let r = 0,
      gr = 0,
      b = 0;
    for (let i = 0; i < px.length; i += 4) {
      r += px[i];
      gr += px[i + 1];
      b += px[i + 2];
    }
    const n = px.length / 4;
    const frame = {
      type: 'camera-frame',
      label: dev.label,
      width: video.videoWidth,
      height: video.videoHeight,
      r: Math.round(r / n),
      g: Math.round(gr / n),
      b: Math.round(b / n),
    };
    emit(frame);
    $('camera').textContent = JSON.stringify(frame);
  }, 250);
  media.push({ stop: () => (clearInterval(timer), stream.getTracks().forEach((t) => t.stop())) });
  return { label: dev.label, settings: stream.getVideoTracks()[0].getSettings() };
}

async function openMicrophone(cmd) {
  const dev = await findInput('audioinput', cmd.match);
  // No processing: echo cancellation and noise suppression would eat a steady tone.
  const stream = await navigator.mediaDevices.getUserMedia({
    audio: { deviceId: { exact: dev.deviceId }, echoCancellation: false, noiseSuppression: false, autoGainControl: false },
  });
  const ctx = new AudioContext();
  await ctx.resume();
  const analyser = ctx.createAnalyser();
  analyser.fftSize = 8192;
  ctx.createMediaStreamSource(stream).connect(analyser);
  const time = new Float32Array(analyser.fftSize);
  const freq = new Float32Array(analyser.frequencyBinCount);
  const timer = setInterval(() => {
    analyser.getFloatTimeDomainData(time);
    let sum = 0;
    for (const s of time) sum += s * s;
    const rms = Math.sqrt(sum / time.length);
    analyser.getFloatFrequencyData(freq);
    let peak = 1; // skip DC
    for (let i = 2; i < freq.length; i++) if (freq[i] > freq[peak]) peak = i;
    const level = {
      type: 'audio-level',
      label: dev.label,
      rms_db: round(20 * Math.log10(rms > 0 ? rms : 1e-9), 1),
      peak_hz: Math.round((peak * ctx.sampleRate) / analyser.fftSize),
    };
    emit(level);
    $('mic').textContent = JSON.stringify(level);
  }, 250);
  media.push({ stop: () => (clearInterval(timer), stream.getTracks().forEach((t) => t.stop()), ctx.close()) });
  return { label: dev.label, sample_rate: ctx.sampleRate, settings: stream.getAudioTracks()[0].getSettings() };
}

// ---- touch and pen: pointer events, positioned as fractions of the screen ----

// Where the viewport's top left is on the screen, in CSS pixels. Chrome has no direct
// property for it; the window's frame is taken as even on the left, right and bottom, with
// the rest at the top (an --app window has no toolbar).
function viewportOrigin() {
  const side = Math.max(0, (outerWidth - innerWidth) / 2);
  return { x: screenX + side, y: screenY + Math.max(0, outerHeight - innerHeight - side) };
}
// A touchscreen or pen maps 0..1 onto the whole screen it is on; screen.availLeft and
// availTop place this window's screen on the desktop. On macOS availTop is below the menu
// bar, which is inside the screen: the main display, whose top is 0 in these coordinates,
// has availTop = the menu bar's height (30 at 1920x1080), so its top is taken as 0.
const isMac = /Mac/.test(navigator.platform);
const screenLeft = () => screen.availLeft ?? 0;
const screenTop = () => (isMac && screen.availTop > 0 && screen.availTop <= 60 ? 0 : (screen.availTop ?? 0));
function toScreen(clientX, clientY) {
  const o = viewportOrigin();
  return { sx: round((o.x + clientX - screenLeft()) / screen.width, 3), sy: round((o.y + clientY - screenTop()) / screen.height, 3) };
}
document.body.style.touchAction = 'none'; // no panning or zooming by the browser
for (const phase of ['down', 'move', 'up', 'cancel']) {
  document.addEventListener('pointer' + phase, (e) => {
    const event = {
      type: 'pointer',
      phase,
      pointer_type: e.pointerType,
      id: e.pointerId,
      ...toScreen(e.clientX, e.clientY),
      pressure: round(e.pressure),
      tilt_x: e.tiltX,
      tilt_y: e.tiltY,
      buttons: e.buttons,
    };
    if (e.pointerType === 'mouse') {
      // The mouse has its own events, under pointer lock. Outside it, a mouse pointer is
      // still reported, at most every 50 ms, so a pen or touch the browser took for a
      // mouse shows up in a failed check as that.
      if (!document.pointerLockElement) later('mouse-pointer', () => emit(event));
      return;
    }
    emit(event);
    $('pointer').textContent = `${e.pointerType} ${phase} ${JSON.stringify(toScreen(e.clientX, e.clientY))} pressure ${round(e.pressure)}`;
  });
}

// Points inside the page, as a touchscreen's x,y, for the runner to tap and draw on.
function where() {
  const at = (fx, fy) => toScreen(innerWidth * fx, innerHeight * fy);
  const c = at(0.5, 0.5),
    l = at(0.3, 0.5),
    r = at(0.7, 0.5);
  // The points as `x,y` for the CLI, and as numbers for $near checks.
  return {
    center: `${c.sx},${c.sy}`,
    left: `${l.sx},${l.sy}`,
    right: `${r.sx},${r.sy}`,
    cx: c.sx,
    cy: c.sy,
    lx: l.sx,
    rx: r.sx,
    screen: { width: screen.width, height: screen.height },
  };
}

// ---- speaker: play a tone into one output ----

async function play(cmd) {
  let list = await navigator.mediaDevices.enumerateDevices();
  // Output labels stay empty until the page has been granted audio input once.
  if (list.some((d) => d.kind === 'audiooutput' && !d.label)) {
    const s = await navigator.mediaDevices.getUserMedia({ audio: true });
    s.getTracks().forEach((t) => t.stop());
  }
  // A speaker plugged a moment ago can take a while to reach the list.
  const wantedNow = (cmd.match || []).filter((m) => typeof m === 'string' && m).map((m) => m.toLowerCase());
  for (let i = 0; i < 60; i++) {
    list = await navigator.mediaDevices.enumerateDevices();
    if (list.some((d) => d.kind === 'audiooutput' && wantedNow.some((w) => d.label.toLowerCase().includes(w)))) break;
    await sleep(250);
  }
  const wanted = (cmd.match || []).filter((m) => typeof m === 'string' && m).map((m) => m.toLowerCase());
  const out = list.find((d) => d.kind === 'audiooutput' && wanted.some((w) => d.label.toLowerCase().includes(w)));
  if (!out) {
    throw new Error(
      `no audiooutput labelled like ${JSON.stringify(wanted)}; the browser lists ${JSON.stringify(list.filter((d) => d.kind === 'audiooutput').map((d) => d.label))}`,
    );
  }
  const ctx = new AudioContext({ sinkId: out.deviceId });
  await ctx.resume();
  // The output device drives the context's clock: until it runs, the device is not open
  // and what plays is lost (Chrome 158 on WSLg takes 2 s to open a PulseAudio stream).
  const opening = performance.now();
  while (ctx.currentTime < 0.05 && performance.now() - opening < 10000) await sleep(20);
  const openMs = Math.round(performance.now() - opening);
  const osc = ctx.createOscillator();
  const gain = ctx.createGain();
  osc.frequency.value = cmd.hz || 440;
  gain.gain.value = 0.5;
  osc.connect(gain).connect(ctx.destination);
  osc.start();
  await sleep(cmd.ms || 1000);
  osc.stop();
  await ctx.close();
  return { label: out.label, open_ms: openMs };
}

// ---- battery and sensors ----

async function watchBattery() {
  if (!navigator.getBattery) throw new Error('no Battery Status API here');
  const b = await navigator.getBattery();
  const report = () => {
    const ev = {
      type: 'battery',
      level: round(b.level),
      charging: b.charging,
      charging_time: b.chargingTime,
      discharging_time: b.dischargingTime,
    };
    emit(ev);
    $('battery').textContent = JSON.stringify(ev);
  };
  for (const name of ['levelchange', 'chargingchange', 'chargingtimechange', 'dischargingtimechange']) b.addEventListener(name, report);
  report();
  media.push({
    stop: () => {
      for (const name of ['levelchange', 'chargingchange', 'chargingtimechange', 'dischargingtimechange'])
        b.removeEventListener(name, report);
    },
  });
  return {};
}

// The Generic Sensor API's sensors, each reporting at 4 Hz; one the browser lacks or
// refuses is reported once as a `sensor-error`.
function watchSensors() {
  const kinds = {
    Accelerometer: ['x', 'y', 'z'],
    Gyroscope: ['x', 'y', 'z'],
    Magnetometer: ['x', 'y', 'z'],
    AmbientLightSensor: ['illuminance'],
    AbsoluteOrientationSensor: ['quaternion'],
  };
  const started = [];
  for (const [name, fields] of Object.entries(kinds)) {
    const Ctor = window[name];
    if (!Ctor) {
      emit({ type: 'sensor-error', name, error: 'not in this browser' });
      continue;
    }
    try {
      const s = new Ctor({ frequency: 4 });
      s.addEventListener('reading', () => {
        const ev = { type: 'sensor', name };
        for (const f of fields) ev[f] = Array.isArray(s[f]) ? s[f].map((v) => round(v, 3)) : round(s[f], 2);
        emit(ev);
        $('sensors').textContent = JSON.stringify(ev);
      });
      s.addEventListener('error', (e) =>
        emit({ type: 'sensor-error', name, error: String(e.error && e.error.name) + ': ' + String(e.error && e.error.message) }),
      );
      s.start();
      started.push(s);
    } catch (e) {
      emit({ type: 'sensor-error', name, error: String((e && e.message) || e) });
    }
  }
  media.push({ stop: () => started.forEach((s) => s.stop()) });
  return { started: started.length };
}

// ---- security key: WebAuthn against this page's own origin ----

const bytes = (n) => crypto.getRandomValues(new Uint8Array(n));
const b64 = (buf) =>
  btoa(String.fromCharCode(...new Uint8Array(buf)))
    .replace(/\+/g, '-')
    .replace(/\//g, '_')
    .replace(/=+$/, '');
const unb64 = (s) => Uint8Array.from(atob(s.replace(/-/g, '+').replace(/_/g, '/')), (c) => c.charCodeAt(0));

async function webauthnCreate(cmd) {
  const cred = await navigator.credentials.create({
    publicKey: {
      rp: { name: 'agent-hardware probe', id: location.hostname },
      user: { id: bytes(16), name: cmd.account || 'probe', displayName: 'agent-hardware probe' },
      challenge: bytes(32),
      pubKeyCredParams: [
        { type: 'public-key', alg: -7 },
        { type: 'public-key', alg: -257 },
      ],
      authenticatorSelection: { authenticatorAttachment: 'cross-platform', residentKey: 'discouraged', userVerification: 'discouraged' },
      attestation: 'none',
      // Without a hint, Windows asks whether to use a phone or a security key and waits
      // for a click; WebAuthn Level 3 hints name the security key.
      hints: ['security-key'],
      timeout: 30000,
    },
  });
  return { id: b64(cred.rawId), type: cred.type, attachment: cred.authenticatorAttachment };
}

async function webauthnGet(cmd) {
  const cred = await navigator.credentials.get({
    publicKey: {
      challenge: bytes(32),
      rpId: location.hostname,
      allowCredentials: [{ type: 'public-key', id: unb64(cmd.id), transports: ['usb'] }],
      userVerification: 'discouraged',
      hints: ['security-key'],
      timeout: 30000,
    },
  });
  return { id: b64(cred.rawId), signature_bytes: cred.response.signature.byteLength };
}

// ---- Web MIDI: a port by name, both ways ----

let midi = null;
async function openMidi(cmd, timeoutMs = 15000) {
  if (!('requestMIDIAccess' in navigator)) throw new Error('no Web MIDI here');
  const wanted = (cmd.match || []).filter((m) => typeof m === 'string' && m).map((m) => m.toLowerCase());
  if (!wanted.length) throw new Error('no name to match');
  // SysEx asks for more than plain MIDI; the probe's profile grants both.
  const access = await navigator.requestMIDIAccess({ sysex: true });
  // WinMM cuts a port's name to 31 characters (MAXPNAMELEN is 32 with its NUL), so a name
  // may be the start of the one asked for.
  const like = (p) => {
    const name = (p.name || '').toLowerCase();
    return wanted.some((w) => name.includes(w) || (name.length >= 24 && w.startsWith(name)));
  };
  const names = (ports) => [...ports.values()].map((p) => p.name);
  const deadline = performance.now() + timeoutMs;
  for (;;) {
    // The first port of the device each way: Windows names the others MIDIIN2 (...) and
    // MIDIOUT2 (...), ALSA "<card> MIDI 2".
    const input = [...access.inputs.values()].find(like);
    const output = [...access.outputs.values()].find(like);
    if (input && output) {
      input.onmidimessage = (e) => emit({ type: 'midi', data: [...e.data], port: input.name });
      await input.open();
      await output.open();
      midi = { input, output };
      media.push({
        stop: () => {
          input.onmidimessage = null;
          void input.close();
          void output.close();
          midi = null;
        },
      });
      return { input: input.name, output: output.name, inputs: names(access.inputs), outputs: names(access.outputs) };
    }
    const listed = `inputs ${JSON.stringify(names(access.inputs))}, outputs ${JSON.stringify(names(access.outputs))}`;
    if (performance.now() > deadline) throw new Error(`no MIDI port named like ${JSON.stringify(wanted)}; the browser lists ${listed}`);
    await sleep(250);
  }
}

// ---- commands ----

function reset() {
  stopMedia();
  if (document.pointerLockElement) document.exitPointerLock();
  armPointerLock = null;
  motion = { dx: 0, dy: 0 };
  wheel = { dx: 0, dy: 0, count: 0 };
  lastPad = {}; // report every pad's state afresh
  $('text').value = '';
  showMouse();
}

// A request as a web app makes one, to http://<host>:<port><path>: `answered` (any response
// at all), `failed` (the browser's network error, as for a reset or an unreachable host) or
// `timeout` (nothing came back). With `read`, it is a CORS request, whose status and body
// the page can read: the server must allow it (Access-Control-Allow-Origin).
async function fetchUrl(cmd) {
  const start = performance.now();
  try {
    const response = await fetch(`http://${cmd.host}:${cmd.port ?? 80}${cmd.path ?? '/'}`, {
      mode: cmd.read ? 'cors' : 'no-cors',
      cache: 'no-store',
      signal: AbortSignal.timeout(cmd.timeout_ms ?? 8000),
    });
    const ms = Math.round(performance.now() - start);
    if (!cmd.read) return { outcome: 'answered', ms };
    return { outcome: 'answered', ms, status: response.status, body: await response.text() };
  } catch (e) {
    const outcome = e.name === 'TimeoutError' ? 'timeout' : 'failed';
    return { outcome, error: String(e), ms: Math.round(performance.now() - start) };
  }
}

async function handle(cmd) {
  switch (cmd.do) {
    case 'reset':
      reset();
      return {};
    // What the page has now, for a failed run's report: its focus, and each pad as the
    // Gamepad API gives it (a timestamp that stopped moving is a pad the browser stopped
    // updating; `now` is the page's clock, which the timestamps count on).
    case 'state':
      return {
        ...focusState(),
        now: round(performance.now(), 1),
        pads: Array.from(typeof navigator.getGamepads === 'function' ? navigator.getGamepads() : [])
          .filter(Boolean)
          .map((gp) => ({
            index: gp.index,
            id: gp.id,
            connected: gp.connected,
            timestamp: round(gp.timestamp),
            pressed: gp.buttons.flatMap((b, i) => (b.pressed ? [i] : [])),
          })),
      };
    case 'focus-text':
      window.focus();
      $('text').focus();
      return {};
    case 'arm-pointer-lock':
      // `raw: false` asks for motion as the OS moves the cursor (pointer speed and
      // acceleration applied) instead of the device's own counts.
      armPointerLock = { raw: cmd.raw !== false };
      return {};
    case 'zero-motion':
      // Count motion from here: what came before (Chrome's first motion under the lock on
      // X11) is not the move a step checks.
      motion = { dx: 0, dy: 0 };
      return {};
    case 'unlock-pointer':
      if (document.pointerLockElement) document.exitPointerLock();
      return {};
    case 'camera':
      return openCamera(cmd);
    case 'microphone':
      return openMicrophone(cmd);
    case 'resend-gamepads':
      // Report every pad's state afresh at the next poll, even unchanged: a state already
      // reported before a step's mark would otherwise never be seen after it.
      lastPad = {};
      return {};
    case 'where':
      return where();
    case 'play':
      return play(cmd);
    case 'battery':
      return watchBattery();
    case 'sensors':
      return watchSensors();
    case 'webauthn-create':
      return webauthnCreate(cmd);
    case 'webauthn-get':
      return webauthnGet(cmd);
    case 'midi':
      return openMidi(cmd);
    case 'midi-send':
      if (!midi) throw new Error('no MIDI port open: do midi first');
      midi.output.send(cmd.data);
      return {};
    case 'fetch':
      return fetchUrl(cmd);
    case 'devices':
      return { devices: (await listDevices()).map((d) => ({ kind: d.kind, label: d.label })) };
    default:
      throw new Error(`unknown command ${JSON.stringify(cmd.do)}`);
  }
}

// What a few layout-dependent keys type under the OS's keyboard layout (Chrome only):
// `type` maps characters to keys by its --layout, which must match the host's.
async function layoutSample() {
  if (!navigator.keyboard || !navigator.keyboard.getLayoutMap) return null;
  try {
    const map = await navigator.keyboard.getLayoutMap();
    const keys = ['KeyQ', 'KeyY', 'KeyZ', 'Comma', 'Period', 'Slash', 'Semicolon', 'Quote', 'BracketLeft', 'Minus'];
    return Object.fromEntries(keys.map((k) => [k, map.get(k) ?? null]));
  } catch {
    return null;
  }
}

async function main() {
  let after;
  for (;;) {
    try {
      after = (await (await fetch('/hello')).json()).after;
      break;
    } catch {
      await sleep(1000);
    }
  }
  $('status').textContent = 'connected: waiting for the runner';
  emit({
    type: 'ready',
    ua: navigator.userAgent,
    device_pixel_ratio: devicePixelRatio,
    keyboard_layout: await layoutSample(),
    ...focusState(),
  });
  showFocus();
  showMouse();
  for (;;) {
    let commands;
    try {
      commands = await (await fetch(`/command?after=${after}`)).json();
    } catch {
      $('status').textContent = 'runner gone';
      await sleep(1000);
      continue;
    }
    for (const cmd of commands) {
      after = cmd.seq;
      $('status').textContent = `running: ${JSON.stringify(cmd)}`;
      try {
        const result = await handle(cmd);
        emit({ type: 'done', cmd: cmd.seq, ok: true, result, ...focusState() });
      } catch (e) {
        emit({ type: 'done', cmd: cmd.seq, ok: false, error: String((e && e.message) || e), ...focusState() });
      }
      showFocus();
    }
  }
}
void main();
