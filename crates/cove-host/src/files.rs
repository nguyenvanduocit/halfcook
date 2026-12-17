//! Files a prompt carries, stored once per session by content hash under their own name, so Claude reads them by
//! path.
use std::path::{Path, PathBuf};

use base64::Engine as _;
use cove_proto::{FILE_BUDGET, FileId, FileInput, FileRef, MAX_FILES, SessionId};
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
    #[must_use]
    pub fn new(state_dir: &Path) -> FileStore {
        FileStore {
            dir: state_dir.join("sessions"),
        }
    }

    /// `sessions/<session>/files`; a session id that is not a plain id (ULID letters and digits) names no folder.
    fn files_dir(&self, session: &SessionId) -> Result<PathBuf, StoreError> {
        if session.0.is_empty() || !session.0.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(StoreError::NotFound(format!("session {session}")));
        }
        Ok(self.dir.join(session.0.as_str()).join("files"))
    }

    /// Stores `file` at `sessions/<session>/files/<hash>/<name>`; the same bytes under the same name are stored once.
    pub fn put(
        &self,
        session: &SessionId,
        file: &FileInput,
    ) -> Result<(FileRef, PathBuf), StoreError> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&file.data_base64)
            .map_err(|e| StoreError::InvalidFile(format!("bad data for {}: {e}", file.name)))?;
        let name = safe_name(&file.name);
        let mut hash = Sha256::new();
        hash.update(name.as_bytes());
        hash.update([0]);
        hash.update(&bytes);
        let id = FileId(hex(&hash.finalize()).chars().take(ID_LEN).collect());
        let dir = self.files_dir(session)?.join(&id.0);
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
    pub fn get(&self, session: &SessionId, id: &FileId) -> Result<(String, Vec<u8>), StoreError> {
        let not_found = || StoreError::NotFound(format!("file {id}"));
        if id.0.len() != ID_LEN || !id.0.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(not_found());
        }
        let dir = self.files_dir(session)?.join(&id.0);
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

/// The name a file is stored under: its last path component, no leading dots, at most [`MAX_NAME`] bytes (cut
/// between characters), `file` when nothing is left.
#[must_use]
pub fn safe_name(name: &str) -> String {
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
