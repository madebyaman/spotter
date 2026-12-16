# Spotter

Ultraworking-style work cycles: session prep → (cycle prep → work → review → break)×N → debrief.
One app, `spotter`: its daemon (`spotter daemon`, started at login) keeps the state and the timers,
stores everything in SQLite and puts Spotter in the tray; `spotter` opens the window. The `spot` CLI
drives it from a terminal.

## Install

```sh
scripts/install.sh            # downloads the latest release and installs it
```

or, from a release tarball, `tar xzf spotter-linux-x86_64.tar.gz && spotter-linux-x86_64/install.sh`.
It installs for your user only: `spotter`, `spot` and `spotter-native-host` in `~/.local/bin`, Spotter
in the app launcher, the daemon as a systemd user unit started with every login (a LaunchAgent on
macOS), and the browser extension in `~/.local/share/spotter/extension`. `install.sh --uninstall`
removes it all and keeps your data and config.

To cut a release: `scripts/package.sh` builds `dist/spotter-<os>-<arch>.tar.gz`, and
`scripts/package.sh --publish` also uploads it as GitHub release `v<version>` (bump `version` in
`Cargo.toml` first).

## Crates

| crate            | what                                                                                         |
|------------------|----------------------------------------------------------------------------------------------|
| `spotter-core`   | Config, state machine, wire protocol. Pure: no I/O, no async, time passed in. All the logic and most tests live here. |
| `spotter-client` | Blocking `std` client for the socket (request/response and subscriptions). Executor-agnostic, for the CLI and the future GPUI app. |
| `spotterd`       | The daemon, as a library: a tokio actor that owns the state and the SQLite store, plus the Unix socket server. Also runs the AI judge. Runs as `spotter daemon`. |
| `spot`           | CLI.                                                                                          |
| `spotter-tray`   | macOS menu bar item: countdown and cycle, an orange dot in overtime, a menu to move on/pause (or open the window when a form is next). |
| `spotter-native-host` | Bridge between the browser extension (`extension/`) and spotterd, over native messaging. |
| `spotter-ui`     | The `spotter` binary. `spotter daemon` runs the daemon and, on Linux, the tray icon. `spotter` is the GPUI window (`spot open`): a sidebar with Now (a start page when idle; the target over a countdown while working; the current questions as a form), Today, History (week / month / year) and Inbox, and a report per session (copy as Markdown, or delete). Built on gpui-kit, themed from the live OS theme by native-theme-gpui (macOS, GNOME/Adwaita, KDE/Breeze; follows light/dark). Wayland app_id `spotter`. |

## Usage

```sh
spot start --cycles 6      # or omit --cycles for an open-ended session
spot answer                # walk through the current questions, then move on
spot                       # status
spot next                  # stop working / end the break / ...
spot pause | spot resume
spot cycles 4              # change the plan ("none" = open-ended)
spot durations --work 50m --break 10m   # this session's lengths, from the next timer on
spot end                   # wrap up (working → review → debrief)
spot watch                 # follow events live (rings the bell on time-up)
spot open                  # the window: Now, Today, History, Inbox
spot report [day|week|month]   # what got done, as Markdown
spot note "look up X"      # park a thought in the distraction inbox
spot inbox [--clear ID|all]   # list (or clear) parked thoughts
spot capture               # the floating capturer (bind it to a key)
spot settings              # session defaults and the AI judge
spot logs [--dir]          # the logs window (or print where the log files are)
spot status --json         # the raw snapshot, for scripts
```

**Timers never move you on.** When work time runs out, you get a desktop notification (and a `time_up`
event) and the cycle carries on in overtime until you run `spot next`. The same goes for breaks. Prep, review and debrief are untimed, and the
break timer starts only after the review.

