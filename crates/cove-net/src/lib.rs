//! cove networking: the embedded Tailscale node, the WebSocket server on the unix, tailnet and direct
//! listeners, and the client side (control connection, ticketed data connections, reconnect).
#![forbid(unsafe_code)]

pub mod client;
pub mod direct;
pub mod node;
#[cfg(windows)]
mod pipe;
pub mod server;
pub mod tickets;
pub mod tokens;

pub use direct::{DirectRoute, LinkError};
pub use client::{
    Attachment, CONNECT_TIMEOUT, Control, Dialer, Download, Link, Resilient, TerminalLink, UPGRADE_EVERY, backoff,
    download,
    forward,
};
pub use node::{AuthState, Node, Peer};
pub use server::{Duplex, Endpoint, Handler, ServerHandle, serve};
pub use tokens::{Tokens, tokens_file};

use cove_proto::ErrorCode;

/// Subprotocol of the control connection.
pub const CONTROL_PROTOCOL: &str = "cove.control.v1";
/// Subprotocol of a session's data connection.
pub const DATA_PROTOCOL: &str = "cove.data.events.v1";
/// Subprotocol of a terminal's data connection: binary `cove_term::frame::Frame`s.
pub const TERMINAL_PROTOCOL: &str = "cove.data.terminal.v1";
/// Subprotocol of a port forward's data connection: the forwarded bytes.
pub const FORWARD_PROTOCOL: &str = "cove.data.forward.v1";
/// Subprotocol of a download's data connection, binary messages from the host only. The first is the file's length
/// in bytes, a big-endian u64 (8 bytes); the rest are the file's bytes. A stream that ends before that many bytes, or
/// carries more, is a failed download.
pub const DOWNLOAD_PROTOCOL: &str = "cove.data.download.v1";
/// Port of the tailnet listener.
pub const PORT: u16 = 7443;

/// The host's default state directory: `~/Library/Application Support/cove/host`.
#[cfg(target_os = "macos")]
#[must_use]
pub fn default_host_dir() -> std::path::PathBuf {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Application Support/cove/host")
}

/// The host's default state directory on Linux: `$XDG_DATA_HOME/cove/host`, `~/.local/share/cove/host`
/// when that is unset.
#[cfg(all(unix, not(target_os = "macos")))]
#[must_use]
pub fn default_host_dir() -> std::path::PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|d| !d.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("HOME")
                .map(std::path::PathBuf::from)
                .unwrap_or_default()
                .join(".local/share")
        })
        .join("cove/host")
}

/// The host's default state directory on Windows: `%APPDATA%\cove\host`, in the user's own profile.
#[cfg(windows)]
#[must_use]
pub fn default_host_dir() -> std::path::PathBuf {
    let appdata = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|home| {
                std::path::PathBuf::from(home)
                    .join("AppData")
                    .join("Roaming")
            })
        })
        .unwrap_or_default();
    appdata.join("cove").join("host")
}

/// The host's control socket under its state directory.
#[cfg(not(windows))]
#[must_use]
pub fn host_socket(state_dir: &std::path::Path) -> std::path::PathBuf {
    state_dir.join("cove.sock")
}

/// The host's local control endpoint on Windows: a named pipe (`\\.\pipe\cove-host-<hash>`) keyed
/// by the state directory, standing in for the unix socket.
#[cfg(windows)]
#[must_use]
pub fn host_socket(state_dir: &std::path::Path) -> std::path::PathBuf {
    pipe::name_for(state_dir).into()
}

/// Who is on the other end of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Caller {
    /// Same machine, same user, through the unix socket (the named pipe on Windows).
    Local,
    /// A device of the host's tailnet.
    Tailnet { hostname: String },
    /// A client of the direct listener, by the name its token was issued to.
    Token { name: String },
}

impl Caller {
    /// Name shown in `RequestResolved{by}` and logs.
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Caller::Local => "local".to_owned(),
            Caller::Tailnet { hostname } => hostname.clone(),
            Caller::Token { name } => name.clone(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("tailscale: {0}")]
    Tailscale(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("websocket: {0}")]
    Ws(String),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("{0}: no such device on the tailnet")]
    HostNotFound(String),
    #[error("connection closed")]
    Closed,
    #[error("{message}")]
    Refused { code: ErrorCode, message: String },
}

impl From<tailscale::Error> for NetError {
    fn from(e: tailscale::Error) -> Self {
        NetError::Tailscale(e.to_string())
    }
}

impl From<tokio_tungstenite::tungstenite::Error> for NetError {
    fn from(e: tokio_tungstenite::tungstenite::Error) -> Self {
        NetError::Ws(e.to_string())
    }
}
