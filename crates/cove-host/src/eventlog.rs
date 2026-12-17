//! A session's event log, `sessions/<id>.jsonl`: one event per line, appended before broadcast.
use std::io;
use std::path::{Path, PathBuf};

use cove_proto::{EventKind, RequestId, SessionEvent, SessionId, SessionStatus};

use crate::store::StoreError;

/// Where appended lines go. The file in production; a failing disk in tests.
pub trait LogSink: Send {
    fn append_line(&mut self, line: &[u8]) -> io::Result<()>;
}

struct FileSink(std::fs::File);

impl LogSink for FileSink {
    fn append_line(&mut self, line: &[u8]) -> io::Result<()> {
        use std::io::Write as _;
        self.0.write_all(line)?;
        self.0.sync_data()
    }
}

pub struct EventLog {
    path: PathBuf,
    session: SessionId,
    sink: Box<dyn LogSink>,
    /// Byte offset of each event's line; `offsets[i]` is seq `i + 1`.
    offsets: Vec<u64>,
    /// Seqs of `UserPrompt` events, ascending.
    turn_starts: Vec<u64>,
    /// Requests asked and not yet resolved.
    open_requests: std::collections::BTreeSet<RequestId>,
    /// A `UserPrompt`, or a `Running`/`WaitingForUser` status, came after the last `Done` or `Error`: a turn is under
    /// way. An `Idle` status does not close it: the host writes one while it shuts down mid-turn.
    turn_open: bool,
    len: u64,
}

