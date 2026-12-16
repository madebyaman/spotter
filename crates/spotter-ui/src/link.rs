//! Requests to spotterd from the windows. (Updates come in through
//! [`spotter_client::follow`].) All blocking: run them off the UI thread.

use std::path::Path;

use spotter_client::{Client, JudgeConfig, Request, Settings};
use spotter_core::report::SessionReport;
use spotter_core::state::Timestamp;

/// Send `requests` in order on one connection, stopping at the first error. The
/// subscription delivers the resulting state.
pub fn send(socket: &Path, requests: &[Request]) -> Result<(), String> {
    let mut client = connect(socket)?;
    for request in requests {
        client.request(request).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn connect(socket: &Path) -> Result<Client, String> {
    Client::connect_to(socket).map_err(|e| e.to_string())
}

/// The settings, and the config file they're in.
pub fn settings(socket: &Path) -> Result<(Settings, String), String> {
    connect(socket)?.settings().map_err(|e| e.to_string())
}

pub fn set_settings(socket: &Path, settings: Settings) -> Result<Settings, String> {
    connect(socket)?.set_settings(settings).map(|(s, _)| s).map_err(|e| e.to_string())
}

/// `(ok, what happened)`.
pub fn check_judge(socket: &Path, judge: JudgeConfig) -> Result<(bool, String), String> {
    connect(socket)?.check_judge(judge).map_err(|e| e.to_string())
}

/// Sessions started in each of `ranges`, on one connection.
pub fn history(socket: &Path, ranges: &[(Timestamp, Timestamp)]) -> Result<Vec<Vec<SessionReport>>, String> {
    let mut client = connect(socket)?;
    ranges.iter().map(|(from, to)| client.history(*from, *to).map_err(|e| e.to_string())).collect()
}
