//! One terminal at work: a thread reads the PTY into the screen and fans the output out to every attached app, a
//! thread writes input to the PTY, and each app has its own writer and reader task, so a slow app stalls neither
//! the PTY nor the other apps.
use std::collections::VecDeque;
use std::io::Read as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cove_net::Duplex;
use cove_proto::{ErrorCode, ProjectId, TerminalId, TerminalInfo, TerminalStatus};
use cove_term::{ClientId, ClientQueue, Frame, MAX_CHUNK, Push, Screen, SizeOwner};
use tokio::sync::{Notify, mpsc};

#[cfg(unix)]
use super::registry::Kept;
use super::registry::{Record, Shared, write_private};
use super::{Ended, Pty, SCROLLBACK};

/// Writes waiting for the shell's input, from all apps and the screen's answers together.
const INPUT_QUEUE: usize = 256;

/// One terminal: its shell (while it runs), its screen and the apps attached to it.
pub(super) struct Terminal {
    pub(super) id: TerminalId,
    shared: Arc<Shared>,
    /// `None` for a terminal whose shell this host never had (it ended before the host started).
    pty: Option<Arc<Pty>>,
    /// Bytes for the shell: apps' input and the screen's answers to the program's queries. Bounded: an app whose
    /// input the shell does not take waits.
    input: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    state: Mutex<State>,
    /// The thread reading the PTY, joined when a restart hands the terminal over.
    reader: Mutex<Option<JoinHandle<()>>>,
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
    /// A restart handed the terminal over: its reader has stopped, and `<id>.snap` is the screen the next host
    /// loads, so it stays on disk.
    pub(super) handed_over: bool,
    /// The owner's size the PTY refused, to try again.
    unapplied: Option<(u16, u16)>,
}

struct Client {
    id: ClientId,
    outbox: Arc<Outbox>,
}

/// Frames waiting for one app. Output counts against the app's 1 MiB queue; a snapshot does not, as it replaces
/// what was dropped. Output queued behind other output joins it, up to [`MAX_CHUNK`] per frame, so a flood of small
/// writes waits as a few large frames rather than many small ones.
#[derive(Default)]
struct Outbox {
    inner: Mutex<OutboxInner>,
    ready: Notify,
}

#[derive(Default)]
struct OutboxInner {
    items: VecDeque<Item>,
    queue: ClientQueue,
    /// Bumped when the queue is dropped, so output from the old one in flight is not taken off the new one.
    generation: u64,
    closed: bool,
}

enum Item {
    /// An encoded frame that does not count against the queue (a snapshot's frames, an exit).
    Control(Vec<u8>),
    /// Output up to `seq`, counted against the queue of `generation`.
    Output {
        seq: u64,
        bytes: Vec<u8>,
        generation: u64,
    },
}

enum Next {
    /// An encoded frame, with the output bytes and generation it counts, if it counts.
    Frame(Vec<u8>, Option<(usize, u64)>),
    Wait,
    Closed,
}

impl Outbox {
    fn lock(&self) -> MutexGuard<'_, OutboxInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Queues output numbered `seq`; `false` when the app's queue is full. Joins the output queued last when it
    /// fits, taking its `seq`: the app gets the same bytes in the same order, in fewer frames.
    fn output(&self, seq: u64, bytes: &[u8]) -> bool {
        let mut inner = self.lock();
        if inner.queue.push(bytes.len()) == Push::Overflow {
            return false;
        }
        let generation = inner.generation;
        match inner.items.back_mut() {
            Some(Item::Output {
                seq: last,
                bytes: queued,
                generation: g,
            }) if *g == generation && queued.len().saturating_add(bytes.len()) <= MAX_CHUNK => {
                queued.extend_from_slice(bytes);
                *last = seq;
            }
            _ => inner.items.push_back(Item::Output {
                seq,
                bytes: bytes.to_vec(),
                generation,
            }),
        }
        drop(inner);
        self.ready.notify_one();
        true
    }