impl EventLog {
    pub fn open(dir: &Path, session: &SessionId) -> Result<EventLog, StoreError> {
        let path = Self::scan_path(dir, session)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)?;
        Self::with_sink(dir, session, Box::new(FileSink(file)))
    }

    /// Opens the log with appends going to `sink`; reads still come from the file.
    pub fn with_sink(
        dir: &Path,
        session: &SessionId,
        sink: Box<dyn LogSink>,
    ) -> Result<EventLog, StoreError> {
        let path = Self::scan_path(dir, session)?;
        let raw = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        let mut log = EventLog {
            path,
            session: session.clone(),
            sink,
            offsets: Vec::new(),
            turn_starts: Vec::new(),
            open_requests: std::collections::BTreeSet::new(),
            turn_open: false,
            len: 0,
        };
        let mut pos = 0usize;
        for line in raw.split_inclusive(|b| *b == b'\n') {
            let complete = line.last() == Some(&b'\n');
            let parsed = serde_json::from_slice::<SessionEvent>(line)
                .ok()
                .filter(|_| complete);
            let Some(ev) = parsed else { break };
            log.index(&ev, pos as u64);
            pos += line.len();
        }
        if pos < raw.len() {
            // A line cut short by a crash: drop it so the next append starts clean.
            let f = std::fs::OpenOptions::new().write(true).open(&log.path)?;
            f.set_len(pos as u64)?;
        }
        log.len = pos as u64;
        Ok(log)
    }

    fn scan_path(dir: &Path, session: &SessionId) -> Result<PathBuf, StoreError> {
        let sessions = dir.join("sessions");
        std::fs::create_dir_all(&sessions)?;
        Ok(sessions.join(format!("{session}.jsonl")))
    }

    fn index(&mut self, ev: &SessionEvent, offset: u64) {
        self.offsets.push(offset);
        match &ev.kind {
            EventKind::UserPrompt { .. } => {
                self.turn_starts.push(ev.seq);
                self.turn_open = true;
            }
            // A turn Claude Code starts by itself (a task notification, a peer message) logs no prompt, only the status.
            EventKind::StatusChanged {
                status: SessionStatus::Running | SessionStatus::WaitingForUser,
                ..
            } => self.turn_open = true,
            EventKind::Done { .. } | EventKind::Error { .. } => self.turn_open = false,
            EventKind::PermissionRequested { request_id, .. }
            | EventKind::QuestionRequested { request_id, .. }
            | EventKind::PlanRequested { request_id, .. }
            | EventKind::ElicitationRequested { request_id, .. } => {
                self.open_requests.insert(request_id.clone());
            }
            EventKind::RequestResolved { request_id, .. } => {
                self.open_requests.remove(request_id);
            }
            _ => {}
        }
    }

    pub fn append(&mut self, kind: EventKind) -> Result<SessionEvent, StoreError> {
        let mut ev = SessionEvent {
            session: self.session.clone(),
            seq: self.last_seq() + 1,
            at: crate::store::now_rfc3339(),
            truncated: false,
            kind,
        };
        cove_proto::cap_fields(&mut ev, cove_proto::MAX_FIELD);
        let mut line = serde_json::to_vec(&ev)?;
        line.push(b'\n');
        self.sink.append_line(&line).map_err(StoreError::Disk)?;
        let offset = self.len;
        self.index(&ev, offset);
        self.len += line.len() as u64;
        Ok(ev)
    }

    /// Number of turns (`UserPrompt` events) in the log.
    #[must_use]
    pub fn turns(&self) -> usize {
        self.turn_starts.len()
    }

    /// Requests the log shows asked and not resolved, oldest id first.
    #[must_use]
    pub fn open_requests(&self) -> Vec<RequestId> {
        self.open_requests.iter().cloned().collect()
    }

    /// The log shows a turn started and not yet ended by a `Done` or `Error`.
    #[must_use]
    pub fn turn_open(&self) -> bool {
        self.turn_open
    }

    #[must_use]
    pub fn last_seq(&self) -> u64 {
        self.offsets.len() as u64
    }

    pub fn read_from(&self, seq: u64) -> Result<Vec<SessionEvent>, StoreError> {
        self.read_range(seq.max(1), u64::MAX)
    }

    /// Events with `from <= seq < until`.
    fn read_range(&self, from: u64, until: u64) -> Result<Vec<SessionEvent>, StoreError> {
        use std::io::{BufRead as _, Seek as _};
        let Some(&offset) = usize::try_from(from - 1)
            .ok()
            .and_then(|i| self.offsets.get(i))
        else {
            return Ok(Vec::new());
        };
        let mut f = std::fs::File::open(&self.path)?;
        f.seek(io::SeekFrom::Start(offset))?;
        let mut out = Vec::new();
        for line in io::BufReader::new(f).lines() {
            let line = line?;
            let Ok(ev) = serde_json::from_str::<SessionEvent>(&line) else {
                break;
            };
            if ev.seq >= until || ev.seq > self.last_seq() {
                break;
            }
            out.push(ev);
        }
        Ok(out)
    }

    /// The last `turns` turns; a turn starts at a `UserPrompt`. Events before the first prompt count
    /// as part of the first turn.
    pub fn read_tail(&self, turns: u32) -> Result<Vec<SessionEvent>, StoreError> {
        self.read_from(self.tail_start(turns))
    }

    /// The `turns` turns that end before `before_seq`.
    pub fn read_before(
        &self,
        before_seq: u64,
        turns: u32,
    ) -> Result<Vec<SessionEvent>, StoreError> {
        let earlier: Vec<u64> = self
            .turn_starts
            .iter()
            .copied()
            .filter(|s| *s < before_seq)
            .collect();
        let skip = earlier.len().saturating_sub(turns as usize);
        let start = if skip == 0 {
            1
        } else {
            earlier.get(skip).copied().unwrap_or(1)
        };
        self.read_range(start, before_seq)
    }

    /// Seq of the event a tail of `turns` turns starts at.
    #[must_use]
    pub fn tail_start(&self, turns: u32) -> u64 {
        let skip = self.turn_starts.len().saturating_sub(turns as usize);
        if skip == 0 {
            1
        } else {
            self.turn_starts.get(skip).copied().unwrap_or(1)
        }
    }
}

