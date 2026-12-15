//! The user's login-shell environment, so `claude` runs as it does in their terminal.
use std::io;
use std::process::{Command, Stdio};

/// Runs `$SHELL -lc 'env -0'` and returns its variables.
pub fn capture_login_env() -> io::Result<Vec<(String, String)>> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/zsh".to_owned());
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
