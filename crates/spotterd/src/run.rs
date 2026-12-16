//! The daemon's entry point, run as `spotter daemon` (the app's binary is the daemon too).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use spotter_core::config::Config;
use spotter_core::paths;
use crate::server::{self, Daemon};
use crate::store::Store;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::prelude::*;

/// Spotter daemon: runs work-cycle sessions, keeps the timers, stores everything locally.
#[derive(Parser)]
#[command(name = "spotter daemon", version)]
struct Args {
    /// Unix socket to listen on [env: SPOTTER_SOCKET]
    #[arg(long)]
    socket: Option<PathBuf>,
    /// SQLite database [env: SPOTTER_DB]
    #[arg(long)]
    db: Option<PathBuf>,
    /// Config file; written with the defaults if missing [env: SPOTTER_CONFIG]
    #[arg(long)]
    config: Option<PathBuf>,
}

/// Run the daemon until SIGTERM or ctrl-c. `args` are its command line arguments, after
/// the program name (`--socket`, `--db`, `--config`). `on_ready` runs once the socket is
/// listening, with its path: the app starts its tray icon there.
pub fn main(args: impl IntoIterator<Item = String>, on_ready: impl FnOnce(&Path)) -> Result<()> {
    let args = Args::parse_from(std::iter::once("spotter daemon".to_string()).chain(args));
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run(args, on_ready))
}

async fn run(args: Args, on_ready: impl FnOnce(&Path)) -> Result<()> {
    let log_error = init_logging().err();
    let socket = args.socket.unwrap_or_else(paths::socket_file);
    let db = args.db.unwrap_or_else(paths::database_file);
    let config = args.config.unwrap_or_else(paths::config_file);

    write_default_config(&config)?;
    // Fail fast on a broken config rather than at the next `start`.
    Config::load(&config)?;

    let store = Store::open(&db)?;
    let daemon = Daemon::new(store, config.clone())?;
    let listener = server::bind(&socket)?;
    if let Some(e) = log_error {
        tracing::warn!("not writing a log file: {e:#}");
    }
    tracing::info!(socket = %socket.display(), db = %db.display(), config = %config.display(), "spotterd ready");

    let handle = server::spawn(daemon);
    on_ready(&socket);
    let result = tokio::select! {
        r = server::serve(listener, handle) => r,
        _ = shutdown_signal() => Ok(()),
    };
    let _ = std::fs::remove_file(&socket);
    tracing::info!("spotterd stopped");
    result
}

/// Log files kept: one a day, so a week.
const LOG_DAYS: usize = 7;

/// Log to a daily file in [`paths::log_dir`] (JSON lines, what the Logs window reads) and
/// to stderr: everything on a terminal; under systemd, where stderr is the journal, only
/// warnings and errors. `RUST_LOG` sets the level (default `info`). Without the file,
/// stderr gets everything.
fn init_logging() -> Result<()> {
    use std::io::IsTerminal as _;
    let level = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let file = open_log(&paths::log_dir());
    let stderr_level = if std::io::stderr().is_terminal() || file.is_err() { level() } else { EnvFilter::new("warn") };
    let (file, error) = match file {
        Ok(file) => (Some(file), None),
        Err(e) => (None, Some(e)),
    };
    let file = file.map(|file| {
        tracing_subscriber::fmt::layer()
            .json()
            .flatten_event(true)
            .with_current_span(false)
            .with_span_list(true)
            .with_target(false)
            .with_writer(file)
            .with_filter(level())
    });
    let stderr = tracing_subscriber::fmt::layer().with_target(false).with_writer(std::io::stderr).with_filter(stderr_level);
    tracing_subscriber::registry().with(file).with(stderr).init();
    error.map_or(Ok(()), Err)
}

fn open_log(dir: &Path) -> Result<tracing_appender::rolling::RollingFileAppender> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    // Window titles and URLs: for this user only.
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("spotterd")
        .filename_suffix("log")
        .max_log_files(LOG_DAYS)
        .build(dir)
        .with_context(|| format!("opening a log file in {}", dir.display()))
}

fn write_default_config(path: &Path) -> Result<()> {
    if path.exists() {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = format!(
        "# Spotter config. Every setting is optional; delete anything to get the default back.\n\
         # Changes apply to the next session started.\n\
         # Durations accept e.g. \"30m\", \"1h 15m\", \"90s\".\n\
         # default_cycles = 6\n\n{}\n{JUDGE_EXAMPLE}\n{BROWSER_EXAMPLE}",
        Config::default().to_toml()
    );
    std::fs::write(path, text).with_context(|| format!("writing default config to {}", path.display()))?;
    tracing::info!(path = %path.display(), "wrote default config");
    Ok(())
}

/// The judge, off by default; the settings window (or uncommenting this) turns it on.
const JUDGE_EXAMPLE: &str = "\
# AI judge: every `interval` of work, the windows you had in front (app, title, minutes)
# go with your session and cycle answers to an OpenAI-compatible server, which says
# whether you're on track, stuck or distracted. Off unless enabled.
# [judge]
# enabled = true
# endpoint = \"http://localhost:11434/v1\"   # Ollama
# model = \"llama3.2\"
# api_key = \"...\"                          # if the server needs one
# interval = \"5m\"
# notify = true
# think = false                            # true lets reasoning models think first (slow)
";

/// The browser extension's block list; these are the defaults.
const BROWSER_EXAMPLE: &str = "\
# Browser extension (extension/ in the Spotter repo): sites blocked while you work,
# subdomains included. `block = []` blocks nothing.
# [browser]
# block = [\"youtube.com\", \"reddit.com\"]
";

async fn shutdown_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let mut term = signal(SignalKind::terminate()).expect("installing SIGTERM handler");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = term.recv() => {}
    }
}