/// Most bytes of events one history reply carries: room under `MAX_MESSAGE` for the reply around them.
pub const HISTORY_BUDGET: usize = 12 * 1024 * 1024;

/// The newest of `events` whose JSON fits in `budget` bytes together, oldest first; the newest one always, so a
/// reader moving back with `before_seq` never stalls. A page cut so starts mid-turn: the rest comes with the next.
#[must_use]
pub fn newest_within(mut events: Vec<SessionEvent>, budget: usize) -> Vec<SessionEvent> {
    let mut used = 0_usize;
    let mut keep = 0_usize;
    for ev in events.iter().rev() {
        let size = serde_json::to_string(ev).map_or(usize::MAX, |t| t.len().saturating_add(1));
        if keep > 0 && used.saturating_add(size) > budget {
            break;
        }
        used = used.saturating_add(size);
        keep += 1;
    }
    events.split_off(events.len().saturating_sub(keep))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid() -> SessionId {
        SessionId("s1".into())
    }

    fn prompt(i: u32) -> EventKind {
        EventKind::UserPrompt {
            text: format!("p{i}"),
            images: vec![],
            files: vec![],
            from: None,
        }
    }

    fn text(t: &str) -> EventKind {
        EventKind::Text { text: t.into() }
    }

    #[test]
    fn eventlog_seq_survives_reopen_and_torn_line() {
        let dir = tempfile::tempdir().unwrap();
        {
            let mut log = EventLog::open(dir.path(), &sid()).unwrap();
            assert_eq!(log.append(prompt(1)).unwrap().seq, 1);
            assert_eq!(log.append(text("a")).unwrap().seq, 2);
        }
        let file = dir.path().join("sessions").join("s1.jsonl");
        let mut raw = std::fs::read(&file).unwrap();
        raw.extend_from_slice(br#"{"session":"s1","seq":3,"at":"x","kind":{"t":"te"#);
        std::fs::write(&file, &raw).unwrap();

        let mut log = EventLog::open(dir.path(), &sid()).unwrap();
        assert_eq!(log.last_seq(), 2);
        let ev = log.append(text("b")).unwrap();
        assert_eq!(ev.seq, 3);
        assert_eq!(ev.session, sid());
        assert!(!ev.at.is_empty());
        let all = log.read_from(1).unwrap();
        assert_eq!(all.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(all[2].kind, text("b"));
        assert_eq!(log.read_from(3).unwrap().len(), 1);
        assert!(log.read_from(4).unwrap().is_empty());
    }

    #[test]
    fn tail_and_before_count_turns() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = EventLog::open(dir.path(), &sid()).unwrap();
        for t in 1..=5 {
            log.append(prompt(t)).unwrap();
            log.append(text("x")).unwrap();
            log.append(EventKind::Done { cost_usd: None }).unwrap();
        }
        let seqs = |v: Vec<SessionEvent>| v.iter().map(|e| e.seq).collect::<Vec<_>>();
        // Turn n covers seqs 3n-2 ..= 3n.
        assert_eq!(
            seqs(log.read_tail(2).unwrap()),
            (10..=15).collect::<Vec<_>>()
        );
        assert_eq!(log.tail_start(2), 10);
        assert_eq!(
            seqs(log.read_tail(99).unwrap()),
            (1..=15).collect::<Vec<_>>()
        );
        assert_eq!(
            seqs(log.read_before(10, 2).unwrap()),
            (4..=9).collect::<Vec<_>>()
        );
        assert_eq!(
            seqs(log.read_before(4, 5).unwrap()),
            (1..=3).collect::<Vec<_>>()
        );
        assert!(log.read_before(1, 5).unwrap().is_empty());
        let reopened = EventLog::open(dir.path(), &sid()).unwrap();
        assert_eq!(seqs(reopened.read_tail(1).unwrap()), vec![13, 14, 15]);
    }
}
