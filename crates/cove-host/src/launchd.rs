//! The macOS LaunchAgent that keeps `cove-host run` running.
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const LABEL: &str = "dev.cove.host";

/// The agent's property list: run `exe run` at login and restart it when it exits.
#[must_use]
pub fn plist(exe: &Path, state_dir: &Path, log: &Path, no_tailnet: bool) -> String {
    let esc = |p: &Path| {
        p.to_string_lossy()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{exe}</string><string>--state-dir</string><string>{state}</string><string>run</string>{flag}</array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict>
</plist>
"#,
        exe = esc(exe),
        state = esc(state_dir),
        log = esc(log),
        flag = if no_tailnet {
            "<string>--no-tailnet</string>"
        } else {
            ""
        },
    )
}

fn plist_path() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?;
    Ok(PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

fn domain() -> io::Result<String> {
    let out = Command::new("id").arg("-u").output()?;
    Ok(format!(
        "gui/{}",
        String::from_utf8_lossy(&out.stdout).trim()
    ))
}

fn launchctl(args: &[&str]) -> io::Result<()> {
    let status = Command::new("launchctl").args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "launchctl {} failed: {status}",
            args.join(" ")
        )))
    }
}

/// Writes the agent for this executable and (re)loads it. Returns the plist path.
pub fn install(state_dir: &Path, no_tailnet: bool) -> io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let path = plist_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::create_dir_all(state_dir)?;
    std::fs::write(
        &path,
        plist(
            &exe,
            state_dir,
            &state_dir.join("cove-host.log"),
            no_tailnet,
        ),
    )?;
    let domain = domain()?;
    // Not loaded yet is fine.
    let _ = Command::new("launchctl")
        .args(["bootout", &format!("{domain}/{LABEL}")])
        .status();
    launchctl(&["bootstrap", &domain, &path.to_string_lossy()])?;
    Ok(path)
}

/// Restarts the agent; the new process captures the login-shell environment again.
pub fn reload() -> io::Result<()> {
    launchctl(&["kickstart", "-k", &format!("{}/{LABEL}", domain()?)])
}

#[cfg(test)]
mod tests {
    #[test]
    fn plist_runs_the_daemon() {
        let p = super::plist(
            "/a b/cove-host".as_ref(),
            "/s&t".as_ref(),
            "/s&t/cove-host.log".as_ref(),
            false,
        );
        assert!(p.contains("<string>/a b/cove-host</string><string>--state-dir</string><string>/s&amp;t</string><string>run</string></array>"));
        assert!(p.contains("<key>KeepAlive</key><true/>"));
    }

    #[test]
    fn plist_can_serve_the_socket_only() {
        let p = super::plist("/x".as_ref(), "/s".as_ref(), "/s/l".as_ref(), true);
        assert!(p.contains("<string>run</string><string>--no-tailnet</string></array>"));
    }
}
