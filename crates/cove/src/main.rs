//! cove: desktop client for Claude Code sessions on cove hosts.
#![forbid(unsafe_code)]

mod app;
mod attach_images;
mod diff;
mod hosts;
mod net;
mod notify;
mod notify_rules;
mod present;
mod view;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_writer(std::io::stderr)
        .init();
    // A host on this machine through its unix socket, instead of Tailscale (development and tests).
    let local = std::env::var_os("COVE_HOST_SOCKET").map(std::path::PathBuf::from);
    gui::run("cove", move || app::setup(local), gui::RunOptions::default())
}
