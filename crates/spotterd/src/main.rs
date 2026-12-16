use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use spotter_core::config::Config;
use spotter_core::paths;
use spotterd::server::{self, Daemon};
use spotterd::store::Store;
use tracing_subscriber::EnvFilter;

/// Spotter daemon: runs work-cycle sessions, keeps the timers, stores everything locally.
#[derive(Parser)]
#[command(version)]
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

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .with_target(false)
        .init();

    let args = Args::parse();
    let socket = args.socket.unwrap_or_else(paths::socket_file);
    let db = args.db.unwrap_or_else(paths::database_file);
    let config = args.config.unwrap_or_else(paths::config_file);

    write_default_config(&config)?;
    // Fail fast on a broken config rather than at the next `start`.
    Config::load(&config)?;

    let store = Store::open(&db)?;
    let daemon = Daemon::new(store, config.clone())?;
    let listener = server::bind(&socket)?;
    tracing::info!(socket = %socket.display(), db = %db.display(), config = %config.display(), "spotterd ready");

    let handle = server::spawn(daemon);
    let result = tokio::select! {
        r = server::serve(listener, handle) => r,
        _ = shutdown_signal() => Ok(()),
    };
    let _ = std::fs::remove_file(&socket);
    tracing::info!("spotterd stopped");
    result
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
