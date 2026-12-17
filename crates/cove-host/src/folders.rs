//! Host folders and paths a client names: the project picker's folders, files a reply shows or cites.
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use cove_proto::Response;

/// Most recent folders returned.
pub const RECENT_LIMIT: usize = 20;

/// The user's home folder: `HOME`, or `USERPROFILE` on Windows (which has no `HOME`).
#[must_use]
pub fn home_dir() -> PathBuf {
    #[cfg(not(windows))]
    let var = "HOME";
    #[cfg(windows)]
    let var = "USERPROFILE";
    std::env::var_os(var).map(PathBuf::from).unwrap_or_default()
}

/// `path` as a reply cites it: itself when it names a file, or else, for a bare name, the one file of that name
/// in `base`'s repository (see [`crate::gitstate::named`]); `Err` with every such file when there are several.
pub async fn locate(base: &Path, path: &str) -> Result<String, Vec<String>> {
    if resolve(base, path).is_file() {
        return Ok(path.to_owned());
    }
    let mut named = crate::gitstate::named(base, path).await;
    match named.len() {
        0 => Ok(path.to_owned()),
        1 => Ok(named.pop().unwrap_or_default()),
        _ => Err(named),
    }
}

/// The file a client names by `path`: absolute, `~/`-relative, a `file://` URL, or relative to `base`.
#[must_use]
pub fn resolve(base: &Path, path: &str) -> PathBuf {
    let path = path.strip_prefix("file://").unwrap_or(path);
    match path.strip_prefix("~/") {
        Some(rest) => home_dir().join(rest),
        None => base.join(path),
    }
}

/// Separators after `~`: Windows accepts both `\` and `/`.
#[cfg(not(windows))]
const SEPARATORS: &[char] = &['/'];
#[cfg(windows)]
const SEPARATORS: &[char] = &['/', '\\'];

/// Lists the sub-folders of `path` (`home` when `None`); with `None` also the recent Claude Code folders.
pub fn list(path: Option<&str>, home: &Path) -> Result<Response, String> {
    let dir = match path.map(str::trim).filter(|p| !p.is_empty()) {
        None => home.to_owned(),
        Some(p) if p.starts_with('~') => {
            home.join(p.trim_start_matches('~').trim_start_matches(SEPARATORS))
        }
        Some(p) => PathBuf::from(p),
    };
    if !dir.is_absolute() {
        return Err(format!("{}: use an absolute path", dir.display()));
    }
    let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut folders: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter(|n| !n.starts_with('.'))
        .collect();
    folders.sort_by_key(|n| n.to_lowercase());
    let recent = if path.is_none() {
        recent_projects(&home.join(".claude/projects"), RECENT_LIMIT)
    } else {
        vec![]
    };
    Ok(Response::Folders {
        path: dir.to_string_lossy().into_owned(),
        parent: dir.parent().map(|p| p.to_string_lossy().into_owned()),
        folders,
        recent,
    })
}

/// Working folders of Claude Code transcripts under `projects_dir`, newest first, existing ones only.
#[must_use]
pub fn recent_projects(projects_dir: &Path, limit: usize) -> Vec<String> {
    let Ok(dirs) = std::fs::read_dir(projects_dir) else {
        return vec![];
    };
    let mut found: Vec<(SystemTime, String)> = dirs
        .filter_map(Result::ok)
        .filter_map(|d| newest_transcript(&d.path()))
        .filter_map(|(at, file)| Some((at, cwd_of(&file)?)))
        .filter(|(_, cwd)| Path::new(cwd).is_dir())
        .collect();
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    let mut out: Vec<String> = Vec::new();
    for (_, cwd) in found {
        if !out.contains(&cwd) {
            out.push(cwd);
        }
        if out.len() == limit {
            break;
        }
    }
    out
}

fn newest_transcript(dir: &Path) -> Option<(SystemTime, PathBuf)> {
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .max_by_key(|(t, _)| *t)
}

/// The `cwd` recorded in the first lines of a transcript.
fn cwd_of(file: &Path) -> Option<String> {
    use std::io::BufRead as _;
    let f = std::fs::File::open(file).ok()?;
    std::io::BufReader::new(f)
        .lines()
        .take(50)
        .map_while(Result::ok)
        .find_map(|line| {
            serde_json::from_str::<serde_json::Value>(&line)
                .ok()?
                .get("cwd")?
                .as_str()
                .map(str::to_owned)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_and_recent_projects() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        for d in ["code/app", "code/lib", "Zeta", ".hidden"] {
            std::fs::create_dir_all(h.join(d)).unwrap();
        }
        std::fs::write(h.join("file.txt"), "x").unwrap();
        let app = h.join("code/app");
        let t = h.join(".claude/projects/-code-app");
        std::fs::create_dir_all(&t).unwrap();
        std::fs::write(
            t.join("a.jsonl"),
            format!(
                "{{\"type\":\"summary\"}}\n{{\"cwd\":{:?}}}\n",
                app.to_str().unwrap()
            ),
        )
        .unwrap();
        let gone = h.join(".claude/projects/-gone");
        std::fs::create_dir_all(&gone).unwrap();
        std::fs::write(gone.join("b.jsonl"), "{\"cwd\":\"/no/such/dir\"}\n").unwrap();

        let Ok(Response::Folders {
            path,
            folders,
            recent,
            ..
        }) = list(None, h)
        else {
            panic!()
        };
        assert_eq!(path, h.to_str().unwrap());
        assert_eq!(folders, ["code", "Zeta"]);
        assert_eq!(recent, [app.to_str().unwrap()]);

        let Ok(Response::Folders {
            folders,
            recent,
            parent,
            ..
        }) = list(Some("~/code"), h)
        else {
            panic!()
        };
        assert_eq!(folders, ["app", "lib"]);
        assert!(recent.is_empty());
        assert_eq!(parent.as_deref(), h.to_str());

        assert!(list(Some("relative/x"), h).is_err());
        assert!(
            list(Some(h.join("nope").to_str().unwrap()), h)
                .unwrap_err()
                .contains("nope")
        );
    }
}
