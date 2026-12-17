//! One terminal at work: a thread reads the PTY into the screen and fans the output out to every attached app, a
//! thread writes input to the PTY, and each app has its own writer and reader task, so a slow app stalls neither
//! the PTY nor the other apps.
use std::collections::VecDeque;
use std::io::Read as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use cove_net::{Caller, Duplex};
use cove_proto::{ProjectId, TerminalId, TerminalInfo, TerminalStatus};
use cove_term::{ClientId, ClientQueue, Frame, MAX_CHUNK, Push, Screen, SizeOwner};
use tokio::sync::{Notify, mpsc};

use super::registry::{Record, Shared};
use super::{Ended, Pty, SCROLLBACK};

/// One terminal: its shell (while it runs), its screen and the apps attached to it.
pub(super) struct Terminal {
    pub(super) id: TerminalId,
    shared: Arc<Shared>,
    /// `None` for a terminal whose shell this host never had (it ended before the host started).
    pty: Option<Arc<Pty>>,
    /// Bytes for the shell: apps' input and the screen's answers to the program's queries.
    input: Mutex<Option<std::sync::mpsc::Sender<Vec<u8>>>>,
    state: Mutex<State>,
}

pub(super) struct State {
    pub(super) record: Record,
    /// The screen; `None` while suspended or not yet made.
    pub(super) screen: Option<Screen>,
    /// `<id>.snap` holds the screen to load when `screen` is `None`.
    pub(super) on_disk: bool,
    /// The `seq` of the last output fed to the screen.
    seq: u64,
    clients: Vec<Client>,
    sizes: SizeOwner,
    /// When the terminal last had output or lost its last app.
    pub(super) quiet_since: Instant,
    pub(super) closed: bool,
}

struct Client {
    id: ClientId,
    caller: Caller,
    outbox: Arc<Outbox>,
}

/// Frames waiting for one app. Output counts against the app's 1 MiB queue; a snapshot does not, as it replaces
/// what was dropped.
#[derive(Default)]
struct Outbox {
    inner: Mutex<OutboxInner>,
    ready: Notify,
}

#[derive(Default)]
struct OutboxInner {
    /// Each frame with the generation of the queue it counts against, if it counts.
    frames: VecDeque<(Vec<u8>, Option<u64>)>,
    queue: ClientQueue,
    /// Bumped when the queue is dropped, so a frame from the old one in flight is not taken off the new one.
    generation: u64,
    closed: bool,
}

enum Next {
    Frame(Vec<u8>, Option<u64>),
    Wait,
    Closed,
}

impl Outbox {
    fn lock(&self) -> MutexGuard<'_, OutboxInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues output; `false` when the app's queue is full.
    fn output(&self, frame: Vec<u8>) -> bool {
        let mut inner = self.lock();
        if inner.queue.push(frame.len()) == Push::Overflow {
            return false;
        }
        let generation = inner.generation;
        inner.frames.push_back((frame, Some(generation)));
        drop(inner);
        self.ready.notify_one();
        true
    }

    /// Drops whatever is queued and queues `frames` (a snapshot, an exit) instead.
    fn replace(&self, frames: Vec<Vec<u8>>) {
        let mut inner = self.lock();
        inner.frames.clear();
        inner.queue = ClientQueue::default();
        inner.generation = inner.generation.wrapping_add(1);
        inner.frames.extend(frames.into_iter().map(|f| (f, None)));
        drop(inner);
        self.ready.notify_one();
    }

    /// Queues a frame that does not count against the queue.
    fn control(&self, frame: Vec<u8>) {
        self.lock().frames.push_back((frame, None));
        self.ready.notify_one();
    }

    fn next(&self) -> Next {
        let mut inner = self.lock();
        match inner.frames.pop_front() {
            Some((frame, counted)) => Next::Frame(frame, counted),
            None if inner.closed => Next::Closed,
            None => Next::Wait,
        }
    }

    fn sent(&self, len: usize, counted: Option<u64>) {
        let mut inner = self.lock();
        if counted == Some(inner.generation) {
            inner.queue.sent(len);
        }
    }

    fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_one();
    }
}

