//! The host's terminals: which exist, their records on disk, and the requests apps make of them.
use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cove_net::Duplex;
use cove_proto::{ControlPush, ErrorCode, FileInput, ProjectId, TerminalId, TerminalInfo, TerminalStatus};
use cove_term::ClientId;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use super::Pty;
use crate::store::StoreError;
use super::stream::Terminal;

/// A terminal whose shell keeps running across a cove-host restart: what the new host needs to take it over.
/// `handover_index` is the PTY master's position in the fds handed over, after the Claude Code pipes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub id: TerminalId,
    pub project: ProjectId,
    pub handover_index: usize,
    pub pid: u32,
    pub pgid: u32,
    pub snapshot: PathBuf,
    pub title: String,
    pub folder: String,
    pub created_at: String,
}

/// The running terminals a restart hands over: what goes in `restart.json`, and their PTY masters in the same order.
#[derive(Default)]
pub struct Handover {
    pub kept: Vec<Kept>,
    #[cfg(unix)]
    pub masters: Vec<std::os::fd::OwnedFd>,
}

/// A terminal's record, `<state>/terminals/<id>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Record {
    pub(super) info: TerminalInfo,
    /// The size of its screen, which a snapshot on disk is laid out for.
    pub(super) cols: u16,
    pub(super) rows: u16,
    /// The title while no program names one.
    pub(super) shell: String,
}

/// What every terminal shares: where records go and who hears of changes.
pub(super) struct Shared {
    pub(super) dir: PathBuf,
    /// The records writer (`write_records`): file writes and pushes stay off the PTY reader threads.
    jobs: std::sync::mpsc::Sender<Job>,
    unsaved: Mutex<Unsaved>,
}

#[derive(Default)]
struct Unsaved {
    /// The latest record per terminal not yet written; a newer one replaces it.
    records: HashMap<TerminalId, Record>,
    /// Terminals removed: a save asked for after the removal (output read as the terminal closed) is dropped, so a
    /// closed terminal never comes back from its record.
    removed: HashSet<TerminalId>,
}

/// Work for the records writer, done in the order it was asked for.
enum Job {
    /// Write the terminal's latest unsaved record.
    Save(TerminalId),
    /// Remove the terminal's record and snapshot.
    Remove(TerminalId),
    /// The terminal's row changed; tell the apps (at most once per [`PUSH_EVERY`] per terminal).
    Changed(TerminalId, ProjectId),
    /// Answer once every job asked for before is done.
    Flush(std::sync::mpsc::SyncSender<()>),
}

/// The least time between two `TerminalsChanged` pushes for one terminal. The last change is always pushed.
const PUSH_EVERY: Duration = Duration::from_millis(500);

impl Shared {
    fn new(dir: PathBuf, pushes: broadcast::Sender<ControlPush>) -> std::io::Result<Arc<Shared>> {
        let (jobs, queue) = std::sync::mpsc::channel();
        let shared = Arc::new(Shared {
            dir,
            jobs,
            unsaved: Mutex::new(Unsaved::default()),
        });
        let writer = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("term-records".to_owned())
            .spawn(move || write_records(&writer, &queue, &pushes))?;
        Ok(shared)
    }

    pub(super) fn record_path(&self, id: &TerminalId) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    pub(super) fn snapshot_path(&self, id: &TerminalId) -> PathBuf {
        self.dir.join(format!("{id}.snap"))
    }

    /// `<id>/`: the files kept for the terminal (`files/`, [`crate::files::FileStore::terminals`]).
    fn files_dir(&self, id: &TerminalId) -> PathBuf {
        self.dir.join(id.0.as_str())
    }

    fn unsaved(&self) -> MutexGuard<'_, Unsaved> {
        self.unsaved.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Saves the record soon, on the records writer.
    pub(super) fn save(&self, record: &Record) {
        let id = record.info.id.clone();
        let mut unsaved = self.unsaved();
        if unsaved.removed.contains(&id) {
            return;
        }
        let queued = unsaved.records.insert(id.clone(), record.clone()).is_some();
        drop(unsaved);
        if !queued {
            let _ = self.jobs.send(Job::Save(id));
        }
    }

    /// Removes the terminal's files, after any save already asked for.
    fn remove(&self, id: &TerminalId) {
        let mut unsaved = self.unsaved();
        unsaved.records.remove(id);
        unsaved.removed.insert(id.clone());
        drop(unsaved);
        let _ = self.jobs.send(Job::Remove(id.clone()));
    }

