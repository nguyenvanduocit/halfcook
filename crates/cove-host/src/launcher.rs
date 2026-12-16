//! Starting the Claude Code CLI. Tests swap in the simulator.
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use claude_code_agent::{Initialize, Session, SessionOptions};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct LaunchError(pub String);

#[async_trait]
pub trait Launcher: Send + Sync {
    async fn launch(&self, opts: SessionOptions) -> Result<Session, LaunchError>;

    /// The CLI's answer to `initialize`, asked with no session; `None` when it cannot say.
    async fn initialize(&self) -> Option<Value> {
        None
    }
}

/// Spawns the real `claude` binary, found on the captured login-shell `PATH`.
pub struct RealLauncher {
    binary: PathBuf,
    /// The environment `claude` runs with; empty = inherit the daemon's.
    env: Vec<(String, String)>,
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
        RealLauncher {
            binary,
            env: env.to_vec(),
        }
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
        RealLauncher {
            binary,
            env: env.to_vec(),
        }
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

    /// Starts `claude` with no prompt, tools, MCP servers, hooks or saved session, and reads its answer to
    /// `initialize`. Its input then closes and it exits on its own: it may be refreshing an OAuth token it must
    /// save, so it is killed only after a minute.
    async fn initialize(&self) -> Option<Value> {
        let mut cmd = tokio::process::Command::new(&self.binary);
        cmd.args([
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--setting-sources",
            "user",
            "--settings",
            r#"{"disableAllHooks":true}"#,
        ])
        .current_dir(crate::folders::home_dir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
        if !self.env.is_empty() {
            cmd.env_clear().envs(self.env.iter().map(|(k, v)| (k, v)));
        }
        let mut child = cmd.spawn().ok()?;
        let mut stdin = child.stdin.take()?;
        let mut lines = BufReader::new(child.stdout.take()?).lines();
        let (answer_tx, answer) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut answer_tx = Some(answer_tx);
            // Read to the end: a closed pipe would kill the CLI before it is done.
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                if msg.get("type").and_then(Value::as_str) == Some("control_response")
                    && let Some(tx) = answer_tx.take()
                {
                    let _ = tx.send(msg.get("response").and_then(|r| r.get("response")).cloned());
                }
            }
        });
        let asked = stdin
            .write_all(b"{\"type\":\"control_request\",\"request_id\":\"models\",\"request\":{\"subtype\":\"initialize\"}}\n")
            .await;
        let init = match asked {
            Ok(()) => tokio::time::timeout(Duration::from_secs(30), answer)
                .await
                .ok()
                .and_then(Result::ok)
                .flatten(),
            Err(_) => None,
        };
        drop(stdin);
        tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_secs(60), child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
            }
        });
        init
    }
}
