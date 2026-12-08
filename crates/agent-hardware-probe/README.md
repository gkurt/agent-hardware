# agent-hardware-probe

End-to-end checks from an app's side. A web page reports what a browser sees of each virtual
device (key events, pointer motion, the Gamepad API, camera frames, microphone levels). The
runner plugs and drives devices through the `agent-hardware` CLI, as an agent would, and
checks those reports. The page is plain HTML and JavaScript and the runner is std Rust, so
the same scenarios run on Linux, Windows and macOS.

```sh
cargo build                                    # the CLI and the probe, side by side
agent-hardware-probe list                      # the scenarios
agent-hardware-probe run                       # all of them, on every available backend
agent-hardware-probe run --only camera --via dshow
agent-hardware-probe run --file my-scenario.json    # a scenario under development
agent-hardware-probe serve --open              # the page alone, its events on stdout
```

`run` launches Chrome, Chromium or Edge (`--browser` to choose; `--no-browser` to open the
page yourself, e.g. in Safari) with a throwaway profile and camera/microphone prompts
auto-granted, never Chrome's fake devices. Each run gets its own daemon session, stopped
afterwards. Lines go to stderr; a JSON report goes to stdout; the exit code is 1 if a run
failed.

**Keyboard and mouse input is real input.** It goes to the foreground window. Windows keeps a
newly opened window behind the one you are using, so click the probe window when it opens and
leave the keyboard alone until it closes. Each scenario first presses Shift alone (up to four
times, saying so) and types only once the page has seen it, so input meant for the probe never
reaches another window. An `expect` step's `tries` re-runs the `run` step before it.

## Scenarios

`scenarios/*.json`, built into the binary. A scenario names the `kind` under test and runs
once per backend that `status` reports for that kind (`via` narrows them). Each step is one
of:

| step | does |
|---|---|
| `{"plug": "<kind>", "as": "<alias>", "args": [...]}` | plugs a device; `{run}` in an argument becomes a word unique to the run |
| `{"run": ["<command>", "$alias", ...]}` | runs a CLI command; `$alias` is the device's id, `$alias.a.b` a field of what `plug` returned |
| `{"page": {"do": "<command>", ...}}` | asks the page to do something (`focus-text`, `arm-pointer-lock`, `camera`, `microphone`, `reset`) and waits for it |
| `{"expect": <pattern>, "timeout_ms": n}` | waits for a page event matching the pattern, after the last plug, run or page step |

A pattern matches an event when each of its keys matches. Operators: `$gt`, `$lt`,
`$near: [target, tolerance]`, `$contains` (substring, or array element), `$any: [patterns]`.
A step's `hint` is added to its failure message. `skip: {"wsl": "why"}` skips a scenario in
an environment; `fresh_browser: "why"` gives it a newly launched browser.

## What it found (2026-12-08, Windows 11, Chrome 158)

- USB cameras, microphones and speakers lost "agent-hardware" from their names, which come
  from iProduct alone; fixed.
- `plug keyboard` and `plug mouse` returned before kbdhid or mouhid started, so the first
  input was lost; fixed.
- `type` assumed a US layout, so on a Turkish Q host "Hello, World!" arrived as
  "Helloö World!". It now types through the host's layout and has a Turkish Q table, checked
  character by character in Chrome.
- Chrome reports raw pointer-lock motion at twice the counts that Raw Input reads.
- Chrome ignores an XInput pad that is plugged in after a HID gamepad left the same browser.