    /// Tells the apps the terminal's row in `project` changed.
    pub(super) fn changed(&self, id: &TerminalId, project: &ProjectId) {
        let _ = self.jobs.send(Job::Changed(id.clone(), project.clone()));
    }

    /// Waits (up to 5 s) until every save and removal asked for so far is on disk.
    fn flush(&self) {
        let (done, flushed) = std::sync::mpsc::sync_channel(1);
        if self.jobs.send(Job::Flush(done)).is_err()
            || flushed.recv_timeout(Duration::from_secs(5)).is_err()
        {
            tracing::warn!("the terminals' records may not all be saved");
        }
    }
}

/// The records writer: runs the jobs in order and sends each terminal's pushes at most once per [`PUSH_EVERY`],
/// holding a change back until then. Ends with the last terminal.
fn write_records(
    shared: &std::sync::Weak<Shared>,
    queue: &std::sync::mpsc::Receiver<Job>,
    pushes: &broadcast::Sender<ControlPush>,
) {
    let mut pushed: HashMap<TerminalId, Instant> = HashMap::new();
    let mut held: HashMap<TerminalId, (ProjectId, Instant)> = HashMap::new();
    loop {
        let job = match held.values().map(|(_, due)| *due).min() {
            Some(due) => match queue.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(job) => Some(job),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            },
            None => match queue.recv() {
                Ok(job) => Some(job),
                Err(_) => break,
            },
        };
        match job {
            Some(Job::Save(id)) => {
                let Some(shared) = shared.upgrade() else { break };
                let record = shared.unsaved().records.remove(&id);
                if let Some(record) = record {
                    write_record(&shared.record_path(&id), &record);
                }
            }
            Some(Job::Remove(id)) => {
                let Some(shared) = shared.upgrade() else { break };
                for path in [shared.record_path(&id), shared.snapshot_path(&id)] {
                    if let Err(e) = std::fs::remove_file(&path)
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        tracing::warn!(path = %path.display(), error = %e, "cannot remove the terminal's file");
                    }
                }
                let files = shared.files_dir(&id);
                if let Err(e) = std::fs::remove_dir_all(&files)
                    && e.kind() != std::io::ErrorKind::NotFound
                {
                    tracing::warn!(path = %files.display(), error = %e, "cannot remove the terminal's files");
                }
            }
            Some(Job::Flush(done)) => {
                let _ = done.send(());
            }
            Some(Job::Changed(id, project)) => {
                let now = Instant::now();
                match pushed.get(&id) {
                    Some(last) if now.duration_since(*last) < PUSH_EVERY => {
                        held.insert(id, (project, *last + PUSH_EVERY));
                    }
                    _ => {
                        held.remove(&id);
                        let _ = pushes.send(ControlPush::TerminalsChanged { project });
                        pushed.insert(id, now);
                    }
                }
            }
            None => {}
        }
        let now = Instant::now();
        let due: Vec<TerminalId> = held
            .iter()
            .filter(|(_, (_, at))| *at <= now)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            if let Some((project, _)) = held.remove(&id) {
                let _ = pushes.send(ControlPush::TerminalsChanged { project });
                pushed.insert(id, now);
            }
        }
        // A terminal not pushed for a while needs no entry.
        pushed.retain(|_, at| now.duration_since(*at) < PUSH_EVERY);
    }
}

fn write_record(path: &Path, record: &Record) {
    let written = serde_json::to_vec_pretty(record)
        .map_err(std::io::Error::other)
        .and_then(|bytes| write_private(path, &bytes));
    if let Err(e) = written {
        tracing::error!(path = %path.display(), error = %e, "cannot save the terminal's record");
    }
}

/// The terminals of this host. Owned by the daemon.
pub struct Terminals {
    shared: Arc<Shared>,
    /// The shell's environment (the captured login environment); empty = the daemon's own.
    env: Vec<(String, String)>,
    terminals: Mutex<HashMap<TerminalId, Arc<Terminal>>>,
    next_client: AtomicU64,
    /// Files given to the terminals' shells.
    files: crate::files::FileStore,
}

