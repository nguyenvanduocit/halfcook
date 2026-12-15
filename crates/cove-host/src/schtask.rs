//! The Windows Scheduled Task that keeps `cove-host run` running, in place of the macOS LaunchAgent.
//!
//! A task, not a service: `claude` needs the user's own login (profile, credentials, PATH), which a
//! service account does not have. The task runs as the current user, starts at their logon, needs no
//! administrator rights, and a time trigger fires every 5 minutes so a daemon that died comes back (a
//! start is ignored while one is running), the way launchd's `KeepAlive` restarts it. The repetition
//! sits on its own trigger because a logon trigger's repetition only begins at a logon, and Task
//! Scheduler does not count a crashed or killed process as a failure to restart.
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const TASK: &str = "cove-host";

/// What `--no-tailnet` answers on Windows: the cove app (the only local client) does not run here.
pub const NO_TAILNET: &str =
    "--no-tailnet is not supported on Windows: the host serves the cove app over the tailnet only";

/// How long `install`/`reload` wait for the old daemon to end before starting the new one.
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// One command-line argument as `CommandLineToArgvW` reads it back. Paths cannot contain `"`, so only
/// trailing backslashes need doubling (they would otherwise escape the closing quote).
fn quote(arg: &Path) -> String {
    let s = arg.to_string_lossy();
    let trailing = s.len() - s.trim_end_matches('\\').len();
    format!("\"{s}{}\"", "\\".repeat(trailing))
}

/// `conhost.exe` from the Windows directory. Running the daemon under `conhost --headless` gives it a
/// console nobody sees: started directly, a console program opens a window at logon, and closing that
/// window would stop the host.
fn conhost() -> PathBuf {
    let windir = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
    windir.join("System32").join("conhost.exe")
}

/// The task definition: run `exe --state-dir <state> run --log-file <log>` hidden, at `user`'s logon
/// and every 5 minutes (while they are logged on) unless already running, with no time limit.
#[must_use]
pub fn task_xml(user: &str, conhost: &Path, exe: &Path, state_dir: &Path, log: &Path) -> String {
    let args = format!(
        "--headless {} --state-dir {} run --log-file {}",
        quote(exe),
        quote(state_dir),
        quote(log)
    );
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Runs cove-host: Claude Code sessions for cove clients on the tailnet.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
    <TimeTrigger>
      <Repetition>
        <Interval>PT5M</Interval>
        <StopAtDurationEnd>false</StopAtDurationEnd>
      </Repetition>
      <StartBoundary>2020-01-01T00:00:00</StartBoundary>
      <Enabled>true</Enabled>
    </TimeTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings>
      <StopOnIdleEnd>false</StopOnIdleEnd>
      <RestartOnIdle>false</RestartOnIdle>
    </IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>7</Priority>
    <RestartOnFailure>
      <Interval>PT1M</Interval>
      <Count>999</Count>
    </RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{command}</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{dir}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#,
        user = xml_escape(user),
        command = xml_escape(&conhost.to_string_lossy()),
        args = xml_escape(&args),
        dir = xml_escape(&state_dir.to_string_lossy()),
    )
}

/// `DOMAIN\user` of the current user, as the logon trigger and principal name it.
fn current_user() -> io::Result<String> {
    let user = std::env::var("USERNAME").map_err(|_| io::Error::other("USERNAME is not set"))?;
    Ok(match std::env::var("USERDOMAIN") {
        Ok(domain) if !domain.is_empty() => format!("{domain}\\{user}"),
        _ => user,
    })
}

