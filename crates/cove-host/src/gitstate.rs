//! A session folder's branch, read with `git`. Parsing is pure; [`branch`] runs the command.
use std::path::Path;
use std::time::Duration;

use tokio::process::Command;

/// How long the git command may run.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// The branch from `git rev-parse --abbrev-ref HEAD`; a detached `HEAD` has none.
#[must_use]
pub fn parse_branch(stdout: &str) -> Option<String> {
    let name = stdout.trim();
    (!name.is_empty() && name != "HEAD").then(|| name.to_owned())
}

/// `dir`'s checked-out branch; `None` when detached, not a git repo, or git failed.
pub async fn branch(dir: &Path) -> Option<String> {
    let run = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(GIT_TIMEOUT, run).await.ok()?.ok()?;
    out.status
        .success()
        .then(|| parse_branch(&String::from_utf8_lossy(&out.stdout)))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_from_rev_parse() {
        assert_eq!(parse_branch("main\n").as_deref(), Some("main"));
        assert_eq!(parse_branch("HEAD\n"), None);
    }
}
