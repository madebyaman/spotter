//! Spotter core: configuration, the work-cycle state machine and the wire protocol.
//!
//! This crate is deliberately pure. It does no I/O (beyond parsing config text and
//! reading environment variables for default paths), spawns nothing and never reads
//! the clock: every function that needs "now" takes it as an argument. That keeps the
//! state machine deterministic and makes it trivial to test and to replay from the
//! event log.
//!
//! The model is event-sourced:
//! - [`state::handle`] validates a [`state::Command`] against the current [`state::State`]
//!   and returns the [`state::Event`]s it produces (or a [`state::TransitionError`]).
//! - [`state::apply`] folds an event into the state.
//! - [`state::tick`] produces timer events (time-up) as the clock moves.
//!
//! The daemon persists events before applying them, so after a crash it rebuilds the
//! exact state by replaying the open session's events.

pub mod browser;
pub mod config;
pub mod judge;
pub mod paths;
pub mod protocol;
pub mod report;
pub mod sharpen;
pub mod state;

pub use browser::BrowserConfig;
pub use config::{Config, Question, QuestionKind, QuestionSet, Settings};
pub use judge::JudgeConfig;
pub use protocol::{Request, Response, Snapshot};
pub use state::{Command, Event, EventKind, Phase, State, TimerKind, TransitionError};
