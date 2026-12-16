# AGENTS.md

Spotter: Ultraworking-style work cycles in Rust. Read `README.md` for usage and the protocol.

## Layout

- `crates/core`: config, state machine (`state.rs`), wire protocol, judge prompt/summary, target sharpener (`sharpen.rs`), reports and their totals (`report.rs`). Pure: no I/O, no clock (time is passed in). Most logic and tests live here.
- `crates/spotterd`: tokio daemon, as a library (`run.rs` is its entry point; it runs as `spotter daemon`). One actor (`server.rs`) owns state, SQLite (`store.rs`), timers, activity sampling (`activity.rs`, idle in `idle.rs`), notifications and the AI judge. It never locks the screen.
- `crates/client`: blocking socket client, shared by the CLI, window and tray.
- `crates/native-host`: `spotter-native-host`, the native messaging bridge from the browser extension to the socket (and its `install`).
- `extension/`: Chrome MV3 extension, plain JS. Pure logic in `lib/rules.js`, tested with `node --test extension/test/*.test.mjs`. Its ID is pinned by `key` in `manifest.json`; the host allows only that ID.
- `crates/spot`: CLI. `crates/spotter-ui`: the `spotter` binary: `spotter daemon` (the daemon plus the Linux tray icon, `tray.rs`, a StatusNotifierItem via ksni) and the GPUI window (`app.rs` the sidebar shell; pages in `now.rs`, `reports.rs`, `inbox.rs`) + settings + logs viewer (`logs.rs`) + the inbox capturer (`capture.rs`, a layer-shell overlay on Wayland). `crates/spotter-tray`: macOS menu bar.

## Commands

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets   # keep it warning-free
```

Isolated dev run: set `SPOTTER_SOCKET`, `SPOTTER_DB`, `SPOTTER_CONFIG`, `SPOTTER_LOG_DIR` to temp paths, then run `target/debug/spotter daemon` and `target/debug/spot`.

Packaging: `scripts/package.sh [--publish]` builds the release tarball (and publishes a GitHub release); `scripts/install.sh` installs one for the user (systemd unit, desktop entry, icon from `assets/`, `contrib/`).

## Rules

- Timers never advance phases on their own; prep, review and debrief are untimed.
- Keep `core` pure. Every state change is an event: persist, then apply, then broadcast.
- Target is Fedora + Hyprland; macOS only needs to work.
- UI must look native per OS: use `native-theme-gpui` geometry/widgets (see `spotter-ui/src/widgets.rs`), not custom styling. Stay on gpui-kit 0.13 until native-theme-gpui supports 1.x. Needs Rust 1.100+.
- `[browser]` (block list) is read live like `[judge]`: at start, each work cycle and on settings save.
- Judge settings (`[judge]` in config) are read live and must never enter the event log (they can hold an API key).
- Logs: spotterd and the native host write JSON lines (`tracing`, daily files, a week kept) to `paths::log_dir()`; `logs.rs` reads them. Log what helps someone see what the app is doing (captured windows, tabs, judge prompts and replies, at `info`), never the API key.
- The distraction inbox (`notes` table) is not session state: it is stored outside the event log and outlives sessions.
- Tests: few, simple, minimal. Test only core behavior that would be costly to break (the state machine's rules, replay, blocking, one socket round trip). Don't add a test for every change, helper, message string or edge case, and prefer extending an existing test to adding a new one. Delete tests that stop earning their keep.