impl Terminal {
    /// A terminal whose shell runs in `pty`: starts its PTY reader and input writer.
    pub(super) fn start(
        shared: Arc<Shared>,
        record: Record,
        pty: Pty,
    ) -> std::io::Result<Arc<Terminal>> {
        let reader = pty.reader()?;
        let pty = Arc::new(pty);
        let (input, typed) = std::sync::mpsc::channel::<Vec<u8>>();
        let screen = Screen::new(record.cols, record.rows, SCROLLBACK);
        let terminal = Arc::new(Terminal {
            id: record.info.id.clone(),
            shared,
            pty: Some(pty.clone()),
            input: Mutex::new(Some(input)),
            state: Mutex::new(State::new(record, Some(screen), false)),
        });
        let id = terminal.id.clone();
        std::thread::Builder::new()
            .name(format!("term-in-{id}"))
            .spawn(move || {
                for bytes in typed {
                    if let Err(e) = pty.write_all(&bytes) {
                        tracing::debug!(terminal = %id, error = %e, "the shell takes no more input");
                        break;
                    }
                }
            })?;
        let read = terminal.clone();
        std::thread::Builder::new()
            .name(format!("term-out-{}", terminal.id))
            .spawn(move || read.read_pty(reader))?;
        Ok(terminal)
    }

