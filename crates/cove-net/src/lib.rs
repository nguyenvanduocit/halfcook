//! cove networking: the embedded Tailscale node, the WebSocket server on the tailnet and unix
//! listeners, and the client side (control connection, ticketed data connections, reconnect).
#![forbid(unsafe_code)]

pub mod client;
pub mod node;
pub mod server;
pub mod tickets;

pub use client::{Attachment, Control, Dialer, Resilient, backoff};
pub use node::{AuthState, Node, Peer};
pub use server::{Handler, ServerHandle, serve};

use cove_proto::ErrorCode;

/// Subprotocol of the control connection.
pub const CONTROL_PROTOCOL: &str = "cove.control.v1";
/// Subprotocol of a session's data connection.
pub const DATA_PROTOCOL: &str = "cove.data.events.v1";
/// Port of the tailnet listener.
pub const PORT: u16 = 7443;

/// The host's default state directory: `~/Library/Application Support/cove/host`.
#[must_use]
pub fn default_host_dir() -> std::path::PathBuf {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/cove/host")
}

/// The host's control socket under its state directory.
#[must_use]
pub fn host_socket(state_dir: &std::path::Path) -> std::path::PathBuf {
    state_dir.join("cove.sock")
}

/// Who is on the other end of a connection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Caller {
    /// Same machine, same user, through the unix socket.
    Local,
    /// A device of the host's tailnet.
    Tailnet { hostname: String },
}

impl Caller {
    /// Name shown in `RequestResolved{by}` and logs.
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Caller::Local => "local".to_owned(),
            Caller::Tailnet { hostname } => hostname.clone(),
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
