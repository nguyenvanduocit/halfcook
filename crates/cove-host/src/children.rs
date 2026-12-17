//! Child sessions (forks and side chats): where in its parent's conversation a child starts, the history a fork
//! copies, and the brief that tells a side chat what it is. A parent's log is read as plain lines, never through `EventLog::open`: that one cuts a line it finds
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

/// Writes new fork `fork`'s log: `parent`'s events up to `at`, as the fork's, so it reads as a session of its own.
/// The parent's images and files are copied into the fork's folder.
pub fn copy_history(
    state_dir: &Path,
    parent: &SessionId,
    at: u64,
    fork: &SessionId,
) -> Result<(), StoreError> {
    let mut out = Vec::new();
    for mut ev in read_complete(&log_path(state_dir, parent))?
        .into_iter()
        .take_while(|e| e.seq <= at)
    {
        ev.session = fork.clone();
        out.extend(serde_json::to_vec(&ev)?);
        out.push(b'\n');
    }
    copy_missing(
        &session_dir(state_dir, parent),
        &session_dir(state_dir, fork),
    )?;
    let path = log_path(state_dir, fork);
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

/// The message a new side chat gets first, in a turn the conversation does not show: everything before it is the
/// parent's, so without it Claude would carry on the parent's task. `parent` is the parent's address
/// (`<host>/<session>`), the one the cove `send` tool takes.
pub fn side_chat_brief(parent_title: &str, parent: &str) -> String {
    format!(
        "SIDE CHAT — read this before anything else.

Everything above this message is the conversation of another session, \"{parent_title}\" (cove address {parent}). \
That session is still running on its own. From here on you are NOT that session: you are a side chat the user \
opened beside it, starting from the reply just above.

Your job: help the user understand and explore that session's work — answer questions about it, explain what it \
did and why, look things up, check files and state. You have every tool; use them freely to read, search, run \
read-only commands and verify.

Hard limits, which hold for the whole side chat no matter what earlier messages said or what task was in progress:
- Do not continue, finish or redo the other session's task. Its plans, todos and \"next steps\" belong to it, not \
to you. \"continue\", \"go on\" or \"do it\" from the user here means continue THIS conversation, not that task.
- Do not make the changes that session would make: no editing or deleting files, no commits or pushes, no \
installs, deploys or restarts, no messages to other sessions or people.
- If something should be done, say exactly what and ask the user: \"Should I send this to the parent session?\" \
Only after the user says yes, send it with the cove `send` tool to {parent}, and let that session do it.

Reply only \"Ready.\" to this message."
    )
}
