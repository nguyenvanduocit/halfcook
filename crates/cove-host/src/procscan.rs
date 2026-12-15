//! Finding a Claude Code process that already holds a session open (e.g. in a terminal).
use std::path::Path;

pub trait ProcScan: Send + Sync {
    /// PID of a running `claude` process whose arguments contain `claude_session_id`.
    fn claude_holding(&self, claude_session_id: &str) -> Option<u32>;
}

#[cfg(not(windows))]
fn is_claude_name(n: &str) -> bool {
    n == "claude" || n == "node"
}

/// Windows process names carry `.exe` and are case-insensitive.
#[cfg(windows)]
fn is_claude_name(n: &str) -> bool {
    let n = n.to_ascii_lowercase();
    let n = n.strip_suffix(".exe").unwrap_or(&n);
    n == "claude" || n == "node"
}

/// Scans the process table. Processes this daemon spawned are skipped.
pub struct SysinfoScan;

impl ProcScan for SysinfoScan {
    fn claude_holding(&self, claude_session_id: &str) -> Option<u32> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let me = sysinfo::Pid::from_u32(std::process::id());
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(UpdateKind::Always)
                .with_exe(UpdateKind::Always),
        );
        let is_claude = |p: &sysinfo::Process| {
            let base = |s: &std::ffi::OsStr| {
                Path::new(s)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            };
            [
                Some(p.name().to_string_lossy().into_owned()),
                p.cmd().first().and_then(|a| base(a)),
                p.exe().and_then(|e| base(e.as_os_str())),
            ]
            .into_iter()
            .flatten()
            .any(|n| is_claude_name(&n))
        };
        sys.processes()
            .values()
            .filter(|p| p.parent() != Some(me) && p.pid() != me)
            .find(|p| {
                is_claude(p)
                    && p.cmd()
                        .iter()
                        .any(|a| a.to_string_lossy().contains(claude_session_id))
            })
            .map(|p| p.pid().as_u32())
    }
}
