//! Blocking client for `spotterd`.
//!
//! Plain `std` I/O with no async runtime, so it works the same from the CLI and from a
//! GPUI app (whose executor isn't tokio): run [`Subscription`] on a background thread and
//! forward each update to the UI.
//!
//! ```no_run
//! let mut client = spotter_client::Client::connect()?;
//! let snapshot = client.next()?;
//! println!("now in {}", snapshot.phase);
//! # Ok::<(), spotter_client::ClientError>(())
//! ```

pub mod bar;
pub mod follow;
pub mod launch;

pub use follow::{Followed, Live, follow};
pub use launch::{open_capture, open_logs, open_settings, open_window};

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

pub use spotter_core::config::Settings;
pub use spotter_core::judge::JudgeConfig;
pub use spotter_core::protocol::{Request, Response, Snapshot};
use spotter_core::state::Event;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("spotterd isn't running (no socket at {0}); start it with `spotter daemon`")]
    NotRunning(PathBuf),
    #[error("{0}")]
    Daemon(String),
    #[error("connection to spotterd closed")]
    Closed,
    #[error("I/O error talking to spotterd: {0}")]
    Io(#[from] std::io::Error),
    #[error("unexpected message from spotterd: {0}")]
    Protocol(String),
}

pub type Result<T> = std::result::Result<T, ClientError>;

pub struct Client {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
}

impl Client {
    /// Connect to the default socket ([`spotter_core::paths::socket_file`]).
    pub fn connect() -> Result<Client> {
        Client::connect_to(&spotter_core::paths::socket_file())
    }

    pub fn connect_to(path: &Path) -> Result<Client> {
        let stream = UnixStream::connect(path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                ClientError::NotRunning(path.to_path_buf())
            }
            _ => ClientError::Io(e),
        })?;
        Ok(Client { writer: stream.try_clone()?, reader: BufReader::new(stream) })
    }

    /// Send any request and wait for its response. Daemon-side errors become
    /// [`ClientError::Daemon`].
    pub fn request(&mut self, request: &Request) -> Result<Snapshot> {
        match self.call(request)? {
            Response::Ok { snapshot } => Ok(snapshot),
            other => Err(ClientError::Protocol(format!("expected a snapshot, got {other:?}"))),
        }
    }

    /// Send any request and return its response as it came; daemon-side errors become
    /// [`ClientError::Daemon`].
    pub fn call(&mut self, request: &Request) -> Result<Response> {
        self.send(request)?;
        match self.read()? {
            Response::Error { message } => Err(ClientError::Daemon(message)),
            Response::Update { .. } => Err(ClientError::Protocol("update before response".into())),
            response => Ok(response),
        }
    }

    /// The config file's settings, and the file's path.
    pub fn settings(&mut self) -> Result<(Settings, String)> {
        self.settings_reply(&Request::GetSettings)
    }

    /// Save settings into the config file; returns them as saved.
    pub fn set_settings(&mut self, settings: Settings) -> Result<(Settings, String)> {
        self.settings_reply(&Request::SetSettings { settings })
    }

    fn settings_reply(&mut self, request: &Request) -> Result<(Settings, String)> {
        match self.call(request)? {
            Response::Settings { settings, config_path } => Ok((settings, config_path)),
            other => Err(ClientError::Protocol(format!("expected settings, got {other:?}"))),
        }
    }

    /// Try a judge config without saving it: `(reachable with the model, what happened)`.
    pub fn check_judge(&mut self, judge: JudgeConfig) -> Result<(bool, String)> {
        match self.call(&Request::CheckJudge { judge })? {
            Response::JudgeCheck { ok, message } => Ok((ok, message)),
            other => Err(ClientError::Protocol(format!("expected a judge check, got {other:?}"))),
        }
    }

    /// Sessions started in `[from, to)`, oldest first.
    pub fn history(
        &mut self,
        from: spotter_core::state::Timestamp,
        to: spotter_core::state::Timestamp,
    ) -> Result<Vec<spotter_core::report::SessionReport>> {
        match self.call(&Request::History { from, to })? {
            Response::History { sessions } => Ok(sessions),
            other => Err(ClientError::Protocol(format!("expected history, got {other:?}"))),
        }
    }

    pub fn status(&mut self) -> Result<Snapshot> {
        self.request(&Request::Status)
    }
    pub fn start(&mut self, cycles: Option<u32>) -> Result<Snapshot> {
        self.request(&Request::Start { cycles })
    }
    pub fn answer(&mut self, question_id: &str, value: &str) -> Result<Snapshot> {
        self.request(&Request::Answer { question_id: question_id.into(), value: value.into() })
    }
    #[allow(clippy::should_implement_trait)] // mirrors the `next` command
    pub fn next(&mut self) -> Result<Snapshot> {
        self.request(&Request::Next)
    }
    pub fn pause(&mut self) -> Result<Snapshot> {
        self.request(&Request::Pause)
    }
    pub fn resume(&mut self) -> Result<Snapshot> {
        self.request(&Request::Resume)
    }
    pub fn set_cycles(&mut self, cycles: Option<u32>) -> Result<Snapshot> {
        self.request(&Request::SetCycles { cycles })
    }
    pub fn set_durations(&mut self, work_secs: Option<u64>, break_secs: Option<u64>) -> Result<Snapshot> {
        self.request(&Request::SetDurations { work_secs, break_secs })
    }
    pub fn end(&mut self) -> Result<Snapshot> {
        self.request(&Request::End)
    }
    /// Park a thought in the distraction inbox.
    pub fn note(&mut self, text: &str) -> Result<Snapshot> {
        self.request(&Request::Note { text: text.into() })
    }
    /// Clear one parked thought, or all of them.
    pub fn clear_notes(&mut self, id: Option<i64>) -> Result<Snapshot> {
        self.request(&Request::ClearNotes { id })
    }

    /// Turn this connection into an update stream. Returns the current snapshot and an
    /// iterator that blocks until the next update; it ends when the daemon goes away.
    pub fn subscribe(mut self) -> Result<(Snapshot, Subscription)> {
        let snapshot = self.request(&Request::Subscribe)?;
        Ok((snapshot, Subscription { client: self }))
    }

    fn send(&mut self, request: &Request) -> Result<()> {
        let mut line = serde_json::to_string(request).expect("requests always serialize");
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        Ok(())
    }

    fn read(&mut self) -> Result<Response> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Err(ClientError::Closed);
        }
        serde_json::from_str(&line).map_err(|e| ClientError::Protocol(format!("{e}: {}", line.trim())))
    }
}

/// A pushed change: the events that happened and the state afterwards.
#[derive(Debug, Clone)]
pub struct Update {
    pub events: Vec<Event>,
    pub snapshot: Snapshot,
}

pub struct Subscription {
    client: Client,
}

impl Iterator for Subscription {
    type Item = Result<Update>;

    fn next(&mut self) -> Option<Self::Item> {
        match self.client.read() {
            Ok(Response::Update { events, snapshot }) => Some(Ok(Update { events, snapshot })),
            Ok(other) => Some(Err(ClientError::Protocol(format!("expected update, got {other:?}")))),
            Err(ClientError::Closed) => None,
            Err(e) => Some(Err(e)),
        }
    }
}
