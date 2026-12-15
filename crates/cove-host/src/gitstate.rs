//! A session folder's branch and uncommitted changes, read with `git`. Parsing is pure; [`read`] runs the commands.
use std::path::Path;
use std::time::Duration;

use cove_proto::FileChange;
use tokio::process::Command;

/// The most of one file's patch a client gets; the rest is cut at a line boundary.
pub const MAX_PATCH_BYTES: usize = 64 * 1024;
/// The most of the whole diff read; files past it are left out.
const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;
/// How long one git command may run.
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

/// What git says about a folder. `changes` is `None` when the folder is not a git repo or git failed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitState {
    pub branch: Option<String>,
    pub changes: Option<Vec<FileChange>>,
}

/// The branch from `git rev-parse --abbrev-ref HEAD`; a detached `HEAD` has none.
#[must_use]
pub fn parse_branch(stdout: &str) -> Option<String> {
    let name = stdout.trim();
    (!name.is_empty() && name != "HEAD").then(|| name.to_owned())
}

/// Split a `git diff` into one patch per file, each cut to `max_bytes`.
#[must_use]
pub fn split_patch(diff: &str, max_bytes: usize) -> Vec<FileChange> {
    let mut files: Vec<FileChange> = Vec::new();
    for line in diff.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            files.push(FileChange {
                path: path_of(rest),
                patch: String::new(),
                truncated: false,
            });
        }
        let Some(file) = files.last_mut() else {
            continue;
        };
        if file.truncated {
            continue;
        }
        if file.patch.len() + line.len() > max_bytes {
            file.truncated = true;
        } else {
            file.patch.push_str(line);
        }
    }
    files
}

/// The new path of a `diff --git a/<old> b/<new>` header.
fn path_of(header: &str) -> String {
    let header = header.trim_end();
    header
        .rfind(" b/")
        .and_then(|at| header.get(at + 3..))
        .unwrap_or(header)
        .to_owned()
}

/// An untracked file as an added-file patch; binary content gives an empty patch.
#[must_use]
pub fn added_file(path: &str, content: &[u8], max_bytes: usize) -> FileChange {
    let Ok(text) = std::str::from_utf8(content) else {
        return FileChange {
            path: path.to_owned(),
            patch: String::new(),
            truncated: false,
        };
    };
    let lines: Vec<&str> = text.lines().collect();
    let body: String = lines.iter().map(|l| format!("+{l}\n")).collect();
    let diff = format!(
        "diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n{body}",
        lines.len()
    );
    split_patch(&diff, max_bytes)
        .into_iter()
        .next()
        .unwrap_or_default()
}

async fn git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let run = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(GIT_TIMEOUT, run).await.ok()?.ok()?;
    out.status.success().then_some(out.stdout)
}

/// Read `dir`'s branch and changes. Any failure gives an empty state.
pub async fn read(dir: &Path) -> GitState {
    let Some(head) = git(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).await else {
        return GitState::default();
    };
    let branch = parse_branch(&String::from_utf8_lossy(&head));
    let Some(diff) = git(dir, &["diff", "HEAD", "--no-color", "--no-ext-diff"]).await else {
        return GitState::default();
    };
    let diff = String::from_utf8_lossy(diff.get(..MAX_DIFF_BYTES).unwrap_or(&diff)).into_owned();
    let mut changes = split_patch(&diff, MAX_PATCH_BYTES);
    let Some(untracked) = git(dir, &["ls-files", "--others", "--exclude-standard", "-z"]).await
    else {
        return GitState::default();
    };
    let mut budget = MAX_DIFF_BYTES.saturating_sub(diff.len());
    for path in untracked.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf8_lossy(path).into_owned();
        let content = tokio::fs::read(dir.join(&path)).await.unwrap_or_default();
        let file = added_file(&path, &content, MAX_PATCH_BYTES.min(budget));
        budget = budget.saturating_sub(file.patch.len());
        changes.push(file);
    }
    GitState {
        branch,
        changes: Some(changes),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_from_rev_parse() {
        assert_eq!(parse_branch("main\n").as_deref(), Some("main"));
        assert_eq!(parse_branch("HEAD\n"), None);
    }

    #[test]
    fn patch_splits_per_file_and_truncates_at_cap() {
        let diff = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-1\n+2\n";
        let files = split_patch(diff, MAX_PATCH_BYTES);
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["a.rs", "b.rs"]
        );
        assert!(
            files
                .first()
                .is_some_and(|f| f.patch.ends_with("+y\n") && !f.truncated)
        );
        let cut = split_patch(diff, 40);
        assert!(
            cut.first()
                .is_some_and(|f| f.truncated && f.patch.len() <= 40 && f.patch.ends_with('\n'))
        );
    }
}
