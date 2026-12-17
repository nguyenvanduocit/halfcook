//! Terminals: the user's login shell in a pseudoterminal on the host.
//!
//! On Unix the PTY is our own small layer over `rustix`; on Windows it is ConPTY through `portable-pty`.
//! `registry` keeps the terminals and their records, `stream` runs each one (PTY to screen to apps), `suspend` moves
//! an idle terminal's screen to disk, `ports` lists and forwards its ports, `files` moves files to and from it, `text`
//! reads its screen as text and encodes an agent's typing.
pub mod files;
pub mod ports;
#[cfg(unix)]
mod pty_unix;
#[cfg(windows)]
mod pty_windows;
mod registry;
mod stream;
mod suspend;
mod text;

#[cfg(unix)]
pub use pty_unix::{Pty, PtyReader, pty_exec};
#[cfg(windows)]
pub use pty_windows::{Pty, PtyReader};
pub use registry::{Handover, Kept, Terminals};

/// What the shell is told the terminal understands.
const TERM_ENV: [(&str, &str); 2] = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];

#[cfg(unix)]
/// How long a hung-up shell has to exit before its process group is killed.
const HANGUP_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// How a shell ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// `None`: a signal ended it.
    pub code: Option<i32>,
}

/// Lines of scrollback each terminal keeps.
const SCROLLBACK: usize = 10_000;
