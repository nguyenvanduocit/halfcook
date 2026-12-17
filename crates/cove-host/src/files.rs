//! Files a prompt carries, or a terminal is given, stored once per session or terminal by content hash under their
//! own name, so Claude or the shell reads them by path.
use std::path::{Path, PathBuf};

use base64::Engine as _;
use cove_proto::{FILE_BUDGET, FileId, FileInput, FileRef, MAX_FILES};
use sha2::{Digest as _, Sha256};

use crate::agents::AgentError;
use crate::store::StoreError;

/// Longest file name kept, in UTF-8 bytes: under the 255 bytes APFS and ext4 allow.
const MAX_NAME: usize = 200;
/// Hex digits of the content hash that name a file's folder.
const ID_LEN: usize = 16;

pub struct FileStore {
    dir: PathBuf,
}

impl FileStore {
    /// Sessions' files: `<state>/sessions/<session>/files`.
    #[must_use]
    pub fn new(state_dir: &Path) -> FileStore {
        FileStore {
            dir: state_dir.join("sessions"),
        }
    }

    /// Terminals' files: `<state>/terminals/<terminal>/files`.
    #[must_use]
    pub fn terminals(state_dir: &Path) -> FileStore {
        FileStore {
            dir: state_dir.join("terminals"),
        }
    }

    /// `<owner>/files`; an owner id that is not a plain id (ULID letters and digits) names no folder.
    fn files_dir(&self, owner: &str) -> Result<PathBuf, StoreError> {
        if owner.is_empty() || !owner.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(StoreError::NotFound(owner.to_owned()));
        }
        Ok(self.dir.join(owner).join("files"))
    }

    /// Stores `file` at `<owner>/files/<hash>/<name>` (`owner` a session's or terminal's id); the same bytes under the
    /// same name are stored once.
    pub fn put(&self, owner: &str, file: &FileInput) -> Result<(FileRef, PathBuf), StoreError> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&file.data_base64)
            .map_err(|e| StoreError::InvalidFile(format!("bad data for {}: {e}", file.name)))?;
        let name = safe_name(&file.name);
        let mut hash = Sha256::new();
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(&bytes);
        let id = FileId(hex(&hash.finalize()).chars().take(ID_LEN).collect());
        let dir = self.files_dir(owner)?.join(&id.0);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(&name);
        if !path.exists() {
            let tmp = dir.join(".partial");
            std::fs::write(&tmp, &bytes)?;
            std::fs::rename(&tmp, &path)?;
        }
        let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        Ok((FileRef { id, name, size }, path))
    }

    /// The stored file's name and bytes.
    pub fn get(&self, owner: &str, id: &FileId) -> Result<(String, Vec<u8>), StoreError> {
        let not_found = || StoreError::NotFound(format!("file {id}"));
        if id.0.len() != ID_LEN || !id.0.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(not_found());
        }
        let dir = self.files_dir(owner)?.join(&id.0);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(not_found()),
            Err(e) => return Err(e.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            return Ok((name, std::fs::read(entry.path())?));
        }
        Err(not_found())
    }
}

/// Characters replaced in a stored name. `<>:"|?*` are reserved on Windows (`C:x` would name a path outside the
/// file's folder, `x:y` an alternate data stream). `$`, `%` and the backtick would be live inside the double quotes
/// a Windows terminal paste uses (PowerShell subexpressions and escapes, cmd variables).
const REPLACED: [char; 10] = ['<', '>', ':', '"', '|', '?', '*', '$', '%', '`'];