    /// Drops whatever is queued and queues `frames` (a snapshot, an exit) instead.
    fn replace(&self, frames: Vec<Vec<u8>>) {
        let mut inner = self.lock();
        inner.items.clear();
        inner.queue = ClientQueue::default();
        inner.generation = inner.generation.wrapping_add(1);
        inner.items.extend(frames.into_iter().map(Item::Control));
        drop(inner);
        self.ready.notify_one();
    }

    /// Queues a frame that does not count against the queue.
    fn control(&self, frame: Vec<u8>) {
        self.lock().items.push_back(Item::Control(frame));
        self.ready.notify_one();
    }

    fn next(&self) -> Next {
        let mut inner = self.lock();
        let item = inner.items.pop_front();
        let closed = inner.closed;
        drop(inner);
        match item {
            Some(Item::Control(frame)) => Next::Frame(frame, None),
            Some(Item::Output {
                seq,
                bytes,
                generation,
            }) => {
                let len = bytes.len();
                Next::Frame(
                    cove_term::encode(&Frame::Output { seq, bytes }),
                    Some((len, generation)),
                )
            }
            None if closed => Next::Closed,
            None => Next::Wait,
        }
    }

    /// The app took output counted as `counted`.
    fn sent(&self, counted: Option<(usize, u64)>) {
        let mut inner = self.lock();
        if let Some((len, generation)) = counted
            && generation == inner.generation
        {
            inner.queue.sent(len);
        }
    }

    fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_one();
    }
}

