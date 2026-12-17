//! Claude Code conversations on this host that cove did not start: the ones a terminal or an editor has open
//! (each registers itself in `~/.claude/sessions/<pid>.json`) and the ones only on disk
//! (`~/.claude/projects/<dir>/<session id>.jsonl`). Lists them, and reads one back as cove events.
use std::collections::HashMap;
use std::io::{BufRead as _, Read as _, Seek as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use claude_code_agent::AgentEvent;
use claude_code_agent::transcript::{Entry, entries};
use cove_proto::{
    ClaudeCodeProcess, ClaudeCodeSession, ClaudeCodeState, EventKind, ProcessInfo, ProjectId, SessionId,
};
use serde::Deserialize;

/// How many conversations a listing reads, newest first.
pub const LIST_LIMIT: usize = 200;
/// How much of a transcript's start and end a listing reads for its folder and title.
const PEEK_BYTES: u64 = 64 * 1024;
const TITLE_CHARS: usize = 120;

/// A running Claude Code process, as it registers itself.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registered {
    pub pid: u32,
    pub session_id: String,
    pub cwd: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub entrypoint: Option<String>,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    /// `derived` when Claude Code made the name up from the folder, not the person.
    #[serde(default)]
    pub name_source: Option<String>,
}

impl Registered {
    #[must_use]
    pub fn state(&self) -> ClaudeCodeState {
        match self.status.as_deref() {
            // `shell`: idle, with a background shell still running.
            Some("idle" | "shell") => ClaudeCodeState::Idle,
            Some("waiting") => ClaudeCodeState::Waiting,
            _ => ClaudeCodeState::Working,
        }
    }

    /// The name the person gave it.
    fn given_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .filter(|_| self.name_source.as_deref() != Some("derived"))
    }
}

/// A conversation's transcript, with what its first and last lines say about it.
#[derive(Debug, Clone)]
pub struct Transcript {
    pub claude_session: String,
    pub path: PathBuf,
    pub modified: SystemTime,
    pub cwd: Option<String>,
    pub title: Option<String>,
}

/// The registrations in `claude_dir/sessions`, live or not; the caller checks the pids.
#[must_use]
pub fn registered(claude_dir: &Path) -> Vec<Registered> {
    let Ok(dir) = std::fs::read_dir(claude_dir.join("sessions")) else {
        return vec![];
    };
    dir.filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| serde_json::from_slice(&std::fs::read(p).ok()?).ok())
        .collect()
}

/// Every transcript in `claude_dir/projects`, newest first, unread.
#[must_use]
pub fn transcripts(claude_dir: &Path) -> Vec<(SystemTime, PathBuf)> {
    let Ok(dirs) = std::fs::read_dir(claude_dir.join("projects")) else {
        return vec![];
    };
    let mut out: Vec<(SystemTime, PathBuf)> = dirs
        .filter_map(Result::ok)
        .filter_map(|d| std::fs::read_dir(d.path()).ok())
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    out.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    out
}

/// The transcript of `claude_session`, read for its folder and title.
#[must_use]
pub fn find(claude_dir: &Path, claude_session: &str) -> Option<Transcript> {
    let name = format!("{claude_session}.jsonl");
    let dirs = std::fs::read_dir(claude_dir.join("projects")).ok()?;
    dirs.filter_map(Result::ok)
        .map(|d| d.path().join(&name))
        .find(|p| p.is_file())
        .and_then(|p| {
            let modified = p.metadata().ok()?.modified().ok()?;
            peek(&p, modified)
        })
}

/// Reads the start and end of the transcript at `path` for its folder and title.
#[must_use]
pub fn peek(path: &Path, modified: SystemTime) -> Option<Transcript> {
    let claude_session = path.file_stem()?.to_str()?.to_owned();
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let mut head = Vec::new();
    (&mut file).take(PEEK_BYTES).read_to_end(&mut head).ok()?;
    let mut tail = Vec::new();
    if len > PEEK_BYTES {
        file.seek(std::io::SeekFrom::Start(len.saturating_sub(PEEK_BYTES)))
            .ok()?;
        file.read_to_end(&mut tail).ok()?;
    }
    let head_lines = whole_lines(&head, false);
    let tail_lines = whole_lines(&tail, true);
    let (cwd, title) = describe(&head_lines, &tail_lines);
    Some(Transcript {
        claude_session,
        path: path.to_owned(),
        modified,
        cwd,
        title,
    })
}

