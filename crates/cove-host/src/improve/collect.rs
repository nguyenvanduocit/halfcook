//! What a report says about this host: version, log, the reporting session, its recent turns and the processes
//! the daemon runs. Each part that cannot be read says why instead, so a report always goes out.
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::Duration;

use cove_proto::AgentAddr;
use serde_json::json;

use super::report::Part;
use crate::agents::Agents;
use crate::procscan::DAEMON_PID_VAR;

/// Lines of the host log a report carries.
const LOG_LINES: usize = 2000;
/// Bytes read from the end of the log to find those lines.
const LOG_TAIL_BYTES: u64 = 8 * 1024 * 1024;
/// Turns of the reporting session a report carries.
const TURNS: u32 = 5;
/// How long `claude --version` may take.
const CLAUDE_VERSION_WAIT: Duration = Duration::from_secs(5);

/// The host's parts of a report filed by `me`, from the daemon whose state is in `state_dir`.
pub async fn host_parts(
    agents: &Agents,
    me: &AgentAddr,
    state_dir: &Path,
    claude_env: &[(String, String)],
) -> Vec<Part> {
    let session = match agents.status(me).await {
        Ok(info) => {
            serde_json::to_string_pretty(&json!({ "address": me.to_string(), "session": info }))
                .unwrap_or_else(|e| format!("cannot write the session: {e}"))
        }
        Err(e) => format!("cannot read the session {me}: {e}"),
    };
    let transcript = match agents.transcript(me, TURNS, None).await {
        Ok(t) => t.text,
        Err(e) => format!("cannot read the transcript of {me}: {e}"),
    };
    let log_path = state_dir.join("cove-host.log");
    let log = tokio::task::spawn_blocking(move || log_tail(&log_path))
        .await
        .unwrap_or_else(|e| format!("cannot read the log: {e}"));
    let metrics = tokio::task::spawn_blocking(metrics)
        .await
        .unwrap_or_else(|e| format!("cannot read the processes: {e}"));
    vec![
        Part::text("host.txt", host_text(me, claude_env).await),
        Part::text("cove-host.log", log),
        Part::text("session.json", session),
        Part::text("transcript.txt", transcript),
        Part::text("metrics.json", metrics),
    ]
}

/// `claude_env`: the environment sessions run `claude` with, so the version is of the `claude` they run.
async fn host_text(me: &AgentAddr, claude_env: &[(String, String)]) -> String {
    let mut command = tokio::process::Command::new(crate::launcher::claude_binary(claude_env));
    if !claude_env.is_empty() {
        command
            .env_clear()
            .envs(claude_env.iter().map(|(k, v)| (k, v)));
    }
    let claude = tokio::time::timeout(CLAUDE_VERSION_WAIT, command.arg("--version").output()).await;
    let claude = match claude {
        Ok(Ok(out)) if out.status.success() => {
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }
        Ok(Ok(out)) => format!("failed: {}", String::from_utf8_lossy(&out.stderr).trim()),
        Ok(Err(e)) => format!("cannot run: {e}"),
        Err(_) => "no answer in 5 s".to_owned(),
    };
    format!(
        "host: {}\ncove-host: {}\nos: {} {}\npid: {}\nclaude: {claude}\n",
        me.host,
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::process::id(),
    )
}

/// The last [`LOG_LINES`] lines of the log at `path`, or why there are none.
fn log_tail(path: &Path) -> String {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) => return format!("no log at {}: {e}", path.display()),
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    let mut bytes = Vec::new();
    if let Err(e) = file
        .seek(SeekFrom::Start(start))
        .and_then(|_| file.read_to_end(&mut bytes))
    {
        return format!("cannot read {}: {e}", path.display());
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(LOG_LINES);
    lines.get(from..).unwrap_or_default().join("\n")
}

/// Memory and CPU time of this daemon and of every process its sessions started (`claude` and what it runs), as
/// JSON.
fn metrics() -> String {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let me = std::process::id();
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_cpu()
            .with_environ(UpdateKind::Always),
    );
    let marker = format!("{DAEMON_PID_VAR}={me}");
    let row = |p: &sysinfo::Process| {
        json!({
            "pid": p.pid().as_u32(),
            "name": p.name().to_string_lossy(),
            "rss_bytes": p.memory(),
            "virtual_bytes": p.virtual_memory(),
            "run_time_s": p.run_time(),
            "cpu_time_ms": p.accumulated_cpu_time(),
        })
    };
    let daemon = sys.process(sysinfo::Pid::from_u32(me)).map(row);
    let sessions: Vec<_> = sys
        .processes()
        .values()
        .filter(|p| p.environ().iter().any(|e| e.to_string_lossy() == marker))
        .map(row)
        .collect();
    serde_json::to_string_pretty(&json!({ "daemon": daemon, "session_processes": sessions }))
        .unwrap_or_else(|e| format!("cannot write the metrics: {e}"))
}
