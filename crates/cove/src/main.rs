//! cove: desktop client for Claude Code sessions on cove hosts.
#![forbid(unsafe_code)]

mod app;
mod diff;
mod hosts;
mod net;
mod present;
mod view;

fn main() {
    // A host on this machine through its unix socket, instead of Tailscale (development and tests).
    let local = std::env::var_os("COVE_HOST_SOCKET").map(std::path::PathBuf::from);
    gui::run("cove", move || app::setup(local), gui::RunOptions::default())
}
