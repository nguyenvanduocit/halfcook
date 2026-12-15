//! Starting the Claude Code CLI. Tests swap in the simulator.
use std::path::PathBuf;

use async_trait::async_trait;
use claude_code_agent::{Initialize, Session, SessionOptions};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LaunchError(pub String);

#[async_trait]
pub trait Launcher: Send + Sync {
    async fn launch(&self, opts: SessionOptions) -> Result<Session, LaunchError>;
}

/// Spawns the real `claude` binary, found on the captured login-shell `PATH`.
pub struct RealLauncher {
    binary: PathBuf,
}

impl RealLauncher {
    #[cfg(not(windows))]
    #[must_use]
    pub fn new(env: &[(String, String)]) -> RealLauncher {
        let path = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_str())
            .unwrap_or_default();
        let binary = path
            .split(':')
            .map(|dir| PathBuf::from(dir).join("claude"))
            .find(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("claude"));
        RealLauncher { binary }
    }

    /// Windows spells the variable `Path`, separates entries with `;`, and the CLI is `claude.exe`
    /// (native install) or `claude.cmd` (npm).
    #[cfg(windows)]
    #[must_use]
    pub fn new(env: &[(String, String)]) -> RealLauncher {
        let path = env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
            .map(|(_, v)| v.as_str())
            .unwrap_or_default();
        let binary = std::env::split_paths(path)
            .flat_map(|dir| ["claude.exe", "claude.cmd"].map(|name| dir.join(name)))
            .find(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("claude"));
        RealLauncher { binary }
    }
}

#[async_trait]
impl Launcher for RealLauncher {
    async fn launch(&self, mut opts: SessionOptions) -> Result<Session, LaunchError> {
        opts.binary = self.binary.clone();
        // Lets a client switch a running session to `bypassPermissions`; every session still starts in the mode asked.
        opts.extra_args
            .push("--allow-dangerously-skip-permissions".to_owned());
        Session::spawn(opts, Initialize::default())
            .await
            .map_err(|e| LaunchError(e.to_string()))
    }
}
