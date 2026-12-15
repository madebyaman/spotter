# Spotter

Ultraworking-style work cycles: session prep → (cycle prep → work → review → break)×N → debrief.
A background daemon keeps the state and the timers and stores everything in SQLite. The `spot` CLI drives it.

## Crates

| crate            | what                                                                                         |
|------------------|----------------------------------------------------------------------------------------------|
| `spotter-core`   | Config, state machine, wire protocol. Pure: no I/O, no async, time passed in. All the logic and most tests live here. |
| `spotter-client` | Blocking `std` client for the socket (request/response and subscriptions). Executor-agnostic, for the CLI and the future GPUI app. |
| `spotterd`       | tokio daemon: an actor that owns the state and the SQLite store, plus the Unix socket server.        |
| `spot`           | CLI.                                                                                          |

## Usage

```sh
cargo install --path crates/spotterd && cargo install --path crates/spot
spotterd &                 # Fedora: see contrib/spotterd.service

spot start --cycles 6      # or omit --cycles for an open-ended session
spot answer                # walk through the current questions, then move on
spot                       # status
spot next                  # stop working / end the break / ...
spot pause | spot resume
spot cycles 4              # change the plan ("none" = open-ended)
spot end                   # wrap up (working → review → debrief)
spot watch                 # follow events live (rings the bell on time-up)
spot status --json         # e.g. for a Waybar custom module
```

**Timers never move you on.** When work time runs out, you get a `time_up` event and the cycle carries on
in overtime until you run `spot next`. The same goes for breaks. Prep, review and debrief are untimed, and the
break timer starts only after the review.

## Files

| what   | default                                    | override         |
|--------|--------------------------------------------|------------------|
| config | `~/.config/spotter/config.toml` (written with defaults on first run; changes apply to the next session) | `SPOTTER_CONFIG` |
| data   | `~/.local/share/spotter/spotter.db`        | `SPOTTER_DB`     |
| socket | `$XDG_RUNTIME_DIR/spotter/spotter.sock`, else `~/.local/state/spotter/spotter.sock` | `SPOTTER_SOCKET` |

## Protocol (for UIs)

Newline-delimited JSON over the socket, one response per request:

```json
{"cmd":"start","cycles":6}     {"cmd":"answer","question_id":"goal","value":"..."}
{"cmd":"next"}  {"cmd":"pause"}  {"cmd":"resume"}  {"cmd":"set_cycles","cycles":null}  {"cmd":"end"}
{"cmd":"status"}               {"cmd":"subscribe"}
```

Responses are `{"type":"ok","snapshot":{...}}` or `{"type":"error","message":"..."}`. After `subscribe`, the
connection also receives `{"type":"update","events":[...],"snapshot":{...}}` on every change.
The snapshot carries the phase, the current questions with their answers, `next_phase` and the timer's
`ends_at`, so a UI renders it as-is and counts down locally.

## Storage

`events` is the append-only source of truth: on startup the daemon replays the open session's events, so a
crash or reboot mid-cycle loses nothing. `sessions`, `cycles` and `answers` are projections updated in the
same transaction, ready to query.
