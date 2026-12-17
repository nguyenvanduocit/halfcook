//! The user's login-shell environment, so `claude` runs as it does in their terminal.
use std::io;
#[cfg(not(windows))]
use std::process::{Command, Stdio};

/// Runs `$SHELL -lc 'env -0'` and returns its variables; with no login shell to ask, the daemon's own.
#[cfg(not(windows))]
pub fn capture_login_env() -> io::Result<Vec<(String, String)>> {
    let Some(shell) = login_shell() else {
        return Ok(own_env());
    };
    let out = Command::new(&shell)
        .args(["-lc", "env -0"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "{shell} -lc 'env -0' failed: {}",
            out.status
        )));
    }
    Ok(parse_env0(&out.stdout))
}

/// The shell to ask. A LaunchAgent starts with almost no environment, `SHELL` included, so macOS falls
/// back to its default shell.
#[cfg(target_os = "macos")]
pub fn login_shell() -> Option<String> {
    Some(std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_owned()))
}

/// The shell to ask. A systemd user service gets `SHELL` from the user's account. A process without it
/// (a container's entrypoint) already runs in the environment its machine was set up with, which a login
/// shell would replace: Debian's `/etc/profile` resets `PATH`.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn login_shell() -> Option<String> {
    std::env::var("SHELL").ok().filter(|s| !s.is_empty())
}

/// Windows has no login shell to ask: a process started at logon (the Scheduled Task) or from a terminal
/// already holds the user's whole environment (system and user variables), so the daemon passes its own
/// on.
#[cfg(windows)]
pub fn capture_login_env() -> io::Result<Vec<(String, String)>> {
    Ok(own_env())
}

/// The daemon's own environment. Variables that are not valid Unicode are skipped.
fn own_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// Parses NUL-separated `KEY=value` entries.
#[must_use]
pub fn parse_env0(raw: &[u8]) -> Vec<(String, String)> {
    raw.split(|b| *b == 0)
        .filter_map(|entry| {
            let (k, v) = std::str::from_utf8(entry).ok()?.split_once('=')?;
            (!k.is_empty()).then(|| (k.to_owned(), v.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_nul_separated_env() {
        let env = super::parse_env0(b"PATH=/a:/b\0MULTI=x\ny\0EQ=a=b\0broken\0");
        assert_eq!(
            env,
            [
                ("PATH".into(), "/a:/b".into()),
                ("MULTI".into(), "x\ny".into()),
                ("EQ".into(), "a=b".into())
            ]
        );
    }
}
