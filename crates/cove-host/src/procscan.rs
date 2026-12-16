//! Finding a Claude Code process that already holds a session open (e.g. in a terminal).
use std::path::Path;
use std::time::{Duration, Instant};

/// Set on every `claude` this daemon starts, to the daemon's pid. A process carrying it whose daemon
/// is gone was left behind by a daemon that stopped mid-turn.
pub const DAEMON_PID_VAR: &str = "COVE_HOST_PID";

/// A running `claude` that has a session open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// Opened by someone else: a terminal, an editor, another live daemon.
    Foreign(u32),
    /// Started by a cove daemon that is no longer running.
    Orphan(u32),
}

pub trait ProcScan: Send + Sync {
    /// A running `claude` process whose arguments contain `claude_session_id`.
    fn claude_holding(&self, claude_session_id: &str) -> Option<Holder>;
    /// Ends `pid`: SIGTERM, then a kill after a grace period. Returns whether it is gone.
    fn end(&self, pid: u32) -> bool;
}

/// A holder started by a cove daemon (`marker` is its pid) is an orphan once that daemon is gone.
fn classify(pid: u32, marker: Option<u32>, daemon_alive: impl Fn(u32) -> bool) -> Holder {
    match marker {
        Some(daemon) if !daemon_alive(daemon) => Holder::Orphan(pid),
        _ => Holder::Foreign(pid),
    }
}

fn marker(environ: &[std::ffi::OsString]) -> Option<u32> {
    let prefix = format!("{DAEMON_PID_VAR}=");
    environ.iter().find_map(|kv| {
        kv.to_str()?
            .strip_prefix(&prefix)
            .and_then(|v| v.parse().ok())
    })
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

const END_GRACE: Duration = Duration::from_secs(5);

/// Scans the process table. Processes this daemon spawned are skipped.
pub struct SysinfoScan;

impl ProcScan for SysinfoScan {
    fn claude_holding(&self, claude_session_id: &str) -> Option<Holder> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let me = sysinfo::Pid::from_u32(std::process::id());
        let mut sys = System::new();
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cmd(UpdateKind::Always)
                .with_exe(UpdateKind::Always)
                .with_environ(UpdateKind::Always),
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
        let p = sys
            .processes()
            .values()
            .filter(|p| p.parent() != Some(me) && p.pid() != me)
            .find(|p| {
                is_claude(p)
                    && p.cmd()
                        .iter()
                        .any(|a| a.to_string_lossy().contains(claude_session_id))
            })?;
        Some(classify(p.pid().as_u32(), marker(p.environ()), |d| {
            sys.process(sysinfo::Pid::from_u32(d)).is_some()
        }))
    }

    fn end(&self, pid: u32) -> bool {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, Signal, System};
        let pid = sysinfo::Pid::from_u32(pid);
        let mut sys = System::new();
        let mut refresh = |sys: &mut System| {
            sys.refresh_processes_specifics(
                ProcessesToUpdate::Some(&[pid]),
                true,
                ProcessRefreshKind::nothing(),
            );
            sys.process(pid).is_none()
        };
        let gone_within = |sys: &mut System, refresh: &mut dyn FnMut(&mut System) -> bool| {
            let deadline = Instant::now() + END_GRACE;
            while Instant::now() < deadline {
                if refresh(sys) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            refresh(sys)
        };
        if refresh(&mut sys) {
            return true;
        }
        // Windows has no SIGTERM: `kill_with` returns `None` there and the kill below ends it.
        if let Some(p) = sys.process(pid) {
            p.kill_with(Signal::Term);
        }
        if gone_within(&mut sys, &mut refresh) {
            return true;
        }
        if let Some(p) = sys.process(pid) {
            p.kill();
        }
        gone_within(&mut sys, &mut refresh)
    }
}
