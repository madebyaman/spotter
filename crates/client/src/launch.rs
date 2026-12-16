//! Start the Spotter window from another client (`spot open`, the bars).

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const UI: &str = "spotter";

/// Launch `spotter` (the window) detached: from next to the running binary (as `cargo install` and
/// `cargo build` both lay them out), else from `PATH`. `socket` is passed on as
/// `SPOTTER_SOCKET` when given.
pub fn open_window(socket: Option<&Path>) -> Result<(), String> {
    launch(socket, &[])
}

/// Launch `spotter --settings`: the settings window on its own.
pub fn open_settings(socket: Option<&Path>) -> Result<(), String> {
    launch(socket, &["--settings"])
}

/// Launch `spotter --logs`: the logs window on its own.
pub fn open_logs(socket: Option<&Path>) -> Result<(), String> {
    launch(socket, &["--logs"])
}

/// Launch `spotter --capture`: the floating capturer for the distraction inbox.
pub fn open_capture(socket: Option<&Path>) -> Result<(), String> {
    launch(socket, &["--capture"])
}

/// Launch `spotter daemon` detached, for when it isn't running yet.
pub fn start_daemon(socket: Option<&Path>) -> Result<(), String> {
    launch(socket, &["daemon"])
}

fn launch(socket: Option<&Path>, args: &[&str]) -> Result<(), String> {
    let beside = std::env::current_exe().map(|exe| exe.with_file_name(UI));
    let program = match beside {
        Ok(path) if path.is_file() => path,
        _ => PathBuf::from(UI),
    };
    let mut command = Command::new(&program);
    command.args(args);
    if let Some(socket) = socket {
        command.env("SPOTTER_SOCKET", socket);
    }
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    {
        // Own process group, so the window outlives a ctrl-c in the launching terminal.
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    // Reap it when it exits: from a long-lived launcher (the window starting the daemon), an
    // unwaited child would linger as a zombie.
    let reap = |mut child: std::process::Child| {
        std::thread::spawn(move || child.wait());
    };
    command.spawn().map(reap).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{UI} isn't installed; see `scripts/install.sh`"),
        _ => format!("could not start {}: {e}", program.display()),
    })
}
