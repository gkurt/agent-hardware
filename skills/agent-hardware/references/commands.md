# Sessions and scripting

## Sessions

Each session has its own set of devices and its own daemon. Pick a session with
`--session <name>`, or set `AGENT_HARDWARE_SESSION`. Stopping a session unplugs its devices.

## batch

`batch '<json>'` runs several commands in order, in one call. You can also pass the JSON on
stdin. The result holds each command's envelope in `data.results`.

The batch is ok only if every command was. Otherwise its error names the first command that
failed, in `details.index`. The remaining commands still run, unless you pass `--bail`.

## wait

`wait <ms>` sleeps for that many milliseconds.

`wait <id> --until <path>` checks `get <id>` again and again until a value holds. The path
points into what `get` returns, such as `observed.mode` or `os.event_nodes.0`.

- With a path alone, it waits until the value is set: not null, false, 0 or empty.
- With `<path>=<value>` or `<path>!=<value>`, it waits until the value matches, or stops
  matching. Strings compare as text. Anything else compares as JSON, such as `true` or `3`.

If the time runs out, it fails with `TIMEOUT`, and `details.value` has the last value it saw.
The default limit is 10000 ms.

## timeline

`timeline` shows the session's history since the daemon started. It keeps the newest 10,000
entries. There are two kinds of entry:

- `by: "os"`: a value in `observed` changed. The entry has `path`, `from` and `to`. Examples
  are `leds.caps_lock`, `rumble.left`, `open`, `line`, `mode`, `volume_db` and
  `waiting_for_touch`.
- `by: "agent"`: you ran a command on a device. The entry has `command`, `args`, and `error`
  if it failed. It is logged when the command starts, so its effects come after it.

`ms` counts from the daemon's start, which is `start_unix_ms`.

The daemon checks `observed` every 20 ms, so it can miss a change shorter than that.
Counters, such as bytes, frames, reports, a printer's IPP requests, a scanner's eSCL requests and the GPS fix, are left
out. `get` has those.

To see only what happened later, pass the reply's `next` as `--since`. `dropped` counts the
entries lost to the 10,000 limit. A device's history stays after it is unplugged.

## mcp

`mcp` serves every command as an MCP tool over stdio. A command with two words becomes one
tool name: `vm start` is `vm_start`.

A tool takes the command's arguments by name. Flags use underscores, so `--hold-ms` is
`hold_ms`. Positional arguments use their names too: `type` takes `text`. Each tool returns
the command's envelope. When the envelope is not ok, the tool result has `isError` set.
