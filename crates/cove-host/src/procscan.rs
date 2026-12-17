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

/// One row of the process table, as a session's process tree shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcRow {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub args: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub running_secs: u64,
}

/// `root` and every process under it, depth first, children in pid order; empty when `root` is not in `rows`.
#[must_use]
pub fn process_tree(rows: &[ProcRow], root: u32) -> Vec<cove_proto::ProcessInfo> {
    let mut children = std::collections::HashMap::<u32, Vec<&ProcRow>>::new();
    for r in rows {
        if let Some(parent) = r.parent.filter(|&p| p != r.pid) {
            children.entry(parent).or_default().push(r);
        }
    }
    for list in children.values_mut() {
        list.sort_by_key(|r| r.pid);
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut stack: Vec<(&ProcRow, u8)> = rows
        .iter()
        .filter(|r| r.pid == root)
        .map(|r| (r, 0))
        .take(1)
        .collect();
    while let Some((r, depth)) = stack.pop() {
        if !seen.insert(r.pid) {
            continue;
        }
        out.push(cove_proto::ProcessInfo {
            pid: r.pid,
            depth,
            name: r.name.clone(),
            args: r.args.clone(),
            cpu_percent: r.cpu_percent,
            memory_bytes: r.memory_bytes,
            running_secs: r.running_secs,
        });
        if let Some(kids) = children.get(&r.pid) {
            stack.extend(kids.iter().rev().map(|k| (*k, depth.saturating_add(1))));
        }
    }
    out
}

/// Samples the process table for session process trees. It keeps the last sample, so a process's CPU use is
/// measured since the previous request.
#[derive(Default)]
pub struct ProcessSampler(std::sync::Mutex<Option<sysinfo::System>>);

impl ProcessSampler {
    /// `root`'s process tree now. Blocks while it reads the process table.
    pub fn tree(&self, root: u32) -> Vec<cove_proto::ProcessInfo> {
        self.trees(&[root]).into_iter().flatten().collect()
    }

    /// The process tree of each of `roots`, from one read of the process table; empty for a root that is gone.
    pub fn trees(&self, roots: &[u32]) -> Vec<Vec<cove_proto::ProcessInfo>> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let mut guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sys = guard.get_or_insert_with(System::new);
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_cmd(UpdateKind::OnlyIfNotSet),
        );
        let rows: Vec<ProcRow> = sys
            .processes()
            .values()
            .map(|p| ProcRow {
                pid: p.pid().as_u32(),
                parent: p.parent().map(sysinfo::Pid::as_u32),
                name: p.name().to_string_lossy().into_owned(),
                args: p
                    .cmd()
                    .iter()
                    .skip(1)
                    .map(|a| a.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" "),
                cpu_percent: p.cpu_usage(),
                memory_bytes: p.memory(),
                running_secs: p.run_time(),
            })
            .collect();
        roots.iter().map(|&root| process_tree(&rows, root)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, parent: Option<u32>) -> ProcRow {
        ProcRow {
            pid,
            parent,
            name: format!("p{pid}"),
            args: String::new(),
            cpu_percent: 0.0,
            memory_bytes: 0,
            running_secs: 0,
        }
    }

    #[test]
    fn process_tree_is_depth_first_under_the_root() {
        // 10 ─ 30 ─ 31
        //    └ 20
        // 1 and 40 are outside the tree; 50 is its own parent.
        let rows = [
            row(1, None),
            row(31, Some(30)),
            row(20, Some(10)),
            row(10, Some(1)),
            row(30, Some(10)),
            row(40, Some(1)),
            row(50, Some(50)),
        ];
        let tree: Vec<(u32, u8)> = process_tree(&rows, 10)
            .iter()
            .map(|p| (p.pid, p.depth))
            .collect();
        assert_eq!(tree, [(10, 0), (20, 1), (30, 1), (31, 2)]);
        assert!(process_tree(&rows, 99).is_empty());
    }
}
