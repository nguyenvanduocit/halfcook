//! The systemd user service that keeps `cove-host run` running on Linux, in place of the macOS LaunchAgent.
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const UNIT: &str = "cove-host.service";

/// The unit file: run `exe run` with the user's service manager and restart it when it exits.
#[must_use]
pub fn unit(exe: &Path, state_dir: &Path, log: &Path, no_tailnet: bool) -> String {
    // ExecStart takes C-style quoted words where `%` starts a specifier and `$` a variable.
    let arg = |p: &Path| {
        let s = p
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
            .replace('$', "$$");
        format!("\"{s}\"")
    };
    // `append:` takes the rest of the line as the path; only `%` is special there.
    let log = log.to_string_lossy().replace('%', "%%");
    format!(
        "[Unit]
Description=cove host: runs Claude Code sessions for cove clients

[Service]
ExecStart={exe} --state-dir {state} run{flag}
Restart=always
RestartSec=2
StandardOutput=append:{log}
StandardError=append:{log}

[Install]
WantedBy=default.target
",
        exe = arg(exe),
        state = arg(state_dir),
        flag = if no_tailnet { " --no-tailnet" } else { "" },
    )
}

fn unit_path() -> io::Result<PathBuf> {
    let config = match std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(
            std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?,
        )
        .join(".config"),
    };
    Ok(config.join("systemd/user").join(UNIT))
}

fn systemctl(args: &[&str]) -> io::Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .map_err(|e| no_manager(&format!("systemctl: {e}")))?;
    if status.success() {
        Ok(())
    } else {
        Err(no_manager(&format!(
            "systemctl --user {} failed: {status}",
            args.join(" ")
        )))
    }
}

fn no_manager(cause: &str) -> io::Error {
    io::Error::other(format!(
        "{cause}. Without a systemd user manager (a container, for one), start `cove-host run` from the machine's own startup instead"
    ))
}

/// Writes the service for this executable, enables it and (re)starts it. Returns the unit path.
pub fn install(state_dir: &Path, no_tailnet: bool) -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = unit_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::create_dir_all(state_dir)?;
    std::fs::write(
        &path,
        unit(
            &exe,
            state_dir,
            &state_dir.join("cove-host.log"),
            no_tailnet,
        ),
    )?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", UNIT])?;
    systemctl(&["restart", UNIT])?;
    Ok(path)
}

/// Restarts the service; the new process captures the login-shell environment again.
pub fn reload() -> io::Result<()> {
    systemctl(&["restart", UNIT])
}

#[cfg(test)]
mod tests {
    #[test]
    fn unit_runs_the_daemon() {
        let u = super::unit(
            "/a b/cove-host".as_ref(),
            "/s%t$".as_ref(),
            "/s%t$/cove-host.log".as_ref(),
            true,
        );
        assert!(
            u.contains("ExecStart=\"/a b/cove-host\" --state-dir \"/s%%t$$\" run --no-tailnet\n")
        );
        assert!(u.contains("StandardOutput=append:/s%%t$/cove-host.log\n"));
        assert!(u.contains("Restart=always\n"));
    }
}
