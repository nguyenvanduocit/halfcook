//! What agents do with terminals on any cove host: list, open, type into, read, wait on, list and kill the processes
//! of, and close them. An agent's
//! terminal is an ordinary one: it shows in the project's sidebar, and anyone can watch it or type along.
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use cove_proto::{
    AgentAddr, ProcessInfo, ProjectId, Request, Response, TerminalId, TerminalInfo, TerminalKey,
    TerminalScreen, TerminalStatus,
};
use futures_util::future::join_all;
use regex::Regex;
use serde::Serialize;

use super::query::HostFailure;
use super::{AgentError, Agents, unexpected};

/// The size an agent's terminal starts at; an app that attaches makes it its own.
const COLS: u16 = 120;
const ROWS: u16 = 40;

/// How often `terminal_wait` reads the screen.
const POLL: Duration = Duration::from_millis(150);

/// A terminal's address, `<host>/<terminal id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalAddr {
    pub host: String,
    pub terminal: TerminalId,
}

impl fmt::Display for TerminalAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.host, self.terminal)
    }
}

impl FromStr for TerminalAddr {
    type Err = AgentError;

    fn from_str(s: &str) -> Result<Self, AgentError> {
        match s.split_once('/') {
            Some((host, id)) if !host.is_empty() && !id.is_empty() && !id.contains('/') => {
                Ok(TerminalAddr {
                    host: host.to_owned(),
                    terminal: TerminalId(id.to_owned()),
                })
            }
            _ => Err(AgentError::BadInput(format!(
                "not a terminal address (want <host>/<terminal>): {s:?}"
            ))),
        }
    }
}

/// A key by the name an agent gives it: `enter`, `tab`, `esc`, `backspace`, `up`, `down`, `left`, `right`, `home`,
/// `end`, `pageup`, `pagedown`, `delete`, `ctrl-<letter>` or `alt-<character>`.
pub fn key(name: &str) -> Result<TerminalKey, AgentError> {
    let one = |rest: &str| {
        let mut chars = rest.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Some(c),
            _ => None,
        }
    };
    let key = match name {
        "enter" => Some(TerminalKey::Enter),
        "tab" => Some(TerminalKey::Tab),
        "esc" => Some(TerminalKey::Esc),
        "backspace" => Some(TerminalKey::Backspace),
        "up" => Some(TerminalKey::Up),
        "down" => Some(TerminalKey::Down),
        "left" => Some(TerminalKey::Left),
        "right" => Some(TerminalKey::Right),
        "home" => Some(TerminalKey::Home),
        "end" => Some(TerminalKey::End),
        "pageup" => Some(TerminalKey::PageUp),
        "pagedown" => Some(TerminalKey::PageDown),
        "delete" => Some(TerminalKey::Delete),
        _ => match name.split_once('-') {
            Some(("ctrl", rest)) => one(rest)
                .filter(char::is_ascii_alphabetic)
                .map(TerminalKey::Ctrl),
            Some(("alt", rest)) => one(rest).map(TerminalKey::Alt),
            _ => None,
        },
    };
    key.ok_or_else(|| {
        AgentError::BadInput(format!(
            "unknown key {name:?}: use enter, tab, esc, backspace, up, down, left, right, home, end, pageup, \
             pagedown, delete, ctrl-<letter> or alt-<character>"
        ))
    })
}

/// One terminal as `terminals` lists it.
#[derive(Debug, Clone, Serialize)]
pub struct TerminalEntry {
    pub address: String,
    pub host: String,
    pub project_name: String,
    #[serde(flatten)]
    pub terminal: TerminalInfo,
}

#[derive(Debug, Clone, Serialize)]
pub struct TerminalList {
    pub terminals: Vec<TerminalEntry>,
    pub failed_hosts: Vec<HostFailure>,
}

/// Why `terminal_wait` returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitReason {
    Matched,
    Quiet,
    Exited,
    Timeout,
}

#[derive(Debug, Clone, Serialize)]
pub struct TerminalWaited {
    pub reason: WaitReason,
    #[serde(flatten)]
    pub screen: TerminalScreen,
}

/// What ends a `terminal_wait`, besides the shell exiting.
#[derive(Debug, Clone)]
pub struct WaitFor {
    /// The screen's lines, joined by newlines, match it.
    pub pattern: Option<Regex>,
    /// No output came for this long.
    pub quiet: Option<Duration>,
    pub timeout: Duration,
}

impl Agents {
    /// The terminals of `host` (every host when `None`), of `project` when given.
    pub async fn terminals(
        &self,
        host: Option<String>,
        project: Option<ProjectId>,
    ) -> Result<TerminalList, AgentError> {
        let hosts: Vec<String> = host.into_iter().collect();
        let (terminals, failed_hosts) = self
            .gather(&hosts, |host| self.host_terminals(host, project.as_ref()))
            .await?;
        Ok(TerminalList {
            terminals,
            failed_hosts,
        })
    }