/// The complete lines of `bytes`; `from_middle` drops the first, which a read starting mid-file cuts.
fn whole_lines(bytes: &[u8], from_middle: bool) -> Vec<String> {
    let mut lines: Vec<String> = bytes
        .split(|&b| b == b'\n')
        .map(|l| String::from_utf8_lossy(l).into_owned())
        .collect();
    // The last piece has no newline after it: cut, or empty.
    lines.pop();
    if from_middle && !lines.is_empty() {
        lines.remove(0);
    }
    lines
}

/// A transcript's folder (its first `cwd`) and title (its last `ai-title`, else its first prompt, else the last
/// prompt Claude Code noted).
fn describe(head: &[String], tail: &[String]) -> (Option<String>, Option<String>) {
    let parsed = |lines: &[String]| -> Vec<serde_json::Value> {
        lines
            .iter()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    };
    let (head_v, tail_v) = (parsed(head), parsed(tail));
    let cwd = head_v
        .iter()
        .chain(&tail_v)
        .find_map(|v| v.get("cwd")?.as_str().map(str::to_owned));
    let ai_title = tail_v
        .iter()
        .rev()
        .chain(head_v.iter().rev())
        .find_map(|v| (v["type"] == "ai-title").then(|| v["aiTitle"].as_str())?)
        .map(str::to_owned);
    let first_prompt = || {
        head.iter().find_map(|l| {
            entries(l).into_iter().find_map(|e| match e {
                Entry::Prompt {
                    text, origin: None, ..
                } => Some(text),
                _ => None,
            })
        })
    };
    let last_prompt = || {
        tail_v
            .iter()
            .rev()
            .chain(head_v.iter().rev())
            .find_map(|v| (v["type"] == "last-prompt").then(|| v["lastPrompt"].as_str())?)
            .map(str::to_owned)
    };
    let title = ai_title
        .or_else(first_prompt)
        .or_else(last_prompt)
        .map(|t| one_line(&t));
    (cwd, title)
}

fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(TITLE_CHARS) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line,
    }
}

/// The title a conversation shows: the name the person gave its process, else its transcript's.
#[must_use]
pub fn title(transcript: &Transcript, process: Option<&Registered>) -> String {
    process
        .and_then(Registered::given_name)
        .map(str::to_owned)
        .or_else(|| transcript.title.clone())
        .unwrap_or_else(|| "Untitled".to_owned())
}

/// The transcript at `path` as cove events: each prompt, what Claude wrote and ran for it, and a `Done` closing
/// every turn. `claude_session` names the conversation its `ClaudeMessage` markers point into.
pub fn history(path: &Path, claude_session: &str, host: &str) -> std::io::Result<Vec<EventKind>> {
    let file = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut out = Vec::new();
    let mut turn_open = false;
    for line in file.lines() {
        for entry in entries(&line?) {
            let event = match entry {
                Entry::Prompt { text, origin, .. } => {
                    if std::mem::replace(&mut turn_open, true) {
                        out.push(EventKind::Done { cost_usd: None });
                    }
                    EventKind::UserPrompt {
                        text,
                        images: vec![],
                        files: vec![],
                        // As a live session shows a turn Claude Code started itself.
                        from: origin.map(|o| cove_proto::PromptFrom::Other { origin: Some(o) }),
                    }
                }
                Entry::Event(e) => match *e {
                    AgentEvent::Message { uuid } => EventKind::ClaudeMessage {
                        uuid,
                        claude_session: claude_session.to_owned(),
                    },
                    e => match crate::mapping::map_event(&e, host) {
                        Some(kind) => kind,
                        None => continue,
                    },
                },
                _ => continue,
            };
            out.push(event);
        }
    }
    if turn_open {
        out.push(EventKind::Done { cost_usd: None });
    }
    Ok(out)
}

