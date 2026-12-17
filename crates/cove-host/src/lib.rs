//! cove-host: runs Claude Code sessions for cove clients.
#![forbid(unsafe_code)]

pub mod accounts;
pub mod agents;
pub mod children;
pub mod claude_code;
pub mod cli;
pub mod daemon;
pub mod deliver;
pub mod envcap;
pub mod eventlog;
pub mod files;
pub mod folders;
pub mod gitstate;
#[cfg(unix)]
pub mod handover;
pub mod host_id;
pub mod images;
pub mod improve;
#[cfg(target_os = "macos")]
pub mod launchd;
pub mod launcher;
pub mod mapping;
pub mod mcp;
pub mod models;
pub mod peers;
pub mod procscan;
pub mod restart;
#[cfg(windows)]
pub mod schtask;
pub mod session;
pub mod store;
pub mod terminal;
#[cfg(all(unix, not(target_os = "macos")))]
pub mod systemd;
pub mod text_file;

mod roster;
