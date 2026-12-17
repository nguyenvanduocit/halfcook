//! The host's terminals: which exist, their records on disk, and the requests apps make of them.
use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use cove_net::{Caller, Duplex};
use cove_proto::{ControlPush, ErrorCode, ProjectId, TerminalId, TerminalInfo, TerminalStatus};
use cove_term::ClientId;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use super::Pty;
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
    pushes: broadcast::Sender<ControlPush>,
}

impl Shared {
    pub(super) fn record_path(&self, id: &TerminalId) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    pub(super) fn snapshot_path(&self, id: &TerminalId) -> PathBuf {
        self.dir.join(format!("{id}.snap"))
    }

    pub(super) fn save(&self, record: &Record) {
        let path = self.record_path(&record.info.id);
        let written = serde_json::to_vec_pretty(record)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_private(&path, &bytes));
        if let Err(e) = written {
            tracing::error!(path = %path.display(), error = %e, "cannot save the terminal's record");
        }
    }

    pub(super) fn changed(&self, project: &ProjectId) {
        let _ = self.pushes.send(ControlPush::TerminalsChanged {
            project: project.clone(),
        });
    }
}

/// The terminals of this host. Owned by the daemon.
pub struct Terminals {
    shared: Arc<Shared>,
    /// The shell's environment (the captured login environment); empty = the daemon's own.
    env: Vec<(String, String)>,
    terminals: Mutex<HashMap<TerminalId, Arc<Terminal>>>,
    next_client: AtomicU64,
}

impl Terminals {
    /// Loads the records under `<state_dir>/terminals`. A record of a running terminal has no shell left (this host
    /// did not start it), so it loads as ended. Starts the task that moves idle screens to disk; call it inside the
    /// runtime.
    pub fn load(
        state_dir: &Path,
        env: Vec<(String, String)>,
        pushes: broadcast::Sender<ControlPush>,
    ) -> Arc<Terminals> {
        let shared = Arc::new(Shared {
            dir: state_dir.join("terminals"),
            pushes,
        });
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
        });
        super::suspend::sweep(Arc::downgrade(&me));
        me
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

    /// Starts a login shell in `folder` for `project`, `cols`×`rows`.
    pub fn open(
        &self,
        project: &ProjectId,
        folder: &Path,
        cols: u16,
        rows: u16,
    ) -> std::io::Result<TerminalInfo> {
        let env = if self.env.is_empty() {
            std::env::vars_os()
                .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
                .collect()
        } else {
            self.env.clone()
        };
        let pty = Pty::spawn(folder, cols, rows, &env)?;
        let shell = crate::envcap::login_shell()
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
        let terminal = Terminal::start(self.shared.clone(), record, pty)?;
        self.terminals().insert(info.id.clone(), terminal);
        self.shared.changed(project);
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
    pub fn attach(
        &self,
        caller: &Caller,
        terminal: &TerminalId,
        cols: u16,
        rows: u16,
    ) -> Result<Duplex, ErrorCode> {
        let client = ClientId(self.next_client.fetch_add(1, Ordering::Relaxed));
        Ok(self.get(terminal)?.attach(client, caller.clone(), cols, rows))
    }

    /// Sets the size the caller's app has for the terminal; it applies while that app owns the size.
    pub fn resize(
        &self,
        terminal: &TerminalId,
        caller: &Caller,
        cols: u16,
        rows: u16,
    ) -> Result<(), ErrorCode> {
        self.get(terminal)?.resize(caller, cols, rows);
        Ok(())
    }

    /// Hangs up the shell (SIGHUP, SIGKILL 3 s later) and forgets the terminal, its record and its screen.
    pub fn close(&self, terminal: &TerminalId) -> Result<(), ErrorCode> {
        let removed = self.terminals().remove(terminal);
        let terminal = removed.ok_or(ErrorCode::NotFound)?;
        let project = terminal.close();
        for path in [
            self.shared.record_path(&terminal.id),
            self.shared.snapshot_path(&terminal.id),
        ] {
            if let Err(e) = std::fs::remove_file(&path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %path.display(), error = %e, "cannot remove the terminal's file");
            }
        }
        self.shared.changed(&project);
        Ok(())
    }

    /// Closes every terminal of the project (before the project is deleted).
    pub fn close_project(&self, project: &ProjectId) {
        for info in self.list(project) {
            let _ = self.close(&info.id);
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

    /// The running terminals to hand to the program a restart `exec`s. Filled in by the restart hand-over.
    #[must_use]
    pub fn for_restart(&self) -> Vec<Kept> {
        Vec::new()
    }

    /// Takes over the terminals a previous host handed over. Filled in by the restart hand-over.
    pub fn adopt(&self, kept: Vec<Kept>) {
        if !kept.is_empty() {
            tracing::warn!(
                count = kept.len(),
                "terminals were handed over, but this host cannot take them over yet"
            );
        }
    }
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
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)
}