    /// A terminal that ended before this host started: its record, and its screen if one is on disk.
    pub(super) fn ended(shared: Arc<Shared>, record: Record) -> Arc<Terminal> {
        let on_disk = shared.snapshot_path(&record.info.id).exists();
        Arc::new(Terminal {
            id: record.info.id.clone(),
            shared,
            pty: None,
            input: Mutex::new(None),
            state: Mutex::new(State::new(record, None, on_disk)),
        })
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn shared(&self) -> &Shared {
        &self.shared
    }

    pub(super) fn info(&self) -> TerminalInfo {
        self.state().record.info.clone()
    }

    pub(super) fn pids(&self) -> Option<(u32, u32)> {
        let pty = self.pty.as_ref()?;
        let running = self.state().record.info.status == TerminalStatus::Running;
        running.then(|| (pty.pid(), pty.pgid()))
    }

    fn type_in(&self, bytes: Vec<u8>) {
        if bytes.is_empty() {
            return;
        }
        let input = self.input.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(input) = input.as_ref() {
            let _ = input.send(bytes);
        }
    }

    /// Reads the shell's output until end of file (after a hang-up too: a shell whose output nobody reads cannot
    /// finish exiting), then records how it ended.
    fn read_pty(self: Arc<Terminal>, mut reader: super::PtyReader) {
        let mut buf = vec![0u8; MAX_CHUNK];
        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    tracing::warn!(terminal = %self.id, error = %e, "cannot read the terminal");
                    break;
                }
            };
            self.output(buf.get(..n).unwrap_or_default());
        }
        let ended = self.reap();
        self.exited(ended);
    }

    /// Feeds output to the screen, answers the program's queries and sends the output to every app.
    fn output(&self, bytes: &[u8]) {
        let mut state = self.state();
        let shared = &self.shared;
        let screen = state.screen(shared);
        screen.feed(bytes);
        let replies = screen.take_replies();
        let title = screen.title().filter(|t| !t.is_empty());
        let cwd = screen.cwd();
        state.seq = state.seq.wrapping_add(1);
        state.quiet_since = Instant::now();
        let frame = cove_term::encode(&Frame::Output {
            seq: state.seq,
            bytes: bytes.to_vec(),
        });
        let mut overflowed = Vec::new();
        for client in &state.clients {
            if !client.outbox.output(frame.clone()) {
                overflowed.push(client.outbox.clone());
            }
        }
        for outbox in overflowed {
            outbox.replace(state.snapshot_frames(shared));
        }
        let title = title.unwrap_or_else(|| state.record.shell.clone());
        let folder = cwd.unwrap_or_else(|| state.record.info.folder.clone());
        let changed = title != state.record.info.title || folder != state.record.info.folder;
        if changed {
            state.record.info.title = title;
            state.record.info.folder = folder;
        }
        let save = (changed && !state.closed).then(|| state.record.clone());
        drop(state);
        self.type_in(replies);
        if let Some(record) = save {
            shared.save(&record);
            shared.changed(&record.info.id, &record.info.project);
        }
    }

    /// Waits for the shell to be reaped once its terminal has closed.
    fn reap(&self) -> Ended {
        let Some(pty) = &self.pty else {
            return Ended { code: None };
        };
        loop {
            match pty.wait() {
                Ok(Some(ended)) => return ended,
                Ok(None) => std::thread::sleep(Duration::from_millis(50)),
                Err(e) => {
                    tracing::warn!(terminal = %self.id, error = %e, "cannot tell how the shell ended");
                    return Ended { code: None };
                }
            }
        }
    }

    /// The shell ended: tell every app, mark the record.
    fn exited(&self, ended: Ended) {
        self.input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut state = self.state();
        state.record.info.status = TerminalStatus::Exited {
            code: ended.code,
            at: crate::store::now_rfc3339(),
        };
        let frame = cove_term::encode(&Frame::Exit { code: ended.code });
        for client in &state.clients {
            client.outbox.control(frame.clone());
        }
        let save = (!state.closed).then(|| state.record.clone());
        drop(state);
        if let Some(record) = save {
            self.shared.save(&record);
            self.shared.changed(&record.info.id, &record.info.project);
        }
    }

    /// Adds an app: it owns the size from now, gets the snapshot, then live output.
    pub(super) fn attach(
        self: &Arc<Terminal>,
        client: ClientId,
        caller: Caller,
        cols: u16,
        rows: u16,
    ) -> Duplex {
        let outbox = Arc::new(Outbox::default());
        let mut state = self.state();
        let size = state.sizes.request(client, cols, rows);
        self.apply_size(&mut state, size);
        let mut frames = state.snapshot_frames(&self.shared);
        if let TerminalStatus::Exited { code, .. } = state.record.info.status {
            frames.push(cove_term::encode(&Frame::Exit { code }));
        }
        outbox.replace(frames);
        state.clients.push(Client {
            id: client,
            caller,
            outbox: outbox.clone(),
        });
        drop(state);
        // Capacity 1: a frame leaves the outbox only as the connection takes it, so the queue counts what the app
        // has not received.
        let (to_app, rx) = mpsc::channel(1);
        let (tx, from_app) = mpsc::channel(64);
        tokio::spawn(write_frames(self.clone(), client, outbox.clone(), to_app));
        tokio::spawn(read_frames(self.clone(), client, outbox, from_app));
        Duplex { rx, tx }
    }

    /// The app left: its size no longer counts.
    fn detach(&self, client: ClientId) {
        let mut state = self.state();
        let before = state.clients.len();
        state.clients.retain(|c| c.id != client);
        if state.clients.len() == before {
            return;
        }
        let size = state.sizes.left(client);
        self.apply_size(&mut state, size);
        if state.clients.is_empty() {
            state.quiet_since = Instant::now();
        }
    }

    /// Input from an app: it goes to the shell, and the app becomes the size owner.
    fn typed(&self, client: ClientId, bytes: Vec<u8>) {
        let mut state = self.state();
        let size = state.sizes.typed(client);
        self.apply_size(&mut state, size);
        drop(state);
        self.type_in(bytes);
    }

    /// The caller's apps now have `cols`×`rows`.
    pub(super) fn resize(&self, caller: &Caller, cols: u16, rows: u16) {
        let mut state = self.state();
        let ids: Vec<ClientId> = state
            .clients
            .iter()
            .filter(|c| &c.caller == caller)
            .map(|c| c.id)
            .collect();
        for id in ids {
            let size = state.sizes.request(id, cols, rows);
            self.apply_size(&mut state, size);
        }
    }

    /// Resizes the shell's terminal and the screen, between two reads of output.
    fn apply_size(&self, state: &mut State, size: Option<(u16, u16)>) {
        let Some((cols, rows)) = size else { return };
        if (cols, rows) == (state.record.cols, state.record.rows) || cols == 0 || rows == 0 {
            return;
        }
        if state.record.info.status != TerminalStatus::Running {
            return;
        }
        if let Some(pty) = &self.pty
            && let Err(e) = pty.resize(cols, rows)
        {
            tracing::warn!(terminal = %self.id, error = %e, "cannot resize the terminal");
            return;
        }
        state.screen(&self.shared).resize(cols, rows);
        state.record.cols = cols;
        state.record.rows = rows;
    }

    /// Hangs the shell up and ends every app's stream. Returns the project it was in.
    pub(super) fn close(&self) -> ProjectId {
        self.input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let mut state = self.state();
        state.closed = true;
        for client in state.clients.drain(..) {
            client.outbox.close();
        }
        let running = state.record.info.status == TerminalStatus::Running;
        let project = state.record.info.project.clone();
        drop(state);
        if running && let Some(pty) = &self.pty {
            pty.hangup();
        }
        project
    }
}