impl Terminal {
    /// A terminal whose shell runs in `pty`: starts its PTY reader and input writer. `on_disk`: its screen is in
    /// `<id>.snap` (a shell a restart handed over), loaded before the first output.
    pub(super) fn start(
        shared: Arc<Shared>,
        record: Record,
        pty: Pty,
        on_disk: bool,
    ) -> std::io::Result<Arc<Terminal>> {
        let reader = pty.reader()?;
        let pty = Arc::new(pty);
        let (input, mut typed) = mpsc::channel::<Vec<u8>>(INPUT_QUEUE);
        let screen = (!on_disk).then(|| Screen::new(record.cols, record.rows, SCROLLBACK));
        let terminal = Arc::new(Terminal {
            id: record.info.id.clone(),
            shared,
            pty: Some(pty.clone()),
            input: Mutex::new(Some(input)),
            state: Mutex::new(State::new(record, screen, on_disk)),
            reader: Mutex::new(None),
        });
        let id = terminal.id.clone();
        std::thread::Builder::new()
            .name(format!("term-in-{id}"))
            .spawn(move || {
                while let Some(bytes) = typed.blocking_recv() {
                    if let Err(e) = pty.write_all(&bytes) {
                        tracing::debug!(terminal = %id, error = %e, "the shell takes no more input");
                        break;
                    }
                }
            })?;
        let read = terminal.clone();
        let reading = std::thread::Builder::new()
            .name(format!("term-out-{}", terminal.id))
            .spawn(move || read.read_pty(reader))?;
        *terminal
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(reading);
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
            reader: Mutex::new(None),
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

    fn input(&self) -> Option<mpsc::Sender<Vec<u8>>> {
        self.input
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The screen's answers to the program's queries. The reader thread never waits for the shell's input: when the
    /// queue is full the program is not reading its input, so the answers are dropped.
    fn answer(&self, replies: Vec<u8>) {
        if replies.is_empty() {
            return;
        }
        if let Some(input) = self.input()
            && let Err(mpsc::error::TrySendError::Full(_)) = input.try_send(replies)
        {
            tracing::warn!(terminal = %self.id, "the shell's input is full; dropping answers to its queries");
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
        // The shell runs on under the host a restart starts.
        if self.state().handed_over {
            return;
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
        let seq = state.seq;
        let mut overflowed = Vec::new();
        for client in &state.clients {
            if !client.outbox.output(seq, bytes) {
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
        self.answer(replies);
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
        tracing::info!(terminal = %self.id, code = ?ended.code, "the terminal's shell exited");
        if let Some(record) = save {
            self.shared.save(&record);
            self.shared.changed(&record.info.id, &record.info.project);
        }
    }

    /// Adds an app: it owns the size from now, gets the snapshot, then live output.
    pub(super) fn attach(
        self: &Arc<Terminal>,
        client: ClientId,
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
    async fn typed(&self, client: ClientId, bytes: Vec<u8>) {
        {
            let mut state = self.state();
            let size = state.sizes.typed(client);
            self.apply_size(&mut state, size);
        }
        if let Some(input) = self.input() {
            let _ = input.send(bytes).await;
        }
    }

    /// An agent types `text` (a `\n` is Enter), then `keys`, encoded for the program's modes. No app becomes the size
    /// owner: it counts as typing only while no app is attached. Fails when the shell has ended.
    pub(super) async fn type_in(&self, text: &str, keys: &[cove_proto::TerminalKey]) -> Result<(), ErrorCode> {
        let bytes = {
            let mut state = self.state();
            if !state.has_clients() {
                // As an app's typing does: a size the PTY refused is tried again.
                self.apply_size(&mut state, None);
            }
            let modes = state.screen(&self.shared).modes();
            super::text::typed(text, keys, &modes)
        };
        let input = self.input().ok_or(ErrorCode::NotFound)?;
        input.send(bytes).await.map_err(|_| ErrorCode::NotFound)
    }

    /// The screen as text, with up to `scrollback` lines above it.
    pub(super) fn screen_text(&self, scrollback: usize) -> cove_proto::TerminalScreen {
        let mut state = self.state();
        let (seq, cols, rows) = (state.seq, state.record.cols, state.record.rows);
        let (lines, cursor) = super::text::lines(state.screen(&self.shared), scrollback);
        let info = &state.record.info;
        cove_proto::TerminalScreen {
            lines,
            cursor,
            title: info.title.clone(),
            cwd: info.folder.clone(),
            status: info.status.clone(),
            cols,
            rows,
            seq,
        }
    }

    /// `text` typed as a paste (bracketed when the program asked for it). Fails when the shell has ended.
    pub(super) async fn paste(&self, text: &str) -> Result<(), ErrorCode> {
        let modes = self.state().screen(&self.shared).modes();
        let input = self.input().ok_or(ErrorCode::NotFound)?;
        input
            .send(cove_term::encode_paste(text, &modes))
            .await
            .map_err(|_| ErrorCode::NotFound)
    }

    /// App `client`'s box now fits `cols`×`rows`: the size it asks for when it owns the size.
    fn resized(&self, client: ClientId, cols: u16, rows: u16) {
        let mut state = self.state();
        let size = state.sizes.request(client, cols, rows);
        self.apply_size(&mut state, size);
    }

    /// Resizes the shell's terminal and the screen, between two reads of output.
    /// A size the terminal could not take is kept and tried again on the next input, attach, resize or detach:
    /// the size owner reports a size only when it changes.
    fn apply_size(&self, state: &mut State, size: Option<(u16, u16)>) {
        let Some((cols, rows)) = size.or_else(|| state.unapplied.take()) else {
            return;
        };
        if (cols, rows) == (state.record.cols, state.record.rows) || cols == 0 || rows == 0 {
            return;
        }
        // A handed-over terminal keeps the size its saved screen is laid out for.
        if state.record.info.status != TerminalStatus::Running || state.handed_over {
            return;
        }
        if let Some(pty) = &self.pty
            && let Err(e) = pty.resize(cols, rows)
        {
            tracing::warn!(terminal = %self.id, error = %e, "cannot resize the terminal; trying again later");
            state.unapplied = Some((cols, rows));
            return;
        }
        state.screen(&self.shared).resize(cols, rows);
        state.record.cols = cols;
        state.record.rows = rows;
        // Every app shows the terminal at its owner's size, after the output laid out at the old one.
        let frame = cove_term::encode(&Frame::Resize { cols, rows });
        for client in &state.clients {
            client.outbox.control(frame.clone());
        }
    }

    /// Writes the screen in memory to `<id>.snap`, and the record that holds its size, so the host a restart starts
    /// shows it: the last screen of a shell that ended, or one the restart ends. Nothing for a closed terminal.
    pub(super) fn save_screen(&self) {
        let state = self.state();
        if state.closed {
            return;
        }
        let Some(screen) = state.screen.as_ref() else {
            return;
        };
        let path = self.shared.snapshot_path(&self.id);
        if let Err(e) = write_private(&path, &cove_term::snapshot(screen)) {
            tracing::warn!(path = %path.display(), error = %e, "cannot save the terminal's screen for the restart");
            return;
        }
        let record = state.record.clone();
        drop(state);
        self.shared.save(&record);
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

#[cfg(unix)]
impl Terminal {
    /// The first step of handing a running terminal to the host a restart starts: its reader stops, so what the
    /// shell writes from now on waits in the terminal for that host. `false` when the shell is not running.
    pub(super) fn stop_for_restart(&self) -> bool {
        let Some(pty) = &self.pty else {
            return false;
        };
        {
            let mut state = self.state();
            if state.closed || state.record.info.status != TerminalStatus::Running {
                return false;
            }
            state.handed_over = true;
        }
        pty.stop_reading();
        true
    }

    /// Whether the PTY reader has ended (or never ran).
    pub(super) fn reader_finished(&self) -> bool {
        self.reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_none_or(JoinHandle::is_finished)
    }

    /// Hangs up a running shell, for a restart that does not keep it: `SIGHUP` now; the caller sends `SIGKILL`
    /// ([`Terminal::kill`]) if it outlives the restart's wait. `false` when the shell is not running.
    pub(super) fn hang_up(&self) -> bool {
        match &self.pty {
            Some(pty) if self.state().record.info.status == TerminalStatus::Running => {
                pty.hangup();
                true
            }
            _ => false,
        }
    }

    /// `SIGKILL` to a shell still running.
    pub(super) fn kill(&self) {
        if let Some(pty) = &self.pty
            && self.state().record.info.status == TerminalStatus::Running
        {
            pty.kill();
        }
    }

    /// Hands over a terminal whose reader stopped ([`Terminal::stop_for_restart`], then [`Terminal::reader_finished`]):
    /// writes its screen to `<id>.snap` and its record, and returns what the started host needs and a copy of the PTY
    /// master, handed over at `handover_index`; `None` when the shell ended meanwhile.
    pub(super) fn hand_over(&self, handover_index: usize) -> Option<(Kept, std::os::fd::OwnedFd)> {
        let pty = self.pty.as_ref()?;
        let reader = self
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(reader) = reader
            && reader.join().is_err()
        {
            tracing::warn!(terminal = %self.id, "the terminal's reader panicked");
        }
        let state = self.state();
        // The shell ended before the reader stopped.
        if state.record.info.status != TerminalStatus::Running {
            return None;
        }
        let master = match pty.master().try_clone_to_owned() {
            Ok(m) => m,
            Err(e) => {
                tracing::error!(terminal = %self.id, error = %e, "cannot keep the terminal across the restart");
                return None;
            }
        };
        let snapshot = self.shared.snapshot_path(&self.id);
        // A suspended screen is on disk already; one never made has nothing to show.
        if let Some(screen) = state.screen.as_ref()
            && let Err(e) = write_private(&snapshot, &cove_term::snapshot(screen))
        {
            tracing::warn!(terminal = %self.id, error = %e, "cannot save the screen; the shell keeps running without it");
        }
        // The record holds the size the snapshot is laid out for.
        let record = state.record.clone();
        drop(state);
        self.shared.save(&record);
        let info = record.info;
        Some((
            Kept {
                id: info.id,
                project: info.project,
                handover_index,
                pid: pty.pid(),
                pgid: pty.pgid(),
                snapshot,
                title: info.title,
                folder: info.folder,
                created_at: info.created_at,
            },
            master,
        ))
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
            handed_over: false,
            unapplied: None,
        }
    }

    pub(super) fn has_clients(&self) -> bool {
        !self.clients.is_empty()
    }

    /// The live screen, loaded from disk first if it was suspended.
    pub(super) fn screen(&mut self, shared: &Shared) -> &mut Screen {
        let (cols, rows) = (self.record.cols, self.record.rows);
        if self.screen.is_none() && self.on_disk {
            // While the shell runs, the screen in memory is the only current one once loaded: the file would show
            // an older screen after a crash. An ended shell's screen never changes, so its file stays the copy that
            // outlives a crash. A handed-over terminal's file is the next host's.
            let path = shared.snapshot_path(&self.record.info.id);
            let loaded = super::suspend::load(&path, cols, rows);
            let running = self.record.info.status == TerminalStatus::Running;
            let removed = if self.handed_over || !running {
                Ok(())
            } else {
                std::fs::remove_file(&path)
            };
            match removed {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    tracing::warn!(path = %path.display(), error = %e, "cannot remove a loaded screen");
                }
                _ => {}
            }
            self.on_disk = false;
            self.screen = Some(loaded.unwrap_or_else(|e| {
                tracing::warn!(path = %path.display(), error = %e, "cannot load the terminal's screen");
                Screen::new(cols, rows, SCROLLBACK)
            }));
        }
        self.screen
            .get_or_insert_with(|| Screen::new(cols, rows, SCROLLBACK))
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
                if to_app.send(frame).await.is_err() {
                    break;
                }
                outbox.sent(counted);
            }
            Next::Wait => outbox.ready.notified().await,
            Next::Closed => break,
        }
    }
    outbox.close();
    terminal.detach(client);
}

/// Takes the app's `Input` frames to the shell and its `Resize` frames to the size owner rule.
async fn read_frames(
    terminal: Arc<Terminal>,
    client: ClientId,
    outbox: Arc<Outbox>,
    mut from_app: mpsc::Receiver<Vec<u8>>,
) {
    while let Some(bytes) = from_app.recv().await {
        match cove_term::decode(&bytes) {
            Ok(Frame::Input(input)) => terminal.typed(client, input).await,
            Ok(Frame::Resize { cols, rows }) => terminal.resized(client, cols, rows),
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

#[cfg(test)]
mod tests {
    use super::{Next, Outbox};
    use cove_term::{Frame, MAX_CHUNK, MAX_PENDING, decode};

    /// The frame the app's writer would send next, decoded, and how much it counts.
    fn next(outbox: &Outbox) -> Option<(Frame, Option<(usize, u64)>)> {
        match outbox.next() {
            Next::Frame(bytes, counted) => decode(&bytes).ok().map(|f| (f, counted)),
            Next::Wait | Next::Closed => None,
        }
    }

    #[test]
    fn output_joins_into_large_frames_and_overflows_at_the_queue_limit() {
        let outbox = Outbox::default();
        // Small writes join one frame that carries the last seq.
        assert!(outbox.output(1, b"ab"));
        assert!(outbox.output(2, b"cd"));
        let Some((Frame::Output { seq, bytes }, counted)) = next(&outbox) else {
            panic!("no output frame");
        };
        assert_eq!((seq, bytes.as_slice()), (2, b"abcd".as_slice()));
        outbox.sent(counted);

        // A frame never grows past MAX_CHUNK; the queue refuses output past MAX_PENDING.
        let chunk = vec![b'x'; MAX_CHUNK];
        let fits = MAX_PENDING / MAX_CHUNK;
        for seq in 0..fits {
            assert!(outbox.output(10 + seq as u64, &chunk));
        }
        assert!(!outbox.output(99, b"y"), "a full queue overflows");

        // After a fresh snapshot, output joins again and an old frame's `sent` does not count.
        let Some((_, stale)) = next(&outbox) else {
            panic!("no queued frame");
        };
        outbox.replace(vec![cove_term::encode(&Frame::SnapshotEnd)]);
        outbox.sent(stale);
        assert!(outbox.output(100, b"z"));
        assert!(matches!(next(&outbox), Some((Frame::SnapshotEnd, None))));
        let Some((Frame::Output { seq, bytes }, Some((len, _)))) = next(&outbox) else {
            panic!("no output after the snapshot");
        };
        assert_eq!((seq, bytes.as_slice(), len), (100, b"z".as_slice(), 1));
    }
}
