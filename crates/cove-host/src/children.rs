//! Child sessions (forks and side chats): where in its parent's conversation a child starts, and moving a fork out
//! of its parent. A parent's log is read as plain lines, never through `EventLog::open`: that one cuts a line it finds
//! unfinished, and the parent may be writing it at that moment.
use std::path::{Path, PathBuf};

use cove_proto::{EventKind, SessionEvent, SessionId};

use crate::store::{ForkStart, StoreError};

/// Where a new child starts in its parent's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForkPoint {
    /// The parent `seq` the child knows up to.
    pub at: u64,
    pub start: ForkStart,
}

/// The fork point at the `ClaudeMessage` marker `at`, or the latest one when `at` is `None`. A log with no marker
/// (written before markers existed) forks its latest state, whole. `claude_session` is the parent's current Claude
/// session id, used when there is no marker.
pub fn fork_point(
    state_dir: &Path,
    parent: &SessionId,
    at: Option<u64>,
    claude_session: &str,
) -> Result<ForkPoint, StoreError> {
    let events = read_complete(&log_path(state_dir, parent))?;
    let mut markers = events.iter().filter_map(|e| match &e.kind {
        EventKind::ClaudeMessage {
            uuid,
            claude_session,
        } => Some((e.seq, uuid, claude_session)),
        _ => None,
    });
    let marker =
        match at {
            Some(at) => Some(markers.rfind(|(seq, ..)| *seq == at).ok_or_else(|| {
                StoreError::NotFound(format!("fork point {at} in session {parent}"))
            })?),
            None => markers.next_back(),
        };
    Ok(match marker {
        Some((seq, uuid, session)) => ForkPoint {
            at: seq,
            start: ForkStart {
                claude_session: session.clone(),
                uuid: Some(uuid.clone()),
            },
        },
        None => ForkPoint {
            at: events.last().map_or(0, |e| e.seq),
            start: ForkStart {
                claude_session: claude_session.to_owned(),
                uuid: None,
            },
        },
    })
}

/// Rewrites `child`'s log so it reads on its own: the parent's events up to `at`, then the child's own, numbered
/// from 1. The parent's images and files are copied into the child's folder. The child's session must not be
/// running: its log is replaced under it.
pub fn take_parent_history(
    state_dir: &Path,
    parent: &SessionId,
    at: u64,
    child: &SessionId,
) -> Result<(), StoreError> {
    let inherited = read_complete(&log_path(state_dir, parent))?
        .into_iter()
        .take_while(|e| e.seq <= at);
    let own = read_complete(&log_path(state_dir, child))?;
    let mut out = Vec::new();
    for (seq, mut ev) in (1u64..).zip(inherited.chain(own)) {
        ev.seq = seq;
        ev.session = child.clone();
        out.extend(serde_json::to_vec(&ev)?);
        out.push(b'\n');
    }
    copy_missing(
        &session_dir(state_dir, parent),
        &session_dir(state_dir, child),
    )?;
    let path = log_path(state_dir, child);
    let tmp = path.with_extension("jsonl.tmp");
    std::fs::write(&tmp, out)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn log_path(state_dir: &Path, session: &SessionId) -> PathBuf {
    state_dir.join("sessions").join(format!("{session}.jsonl"))
}

fn session_dir(state_dir: &Path, session: &SessionId) -> PathBuf {
    state_dir.join("sessions").join(session.0.as_str())
}

/// The log's whole lines; a line still being written is left out.
fn read_complete(path: &Path) -> Result<Vec<SessionEvent>, StoreError> {
    let raw = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    Ok(raw
        .split_inclusive(|b| *b == b'\n')
        .map_while(|line| {
            line.ends_with(b"\n")
                .then(|| serde_json::from_slice::<SessionEvent>(line).ok())
                .flatten()
        })
        .collect())
}

/// Copies every file under `from` into `to` that `to` does not have yet.
fn copy_missing(from: &Path, to: &Path) -> Result<(), StoreError> {
    let entries = match std::fs::read_dir(from) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    std::fs::create_dir_all(to)?;
    for entry in entries {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_missing(&entry.path(), &target)?;
        } else if !target.exists() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}
