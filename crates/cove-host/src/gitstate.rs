//! A session folder's branch and its files by name, read with `git`. Parsing is pure; [`branch`] and [`named`]
//! run the command.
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

/// The files named `name` anywhere in `dir`'s repository, relative to `dir`: tracked, or untracked and not
/// ignored. Empty when `name` holds a `/` or a glob character, `dir` is not a git repo, or git failed.
pub async fn named(dir: &Path, name: &str) -> Vec<String> {
    if name.is_empty() || name.contains(['/', '\\', '*', '?', '[', ']', ':']) {
        return Vec::new();
    }
    let run = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["ls-files", "-z", "--cached", "--others", "--exclude-standard", "--"])
        .arg(format!(":(glob)**/{name}"))
        .kill_on_drop(true)
        .output();
    let Some(out) = tokio::time::timeout(GIT_TIMEOUT, run).await.ok().and_then(Result::ok) else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    let mut files: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|f| !f.is_empty())
        .map(str::to_owned)
        .collect();
    // A file both tracked and changed is listed once per state.
    files.dedup();
    files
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
