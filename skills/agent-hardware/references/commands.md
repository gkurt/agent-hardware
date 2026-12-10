# Sessions and scripting

## Sessions

`--session <name>` (or `AGENT_HARDWARE_SESSION`) keeps a separate set of devices, each session
with its own daemon. Stopping a session unplugs its devices.

## batch

`batch '<json>'` (or the JSON on stdin) runs commands in order in one call and returns each
envelope in `data.results`. It is ok only if all were; otherwise its error names the first
that failed (`details.index`), the rest having run unless `--bail`.

## wait

`wait <ms>` sleeps. `wait <id> --until <path>[=|!=<value>]` polls what `get` returns
(`observed.mode`, `os.event_nodes.0`) until it holds. A path alone waits for a value that is
set (not null, false, 0 or empty); a string compares as itself, anything else as JSON
(`true`, `3`). It fails `TIMEOUT` (default 10000 ms) with the last value in `details.value`.

## timeline

The session's history since the daemon started (the newest 10,000 entries):

- `by: "os"`: a value of `observed` that changed (`path`, `from`, `to`: `leds.caps_lock`,
  `rumble.left`, `open`, `line`, `mode`, `volume_db`, `waiting_for_touch`, ...).
- `by: "agent"`: a command that acts on a device (`command`, `args`, `error` if it failed),
  logged as it starts, so its effects come after it.

`ms` counts from the daemon's start (`start_unix_ms`). `observed` is sampled every 20 ms, so
a change shorter than that can be missed; counters (bytes, frames, reports, the GPS fix) are
left out, as `get` has them. Pass the reply's `next` as `--since` for what came after;
`dropped` counts entries lost to the limit. A device's history stays after it is unplugged.

## mcp

`mcp` serves every command as an MCP tool over stdio (`vm start` is `vm_start`). A tool takes
the command's arguments by name (`hold_ms`, not `--hold-ms`; `type` takes `text`) and
returns its envelope, with `isError` when not ok.