/// Names Windows keeps for devices, whatever the extension.
const DEVICES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// The name a file is stored under, the same on every host: its last path component, no leading dots, no control
/// characters, at most [`MAX_NAME`] bytes (cut between characters), [`REPLACED`] characters as `_`, no trailing dots
/// or spaces, and a Windows device name (`CON`, `com1.txt`) prefixed with `_`. `file` when nothing is left.
#[must_use]
pub fn safe_name(name: &str) -> String {
    let plain: String = plain_name(name)
        .chars()
        .map(|c| if REPLACED.contains(&c) { '_' } else { c })
        .collect();
    let trimmed = plain.trim_end_matches(['.', ' ']);
    if trimmed.trim().is_empty() {
        return "file".to_owned();
    }
    let stem = trimmed.split('.').next().unwrap_or_default().trim_end();
    let numbered = |prefix: &str| {
        stem.len() == 4
            && stem.get(..3).is_some_and(|p| p.eq_ignore_ascii_case(prefix))
            && stem.as_bytes().get(3).is_some_and(u8::is_ascii_digit)
    };
    let device = DEVICES.iter().any(|d| stem.eq_ignore_ascii_case(d)) || numbered("COM") || numbered("LPT");
    if device {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// The last path component, no leading dots, no control characters, at most [`MAX_NAME`] bytes.
fn plain_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let mut cut = String::new();
    for c in last
        .trim_start_matches('.')
        .chars()
        .filter(|c| !c.is_control())
    {
        if cut.len().saturating_add(c.len_utf8()) > MAX_NAME {
            break;
        }
        cut.push(c);
    }
    if cut.trim().is_empty() {
        "file".to_owned()
    } else {
        cut
    }
}

/// `n` bytes as people read them: `5 B`, `12.3 KB`, `4.0 MB`.
#[must_use]
pub fn human_size(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)] // display only
    let f = n as f64;
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", f / 1024.0)
    } else {
        format!("{:.1} MB", f / (1024.0 * 1024.0))
    }
}

/// The lines a prompt's text ends with so Claude finds its attachments: each stored path and its size.
#[must_use]
pub fn attached_block(attached: &[(PathBuf, u64)]) -> String {
    if attached.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = attached
        .iter()
        .map(|(path, size)| format!("- {} ({})", path.display(), human_size(*size)))
        .collect();
    format!("\n\nAttached files:\n{}", lines.join("\n"))
}

/// The files at `paths` (absolute or `~/`) on this host, ready to attach. Refused, naming the path, when one is
/// missing, not a file or relative; refused when they hold more than [`FILE_BUDGET`] bytes together.
pub fn read_attachments(paths: &[String]) -> Result<Vec<FileInput>, AgentError> {
    let mut total: usize = 0;
    let mut out = Vec::with_capacity(paths.len());
    if paths.len() > MAX_FILES {
        return Err(AgentError::BadInput(format!(
            "{} files; at most {MAX_FILES} per message",
            paths.len()
        )));
    }
    for raw in paths {
        let path = match raw.strip_prefix("~/") {
            Some(rest) => crate::folders::home_dir().join(rest),
            None => PathBuf::from(raw),
        };
        if !path.is_absolute() {
            return Err(AgentError::BadInput(format!(
                "{raw}: give an absolute or ~/ path"
            )));
        }
        let bytes =
            std::fs::read(&path).map_err(|e| AgentError::BadInput(format!("{raw}: {e}")))?;
        total = total.saturating_add(bytes.len());
        if total > FILE_BUDGET {
            return Err(AgentError::BadInput(format!(
                "the files are over {} MB together; at most {} MB per message",
                total / (1024 * 1024),
                FILE_BUDGET / (1024 * 1024)
            )));
        }
        let name = path
            .file_name()
            .map_or_else(|| raw.clone(), |n| n.to_string_lossy().into_owned());
        out.push(FileInput {
            name,
            data_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
        });
    }
    Ok(out)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_names_stay_plain_file_names() {
        assert_eq!(safe_name("C:evil.txt"), "C_evil.txt");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name("a/b"), "b");
        assert_eq!(safe_name(r"a\b"), "b");
        assert_eq!(safe_name("CON"), "_CON");
        assert_eq!(safe_name("com1.txt"), "_com1.txt");
        assert_eq!(safe_name("it's $(x) `y` %z%.txt. "), "it's _(x) _y_ _z_.txt");
        let dir = Path::new("files");
        assert_eq!(dir.join(safe_name("C:evil.txt")).parent(), Some(dir));
    }
}