impl Terminals {
    /// Loads the records under `<state_dir>/terminals`. A record of a running terminal loads as ended: its shell is
    /// gone, unless a restart handed it over ([`Terminals::adopt`] takes it back then). Starts the task that moves
    /// idle screens to disk; call it inside the runtime. Fails only when the records writer cannot start.
    pub fn load(
        state_dir: &Path,
        env: Vec<(String, String)>,
        pushes: broadcast::Sender<ControlPush>,
    ) -> std::io::Result<Arc<Terminals>> {
        let shared = Shared::new(state_dir.join("terminals"), pushes)?;
        let mut terminals = HashMap::new();
        for mut record in read_records(&shared.dir) {
            if record.info.status == TerminalStatus::Running {
                record.info.status = TerminalStatus::Exited {
                    code: None,
                    at: crate::store::now_rfc3339(),
                };
                shared.save(&record);
            }
            let id = record.info.id.clone();
            terminals.insert(id, Terminal::ended(shared.clone(), record));
        }
        let me = Arc::new(Terminals {
            shared,
            env,
            terminals: Mutex::new(terminals),
            next_client: AtomicU64::new(1),
            files: crate::files::FileStore::terminals(state_dir),
        });
        super::suspend::sweep(Arc::downgrade(&me));
        Ok(me)
    }

    fn terminals(&self) -> MutexGuard<'_, HashMap<TerminalId, Arc<Terminal>>> {
        self.terminals.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn get(&self, id: &TerminalId) -> Result<Arc<Terminal>, ErrorCode> {
        self.terminals().get(id).cloned().ok_or(ErrorCode::NotFound)
    }

    pub(super) fn all(&self) -> Vec<Arc<Terminal>> {
        self.terminals().values().cloned().collect()
    }

    /// Starts a login shell in `folder` for `project`, `cols`×`rows` within [`cove_term::bound_size`].
    pub fn open(
        &self,
        project: &ProjectId,
        folder: &Path,
        cols: u16,
        rows: u16,
    ) -> std::io::Result<TerminalInfo> {
        let (cols, rows) = cove_term::bound_size(cols, rows);
        let env = if self.env.is_empty() {
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect()
        } else {
            self.env.clone()
        };
        let pty = Pty::spawn(folder, cols, rows, &env)?;
        let shell = shell_path()
            .as_deref()
            .and_then(|s| Path::new(s).file_name())
            .map_or_else(|| "shell".to_owned(), |n| n.to_string_lossy().into_owned());
        let record = Record {
            info: TerminalInfo {
                id: TerminalId(ulid::Ulid::new().to_string()),
                project: project.clone(),
                title: shell.clone(),
                folder: folder.to_string_lossy().into_owned(),
                status: TerminalStatus::Running,
                created_at: crate::store::now_rfc3339(),
            },
            cols,
            rows,
            shell,
        };
        let info = record.info.clone();
        self.shared.save(&record);
        let terminal = Terminal::start(self.shared.clone(), record, pty, false)?;
        self.terminals().insert(info.id.clone(), terminal);
        self.shared.changed(&info.id, project);
        Ok(info)
    }

    /// The project's terminals, oldest first.
    pub fn list(&self, project: &ProjectId) -> Vec<TerminalInfo> {
        let mut infos: Vec<TerminalInfo> = self
            .all()
            .iter()
            .map(|t| t.info())
            .filter(|i| &i.project == project)
            .collect();
        infos.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        infos
    }

    /// Whether the terminal exists (an attach is answered before its stream opens).
    #[must_use]
    pub fn exists(&self, terminal: &TerminalId) -> bool {
        self.terminals().contains_key(terminal)
    }

    /// Opens an app's stream: a snapshot of the screen, then live output; `Input` frames from the app go to the
    /// shell. The app becomes the size owner at `cols`×`rows`.
    pub fn attach(&self, terminal: &TerminalId, cols: u16, rows: u16) -> Result<Duplex, ErrorCode> {
        let client = ClientId(self.next_client.fetch_add(1, Ordering::Relaxed));
        Ok(self.get(terminal)?.attach(client, cols, rows))
    }

    /// Hangs up the shell (SIGHUP, SIGKILL 3 s later) and forgets the terminal, its record, its screen and its uploads.
    /// `by` (the caller's name) and `why` go in the host's log.
    pub fn close(&self, terminal: &TerminalId, by: &str, why: &str) -> Result<(), ErrorCode> {
        let removed = self.terminals().remove(terminal);
        let terminal = removed.ok_or(ErrorCode::NotFound)?;
        let project = terminal.close();
        tracing::info!(terminal = %terminal.id, project = %project, by, why, "terminal closed");
        self.shared.remove(&terminal.id);
        self.shared.changed(&terminal.id, &project);
        Ok(())
    }