impl State {
    fn new(record: Record, screen: Option<Screen>, on_disk: bool) -> State {
        State {
            record,
            screen,
            on_disk,
            seq: 0,
            clients: Vec::new(),
            sizes: SizeOwner::default(),
            quiet_since: Instant::now(),
            closed: false,
        }
    }

    pub(super) fn has_clients(&self) -> bool {
        !self.clients.is_empty()
    }

    /// The live screen, loaded from disk first if it was suspended.
    pub(super) fn screen(&mut self, shared: &Shared) -> &mut Screen {
        let (cols, rows) = (self.record.cols, self.record.rows);
        let on_disk = self.on_disk;
        let id = &self.record.info.id;
        self.screen.get_or_insert_with(|| {
            if !on_disk {
                return Screen::new(cols, rows, SCROLLBACK);
            }
            let path = shared.snapshot_path(id);
            super::suspend::load(&path, cols, rows).unwrap_or_else(|e| {
                tracing::warn!(path = %path.display(), error = %e, "cannot load the terminal's screen");
                Screen::new(cols, rows, SCROLLBACK)
            })
        })
    }

    /// `SnapshotBegin`, the snapshot in chunks, `SnapshotEnd`: the screen as of the last output fed to it.
    fn snapshot_frames(&mut self, shared: &Shared) -> Vec<Vec<u8>> {
        let seq = self.seq;
        let (cols, rows) = (self.record.cols, self.record.rows);
        let bytes = cove_term::snapshot(self.screen(shared));
        let mut frames = vec![cove_term::encode(&Frame::SnapshotBegin { seq, cols, rows })];
        frames.extend(
            bytes
                .chunks(MAX_CHUNK)
                .map(|c| cove_term::encode(&Frame::SnapshotChunk(c.to_vec()))),
        );
        frames.push(cove_term::encode(&Frame::SnapshotEnd));
        frames
    }
}

/// Sends the app's frames as its connection takes them.
async fn write_frames(
    terminal: Arc<Terminal>,
    client: ClientId,
    outbox: Arc<Outbox>,
    to_app: mpsc::Sender<Vec<u8>>,
) {
    loop {
        match outbox.next() {
            Next::Frame(frame, counted) => {
                let len = frame.len();
                if to_app.send(frame).await.is_err() {
                    break;
                }
                outbox.sent(len, counted);
            }
            Next::Wait => outbox.ready.notified().await,
            Next::Closed => break,
        }
    }
    outbox.close();
    terminal.detach(client);
}

/// Takes the app's `Input` frames to the shell.
async fn read_frames(
    terminal: Arc<Terminal>,
    client: ClientId,
    outbox: Arc<Outbox>,
    mut from_app: mpsc::Receiver<Vec<u8>>,
) {
    while let Some(bytes) = from_app.recv().await {
        match cove_term::decode(&bytes) {
            Ok(Frame::Input(input)) => terminal.typed(client, input),
            Ok(other) => {
                tracing::debug!(terminal = %terminal.id, frame = ?other, "ignoring a frame an app may not send");
            }
            Err(e) => {
                tracing::warn!(terminal = %terminal.id, error = %e, "ending a stream that sent a bad frame");
                break;
            }
        }
    }
    outbox.close();
    terminal.detach(client);
}
