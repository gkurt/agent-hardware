// What a web app sees of agent-hardware's devices, reported to the probe server as JSON
// events. The page only observes and does what a command asks; the runner decides what
// passes. Every event has a `type`; commands are answered with a `done` event.
"use strict";

const $ = (id) => document.getElementById(id);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const round = (x, places = 2) => Math.round(x * 10 ** places) / 10 ** places;

// Events go out in order: each POST starts after the previous one finished.
let sending = Promise.resolve();
const QUIET = new Set(["camera-frame", "audio-level", "motion", "wheel"]);
function emit(event) {
  event.t = Math.round(performance.now());
  const body = JSON.stringify(event);
  sending = sending.then(() =>
    fetch("/event", { method: "POST", headers: { "content-type": "application/json" }, body }).catch(() => {}),
  );
  if (!QUIET.has(event.type)) {
    const log = $("events");
    log.textContent = (body + "\n" + log.textContent).slice(0, 6000);
  }
}

// ---- focus: input goes to the focused window only, so every keyboard step checks it ----

function focusState() {
  return { has_focus: document.hasFocus(), visible: document.visibilityState === "visible" };
}
function showFocus() {
  $("focus").textContent = JSON.stringify(focusState());
}
window.addEventListener("focus", () => (emit({ type: "focus", ...focusState() }), showFocus()));
window.addEventListener("blur", () => (emit({ type: "focus", ...focusState() }), showFocus()));
document.addEventListener("visibilitychange", () => (emit({ type: "focus", ...focusState() }), showFocus()));

// ---- keyboard ----

const mods = (e) => ({ shift: e.shiftKey, ctrl: e.ctrlKey, alt: e.altKey, meta: e.metaKey });
let armPointerLock = null; // the lock options to request on the next key press

function onKey(phase) {
  return (e) => {
    emit({ type: "key", phase, key: e.key, code: e.code, repeat: e.repeat, ...mods(e), caps_lock: e.getModifierState("CapsLock") });
    // Keep combinations from reaching the browser's own shortcuts.
    if (e.ctrlKey || e.altKey || e.metaKey) e.preventDefault();
    // A key press is a user activation, which pointer lock needs: the runner arms the lock,
    // then presses a key on a virtual keyboard.
    if (phase === "down" && armPointerLock) {
      const raw = armPointerLock.raw;
      armPointerLock = null;
      e.preventDefault();
      lockPointer(raw);
    }
  };
}
window.addEventListener("keydown", onKey("down"), true);
window.addEventListener("keyup", onKey("up"), true);
$("text").addEventListener("input", () => emit({ type: "text", value: $("text").value }));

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
  $("mouse").textContent = JSON.stringify({ locked: !!document.pointerLockElement, raw: rawMotion, motion, wheel });
}

async function lockPointer(raw) {
  if (!raw) {
    rawMotion = false;
    return document.body.requestPointerLock().catch((e) => emit({ type: "pointerlock", locked: false, error: String((e && e.message) || e) }));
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
      emit({ type: "pointerlock", locked: false, error: String((e && e.message) || e) });
    }
  }
}
document.addEventListener("pointerlockchange", () => {
  const locked = !!document.pointerLockElement;
  if (locked) motion = { dx: 0, dy: 0 };
  emit({ type: "pointerlock", locked, raw: rawMotion });
  showMouse();
});
document.addEventListener("mousemove", (e) => {
  if (!document.pointerLockElement) return; // the user's own mouse, outside a test
  motion.dx += e.movementX;
  motion.dy += e.movementY;
  later("motion", () => (emit({ type: "motion", total_dx: motion.dx, total_dy: motion.dy, raw: rawMotion }), showMouse()));
});
for (const phase of ["down", "up"]) {
  document.addEventListener("mouse" + phase, (e) => {
    emit({ type: "button", phase, button: e.button, locked: !!document.pointerLockElement });
    if (e.button !== 0) e.preventDefault();
  });
}
document.addEventListener("contextmenu", (e) => e.preventDefault());
document.addEventListener(
  "wheel",
  (e) => {
    e.preventDefault();
    wheel.dx += e.deltaX;
    wheel.dy += e.deltaY;
    wheel.count += 1;
    later("wheel", () => (emit({ type: "wheel", sum_dx: round(wheel.dx), sum_dy: round(wheel.dy), count: wheel.count, mode: e.deltaMode }), showMouse()));
  },
  { passive: false },
);

// ---- gamepad: the API is polled; report each pad whenever anything about it changes ----

let lastPad = {};
function pollPads() {
  for (const gp of navigator.getGamepads ? navigator.getGamepads() : []) {
    if (!gp) continue;
    const snap = {
      type: "gamepad",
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
      $("pad").textContent = JSON.stringify(snap, null, 1);
    }
  }
}
setInterval(pollPads, 16);
window.addEventListener("gamepadconnected", (e) => emit({ type: "gamepad-connected", index: e.gamepad.index, id: e.gamepad.id, mapping: e.gamepad.mapping }));
window.addEventListener("gamepaddisconnected", (e) => emit({ type: "gamepad-disconnected", index: e.gamepad.index, id: e.gamepad.id }));

// ---- camera and microphone ----

let media = [];
function stopMedia() {
  for (const m of media) m.stop();
  media = [];
  $("video").srcObject = null;
}

async function listDevices() {
  const list = await navigator.mediaDevices.enumerateDevices();
  emit({ type: "media-devices", devices: list.map((d) => ({ kind: d.kind, label: d.label })) });
  return list;
}