fn schtasks(args: &[&str]) -> io::Result<String> {
    let out = Command::new("schtasks").args(args).output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(io::Error::other(format!(
            "schtasks {} failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Whether the task is running now. Asks PowerShell, whose state names are not localized as
/// `schtasks /Query` output is.
fn running() -> io::Result<bool> {
    let out = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!("(Get-ScheduledTask -TaskName '{TASK}').State"),
        ])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "Get-ScheduledTask {TASK} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim() == "Running")
}

/// Whether a command line is `cove-host … --state-dir <state_dir> … run`: a daemon of this state
/// directory.
fn serves(args: &[String], state_dir: &Path) -> bool {
    let want = state_dir.to_string_lossy().to_lowercase();
    let is_host = args.first().is_some_and(|a| {
        Path::new(a)
            .file_stem()
            .is_some_and(|s| s.eq_ignore_ascii_case("cove-host"))
    });
    let dir = args
        .iter()
        .enumerate()
        .find_map(|(i, a)| match a.strip_prefix("--state-dir") {
            Some("") => args.get(i + 1).map(String::as_str),
            Some(rest) => rest.strip_prefix('='),
            None => None,
        });
    is_host && args.iter().any(|a| a == "run") && dir.is_some_and(|d| d.to_lowercase() == want)
}

/// Kills the daemons of `state_dir` with their process trees (the `claude` processes they started).
/// Ending the task is not enough: `schtasks /End` stops `conhost` and leaves its child running, holding
/// the pipe. Killing is the Windows counterpart of launchd's restart: there is no SIGTERM to send a
/// windowless console process, and the daemon's state on disk survives a kill.
fn kill_daemons(state_dir: &Path) -> io::Result<()> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    let me = std::process::id();
    let pids: Vec<u32> = sys
        .processes()
        .values()
        .filter(|p| p.pid().as_u32() != me)
        .filter(|p| {
            let args: Vec<String> = p
                .cmd()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            serves(&args, state_dir)
        })
        .map(|p| p.pid().as_u32())
        .collect();
    for pid in pids {
        let out = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .output()?;
        // 128: the process ended on its own in the meantime.
        if !out.status.success() && out.status.code() != Some(128) {
            return Err(io::Error::other(format!(
                "taskkill /PID {pid} failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
    }
    Ok(())
}

/// Stops the daemon of `state_dir` and waits until the task is no longer running: a start while the
/// old one is up would be ignored (`IgnoreNew`).
fn stop(state_dir: &Path) -> io::Result<()> {
    kill_daemons(state_dir)?;
    if running()? {
        schtasks(&["/End", "/TN", TASK])?;
    }
    let started = Instant::now();
    while running()? {
        if started.elapsed() > STOP_TIMEOUT {
            return Err(io::Error::other(format!(
                "the {TASK} task is still running {}s after its daemon was stopped",
                STOP_TIMEOUT.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Ok(())
}

/// Registers the task for this executable (replacing an older one) and (re)starts it. Returns the path
/// of the task definition it registered.
pub fn install(state_dir: &Path, no_tailnet: bool) -> io::Result<PathBuf> {
    if no_tailnet {
        return Err(io::Error::other(NO_TAILNET));
    }
    let exe = std::env::current_exe()?;
    std::fs::create_dir_all(state_dir)?;
    let xml = task_xml(
        &current_user()?,
        &conhost(),
        &exe,
        state_dir,
        &state_dir.join("cove-host.log"),
    );
    let path = state_dir.join("cove-host-task.xml");
    // Task Scheduler reads the definition as UTF-16 (little-endian, with a byte order mark).
    let bytes: Vec<u8> = std::iter::once(0xFEFF_u16)
        .chain(xml.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    std::fs::write(&path, bytes)?;
    let exists = schtasks(&["/Query", "/TN", TASK]).is_ok();
    if exists {
        stop(state_dir)?;
    }
    schtasks(&[
        "/Create",
        "/TN",
        TASK,
        "/XML",
        &path.to_string_lossy(),
        "/F",
    ])?;
    schtasks(&["/Run", "/TN", TASK])?;
    Ok(path)
}

/// Restarts the daemon; the new process reads the user's environment again.
pub fn reload(state_dir: &Path) -> io::Result<()> {
    stop(state_dir)?;
    schtasks(&["/Run", "/TN", TASK]).map(drop)
}

#[cfg(test)]
mod tests {
    #[test]
    fn task_runs_the_daemon_hidden_at_logon() {
        let x = super::task_xml(
            r"PC\me",
            r"C:\Windows\System32\conhost.exe".as_ref(),
            r"C:\a b\cove-host.exe".as_ref(),
            r"C:\s&t\".as_ref(),
            r"C:\s&t\cove-host.log".as_ref(),
        );
        assert!(x.contains(
            r#"<Arguments>--headless &quot;C:\a b\cove-host.exe&quot; --state-dir &quot;C:\s&amp;t\\&quot; run --log-file &quot;C:\s&amp;t\cove-host.log&quot;</Arguments>"#
        ));
        assert!(x.contains(r"<UserId>PC\me</UserId>"));
        assert!(x.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(x.contains("<TimeTrigger>\n      <Repetition>\n        <Interval>PT5M</Interval>"));
        assert!(x.contains("<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>"));
    }

    #[test]
    fn finds_the_daemon_of_a_state_dir() {
        let args = |s: &str| s.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let dir: &std::path::Path = r"C:\S\host".as_ref();
        assert!(super::serves(
            &args(r"C:\bin\cove-host.exe --state-dir c:\s\host run --log-file x"),
            dir
        ));
        assert!(super::serves(
            &args(r"cove-host --state-dir=C:\S\host run"),
            dir
        ));
        assert!(!super::serves(
            &args(r"C:\bin\cove-host.exe --state-dir C:\other run"),
            dir
        ));
        assert!(!super::serves(
            &args(r"C:\bin\cove-host.exe --state-dir C:\S\host status"),
            dir
        ));
        assert!(!super::serves(
            &args(r"C:\bin\conhost.exe --headless cove-host.exe --state-dir C:\S\host run"),
            dir
        ));
    }
}
