//! `spotter-tray`: Spotter in the macOS menu bar.
//!
//! The title is a short status line (`12:34 · 2/6`, `+03:12 · 2/6`, ...);
//! the dot beside it turns orange in overtime. The menu moves on or pauses while working or
//! on break; where the next step is a form (prep, review, debrief) it opens the window.
//!

#[cfg(target_os = "macos")]
mod tray;

#[cfg(target_os = "macos")]
fn main() {
    tray::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("spotter-tray is for the macOS menu bar. On Linux, open the window with `spotter`.");
    std::process::exit(2);
}