/// `~/.claude`, or `CLAUDE_CONFIG_DIR` when the daemon runs with one.
#[must_use]
pub fn claude_dir(home: &Path) -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR").map_or_else(|| home.join(".claude"), PathBuf::from)
}

/// The registrations whose process still runs, with that process's tree (the CLI first).
fn live(
    registered: Vec<Registered>,
    sampler: &crate::procscan::ProcessSampler,
) -> Vec<(Registered, Vec<ProcessInfo>)> {
    let pids: Vec<u32> = registered.iter().map(|r| r.pid).collect();
    registered
        .into_iter()
        .zip(sampler.trees(&pids))
        .filter(|(_, tree)| !tree.is_empty())
        .collect()
}

fn process(r: &Registered, tree: &[ProcessInfo]) -> ClaudeCodeProcess {
    ClaudeCodeProcess {
        pid: r.pid,
        state: r.state(),
        entrypoint: r.entrypoint.clone(),
        version: r.version.clone(),
        children: tree.iter().filter(|p| p.depth > 0).cloned().collect(),
    }
}

/// The conversations under `claude_dir`, newest first: the [`LIST_LIMIT`] newest transcripts and every one a process
/// has open, with how many transcripts there are. `in_cove` maps a Claude session id to the cove session holding
/// it, `projects` a folder to its cove project. Blocks while it reads the disk and the process table.
#[must_use]
pub fn list(
    claude_dir: &Path,
    in_cove: &HashMap<String, SessionId>,
    projects: &HashMap<String, ProjectId>,
    sampler: &crate::procscan::ProcessSampler,
) -> (Vec<ClaudeCodeSession>, u32) {
    let all = transcripts(claude_dir);
    let total = u32::try_from(all.len()).unwrap_or(u32::MAX);
    let mut running: HashMap<String, (Registered, Vec<ProcessInfo>)> =
        live(registered(claude_dir), sampler)
            .into_iter()
            .map(|(r, tree)| (r.session_id.clone(), (r, tree)))
            .collect();
    let mut found: Vec<Transcript> = all
        .iter()
        .take(LIST_LIMIT)
        .filter_map(|(at, path)| peek(path, *at))
        .collect();
    for id in running.keys() {
        if !found.iter().any(|t| &t.claude_session == id)
            && let Some(t) = find(claude_dir, id)
        {
            found.push(t);
        }
    }
    found.sort_by_key(|t| std::cmp::Reverse(t.modified));
    let sessions = found
        .into_iter()
        .filter_map(|t| {
            let proc = running.remove(&t.claude_session);
            let cwd = proc
                .as_ref()
                .map(|(r, _)| r.cwd.clone())
                .or_else(|| t.cwd.clone())?;
            Some(ClaudeCodeSession {
                title: title(&t, proc.as_ref().map(|(r, _)| r)),
                updated_at: rfc3339(t.modified),
                project: projects.get(&cwd).cloned(),
                in_cove: in_cove.get(&t.claude_session).cloned(),
                running: proc.as_ref().map(|(r, tree)| process(r, tree)),
                claude_session: t.claude_session,
                missing: !Path::new(&cwd).is_dir(),
                cwd,
            })
        })
        .collect();
    (sessions, total)
}

/// The conversation `claude_session`: its transcript, and the process that has it open when one runs. Blocks
/// while it reads the disk and the process table.
#[must_use]
pub fn locate(
    claude_dir: &Path,
    claude_session: &str,
    sampler: &crate::procscan::ProcessSampler,
) -> Option<(Transcript, Option<Registered>)> {
    let transcript = find(claude_dir, claude_session)?;
    let mine: Vec<Registered> = registered(claude_dir)
        .into_iter()
        .filter(|r| r.session_id == claude_session)
        .collect();
    let process = live(mine, sampler).into_iter().next().map(|(r, _)| r);
    Some((transcript, process))
}

fn rfc3339(t: SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}
