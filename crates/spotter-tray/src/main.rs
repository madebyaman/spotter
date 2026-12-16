//! `spotter-tray`: Spotter in the macOS menu bar.
//!
//! The title is the same line as the Linux tray's tooltip (`12:34 · 2/6`, `+03:12 · 2/6`, ...);
//! the dot beside it turns orange in overtime. The menu moves on or pauses while working or
//! on break; where the next step is a form (prep, review, debrief) it opens the window.
//!
//! On Linux, `spotter daemon` has the tray icon built in (`spotter-ui/src/tray.rs`).

#[cfg(target_os = "macos")]
mod tray;

#[cfg(target_os = "macos")]
fn main() {
    tray::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("spotter-tray is for the macOS menu bar. On Linux, `spotter daemon` puts Spotter in the tray.");
    std::process::exit(2);
}
