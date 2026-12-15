//! The daemon: one actor task owns the state and the store; connection tasks forward
//! requests to it and relay updates to subscribers.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::Utc;
use spotter_core::config::Config;
use spotter_core::protocol::{Request, Response, Snapshot};
use spotter_core::state::{self, Command, Event, State};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::MissedTickBehavior;

use crate::store::Store;

/// How often timers are checked. Wall-clock based, so sleep/suspend can't skew them.
const TICK: Duration = Duration::from_secs(1);

pub struct Daemon {
    state: State,
    store: Store,
    config_path: PathBuf,
    updates: broadcast::Sender<Response>,
}

type Job = (Request, oneshot::Sender<Response>);

impl Daemon {
    /// Restores any open session from the store.
    pub fn new(store: Store, config_path: PathBuf) -> Result<Daemon> {
        let events = store.open_session_events().context("loading the open session")?;
        let state = State::replay(&events);
        if let Some(s) = &state.session {
            tracing::info!(session = %s.id, phase = %s.phase, cycle = s.cycle, "restored session");
        }
        let (updates, _) = broadcast::channel(256);
        Ok(Daemon { state, store, config_path, updates })
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot::of(&self.state, Utc::now())
    }

    fn handle(&mut self, request: Request) -> Response {
        match self.try_handle(request) {
            Ok(snapshot) => Response::Ok { snapshot },
            Err(e) => Response::Error { message: format!("{e:#}") },
        }
    }

    fn try_handle(&mut self, request: Request) -> Result<Snapshot> {
        let command = match request {
            Request::Status | Request::Subscribe => return Ok(self.snapshot()),
            Request::Start { cycles } => {
                // Read the config fresh so edits apply to the next session.
                let config = Config::load(&self.config_path)?;
                Command::Start {
                    session_id: uuid::Uuid::now_v7().to_string(),
                    planned_cycles: cycles.or(config.default_cycles),
                    config,
                }
            }
            Request::Answer { question_id, value } => Command::Answer { question_id, value },
            Request::Next => Command::Next,
            Request::Pause => Command::Pause,
            Request::Resume => Command::Resume,
            Request::SetCycles { cycles } => Command::SetPlannedCycles(cycles),
            Request::SetDurations { work_secs, break_secs } => Command::SetDurations { work_secs, break_secs },
            Request::End => Command::End,
        };
        let events = state::handle(&self.state, &command, Utc::now())?;
        self.commit(events)?;
        Ok(self.snapshot())
    }

    fn tick(&mut self) {
        let events = state::tick(&self.state, Utc::now());
        if !events.is_empty()
            && let Err(e) = self.commit(events)
        {
            tracing::error!("failed to record timer event: {e:#}");
        }
    }

    /// Persist, then apply, then notify. If persisting fails the state is untouched.
    fn commit(&mut self, events: Vec<Event>) -> Result<()> {
        let session_id = match (&self.state.session, events.first().map(|e| &e.kind)) {
            (Some(s), _) => s.id.clone(),
            (None, Some(state::EventKind::SessionStarted { session_id, .. })) => session_id.clone(),
            (None, _) => anyhow::bail!("events without a session"),
        };
        self.store.append(&session_id, &events).context("saving to the database")?;
        for event in &events {
            tracing::info!(event = event.kind.name(), "{}", serde_json::to_string(&event.kind)?);
            state::apply(&mut self.state, event);
        }
        // No subscribers is fine.
        let _ = self.updates.send(Response::Update { events, snapshot: self.snapshot() });
        Ok(())
    }

    async fn run(mut self, mut jobs: mpsc::Receiver<Job>) {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                job = jobs.recv() => match job {
                    Some((request, reply)) => { let _ = reply.send(self.handle(request)); }
                    None => break,
                },
                _ = ticker.tick() => self.tick(),
            }
        }
    }
}

/// A cheap, cloneable handle for talking to the actor.
#[derive(Clone)]
pub struct Handle {
    jobs: mpsc::Sender<Job>,
    updates: broadcast::Sender<Response>,
}

impl Handle {
    pub async fn request(&self, request: Request) -> Response {
        let (tx, rx) = oneshot::channel();
        if self.jobs.send((request, tx)).await.is_err() {
            return Response::Error { message: "daemon is shutting down".into() };
        }
        rx.await.unwrap_or(Response::Error { message: "daemon is shutting down".into() })
    }
}

/// Start the actor task.
pub fn spawn(daemon: Daemon) -> Handle {
    let (jobs, rx) = mpsc::channel(64);
    let handle = Handle { jobs, updates: daemon.updates.clone() };
    tokio::spawn(daemon.run(rx));
    handle
}

/// Bind the socket, refusing to start if another daemon is already listening on it.
pub fn bind(path: &Path) -> Result<UnixListener> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        set_mode(dir, 0o700)?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            anyhow::bail!("spotterd is already running (socket {})", path.display());
        }
        std::fs::remove_file(path).with_context(|| format!("removing stale socket {}", path.display()))?;
    }
    let listener = UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    set_mode(path, 0o600)?;
    Ok(listener)
}

fn set_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("setting permissions on {}", path.display()))
}

/// Accept connections forever.
pub async fn serve(listener: UnixListener, handle: Handle) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        let handle = handle.clone();
        tokio::spawn(async move {
            if let Err(e) = connection(stream, handle).await {
                tracing::debug!("connection closed: {e:#}");
            }
        });
    }
}

async fn connection(stream: UnixStream, handle: Handle) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let request = match serde_json::from_str::<Request>(&line) {
            Ok(r) => r,
            Err(e) => {
                send(&mut write, &Response::Error { message: format!("bad request: {e}") }).await?;
                continue;
            }
        };
        if request == Request::Subscribe {
            // Subscribe before taking the snapshot so no update is missed in between.
            let mut updates = handle.updates.subscribe();
            send(&mut write, &handle.request(Request::Status).await).await?;
            loop {
                let update = match updates.recv().await {
                    Ok(update) => update,
                    // Too slow to keep up: skip ahead to the current state.
                    Err(broadcast::error::RecvError::Lagged(_)) => match handle.request(Request::Status).await {
                        Response::Ok { snapshot } => Response::Update { events: vec![], snapshot },
                        other => other,
                    },
                    Err(broadcast::error::RecvError::Closed) => return Ok(()),
                };
                send(&mut write, &update).await?;
            }
        }
        send(&mut write, &handle.request(request).await).await?;
    }
    Ok(())
}

async fn send(write: &mut tokio::net::unix::OwnedWriteHalf, response: &Response) -> Result<()> {
    let mut line = serde_json::to_string(response)?;
    line.push('\n');
    write.write_all(line.as_bytes()).await?;
    Ok(())
}
