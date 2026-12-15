//! Requests to spotterd from the window. (Updates come in through
//! [`spotter_client::follow`].)

use std::path::Path;

use spotter_client::{Client, Request};

/// Send `requests` in order on one connection, stopping at the first error. Blocking: run it
/// off the UI thread. The subscription delivers the resulting state.
pub fn send(socket: &Path, requests: &[Request]) -> Result<(), String> {
    let mut client = Client::connect_to(socket).map_err(|e| e.to_string())?;
    for request in requests {
        client.request(request).map_err(|e| e.to_string())?;
    }
    Ok(())
}