    /// Closes every terminal of the project (once the project is deleted by `by`).
    pub fn close_project(&self, project: &ProjectId, by: &str) {
        for info in self.list(project) {
            let _ = self.close(&info.id, by, "its project was deleted");
        }
    }

    /// The shell's pid and process group while it runs.
    #[must_use]
    pub fn pids(&self, terminal: &TerminalId) -> Option<(u32, u32)> {
        self.get(terminal).ok()?.pids()
    }

    /// The folder the shell is in (its last OSC 7 report, else the one it started in).
    #[must_use]
    pub fn cwd(&self, terminal: &TerminalId) -> Option<PathBuf> {
        self.get(terminal)
            .ok()
            .map(|t| PathBuf::from(t.info().folder))
    }

    /// Stores `files` for the terminal's shell as a session's files are stored
    /// (`<state>/terminals/<id>/files/<hash>/<name>`, [`crate::files::FileStore`]). Returns their paths in order.
    /// Nothing is stored for a shell that has ended: no one could paste them.
    pub fn store_files(&self, terminal: &TerminalId, files: &[FileInput]) -> Result<Vec<PathBuf>, StoreError> {
        let not_found = || StoreError::NotFound(format!("terminal {terminal}"));
        let terminal = self.get(terminal).map_err(|_| not_found())?;
        if terminal.pids().is_none() {
            return Err(not_found());
        }
        files
            .iter()
            .map(|f| self.files.put(&terminal.id.0, f).map(|(_, path)| path))
            .collect()
    }

    /// Types `text` into the terminal's shell as a paste.
    pub async fn paste(&self, terminal: &TerminalId, text: &str) -> Result<(), ErrorCode> {
        self.get(terminal)?.paste(text).await
    }

    /// Types `text` (a `\n` is Enter), then `keys`, into the terminal's shell, as an agent does. `NotFound` once the
    /// shell has ended.
    pub async fn type_in(&self, terminal: &TerminalId, text: &str, keys: &[cove_proto::TerminalKey]) -> Result<(), ErrorCode> {
        self.get(terminal)?.type_in(text, keys).await
    }

    /// The terminal's screen as text, with up to `scrollback` lines above it.
    pub fn screen(&self, terminal: &TerminalId, scrollback: usize) -> Result<cove_proto::TerminalScreen, ErrorCode> {
        Ok(self.get(terminal)?.screen_text(scrollback))
    }

    /// Readies the terminals for the program a restart `exec`s, and every record is on disk when this returns, with
    /// the last screen of every terminal not kept: one whose shell ended, or ends here.
    ///
    /// With `keep`, every running terminal stops reading its PTY at once and saves its screen; their masters are to
    /// be handed over from `first_index` on, in order. A reader that has not stopped within [`RESTART_WAIT`] waits
    /// for a shell that closed its terminal and runs on: that terminal is not kept.
    ///
    /// The shells not kept end here rather than by their masters closing at `exec`, so one that ignores `SIGHUP`
    /// ends too: `SIGHUP` now, `SIGKILL` to those still running when the same [`RESTART_WAIT`] is over, then up to
    /// [`KILL_REAP`] for them to be reaped. Blocks for at most their sum.
    #[cfg(unix)]
    #[must_use]
    pub fn for_restart(&self, first_index: usize, keep: bool) -> Handover {
        let deadline = Instant::now() + RESTART_WAIT;
        let (stopping, others): (Vec<_>, Vec<_>) = if keep {
            self.all().into_iter().partition(|t| t.stop_for_restart())
        } else {
            (Vec::new(), self.all())
        };
        let mut ending: Vec<_> = others.into_iter().filter(|t| t.hang_up()).collect();
        for terminal in &ending {
            tracing::info!(terminal = %terminal.id, "terminal closed: the restart does not keep terminals; shell hung up");
        }
        wait_for_readers(stopping.iter().chain(&ending), deadline);
        let mut handover = Handover::default();
        for terminal in stopping {
            if !terminal.reader_finished() {
                tracing::warn!(terminal = %terminal.id, "the shell closed its terminal and runs on; ending it");
                ending.push(terminal);
                continue;
            }
            let index = first_index.saturating_add(handover.kept.len());
            if let Some((kept, master)) = terminal.hand_over(index) {
                handover.kept.push(kept);
                handover.masters.push(master);
            }
        }
        for terminal in ending.iter().filter(|t| !t.reader_finished()) {
            terminal.kill();
        }
        wait_for_readers(ending.iter(), Instant::now() + KILL_REAP);
        for terminal in self.all() {
            if !handover.kept.iter().any(|k| k.id == terminal.id) {
                terminal.save_screen();
            }
        }
        self.shared.flush();
        handover
    }

