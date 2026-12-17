//! Terminals: the user's login shell in a pseudoterminal on the host.
//!
//! On Unix the PTY is our own small layer over `rustix`; on Windows it is ConPTY through `portable-pty`.
#[cfg(unix)]
mod pty_unix;
#[cfg(windows)]
mod pty_windows;

#[cfg(unix)]
pub use pty_unix::{Pty, PtyReader, pty_exec};
#[cfg(windows)]
pub use pty_windows::{Pty, PtyReader};

/// What the shell is told the terminal understands.
const TERM_ENV: [(&str, &str); 2] = [("TERM", "xterm-256color"), ("COLORTERM", "truecolor")];

#[cfg(unix)]
/// How long a hung-up shell has to exit before its process group is killed.
const HANGUP_GRACE: std::time::Duration = std::time::Duration::from_secs(3);