// Find the input whose label contains one of `match`, waiting for it to appear: a device
// plugged a moment ago can take seconds to reach the browser's list.
async function findInput(kind, match, timeoutMs = 15000) {
  const wanted = (match || []).filter((m) => typeof m === "string" && m).map((m) => m.toLowerCase());
  if (!wanted.length) throw new Error("no label to match");
  const deadline = performance.now() + timeoutMs;
  let unlocked = false;
  for (;;) {
    const list = await navigator.mediaDevices.enumerateDevices();
    // Labels stay empty until the page has been granted that kind of device once.
    if (!unlocked && list.some((d) => d.kind === kind && !d.label)) {
      const s = await navigator.mediaDevices.getUserMedia(kind === "videoinput" ? { video: true } : { audio: true });
      s.getTracks().forEach((t) => t.stop());
      unlocked = true;
      continue;
    }
    const found = list.find((d) => d.kind === kind && wanted.some((w) => d.label.toLowerCase().includes(w)));
    if (found) return found;
    if (performance.now() > deadline) {
      const seen = list.filter((d) => d.kind === kind).map((d) => d.label);
      throw new Error(`no ${kind} labelled like ${JSON.stringify(wanted)}; the browser lists ${JSON.stringify(seen)}`);
    }
    await sleep(250);
  }
}

async function openCamera(cmd) {
  const dev = await findInput("videoinput", cmd.match);
  const stream = await navigator.mediaDevices.getUserMedia({ video: { deviceId: { exact: dev.deviceId } } });
  const video = $("video");
  video.srcObject = stream;
  await video.play();
  const canvas = document.createElement("canvas");
  canvas.width = 32;
  canvas.height = 24;
  const g = canvas.getContext("2d", { willReadFrequently: true });
  const timer = setInterval(() => {
    if (video.readyState < 2) return;
    g.drawImage(video, 0, 0, canvas.width, canvas.height);
    const px = g.getImageData(0, 0, canvas.width, canvas.height).data;
    let r = 0, gr = 0, b = 0;
    for (let i = 0; i < px.length; i += 4) (r += px[i]), (gr += px[i + 1]), (b += px[i + 2]);
    const n = px.length / 4;
    const frame = { type: "camera-frame", label: dev.label, width: video.videoWidth, height: video.videoHeight, r: Math.round(r / n), g: Math.round(gr / n), b: Math.round(b / n) };
    emit(frame);
    $("camera").textContent = JSON.stringify(frame);
  }, 250);
  media.push({ stop: () => (clearInterval(timer), stream.getTracks().forEach((t) => t.stop())) });
  return { label: dev.label, settings: stream.getVideoTracks()[0].getSettings() };
}

async function openMicrophone(cmd) {
  const dev = await findInput("audioinput", cmd.match);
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
    const level = { type: "audio-level", label: dev.label, rms_db: round(20 * Math.log10(rms || 1e-9), 1), peak_hz: Math.round((peak * ctx.sampleRate) / analyser.fftSize) };
    emit(level);
    $("mic").textContent = JSON.stringify(level);
  }, 250);
  media.push({ stop: () => (clearInterval(timer), stream.getTracks().forEach((t) => t.stop()), ctx.close()) });
  return { label: dev.label, sample_rate: ctx.sampleRate, settings: stream.getAudioTracks()[0].getSettings() };
}

// ---- commands ----

function reset() {
  stopMedia();
  if (document.pointerLockElement) document.exitPointerLock();
  armPointerLock = null;
  motion = { dx: 0, dy: 0 };
  wheel = { dx: 0, dy: 0, count: 0 };
  lastPad = {}; // report every pad's state afresh
  $("text").value = "";
  showMouse();
}

async function handle(cmd) {
  switch (cmd.do) {
    case "reset":
      reset();
      return {};
    case "focus-text":
      window.focus();
      $("text").focus();
      return {};
    case "arm-pointer-lock":
      // `raw: false` asks for motion as the OS moves the cursor (pointer speed and
      // acceleration applied) instead of the device's own counts.
      armPointerLock = { raw: cmd.raw !== false };
      return {};
    case "unlock-pointer":
      if (document.pointerLockElement) document.exitPointerLock();
      return {};
    case "camera":
      return openCamera(cmd);
    case "microphone":
      return openMicrophone(cmd);
    case "devices":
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
    const keys = ["KeyQ", "KeyY", "KeyZ", "Comma", "Period", "Slash", "Semicolon", "Quote", "BracketLeft", "Minus"];
    return Object.fromEntries(keys.map((k) => [k, map.get(k) ?? null]));
  } catch {
    return null;
  }
}

async function main() {
  let after;
  for (;;) {
    try {
      after = (await (await fetch("/hello")).json()).after;
      break;
    } catch {
      await sleep(1000);
    }
  }
  $("status").textContent = "connected: waiting for the runner";
  emit({ type: "ready", ua: navigator.userAgent, device_pixel_ratio: devicePixelRatio, keyboard_layout: await layoutSample(), ...focusState() });
  showFocus();
  showMouse();
  for (;;) {
    let commands;
    try {
      commands = await (await fetch(`/command?after=${after}`)).json();
    } catch {
      $("status").textContent = "runner gone";
      await sleep(1000);
      continue;
    }
    for (const cmd of commands) {
      after = cmd.seq;
      $("status").textContent = `running: ${JSON.stringify(cmd)}`;
      try {
        const result = await handle(cmd);
        emit({ type: "done", cmd: cmd.seq, ok: true, result, ...focusState() });
      } catch (e) {
        emit({ type: "done", cmd: cmd.seq, ok: false, error: String((e && e.message) || e), ...focusState() });
      }
      showFocus();
    }
  }
}
main();
