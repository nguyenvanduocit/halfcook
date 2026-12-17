//! A restart the host was asked for (`Request::RestartHost`): what it owes once it is back, kept in
//! `restart.json` across the restart, and the messages that settle it.
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cove_proto::{AgentAddr, SessionId};
use serde::{Deserialize, Serialize};

/// How long the host waits after accepting a restart before it stops, so its reply leaves first.
pub const REPLY_GRACE: std::time::Duration = std::time::Duration::from_millis(500);

/// A restart accepted and not yet begun: the session to message once the host is back, and whether the CLIs stop
/// (`fresh`) rather than keep running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub notify: Option<AgentAddr>,
    pub fresh: bool,
}

/// What `daemon::run` ended with: the program stops, or runs itself again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    Stop,
    Restart,
}

/// A restart under way, as the stopping host writes it and the started one reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// The session that asked; `None` when the app asked.
    pub notify: Option<AgentAddr>,
    /// This host's sessions that were running or waiting for an answer when it stopped.
    pub cut_off: Vec<SessionId>,
    pub old_pid: u32,
    /// Unix milliseconds when the restart was accepted.
    pub asked_ms: u64,
    /// The terminals whose shells keep running; their PTY masters are handed over after the Claude Code pipes.
    #[serde(default)]
    pub terminals: Vec<crate::terminal::Kept>,
}

/// The program the started host runs, for the caller to check it is the one it installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub pid: u32,
    pub path: String,
    /// When the program file was last written (RFC 3339), when known.
    pub modified: Option<String>,
}

/// Each message the restart owes, to whom: the caller with what it can check, and every session it cut off
/// asked to continue. A caller that was cut off gets one message.
#[must_use]
pub fn notices(p: &Pending, host: &str, now: &Program, now_ms: u64) -> Vec<(AgentAddr, String)> {
    let here = |session: &SessionId| AgentAddr {
        host: host.to_owned(),
        session: Some(session.clone()),
    };
    let caller_cut = |a: &AgentAddr| a.session.as_ref().is_some_and(|s| p.cut_off.contains(s));
    let mut out = Vec::new();
    if let Some(caller) = &p.notify {
        let secs = now_ms.saturating_sub(p.asked_ms) as f64 / 1000.0;
        let modified = now
            .modified
            .as_deref()
            .map_or(String::new(), |m| format!(", written {m}"));
        let mut text = format!(
            "cove-host on {host} restarted as you asked and is back after {secs:.1} s: pid {} → {}, running {}{modified}.",
            p.old_pid, now.pid, now.path
        );
        if caller_cut(caller) {
            text.push_str(" Your turn stopped with it; continue where you left off.");
        }
        out.push((caller.clone(), text));
    }
    let by = p
        .notify
        .as_ref()
        .map_or("from the cove app".to_owned(), |a| format!("by {a}"));
    for s in &p.cut_off {
        if p.notify.as_ref().and_then(|a| a.session.as_ref()) == Some(s) {
            continue;
        }
        let text = format!(
            "cove-host on {host} restarted (asked {by}) while your turn was running, and stopped it. It is back; continue where you left off."
        );
        out.push((here(s), text));
    }
    out
}

fn path(state_dir: &Path) -> PathBuf {
    state_dir.join("restart.json")
}

#[must_use]
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

pub fn save(state_dir: &Path, p: &Pending) -> std::io::Result<()> {
    let text = serde_json::to_vec(p).map_err(std::io::Error::other)?;
    std::fs::write(path(state_dir), text)
}

/// The terminals the restart the previous run left handed over, leaving `restart.json` for [`take`]: a start that
/// fails after reading them still delivers the restart's messages on the next start.
#[must_use]
pub fn kept_terminals(state_dir: &Path) -> Vec<crate::terminal::Kept> {
    std::fs::read(path(state_dir))
        .ok()
        .and_then(|text| serde_json::from_slice::<Pending>(&text).ok())
        .map(|p| p.terminals)
        .unwrap_or_default()
}

/// The restart the previous run left, removed so it is settled once; `None` when there was none.
pub fn take(state_dir: &Path) -> Option<Pending> {
    let file = path(state_dir);
    let text = std::fs::read(&file).ok()?;
    if let Err(e) = std::fs::remove_file(&file) {
        tracing::warn!(error = %e, "cannot remove restart.json");
    }
    serde_json::from_slice(&text)
        .inspect_err(|e| tracing::warn!(error = %e, "unreadable restart.json"))
        .ok()
}

/// This process's program, as `notices` reports it.
#[must_use]
pub fn program() -> Program {
    let path = program_path();
    let modified = path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| {
            time::OffsetDateTime::from(t)
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        });
    Program {
        pid: std::process::id(),
        path: path.map_or_else(|| "?".to_owned(), |p| p.display().to_string()),
        modified,
    }
}

/// The program to run again: the absolute path it was started by (which names a newly installed file, where
/// Linux's `current_exe` would name the replaced one), else `current_exe`.
#[must_use]
pub fn program_path() -> Option<PathBuf> {
    std::env::args_os()
        .next()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::current_exe().ok())
}

/// Starts the program a restart would run (`program_path`) with `--help`, so a restart never runs into one that
/// cannot start. On macOS a program copied onto the installed file in place is killed at every start
/// (`OS_REASON_CODESIGNING`): the kernel keeps the signature it checked for that file.
pub fn check_program() -> Result<(), String> {
    let Some(program) = program_path() else {
        return Err("cannot tell which program runs".to_owned());
    };
    let shown = program.display();
    let status = std::process::Command::new(&program)
        .arg("--help")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("not restarting: cannot start {shown}: {e}"))?;
    if status.success() {
        return Ok(());
    }
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Err(format!(
            "not restarting: {shown} is killed when it starts (signal {signal}). On macOS this happens when the \
             program was copied onto the installed file in place; install it as a new file moved over the old one \
             (scripts/install-host.sh)"
        ));
    }
    Err(format!(
        "not restarting: {shown} --help ended with {status}"
    ))
}

/// Runs this program again with the same arguments, in this process on Unix (the pid and whatever supervises it
/// stay), as a new process on Windows. Returns only on failure.
pub fn run_again() -> std::io::Error {
    let Some(program) = program_path() else {
        return std::io::Error::other("cannot tell which program runs");
    };
    let mut cmd = std::process::Command::new(program);
    cmd.args(std::env::args_os().skip(1));
    #[cfg(unix)]
    {
        std::os::unix::process::CommandExt::exec(&mut cmd)
    }
    #[cfg(not(unix))]
    {
        match cmd.spawn() {
            Ok(_) => std::process::exit(0),
            Err(e) => e,
        }
    }
}