Building `spotter-ui` needs Rust 1.100+ (native-theme-gpui's MSRV). gpui-kit stays on 0.13 until
native-theme-gpui supports 1.x. On Fedora, GPUI needs the usual build deps (`libxkbcommon-devel`,
`wayland-devel`, `vulkan-loader-devel`, `fontconfig-devel`, ...).

## AI judge

Optional, off until you turn it on. During a work cycle, Spotter notes the app and window title in front
every 5 seconds. Every few minutes of work (5 by default; pauses don't count), it folds the latest stretch
into a short table (app, title, minutes) and sends it, with your session and cycle prep answers, to an
OpenAI-compatible server. The model answers with a JSON-schema verdict, `on_track`, `stuck` or
`distracted`, plus a short note: cheering you on, calling out the distraction by name, or suggesting a
way to get unstuck. The note shows as a desktop notification and in the window (`spot status` too).

After a minute with no keyboard or mouse input, samples say `(away)` instead of the window, so the judge
knows you stepped away rather than reading one page for ten minutes. On Linux this comes from the
compositor (Wayland `ext-idle-notify-v1`; idle inhibitors such as a fullscreen video count as present).
Spotter only reads idle state; it never locks the screen.

Nothing is sampled on breaks, during prep or review, while paused, or with the judge off. Activity and
verdicts stay in the local database (`activity` and `verdicts` tables); the server only sees each
check-in's summary.

Set it up in the settings window (`spot settings`; on macOS Spotter → Settings…, ⌘,; on Linux the
Preferences button, Ctrl+,) or in `config.toml`:

```toml
[judge]
enabled = true
endpoint = "http://localhost:11434/v1"   # Ollama; any OpenAI-compatible server works
model = "llama3.2"
# api_key = "..."                        # sent as a bearer token, if set
interval = "5m"
notify = true
think = false                            # true lets reasoning models (qwen3, deepseek-r1) think first
sharpen = true                           # check cycle targets at cycle prep (below)
```

For Ollama: `ollama pull llama3.2` (or any model that follows JSON schemas well), then "Test
Connection" in the settings. Thinking is off by default (`reasoning_effort: "none"`): on a local
reasoning model like `qwen3.5:9b` that takes a check-in from about a minute to well under a second. Seeing the window needs **Hyprland** on Linux (spotterd asks its socket;
as a systemd service it finds the running instance on its own) or, on **macOS**, permission for `spotter`
(or the terminal running it) to control System Events, plus Accessibility for window titles.

### Target sharpener

With the judge on (and `sharpen = true`, the default), Spotter checks each cycle's target at cycle
prep: the same model reads it, with your session plan and the cycle length, and decides whether it has
a concrete done-condition, i.e. whether you'll be able to say yes or no to "did I hit it?". A vague
target ("work on the README") gets a short question and a suggested rewrite ("Draft the README intro,
about 300 words"). The window shows it under the target with a "Use suggestion" button, `spot status`
prints it and `spot answer` offers it. It's advisory: you can always start anyway. The window sends the
target as soon as you leave the field, so the check runs while you answer the rest.

## Reports and history

Everything a session records stays in the database, and the window reads it back. **Today** lists
any day's cycles: each target with how it went (the first cycle review answer: yes / half / no),
minutes worked and overtime, and what the AI judge said; click a cycle for its prep and review
answers. **History** shows a week, month or year: focused time per day (or month), the share of
targets hit, the judge's check-ins, and the sessions. A session's report has its plan, cycles and
debrief, a button to copy it as Markdown and one to delete it (for test runs; a running session
can't be deleted). `spot report` prints the same as Markdown.

When idle, the start page offers the last session's missed and half-done targets: pick one and it
goes into the next cycle's target.

## Distraction inbox

Park a stray thought without leaving the cycle: `spot note "reply to Sam"` in a terminal, or the
capturer, a small launcher-style box: type, Enter parks it and closes, Esc closes. It lists what's
parked, each with a clear button. Thoughts stay until you clear them (they're not tied to a session),
and the window shows them on breaks, at the debrief and when idle.

On Hyprland, bind it to a key:

```ini
bind = SUPER, N, exec, spot capture
```

On Wayland the capturer is a layer-shell overlay (namespace `spotter-capture`): it floats above
everything, keeps the keyboard until closed and needs no window rules (`layerrule`s like
`blur, spotter-capture` apply if you want them). Without layer shell it opens as a normal window with
app_id `spotter-capture`. A second press while it's open does nothing.

## Logs

spotterd keeps a log of what it's doing: phase changes, the front window as it changes, the tab the
browser extension reports, and every judge or target-check call with its full system prompt, prompt
and reply (never the API key). Each line inside a cycle is tagged with it, like a request id. The
native host logs the extension connecting and losing spotterd.

Open them with `spot logs` (on macOS Spotter → Logs, ⇧⌘L; on Linux the Logs button, Ctrl+Shift+L).
The window shows the last two days, follows new lines while scrolled to the bottom, filters by text and
level, and shows a whole line (the prompts, the reply) when you click it.

They're JSON lines, one file a day per program, a week kept (a few MB at most), in
`~/.local/state/spotter/logs`. `RUST_LOG=debug` logs more. Under systemd the journal gets only
warnings and errors; in a terminal spotterd prints everything too.

## Browser extension

`extension/` is a Chrome extension (Chromium, Brave, Edge and Vivaldi too). While you work it blocks
distracting sites (YouTube and Reddit by default) with a page showing the time left and your cycle's
target, and it tells Spotter which site is in front, so the judge sees `Some video · youtube.com`
rather than just the browser. Its badge counts down the minutes. Breaks unblock everything.

`install.sh` registers the native host; then chrome://extensions → Developer mode → Load unpacked →
`~/.local/share/spotter/extension` (or `extension/` in a checkout).

```toml
[browser]
block = ["youtube.com", "reddit.com"]   # subdomains included; read again at each cycle
```

See [`extension/README.md`](extension/README.md).

## Tray

`spotter daemon` puts Spotter in the tray (a StatusNotifierItem: Waybar's `tray` module, KDE, GNOME
with AppIndicator support...). The icon is Spotter's mark in plain white. Its tooltip has the
status (`12:34 · 2/6`, the phase, when the timer ends), and its menu moves on, pauses, ends the session, parks a thought and opens
the window or settings. Left click opens the window; middle click moves on (or opens the window when
the next step is a form).

**macOS**: run `spotter-tray` for the menu bar item (add it to Login Items to start it with the Mac).

## Running on Fedora + Hyprland

`scripts/install.sh` sets it all up: the `spotter.service` user unit (in `contrib/`) starts
`spotter daemon` with `graphical-session.target`. Started that way, it finds Hyprland's socket
(windows) and the Wayland socket (idle) even without `HYPRLAND_INSTANCE_SIGNATURE`/`WAYLAND_DISPLAY`,
and retries until the compositor is up. Notifications go through the freedesktop service (swaync,
mako, dunst...). The tray icon needs Waybar's `tray` module. `systemctl --user status spotter`,
`spot logs` (or `journalctl --user -u spotter` for warnings and errors).

From a checkout, without installing: `cargo build`, then `target/debug/spotter daemon` and
`target/debug/spot`. The window starts the daemon itself if it isn't running.

## Files

| what   | default                                    | override         |
|--------|--------------------------------------------|------------------|
| config | `~/.config/spotter/config.toml` (written with defaults on first run; changes apply to the next session, `[judge]` to its next check; the settings window edits it in place, comments kept) | `SPOTTER_CONFIG` |
| data   | `~/.local/share/spotter/spotter.db`        | `SPOTTER_DB`     |
| socket | `$XDG_RUNTIME_DIR/spotter/spotter.sock`, else `~/.local/state/spotter/spotter.sock` | `SPOTTER_SOCKET` |
| logs   | `~/.local/state/spotter/logs` (`spotterd.<date>.log`, `native-host.<date>.log`; a week kept) | `SPOTTER_LOG_DIR` |

## Protocol (for UIs)

Newline-delimited JSON over the socket, one response per request:

```json
{"cmd":"start","cycles":6}     {"cmd":"answer","question_id":"goal","value":"..."}
{"cmd":"next"}  {"cmd":"pause"}  {"cmd":"resume"}  {"cmd":"set_cycles","cycles":null}  {"cmd":"end"}
{"cmd":"status"}               {"cmd":"subscribe"}
{"cmd":"get_settings"}         {"cmd":"set_settings","settings":{...}}    {"cmd":"check_judge","judge":{...}}
{"cmd":"browser_tab","url":"...","title":"..."}
{"cmd":"note","text":"..."}    {"cmd":"clear_notes","id":3}   {"cmd":"clear_notes"}   (all)
```

Responses are `{"type":"ok","snapshot":{...}}` or `{"type":"error","message":"..."}`. After `subscribe`, the
connection also receives `{"type":"update","events":[...],"snapshot":{...}}` on every change.
Settings requests answer `{"type":"settings","settings":{...},"config_path":"..."}`; `check_judge` answers
`{"type":"judge_check","ok":true,"message":"..."}`. The snapshot carries the phase, the current questions with their answers, `next_phase` and the timer's
`ends_at`, so a UI renders it as-is and counts down locally, and while working (or reviewing) with the judge
on, `judge`: the latest verdict, whether a check is in flight, and the last error. While working, `browser`
lists the sites to block (`block`) and the cycle's `target`. During cycle prep with the sharpener on,
`target_check` holds its verdict on the target. `notes` lists the inbox, in every phase.

## Storage

`events` is the append-only source of truth: on startup the daemon replays the open session's events, so a
crash or reboot mid-cycle loses nothing. `sessions`, `cycles` and `answers` are projections updated in the
same transaction, ready to query. `notes` (the inbox) sits outside the event log: parked thoughts
belong to no session.
