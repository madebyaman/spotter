//! Default file locations. XDG-style on both Linux and macOS (no `~/Library`), each
//! overridable by an environment variable so tests and dev runs can be isolated.
//!
//! | what   | override          | default                                                        |
//! |--------|-------------------|----------------------------------------------------------------|
//! | config | `SPOTTER_CONFIG`  | `$XDG_CONFIG_HOME/spotter/config.toml` (`~/.config/...`)       |
//! | db     | `SPOTTER_DB`      | `$XDG_DATA_HOME/spotter/spotter.db` (`~/.local/share/...`)     |
//! | socket | `SPOTTER_SOCKET`  | `$XDG_RUNTIME_DIR/spotter/spotter.sock`, else `$XDG_STATE_HOME/spotter/spotter.sock` (`~/.local/state/...`) |
//! | logs   | `SPOTTER_LOG_DIR` | `$XDG_STATE_HOME/spotter/logs` (`~/.local/state/...`)          |

use std::env;
use std::path::PathBuf;

fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    match env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(fallback),
    }
}

fn override_or(var: &str, default: impl FnOnce() -> PathBuf) -> PathBuf {
    match env::var_os(var) {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => default(),
    }
}

pub fn config_file() -> PathBuf {
    override_or("SPOTTER_CONFIG", || xdg("XDG_CONFIG_HOME", ".config").join("spotter/config.toml"))
}

pub fn database_file() -> PathBuf {
    override_or("SPOTTER_DB", || xdg("XDG_DATA_HOME", ".local/share").join("spotter/spotter.db"))
}

pub fn socket_file() -> PathBuf {
    override_or("SPOTTER_SOCKET", || {
        // XDG_RUNTIME_DIR is set on Fedora (systemd); macOS has no equivalent, so fall
        // back to the state dir. Keep the path short: macOS caps socket paths at 104 bytes.
        let dir = match env::var_os("XDG_RUNTIME_DIR") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => xdg("XDG_STATE_HOME", ".local/state"),
        };
        dir.join("spotter/spotter.sock")
    })
}

/// Where spotterd and the native host write their logs, and the Logs window reads them.
pub fn log_dir() -> PathBuf {
    override_or("SPOTTER_LOG_DIR", || xdg("XDG_STATE_HOME", ".local/state").join("spotter/logs"))
}
