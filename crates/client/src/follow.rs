//! A subscription that survives the daemon: for long-running clients (the window, the bars).

use std::path::PathBuf;
use std::time::{Duration, Instant};

use spotter_core::protocol::{Snapshot, TimerView};

use crate::Client;

const RETRY: Duration = Duration::from_secs(2);

/// What a [`follow`] callback receives.
// Snapshots arrive a few times a minute at most: not worth boxing.
#[allow(clippy::large_enum_variant)]
pub enum Followed {
    /// The latest state, and when it arrived.
    Snapshot(Live),
    /// Not connected, with the reason. Retrying.
    Down(String),
}

/// A snapshot plus when it was received, so timers can be counted down locally without
/// comparing the daemon's clock with ours.
#[derive(Debug, Clone)]
pub struct Live {
    pub snapshot: Snapshot,
    pub received: Instant,
}

impl Live {
    pub fn now(snapshot: Snapshot) -> Live {
        Live { snapshot, received: Instant::now() }
    }

    pub fn timer(&self) -> Option<&TimerView> {
        self.snapshot.session.as_ref()?.timer.as_ref()
    }

    /// Seconds left on the running timer as of now; negative in overtime.
    pub fn remaining_secs(&self) -> Option<i64> {
        let timer = self.timer()?;
        if timer.paused {
            return Some(timer.remaining_secs);
        }
        Some(timer.remaining_secs - self.received.elapsed().as_secs() as i64)
    }
}

/// Subscribe to the daemon at `socket` on a background thread, reconnecting every 2s
/// whenever it isn't there. `on_event` runs on that thread; return `false` to stop.
pub fn follow(socket: PathBuf, mut on_event: impl FnMut(Followed) -> bool + Send + 'static) {
    std::thread::Builder::new()
        .name("spotterd-follow".into())
        .spawn(move || {
            loop {
                let reason = match Client::connect_to(&socket).and_then(Client::subscribe) {
                    Ok((snapshot, updates)) => {
                        if !on_event(Followed::Snapshot(Live::now(snapshot))) {
                            return;
                        }
                        let mut reason = "spotterd went away".to_string();
                        for update in updates {
                            match update {
                                Ok(update) => {
                                    if !on_event(Followed::Snapshot(Live::now(update.snapshot))) {
                                        return;
                                    }
                                }
                                Err(e) => {
                                    reason = e.to_string();
                                    break;
                                }
                            }
                        }
                        reason
                    }
                    Err(e) => e.to_string(),
                };
                if !on_event(Followed::Down(reason)) {
                    return;
                }
                std::thread::sleep(RETRY);
            }
        })
        .expect("spawn the spotterd follow thread");
}