    /// Windows cannot hand a pseudoconsole to another process: its shells end with the host, and every terminal
    /// comes back ended with the screen saved here.
    #[cfg(windows)]
    #[must_use]
    pub fn for_restart(&self, _first_index: usize, _keep: bool) -> Handover {
        for terminal in self.all() {
            terminal.save_screen();
        }
        self.shared.flush();
        Handover::default()
    }

    /// Takes over the terminals the host before this `exec` handed over, from their masters by hand-over index.
    /// A terminal whose master did not arrive stays ended. A shell that ended during the restart is taken over
    /// too: its last output reaches the screen, then it shows as ended.
    #[cfg(unix)]
    pub fn adopt(&self, kept: Vec<Kept>, mut masters: HashMap<usize, std::os::fd::OwnedFd>) {
        for k in kept {
            let Some(master) = masters.remove(&k.handover_index) else {
                tracing::error!(terminal = %k.id, "the terminal's master was not handed over; its shell is lost");
                continue;
            };
            let Ok(ended) = self.get(&k.id) else {
                tracing::error!(terminal = %k.id, "no record of the handed-over terminal; hanging its shell up");
                continue;
            };
            let mut record = ended.state().record.clone();
            let pty = match Pty::adopt(master, k.pid, k.pgid) {
                Ok(pty) => pty,
                Err(e) => {
                    tracing::error!(terminal = %k.id, error = %e, "cannot take the terminal over");
                    continue;
                }
            };
            // Not this process's child: nothing could tell when it ends. Dropping the master hangs it up.
            if let Err(e) = pty.wait() {
                tracing::error!(terminal = %k.id, pid = k.pid, error = %e, "the handed-over shell is not ours");
                continue;
            }
            record.info.status = TerminalStatus::Running;
            record.info.title = k.title;
            record.info.folder = k.folder;
            record.info.created_at = k.created_at;
            let on_disk = k.snapshot.exists();
            match Terminal::start(self.shared.clone(), record.clone(), pty, on_disk) {
                Ok(terminal) => {
                    self.shared.save(&record);
                    self.terminals().insert(k.id, terminal);
                }
                Err(e) => {
                    tracing::error!(terminal = %k.id, error = %e, "cannot take the terminal over")
                }
            }
        }
    }
}

/// How long a restart waits, for all terminals together, for their readers to stop and for the shells it does not
/// keep to end after `SIGHUP`.
#[cfg(unix)]
const RESTART_WAIT: Duration = Duration::from_secs(3);

/// How long a restart waits for the shells it sent `SIGKILL` to be reaped.
#[cfg(unix)]
const KILL_REAP: Duration = Duration::from_millis(500);

/// Waits until every terminal's reader has ended, or `deadline`.
#[cfg(unix)]
fn wait_for_readers<'a>(
    terminals: impl Iterator<Item = &'a Arc<Terminal>> + Clone,
    deadline: Instant,
) {
    while terminals.clone().any(|t| !t.reader_finished()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The shell a terminal runs, for its title while no program names one.
fn shell_path() -> Option<String> {
    #[cfg(unix)]
    return crate::envcap::login_shell();
    // ConPTY's default program.
    #[cfg(windows)]
    return std::env::var("ComSpec").ok();
}

/// Every record that reads; one that does not is logged and skipped.
fn read_records(dir: &Path) -> Vec<Record> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            tracing::error!(dir = %dir.display(), error = %e, "cannot list the terminals' records");
            return Vec::new();
        }
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|path| {
            let read = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|b| serde_json::from_slice::<Record>(&b).map_err(|e| e.to_string()));
            read.map_err(|e| {
                tracing::error!(path = %path.display(), error = %e, "skipping an unreadable terminal record");
            })
            .ok()
        })
        .collect()
}

/// Writes `path` whole, readable only by its owner (temp file, then rename).
pub(super) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // A temp file left by a crash would keep its own mode: the mode below applies only to a file it creates.
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}