    async fn host_terminals(
        &self,
        host: String,
        only: Option<&ProjectId>,
    ) -> Result<Vec<TerminalEntry>, AgentError> {
        let projects = self
            .projects(&host)
            .await?
            .into_iter()
            .filter(|p| only.is_none_or(|id| &p.id == id));
        let lists = join_all(projects.map(|p| {
            let req = Request::ListTerminals {
                project: p.id.clone(),
            };
            let host = &host;
            async move { (p, self.call(host, req).await) }
        }))
        .await;
        let mut out = vec![];
        for (project, answer) in lists {
            let terminals = match answer {
                Ok(Response::Terminals { terminals }) => terminals,
                // Deleted after it was listed.
                Err(AgentError::NotFound(_)) => continue,
                Ok(r) => return Err(unexpected(&r)),
                Err(e) => return Err(e),
            };
            out.extend(terminals.into_iter().map(|terminal| TerminalEntry {
                address: TerminalAddr {
                    host: host.clone(),
                    terminal: terminal.id.clone(),
                }
                .to_string(),
                host: host.clone(),
                project_name: project.name.clone(),
                terminal,
            }));
        }
        Ok(out)
    }

    /// Opens a terminal in the project's folder, or in `folder` (absolute, or relative to the project's folder).
    pub async fn open_terminal(
        &self,
        host: &str,
        project: ProjectId,
        folder: Option<String>,
    ) -> Result<TerminalAddr, AgentError> {
        let req = Request::OpenTerminal {
            project,
            cols: COLS,
            rows: ROWS,
            folder,
        };
        match self.call(host, req).await? {
            Response::Terminal { terminal } => Ok(TerminalAddr {
                host: host.to_owned(),
                terminal: terminal.id,
            }),
            r => Err(unexpected(&r)),
        }
    }

    pub async fn terminal_input(
        &self,
        target: &TerminalAddr,
        text: String,
        keys: Vec<TerminalKey>,
    ) -> Result<(), AgentError> {
        if text.is_empty() && keys.is_empty() {
            return Err(AgentError::BadInput("give `text`, `keys` or both".into()));
        }
        let req = Request::TerminalInput {
            terminal: target.terminal.clone(),
            text,
            keys,
        };
        self.call(&target.host, req).await.map(drop)
    }

    pub async fn terminal_screen(
        &self,
        target: &TerminalAddr,
        scrollback: u32,
    ) -> Result<TerminalScreen, AgentError> {
        let req = Request::TerminalScreen {
            terminal: target.terminal.clone(),
            scrollback,
        };
        match self.call(&target.host, req).await? {
            Response::TerminalScreen { screen } => Ok(screen),
            r => Err(unexpected(&r)),
        }
    }

    /// Reads the screen until it matches, goes quiet, the shell exits or the time is up: whichever comes first.
    pub async fn terminal_wait(
        &self,
        target: &TerminalAddr,
        until: &WaitFor,
    ) -> Result<TerminalWaited, AgentError> {
        let started = tokio::time::Instant::now();
        let deadline = started + until.timeout;
        let (mut seq, mut output_at) = (None, started);
        loop {
            let screen = self.terminal_screen(target, 0).await?;
            let now = tokio::time::Instant::now();
            if seq != Some(screen.seq) {
                // The first read counts as output: quiet is measured from the call.
                seq = Some(screen.seq);
                output_at = now;
            }
            let reason = if until
                .pattern
                .as_ref()
                .is_some_and(|p| p.is_match(&screen.lines.join("\n")))
            {
                Some(WaitReason::Matched)
            } else if matches!(screen.status, TerminalStatus::Exited { .. }) {
                Some(WaitReason::Exited)
            } else if until
                .quiet
                .is_some_and(|q| now.duration_since(output_at) >= q)
            {
                Some(WaitReason::Quiet)
            } else if now >= deadline {
                Some(WaitReason::Timeout)
            } else {
                None
            };
            if let Some(reason) = reason {
                return Ok(TerminalWaited { reason, screen });
            }
            tokio::time::sleep(POLL.min(deadline.saturating_duration_since(now))).await;
        }
    }

    /// The terminal's shell (depth 0) and every process under it.
    pub async fn terminal_processes(&self, target: &TerminalAddr) -> Result<Vec<ProcessInfo>, AgentError> {
        let req = Request::TerminalProcesses {
            terminal: target.terminal.clone(),
        };
        match self.call(&target.host, req).await? {
            Response::Processes { processes } => Ok(processes.processes),
            r => Err(unexpected(&r)),
        }
    }

    /// Ends process `pid` under the terminal's shell for the agent `by`, as Kill in the terminal's Processes tab does.
    pub async fn kill_terminal_process(&self, by: &AgentAddr, target: &TerminalAddr, pid: u32) -> Result<(), AgentError> {
        tracing::info!(terminal = %target, agent = %by, pid, "an agent kills a process with kill_terminal_process");
        let req = Request::KillTerminalProcess {
            terminal: target.terminal.clone(),
            pid,
        };
        self.call(&target.host, req).await.map(drop)
    }

    /// Closes the terminal for the agent `by`; the host it is on logs the close as a request from this host.
    pub async fn close_terminal(&self, by: &AgentAddr, target: &TerminalAddr) -> Result<(), AgentError> {
        tracing::info!(terminal = %target, agent = %by, "an agent closes a terminal with close_terminal");
        let req = Request::CloseTerminal {
            terminal: target.terminal.clone(),
        };
        self.call(&target.host, req).await.map(drop)
    }
}
