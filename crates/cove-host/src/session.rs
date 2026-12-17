//! One cove session: owns its event log and, while needed, a Claude Code process.
//!
//! Each session is an actor task. Commands arrive on a channel; SDK events, permission asks and the
//! idle timer are selected beside them, so one task decides every state change of the session.
use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use claude_code_agent::protocol::ImageSource;
use claude_code_agent::{
    Agent, AgentEvent, AgentStream, CanUseTool, CanUseToolRequest, ContentBlock,
    ElicitationRequest, ElicitationResponse, OnElicitation, Session, SessionOptions,
    ThinkingDisplay, ToolDecision, TurnResult, UserMessage,
};
use cove_proto::{
    AttachFrom, ContextUse, ControlPush, DraftBlock, Effort, ElicitationAction, ErrorKind,
    EventKind, FileInput, FileRef, ImageId, ImageInput, PermissionDecision, PermissionMode,
    Priority, ProjectId, QueuedPrompt, RequestId, SessionEvent, SessionId, SessionLive,
    SessionStatus, TaskInfo, TaskKind, TitleSource, auto_title,
};
use futures_util::StreamExt as _;
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::time::Instant;

/// How many times one prompt is resent on another account after Claude rejects the account it ran on.
/// Each rejection disables that token, so this only bounds a token that keeps changing under the session.
const ACCOUNT_RETRIES: u32 = 3;

use crate::accounts::{AccountPool, Checkout, Lease};
use crate::eventlog::EventLog;
use crate::images::{ImageStore, MAX_IMAGES_PER_PROMPT};
use crate::launcher::Launcher;
use crate::mapping::{map_event, map_stopped_turn_end};
use crate::procscan::{DAEMON_PID_VAR, Holder, ProcScan};
use crate::store::{SessionRecord, Store, StoreError};
use cove_proto::MAX_FILES;

/// What every session of this host shares.
pub struct HostCtx {
    pub store: Arc<Mutex<Store>>,
    pub images: ImageStore,
    pub files: crate::files::FileStore,
    /// Claude accounts `claude` processes are spread over.
    pub accounts: AccountPool,
    pub launcher: Arc<dyn Launcher>,
    pub procscan: Arc<dyn ProcScan>,
    /// Environment `claude` runs with (the captured login shell's); empty = inherit the daemon's.
    pub env: Vec<(String, String)>,
    /// How long an idle `claude` process is kept.
    pub idle: Duration,
    /// This machine's name, used in messages that tell the owner where to act.
    pub host_name: String,
    pub pushes: broadcast::Sender<ControlPush>,
    /// Base URL of the agents' MCP endpoint (`http://127.0.0.1:7444`); `None` gives sessions no MCP server.
    pub mcp_base: Option<String>,
}

impl HostCtx {
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The models this host offers, with its Claude settings read now.
    pub fn models(&self) -> cove_proto::HostModels {
        let settings = crate::models::read_settings(&self.env, crate::folders::home_dir());
        let store = self.store();
        cove_proto::HostModels {
            models: crate::models::offered(store.claude_models(), &settings, store.saved_models()),
            checked_at: store.models_checked_at().map(str::to_owned),
        }
    }

    /// Keeps the models Claude Code listed in its answer to `initialize`, and tells every client. Whether it
    /// listed any.
    pub fn keep_claude_models(&self, init: &serde_json::Value) -> bool {
        let models = crate::models::from_initialize(init);
        if models.is_empty() {
            return false;
        }
        let mut store = self.store();
        let merged = crate::models::merge(models, store.claude_models());
        let kept = store.set_claude_models(merged);
        drop(store);
        if let Err(e) = kept {
            tracing::warn!(error = %e, "could not keep the models Claude Code listed");
        }
        self.models_changed();
        true
    }

    /// Tells every client the models the host offers now.
    pub fn models_changed(&self) {
        let _ = self.pushes.send(ControlPush::ModelsChanged {
            models: self.models(),
        });
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("request {0} was already answered or does not exist")]
    NoSuchRequest(RequestId),
    #[error("request {0} is a {1} request")]
    WrongKind(RequestId, &'static str),
    #[error("{0}")]
    InvalidImage(String),
    #[error("{0}")]
    InvalidFile(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("Claude Code: {0}")]
    Claude(String),
    #[error("{0}")]
    Account(String),
    #[error("the session has shut down")]
    Closed,
    #[error("prompt {0} is not waiting in the queue")]
    NoSuchQueued(String),
    #[error("the session is busy; ask for a recap once its turn ends")]
    Busy,
}

/// A session's running `claude` process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliProcess {
    /// `None` for a CLI without a process of its own (a replay).
    pub pid: Option<u32>,
}

type Reply<T> = oneshot::Sender<Result<T, SessionError>>;

enum Answer {
    Permission(PermissionDecision),
    Question(BTreeMap<String, String>),
    Plan {
        approve: bool,
        mode_after: Option<PermissionMode>,
    },
    Elicitation(ElicitationAction),
}

enum Cmd {
    Prompt {
        text: String,
        images: Vec<ImageInput>,
        files: Vec<FileInput>,
        priority: Priority,
        /// The person wrote it: a question Claude waits on stops the turn first, keeping the queue.
        stops_question: bool,
        reply: Reply<()>,
    },
    Interrupt(Reply<()>),
    StopTask(String, Reply<()>),
    Answer {
        request_id: RequestId,
        answer: Answer,
        by: String,
        reply: Reply<()>,
    },
    SetPermissionMode(PermissionMode, Reply<()>),
    SetModel(Option<String>, Reply<()>),
    SetEffort(Option<Effort>, Reply<()>),
    SetAccount(Option<String>, Reply<()>),
    EditQueued {
        id: String,
        text: String,
        reply: Reply<()>,
    },
    RemoveQueued(String, Reply<()>),
    SteerQueued(String, Reply<()>),
    ReorderQueue(Vec<String>, Reply<()>),
    /// Send the live state to clients now, changed or not: a client just attached.
    AnnounceLive(Reply<()>),
    Subscribe(AttachFrom, Reply<mpsc::Receiver<SessionEvent>>),
    LoadBefore {
        before_seq: u64,
        turns: u32,
        reply: Reply<Vec<SessionEvent>>,
    },
    Archive(bool, Reply<()>),
    /// Ends the `claude` process; the next prompt starts a fresh one that resumes the session.
    RestartCli(Reply<()>),
    Recap(bool, Reply<()>),
    /// Tells a side chat what it is, in a turn of its own the conversation does not show.
    Brief(String),
    /// The running `claude` process, if any.
    Claude(oneshot::Sender<Option<Session>>),
    Status(oneshot::Sender<(SessionStatus, bool)>),
    /// Stop driving `claude` without ending it, for a restart that keeps it running.
    #[cfg(unix)]
    Detach(oneshot::Sender<Option<Survivor>>),
    Shutdown(oneshot::Sender<()>),
}

/// A session whose `claude` keeps running across a host restart: what the host after the `exec` needs to drive it
/// again, written down by the host before it ([`SessionHandle::detach`], [`SessionHandle::spawn`]).
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Saved {
    detached: claude_code_agent::Detached,
    turn: Option<Turn>,
    /// The seat the CLI runs on; its environment was set at start, so it cannot change.
    seat: Option<String>,
    status: SessionStatus,
    /// The background tasks the CLI last listed: they keep running with it.
    tasks: Vec<TaskInfo>,
    task_tools: BTreeMap<String, String>,
    interrupted: bool,
    rate_limited: bool,
}

/// A detached `claude`: what to write down, and its stdin, stdout and stderr to hand over.
#[cfg(unix)]
pub struct Survivor {
    pub saved: Saved,
    pub fds: [std::os::fd::OwnedFd; 3],
}

/// No CLI survives a restart on Windows, which restarts as a new process.
#[cfg(not(unix))]
pub enum Survivor {}

/// A question from the CLI that waits for a person.
enum Ask {
    Tool(CanUseToolRequest, oneshot::Sender<ToolDecision>),
    Elicit(ElicitationRequest, oneshot::Sender<ElicitationResponse>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolAsk {
    Permission,
    Question,
    Plan,
}

impl ToolAsk {
    fn name(self) -> &'static str {
        match self {
            ToolAsk::Permission => "permission",
            ToolAsk::Question => "question",
            ToolAsk::Plan => "plan",
        }
    }
}

enum Pending {
    Tool {
        ask: ToolAsk,
        input: Value,
        suggestions: Option<Vec<Value>>,
        reply: oneshot::Sender<ToolDecision>,
    },
    Elicit(oneshot::Sender<ElicitationResponse>),
}

#[derive(Clone)]
struct Queued {
    id: String,
    text: String,
    ids: Vec<ImageId>,
    images: Vec<ImageInput>,
    files: Vec<FileRef>,
    /// Where each image and file is stored, and its size: listed to Claude after the text.
    attached: Vec<(PathBuf, u64)>,
    /// Resent after Claude rejected the account it ran on: already in the log, so not logged again.
    replay: bool,
}

/// Cheap to clone; every clone talks to the same session task.
#[derive(Clone)]
pub struct SessionHandle {
    tx: mpsc::Sender<Cmd>,
}

impl SessionHandle {
    /// Starts the session task. A session that ran Claude before (it has a Claude session id) comes
    /// back `Stopped`: its process did not survive the host restart, unless the host before the restart
    /// handed it over (`survivor`), and then it goes on.
    #[must_use]
    pub fn spawn(
        ctx: Arc<HostCtx>,
        record: SessionRecord,
        log: EventLog,
        survivor: Option<Survivor>,
    ) -> SessionHandle {
        let (tx, rx) = mpsc::channel(64);
        let (asks_tx, asks_rx) = mpsc::unbounded_channel();
        let (live, _) = broadcast::channel(1024);
        let status = if record.claude_session_id.is_some() {
            SessionStatus::Stopped
        } else {
            SessionStatus::Idle
        };
        let mut actor = Actor {
            ctx,
            id: record.info.id.clone(),
            project: record.info.project_id.clone(),
            log,
            live,
            status: record.info.status,
            claude: None,
            account: None,
            events: None,
            asks_tx,
            queue: VecDeque::new(),
            turn: None,
            recap_reply: None,
            interrupted: false,
            pending: BTreeMap::new(),
            tasks: Vec::new(),
            task_tools: BTreeMap::new(),
            idle_since: None,
            mode: record.info.mode,
            model: record.info.model.clone(),
            effort: record.info.effort,
            seat: None,
            last_seat: None,
            inflight: None,
            account_retries: 0,
            rate_limited: false,
            disk_failure: None,
            draft: None,
            branch: None,
            context: None,
            announced: None,
            handed_over: false,
        };
        tokio::spawn(async move {
            // A request the log leaves open died with the process that asked it: nothing can answer it now.
            // A surviving CLI asks again what it still waits for, under a new id.
            for request_id in actor.log.open_requests() {
                actor.emit(EventKind::RequestResolved {
                    request_id,
                    by: "stopped".to_owned(),
                });
            }
            #[cfg(unix)]
            if let Some(survivor) = survivor
                && actor.adopt(survivor).await
            {
                actor.run(rx, asks_rx).await;
                return;
            }
            #[cfg(not(unix))]
            let _ = survivor;
            // A turn the log leaves open was cut off with the host: say so, which also closes it.
            if actor.log.turn_open() {
                actor.emit(EventKind::Error {
                    kind: ErrorKind::Generic,
                    message: "cove-host stopped during the turn".into(),
                });
                actor.set_status(status, Some(ErrorKind::Generic));
            } else if actor.status != status {
                actor.set_status(status, None);
            }
            if record.info.shells != 0 {
                // Its shells ended with the `claude` that ran them.
                actor.publish_shells();
            }
            actor.run(rx, asks_rx).await;
        });
        SessionHandle { tx }
    }

    async fn call<T>(&self, make: impl FnOnce(Reply<T>) -> Cmd) -> Result<T, SessionError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(make(reply))
            .await
            .map_err(|_| SessionError::Closed)?;
        rx.await.map_err(|_| SessionError::Closed)?
    }

    /// Queues the person's prompt; it is sent when the running turn (if any) ends. A question Claude waits
    /// on stops the turn, as Esc does in the CLI, so the prompt starts right after it.
    pub async fn prompt(
        &self,
        text: String,
        images: Vec<ImageInput>,
        files: Vec<FileInput>,
    ) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Prompt {
            text,
            images,
            files,
            priority: Priority::Later,
            stops_question: true,
            reply,
        })
        .await
    }

    /// Takes a prompt in as `priority` says: queued, into the running turn, or in place of it.
    pub async fn send(
        &self,
        text: String,
        images: Vec<ImageInput>,
        files: Vec<FileInput>,
        priority: Priority,
    ) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Prompt {
            text,
            images,
            files,
            priority,
            stops_question: false,
            reply,
        })
        .await
    }

    /// Stops the running turn and drops queued prompts.
    pub async fn interrupt(&self) -> Result<(), SessionError> {
        self.call(Cmd::Interrupt).await
    }

    /// Stops background task `task_id`; its end comes as a `BackgroundTasks` event.
    pub async fn stop_task(&self, task_id: String) -> Result<(), SessionError> {
        self.call(|reply| Cmd::StopTask(task_id, reply)).await
    }

    pub async fn answer_permission(
        &self,
        request_id: RequestId,
        decision: PermissionDecision,
        by: String,
    ) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Answer {
            request_id,
            answer: Answer::Permission(decision),
            by,
            reply,
        })
        .await
    }

    pub async fn answer_question(
        &self,
        request_id: RequestId,
        answers: BTreeMap<String, String>,
        by: String,
    ) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Answer {
            request_id,
            answer: Answer::Question(answers),
            by,
            reply,
        })
        .await
    }

    pub async fn answer_plan(
        &self,
        request_id: RequestId,
        approve: bool,
        mode_after: Option<PermissionMode>,
        by: String,
    ) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Answer {
            request_id,
            answer: Answer::Plan {
                approve,
                mode_after,
            },
            by,
            reply,
        })
        .await
    }

    pub async fn answer_elicitation(
        &self,
        request_id: RequestId,
        action: ElicitationAction,
        by: String,
    ) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Answer {
            request_id,
            answer: Answer::Elicitation(action),
            by,
            reply,
        })
        .await
    }

    pub async fn set_permission_mode(&self, mode: PermissionMode) -> Result<(), SessionError> {
        self.call(|reply| Cmd::SetPermissionMode(mode, reply)).await
    }

    pub async fn set_model(&self, model: Option<String>) -> Result<(), SessionError> {
        self.call(|reply| Cmd::SetModel(model, reply)).await
    }

    pub async fn set_effort(&self, effort: Option<Effort>) -> Result<(), SessionError> {
        self.call(|reply| Cmd::SetEffort(effort, reply)).await
    }

    /// Replaces the text of a prompt still waiting in the queue.
    pub async fn edit_queued(&self, id: String, text: String) -> Result<(), SessionError> {
        self.call(|reply| Cmd::EditQueued { id, text, reply }).await
    }

    /// Drops a prompt still waiting in the queue.
    pub async fn remove_queued(&self, id: String) -> Result<(), SessionError> {
        self.call(|reply| Cmd::RemoveQueued(id, reply)).await
    }

    /// Sends a prompt waiting in the queue now: into the running turn, where Claude reads it at its next step, or
    /// as the next turn when none runs.
    pub async fn steer_queued(&self, id: String) -> Result<(), SessionError> {
        self.call(|reply| Cmd::SteerQueued(id, reply)).await
    }

    /// Puts the named prompts first, in that order; the rest keep their order after them.
    pub async fn reorder_queue(&self, ids: Vec<String>) -> Result<(), SessionError> {
        self.call(|reply| Cmd::ReorderQueue(ids, reply)).await
    }

    /// Sends the session's live state to clients now.
    pub async fn announce_live(&self) -> Result<(), SessionError> {
        self.call(Cmd::AnnounceLive).await
    }

    /// Logged events from `from`, then live ones, without a gap. The stream ends when the reader
    /// falls too far behind; it re-attaches from its last seq.
    pub async fn subscribe(
        &self,
        from: AttachFrom,
    ) -> Result<mpsc::Receiver<SessionEvent>, SessionError> {
        self.call(|reply| Cmd::Subscribe(from, reply)).await
    }

    /// The `turns` turns before `before_seq`.
    pub async fn load_before(
        &self,
        before_seq: u64,
        turns: u32,
    ) -> Result<Vec<SessionEvent>, SessionError> {
        self.call(|reply| Cmd::LoadBefore {
            before_seq,
            turns,
            reply,
        })
        .await
    }

    /// Runs the session on `seat` (`None`: the least loaded account) from now on; an idle process restarts on it.
    pub async fn set_account(&self, seat: Option<String>) -> Result<(), SessionError> {
        self.call(|reply| Cmd::SetAccount(seat, reply)).await
    }

    /// Hides or shows the session; archiving stops its process.
    pub async fn archive(&self, archived: bool) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Archive(archived, reply)).await
    }

    /// Ends the session's `claude` process; the session stays, and its next prompt starts a fresh one that resumes it.
    pub async fn restart_cli(&self) -> Result<(), SessionError> {
        self.call(Cmd::RestartCli).await
    }

    /// Asks the CLI for a recap of the session (`/recap`), logged as `EventKind::Recap`; answers once it is.
    /// See `Request::Recap` for what `owner` changes.
    pub async fn recap(&self, owner: bool) -> Result<(), SessionError> {
        self.call(|reply| Cmd::Recap(owner, reply)).await
    }

    /// Queues `note` for Claude as a turn of its own that the session's log leaves out: a side chat's first turn,
    /// which tells it what it is. Prompts sent after this call wait for that turn to end.
    pub async fn brief(&self, note: String) -> Result<(), SessionError> {
        self.tx
            .send(Cmd::Brief(note))
            .await
            .map_err(|_| SessionError::Closed)
    }

    /// What fills the context window, counted exactly by the CLI (`get_context_usage`, detail `full`); `None` while
    /// no `claude` runs. The CLI answers outside the session task, so events keep flowing while it counts.
    pub async fn context_detail(&self) -> Result<Option<Value>, SessionError> {
        let Some(c) = self.claude().await? else {
            return Ok(None);
        };
        c.context_usage(true)
            .await
            .map(Some)
            .map_err(|e| SessionError::Claude(e.to_string()))
    }

    /// The running `claude` process; `None` while none runs.
    pub async fn cli_process(&self) -> Result<Option<CliProcess>, SessionError> {
        Ok(self.claude().await?.map(|c| CliProcess { pid: c.pid() }))
    }

    async fn claude(&self) -> Result<Option<Session>, SessionError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Claude(reply))
            .await
            .map_err(|_| SessionError::Closed)?;
        rx.await.map_err(|_| SessionError::Closed)
    }

    /// The status and whether a `claude` process runs for the session.
    pub async fn status(&self) -> Result<(SessionStatus, bool), SessionError> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(Cmd::Status(reply))
            .await
            .map_err(|_| SessionError::Closed)?;
        rx.await.map_err(|_| SessionError::Closed)
    }

    /// Hands the running `claude` over for a restart that keeps it running: `None` when there is none, or when it
    /// cannot be detached and is stopped by the shutdown that follows instead.
    #[cfg(unix)]
    pub async fn detach(&self) -> Option<Survivor> {
        let (reply, rx) = oneshot::channel();
        self.tx.send(Cmd::Detach(reply)).await.ok()?;
        rx.await.ok().flatten()
    }

    /// Stops the process and ends the session task.
    pub async fn shutdown(&self) {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(Cmd::Shutdown(reply)).await.is_ok() {
            let _ = rx.await;
        }
    }
}

struct Actor {
    ctx: Arc<HostCtx>,
    id: SessionId,
    project: ProjectId,
    log: EventLog,
    live: broadcast::Sender<SessionEvent>,
    status: SessionStatus,
    claude: Option<Session>,
    /// The account `claude` runs on; `None` = the host's own login.
    account: Option<Lease>,
    events: Option<AgentStream>,
    asks_tx: mpsc::UnboundedSender<Ask>,
    queue: VecDeque<Queued>,
    /// The turn Claude is in, as the CLI reports it; `None` between turns.
    turn: Option<Turn>,
    /// Who waits for the running `Turn::Recap`.
    recap_reply: Option<Reply<()>>,
    /// The owner stopped the running turn.
    interrupted: bool,
    /// The running turn's account was refused for its rate limit; its closing error says so.
    rate_limited: bool,
    pending: BTreeMap<RequestId, Pending>,
    /// The live background tasks of the last `BackgroundTasks` event, ambient ones left out.
    tasks: Vec<TaskInfo>,
    /// Task id → the `Agent`/`Task` tool call that launched it, from `task_started`.
    task_tools: BTreeMap<String, String>,
    idle_since: Option<Instant>,
    mode: PermissionMode,
    model: Option<String>,
    effort: Option<Effort>,
    /// The seat the owner picked; `None` lets the pool choose. Used when it is usable.
    seat: Option<String>,
    /// The seat `claude` last ran on. A restart goes back to it while it is usable, so the
    /// conversation keeps its prompt cache; `None` until a start or the log names one.
    last_seat: Option<String>,
    /// The running turn's prompt, kept to resend it on another account after a rejection.
    inflight: Option<Queued>,
    /// How many times `inflight` was resent.
    account_retries: u32,
    /// Set when appending to the log failed; handled after the current step.
    disk_failure: Option<String>,
    branch: Option<String>,
    context: Option<ContextUse>,
    /// The live state clients last heard; `None` sends it on the next step.
    announced: Option<SessionLive>,
    /// The block Claude is writing, streamed live piece by piece; its whole block is logged.
    draft: Option<Draft>,
    /// `claude` was detached for a restart that keeps it running: the shutdown that follows leaves it be.
    handed_over: bool,
}

struct Draft {
    block: DraftBlock,
    text: String,
}

enum Next {
    Cmd(Option<Cmd>),
    Ask(Ask),
    Event(Option<AgentEvent>),
    Idle,
}

async fn next_event(events: &mut Option<AgentStream>) -> Option<AgentEvent> {
    match events {
        Some(s) => s.next().await,
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

impl Actor {
    async fn run(mut self, mut cmds: mpsc::Receiver<Cmd>, mut asks: mpsc::UnboundedReceiver<Ask>) {
        loop {
            self.update_idle();
            let idle_at = self.idle_since.map(|t| t + self.ctx.idle);
            let next = tokio::select! {
                c = cmds.recv() => Next::Cmd(c),
                Some(a) = asks.recv() => Next::Ask(a),
                e = next_event(&mut self.events) => Next::Event(e),
                () = sleep_until(idle_at) => Next::Idle,
            };
            match next {
                Next::Cmd(None) => break,
                Next::Cmd(Some(Cmd::Shutdown(reply))) => {
                    self.stop_unless_handed_over().await;
                    let _ = reply.send(());
                    return;
                }
                Next::Cmd(Some(cmd)) => self.on_cmd(cmd).await,
                Next::Ask(ask) => self.on_ask(ask),
                Next::Event(Some(ev)) => self.on_agent_event(ev).await,
                Next::Event(None) => self.on_claude_exit().await,
                Next::Idle => self.stop_claude().await,
            }
            if let Some(reason) = self.disk_failure.take() {
                self.on_disk_failure(reason).await;
            }
            self.sync_live();
        }
        self.stop_unless_handed_over().await;
    }

    /// Ends the session's `claude`, unless it went on to the next host: that one keeps its turn, its status, its
    /// tasks and the questions it waits on.
    async fn stop_unless_handed_over(&mut self) {
        if !self.handed_over {
            self.stop_claude().await;
        }
    }

    fn update_idle(&mut self) {
        let idle = self.claude.is_some()
            && self.turn.is_none()
            && self.pending.is_empty()
            && self.tasks.is_empty()
            && self.queue.is_empty();
        self.idle_since = if idle {
            self.idle_since.or_else(|| Some(Instant::now()))
        } else {
            None
        };
    }

    async fn on_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Prompt {
                text,
                images,
                files,
                priority,
                stops_question,
                reply,
            } => match (self.accept_prompt(text, images, &files), priority) {
                (Err(e), _) => {
                    let _ = reply.send(Err(e));
                }
                (Ok(_), Priority::Later) if stops_question && self.asked() => {
                    let r = self.stop_question().await;
                    let _ = reply.send(r);
                }
                (Ok(_), Priority::Later) => {
                    let _ = reply.send(Ok(()));
                    self.pump().await;
                }
                (Ok(id), priority) => {
                    let r = self.send_now(&id, priority).await;
                    let _ = reply.send(r);
                }
            },
            Cmd::Interrupt(reply) => {
                self.queue.clear();
                let r = match (&self.claude, self.turn.is_some()) {
                    (Some(c), true) => {
                        self.interrupted = true;
                        c.interrupt()
                            .await
                            .map_err(|e| SessionError::Claude(e.to_string()))
                    }
                    _ => Ok(()),
                };
                self.withdraw_pending("interrupt");
                // Stop means the whole session's work, so the subagents the turn launched stop too.
                let agents: Vec<String> = self
                    .tasks
                    .iter()
                    .filter(|t| t.kind.holds_turn())
                    .map(|t| t.id.clone())
                    .collect();
                let mut r = r;
                for id in agents {
                    let stopped = self.stop_task(&id).await;
                    r = r.and(stopped);
                }
                let _ = reply.send(r);
            }
            Cmd::StopTask(task_id, reply) => {
                let r = self.stop_task(&task_id).await;
                let _ = reply.send(r);
            }
            Cmd::Answer {
                request_id,
                answer,
                by,
                reply,
            } => {
                let r = self.answer(request_id, answer, by).await;
                let _ = reply.send(r);
            }
            Cmd::SetPermissionMode(mode, reply) => {
                self.set_mode(mode);
                let r = match &self.claude {
                    Some(c) => c
                        .set_permission_mode(to_sdk_mode(mode))
                        .await
                        .map_err(|e| SessionError::Claude(e.to_string())),
                    None => Ok(()),
                };
                let _ = reply.send(r);
            }
            Cmd::SetModel(model, reply) => {
                let r = match &self.claude {
                    Some(c) => c
                        .set_model(model.as_deref())
                        .await
                        .map_err(|e| SessionError::Claude(e.to_string())),
                    None => Ok(()),
                };
                if r.is_ok() {
                    self.set_model(model);
                }
                let _ = reply.send(r);
            }
            Cmd::SetEffort(effort, reply) => {
                let r = match &self.claude {
                    Some(c) => c
                        .set_effort(effort.map(to_sdk_effort))
                        .await
                        .map_err(|e| SessionError::Claude(e.to_string())),
                    None => Ok(()),
                };
                if r.is_ok() {
                    self.set_effort(effort);
                }
                let _ = reply.send(r);
            }
            Cmd::SetAccount(seat, reply) => {
                let r = self.set_account(seat).await;
                let _ = reply.send(r);
            }
            Cmd::EditQueued { id, text, reply } => {
                let r = match self.queue.iter_mut().find(|q| q.id == id) {
                    Some(q) => {
                        q.text = text;
                        Ok(())
                    }
                    None => Err(SessionError::NoSuchQueued(id)),
                };
                let _ = reply.send(r);
            }
            Cmd::RemoveQueued(id, reply) => {
                let before = self.queue.len();
                self.queue.retain(|q| q.id != id);
                let r = if self.queue.len() < before {
                    Ok(())
                } else {
                    Err(SessionError::NoSuchQueued(id))
                };
                let _ = reply.send(r);
            }
            Cmd::SteerQueued(id, reply) => {
                let r = self.send_now(&id, Priority::Next).await;
                let _ = reply.send(r);
            }
            Cmd::ReorderQueue(ids, reply) => {
                let r = match ids
                    .iter()
                    .find(|id| !self.queue.iter().any(|q| &q.id == *id))
                {
                    Some(id) => Err(SessionError::NoSuchQueued(id.clone())),
                    None => {
                        self.queue = reordered(std::mem::take(&mut self.queue), &ids);
                        Ok(())
                    }
                };
                let _ = reply.send(r);
            }
            Cmd::AnnounceLive(reply) => {
                self.refresh_branch().await;
                self.announced = None;
                let _ = reply.send(Ok(()));
            }
            Cmd::Subscribe(from, reply) => {
                let _ = reply.send(self.subscribe(from));
            }
            Cmd::LoadBefore {
                before_seq,
                turns,
                reply,
            } => {
                // A page over the message limit would be dropped on the wire and leave the client waiting.
                let _ = reply.send(
                    self.log
                        .read_before(before_seq, turns)
                        .map(|events| {
                            crate::eventlog::newest_within(events, crate::eventlog::HISTORY_BUDGET)
                        })
                        .map_err(SessionError::from),
                );
            }
            Cmd::Archive(archived, reply) => {
                let r = self
                    .ctx
                    .store()
                    .update_session(&self.id, |r| r.info.archived = archived)
                    .map(|_| ());
                if archived {
                    self.queue.clear();
                    self.stop_claude().await;
                }
                self.push(ControlPush::SessionsChanged {
                    project: self.project.clone(),
                });
                let _ = reply.send(r.map_err(SessionError::from));
            }
            Cmd::RestartCli(reply) => {
                let mid_turn = self.turn.is_some();
                self.stop_claude().await;
                if mid_turn {
                    self.emit(EventKind::Error {
                        kind: ErrorKind::Generic,
                        message: "Claude Code was restarted during the turn".into(),
                    });
                }
                let _ = reply.send(Ok(()));
                self.pump().await;
            }
            Cmd::Recap(owner, reply) => self.start_recap(owner, reply).await,
            Cmd::Brief(note) => {
                if let Err(e) = self.start_brief(note).await {
                    tracing::warn!(session = %self.id.0, error = %e, "could not brief the side chat");
                }
            }
            Cmd::Claude(reply) => {
                let _ = reply.send(self.claude.clone());
            }
            Cmd::Status(reply) => {
                let _ = reply.send((self.status, self.claude.is_some()));
            }
            #[cfg(unix)]
            Cmd::Detach(reply) => {
                let survivor = self.detach().await;
                let _ = reply.send(survivor);
            }
            Cmd::Shutdown(reply) => {
                let _ = reply.send(());
            }
        }
    }

    /// Validates and stores the prompt's images and files, un-archives the session and queues the prompt.
    fn accept_prompt(
        &mut self,
        text: String,
        images: Vec<ImageInput>,
        files: &[FileInput],
    ) -> Result<String, SessionError> {
        if files.len() > MAX_FILES {
            return Err(SessionError::InvalidFile(format!(
                "{} files; at most {MAX_FILES} per prompt",
                files.len()
            )));
        }
        if images.len() > MAX_IMAGES_PER_PROMPT {
            return Err(SessionError::InvalidImage(format!(
                "{} images; at most {MAX_IMAGES_PER_PROMPT} per prompt",
                images.len()
            )));
        }
        let mut ids = Vec::with_capacity(images.len());
        let mut attached = Vec::with_capacity(images.len() + files.len());
        for image in &images {
            let (id, path) = self.ctx.images.put(&self.id, image).map_err(|e| match e {
                StoreError::InvalidImage(m) => SessionError::InvalidImage(m),
                e => SessionError::Store(e),
            })?;
            ids.push(id);
            let size = std::fs::metadata(&path).map_or(0, |m| m.len());
            attached.push((path, size));
        }
        let mut refs = Vec::with_capacity(files.len());
        for file in files {
            let (r, path) = self.ctx.files.put(&self.id.0, file).map_err(|e| match e {
                StoreError::InvalidFile(m) => SessionError::InvalidFile(m),
                e => SessionError::Store(e),
            })?;
            attached.push((path, r.size));
            refs.push(r);
        }
        let unarchived = {
            let mut store = self.ctx.store();
            match store.session(&self.id) {
                Some(r) if r.info.archived => {
                    store.update_session(&self.id, |r| r.info.archived = false)?;
                    true
                }
                _ => false,
            }
        };
        if unarchived {
            self.push(ControlPush::SessionsChanged {
                project: self.project.clone(),
            });
        }
        let id = ulid::Ulid::new().to_string();
        self.queue.push_back(Queued {
            id: id.clone(),
            text,
            ids,
            images,
            files: refs,
            attached,
            replay: false,
        });
        Ok(id)
    }

    /// Starts the next queued prompt when no turn runs.
    async fn pump(&mut self) {
        while self.turn.is_none() && self.disk_failure.is_none() {
            let Some(q) = self.queue.pop_front() else {
                return;
            };
            self.start_turn(q).await;
        }
    }

    async fn start_turn(&mut self, q: Queued) {
        let first = !q.replay && self.log.turns() == 0;
        if !q.replay {
            if !self.emit(EventKind::UserPrompt {
                text: q.text.clone(),
                images: q.ids.clone(),
                files: q.files.clone(),
                from: None,
            }) {
                return;
            }
            if first {
                self.auto_title(&q.text);
            }
            self.account_retries = 0;
        }
        self.inflight = Some(q.clone());
        if self.claude.is_none() && !self.spawn_claude().await {
            self.queue.clear();
            return;
        }
        let title_from = first.then(|| q.text.clone());
        let message = user_message(q);
        self.turn = Some(Turn::Prompted(vec![message.uuid.clone()]));
        self.interrupted = false;
        self.rate_limited = false;
        self.set_status(SessionStatus::Running, None);
        let sent = match &self.claude {
            Some(c) => c.send_prompt(&message).await.map_err(|e| e.to_string()),
            None => Err("Claude Code is not running".to_owned()),
        };
        match sent {
            Ok(()) => {
                if let Some(prompt) = title_from {
                    self.generate_title(&prompt);
                }
            }
            Err(e) => {
                self.turn = None;
                self.emit(EventKind::Error {
                    kind: ErrorKind::Generic,
                    message: format!("could not send the prompt: {e}"),
                });
                self.stop_claude().await;
                self.set_status(SessionStatus::Idle, Some(ErrorKind::Generic));
            }
        }
    }

    /// Asks Claude Code to name the session from its first prompt, the way its own sessions are named, while
    /// the turn runs. The name replaces the first-line title unless the user set one meanwhile; on failure that
    /// title stays.
    fn generate_title(&self, prompt: &str) {
        let Some(claude) = self.claude.clone() else {
            return;
        };
        let (ctx, id, project) = (Arc::clone(&self.ctx), self.id.clone(), self.project.clone());
        let request = serde_json::json!({
            "subtype": "generate_session_title",
            "description": prompt,
            "persist": false,
        });
        tokio::spawn(async move {
            let title = match claude.control(&request).await {
                Ok(reply) => reply
                    .get("title")
                    .and_then(serde_json::Value::as_str)
                    .map(str::trim)
                    .unwrap_or_default()
                    .to_owned(),
                Err(e) => {
                    tracing::warn!(session = %id.0, error = %e, "Claude Code could not name the session");
                    return;
                }
            };
            if title.is_empty() {
                return;
            }
            let changed = ctx.store().set_auto_title(&id, &title).unwrap_or(false);
            if changed {
                let _ = ctx.pushes.send(ControlPush::SessionsChanged { project });
            }
        });
    }

    /// Sends `/recap` to the CLI as a turn of the host's own: neither the prompt nor the reply joins the
    /// conversation, and the status stays as it is. `reply` is answered once the recap is logged; see
    /// `Request::Recap` for when there is none and what `owner` changes.
    async fn start_recap(&mut self, owner: bool, reply: Reply<()>) {
        let busy = self.turn.is_some() || !self.queue.is_empty() || !self.pending.is_empty();
        if busy {
            let _ = reply.send(if owner {
                Err(SessionError::Busy)
            } else {
                Ok(())
            });
            return;
        }
        let last_turn = match self.log.read_tail(1) {
            Ok(events) => events,
            Err(e) => {
                let _ = reply.send(Err(e.into()));
                return;
            }
        };
        let ran = last_turn
            .iter()
            .any(|ev| matches!(ev.kind, EventKind::Done { .. } | EventKind::Error { .. }));
        let recapped = last_turn
            .iter()
            .any(|ev| matches!(ev.kind, EventKind::Recap { .. }));
        if !ran || (recapped && !owner) || (self.claude.is_none() && !owner) {
            let _ = reply.send(Ok(()));
            return;
        }
        if self.claude.is_none() && !self.spawn_claude().await {
            let _ = reply.send(Err(SessionError::Claude(
                "could not start Claude Code; the conversation says why".to_owned(),
            )));
            return;
        }
        let message = UserMessage::text("/recap");
        let uuid = message.uuid.clone();
        let sent = match &self.claude {
            Some(c) => c.send_prompt(&message).await.map_err(|e| e.to_string()),
            None => Err("Claude Code is not running".to_owned()),
        };
        if let Err(e) = sent {
            let _ = reply.send(Err(SessionError::Claude(e)));
            return;
        }
        self.turn = Some(Turn::Recap {
            uuid,
            text: String::new(),
        });
        self.recap_reply = Some(reply);
    }

    /// Starts the hidden turn [`SessionHandle::brief`] asks for.
    async fn start_brief(&mut self, note: String) -> Result<(), SessionError> {
        if self.turn.is_some() {
            return Err(SessionError::Busy);
        }
        if self.claude.is_none() && !self.spawn_claude().await {
            return Err(SessionError::Claude(
                "could not start Claude Code; the conversation says why".to_owned(),
            ));
        }
        let message = UserMessage::text(note);
        let uuid = message.uuid.clone();
        match &self.claude {
            Some(c) => c
                .send_prompt(&message)
                .await
                .map_err(|e| SessionError::Claude(e.to_string()))?,
            None => return Err(SessionError::Claude("Claude Code is not running".to_owned())),
        }
        self.turn = Some(Turn::Brief { uuid });
        Ok(())
    }

    /// An event of the brief's turn: none is logged, and its end lets queued prompts start.
    async fn on_brief_event(&mut self, ev: AgentEvent) {
        let Some(Turn::Brief { uuid }) = &self.turn else {
            return;
        };
        match &ev {
            // The side chat has its own conversation from this turn on: later starts resume it.
            AgentEvent::System { subtype, data } if subtype == "init" => self.remember_claude_id(
                data.get("session_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
            AgentEvent::Done(r) if answers(r, uuid) => {
                self.remember_claude_id(r.session_id.clone());
                self.turn = None;
                self.pump().await;
            }
            AgentEvent::Error(e) => {
                tracing::warn!(session = %self.id.0, error = ?e, "the side chat's brief failed");
                self.turn = None;
                self.pump().await;
            }
            _ => {}
        }
    }

    /// Answers whoever waits for the recap that just ended.
    fn end_recap(&mut self, result: Result<(), SessionError>) {
        if let Some(reply) = self.recap_reply.take() {
            let _ = reply.send(result);
        }
    }

    /// An event of the recap turn: its text is kept, and its end logs the recap and lets queued prompts start.
    async fn on_recap_event(&mut self, ev: AgentEvent) {
        let Some(Turn::Recap { uuid, text }) = &mut self.turn else {
            return;
        };
        match &ev {
            AgentEvent::Text(piece) => text.push_str(piece),
            AgentEvent::Done(r) if answers(r, uuid) => {
                let recap = text.trim().to_owned();
                self.turn = None;
                if !recap.is_empty() {
                    self.emit(EventKind::Recap { text: recap });
                }
                self.end_recap(Ok(()));
                self.pump().await;
            }
            AgentEvent::Error(e) => {
                tracing::warn!(session = %self.id.0, error = ?e, "the recap failed");
                self.turn = None;
                self.end_recap(Err(SessionError::Claude(
                    "the recap failed; the host log says why".to_owned(),
                )));
                self.pump().await;
            }
            _ => {}
        }
    }

    /// Sends queued prompt `id` now. Into a running turn it goes straight to Claude with `priority`: `Next`
    /// reads it at the turn's next step, `Now` aborts the turn and starts on it (`Later` leaves it to the CLI's
    /// own queue). With none running it goes first in the queue and starts.
    async fn send_now(&mut self, id: &str, priority: Priority) -> Result<(), SessionError> {
        let Some(q) = self
            .queue
            .iter()
            .position(|q| q.id == id)
            .and_then(|at| self.queue.remove(at))
        else {
            return Err(SessionError::NoSuchQueued(id.to_owned()));
        };
        let conversing = self
            .turn
            .as_ref()
            .is_some_and(|t| !matches!(t, Turn::Recap { .. } | Turn::Brief { .. }));
        let Some(claude) = self.claude.as_ref().filter(|_| conversing) else {
            self.queue.push_front(q);
            self.pump().await;
            return Ok(());
        };
        let (text, images, files) = (q.text.clone(), q.ids.clone(), q.files.clone());
        let message = user_message(q).with_priority(to_sdk_priority(priority));
        claude
            .send_prompt(&message)
            .await
            .map_err(|e| SessionError::Claude(e.to_string()))?;
        // Claude answers it in this turn, or in one of its own right after: the turn runs until it does.
        match &mut self.turn {
            Some(Turn::Prompted(uuids)) => uuids.push(message.uuid),
            _ => self.turn = Some(Turn::Prompted(vec![message.uuid])),
        }
        self.emit(EventKind::UserPrompt {
            text,
            images,
            files,
            from: None,
        });
        Ok(())
    }

    /// Starts `claude` for this session. On failure the error is logged and the session is `Stopped`.
    async fn spawn_claude(&mut self) -> bool {
        let (project, resume, fork) = {
            let store = self.ctx.store();
            let record = store.session(&self.id);
            let (resume, fork) = match record {
                Some(r) => match r.claude_session_id {
                    Some(id) => (Some(id), None),
                    // A child that never ran: it starts as a fork of its parent's conversation.
                    None => (r.fork.as_ref().map(|f| f.claude_session.clone()), r.fork),
                },
                None => (None, None),
            };
            (store.project(&self.project), resume, fork)
        };
        let Some(project) = project.filter(|p| !p.missing) else {
            let path = self
                .ctx
                .store()
                .project(&self.project)
                .map(|p| p.path)
                .unwrap_or_default();
            return self.fail_start(
                ErrorKind::ProjectMissing,
                format!(
                    "the project folder {path} no longer exists on {}",
                    self.ctx.host_name
                ),
            );
        };
        if let Some(claude_id) = &resume
            && let Some(pid) = foreign_holder(Arc::clone(&self.ctx.procscan), claude_id).await
        {
            return self.fail_start(
                ErrorKind::OpenElsewhere,
                format!(
                    "this session is open in another Claude Code process (pid {pid}) on {}; close it, or continue there with `claude --resume {claude_id}` in {}",
                    self.ctx.host_name, project.path
                ),
            );
        }
        if self.last_seat.is_none() {
            self.last_seat = last_seat(&self.log);
        }
        let prefer = self.seat.as_deref().or(self.last_seat.as_deref());
        let account = match self.ctx.accounts.checkout(prefer) {
            Ok(Checkout::HostLogin) => None,
            Ok(Checkout::Account(lease)) => Some(lease),
            Ok(Checkout::Exhausted { retry_at }) => {
                let until = retry_at
                    .map(|t| format!(" until {}", rfc3339(t)))
                    .unwrap_or_default();
                return self.fail_start(
                    ErrorKind::RateLimited,
                    format!(
                        "every Claude account on {} is rate limited or rejected{until}",
                        self.ctx.host_name
                    ),
                );
            }
            Err(e) => {
                return self.fail_start(
                    ErrorKind::Generic,
                    format!("cannot read the Claude accounts: {e}"),
                );
            }
        };
        let mut env = match &account {
            Some(lease) => lease.env(&self.ctx.env),
            None => self.ctx.env.clone(),
        };
        env.push((DAEMON_PID_VAR.to_owned(), std::process::id().to_string()));
        let (can_use_tool, on_elicitation) = self.handlers();
        let (extra_args, allowed_tools) = match &self.ctx.mcp_base {
            Some(base) => {
                let config = serde_json::json!({ "mcpServers": { crate::mcp::SERVER: {
                    "type": "http",
                    "url": format!("{base}/mcp/{}", self.id),
                }}});
                (
                    vec!["--mcp-config".to_owned(), config.to_string()],
                    vec![format!("mcp__{}", crate::mcp::SERVER)],
                )
            }
            None => (vec![], vec![]),
        };
        let opts = SessionOptions {
            extra_args,
            allowed_tools,
            cwd: Some(project.path.into()),
            resume,
            fork_session: fork.is_some(),
            resume_session_at: fork.and_then(|f| f.uuid),
            permission_mode: Some(to_sdk_mode(self.mode)),
            model: self.model.clone(),
            effort: self.effort.map(to_sdk_effort),
            // Newer models omit thinking text unless asked; cove shows it, so ask for the summary.
            thinking_display: Some(ThinkingDisplay::Summarized),
            // Text and thinking arrive piece by piece, so clients show them as Claude writes.
            include_partial: true,
            can_use_tool: Some(can_use_tool),
            on_elicitation: Some(on_elicitation),
            setting_sources: Some(vec!["user".into(), "project".into(), "local".into()]),
            clear_env: !self.ctx.env.is_empty(),
            env,
            ..SessionOptions::default()
        };
        match self.ctx.launcher.launch(opts).await {
            Ok(session) => {
                if let Some(lease) = &account {
                    tracing::info!(session = %self.id.0, account = %lease.id, "claude started on account");
                    self.last_seat = Some(lease.id.clone());
                }
                self.account = account;
                if let Some(init) = session.initialize_response() {
                    self.ctx.keep_claude_models(init);
                }
                self.events = Some(Agent::new(session.clone()).watch());
                self.claude = Some(session);
                self.clear_tasks();
                true
            }
            Err(e) => self.fail_start(
                ErrorKind::Generic,
                format!("could not start Claude Code: {e}"),
            ),
        }
    }

    /// What answers the CLI's questions: they go to this session's person as `Ask`s.
    fn handlers(&self) -> (CanUseTool, OnElicitation) {
        let asks = self.asks_tx.clone();
        let can_use_tool = CanUseTool::new(move |req| {
            let asks = asks.clone();
            async move {
                let (reply, rx) = oneshot::channel();
                if asks.send(Ask::Tool(req, reply)).is_err() {
                    return ToolDecision::deny("the cove session ended");
                }
                rx.await
                    .unwrap_or_else(|_| ToolDecision::deny("the request was withdrawn"))
            }
        });
        let asks = self.asks_tx.clone();
        let on_elicitation = OnElicitation::new(move |req| {
            let asks = asks.clone();
            async move {
                let (reply, rx) = oneshot::channel();
                if asks.send(Ask::Elicit(req, reply)).is_err() {
                    return ElicitationResponse::cancel();
                }
                rx.await.unwrap_or_else(|_| ElicitationResponse::cancel())
            }
        });
        (can_use_tool, on_elicitation)
    }

    /// Stops driving `claude` without ending it, for a restart that keeps it running. `None` leaves it to the
    /// shutdown: no `claude` runs, a recap waits for an answer in this process, or the SDK refused.
    #[cfg(unix)]
    async fn detach(&mut self) -> Option<Survivor> {
        if matches!(self.turn, Some(Turn::Recap { .. })) {
            return None;
        }
        let (detached, fds) = match self.claude.as_ref()?.detach().await {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(session = %self.id.0, error = %e, "claude cannot keep running across the restart");
                return None;
            }
        };
        self.claude = None;
        self.events = None;
        self.handed_over = true;
        let saved = Saved {
            detached,
            turn: self.turn.clone(),
            seat: self.account.take().map(|lease| lease.id.clone()),
            status: self.status,
            tasks: self.tasks.clone(),
            task_tools: self.task_tools.clone(),
            interrupted: self.interrupted,
            rate_limited: self.rate_limited,
        };
        Some(Survivor { saved, fds })
    }

    /// Drives the `claude` the host before the restart detached: its turn goes on. `false` when it cannot be
    /// taken over (it ended meanwhile, say); the session then starts as after any restart.
    #[cfg(unix)]
    async fn adopt(&mut self, survivor: Survivor) -> bool {
        let Survivor { saved, fds } = survivor;
        let (can_use_tool, on_elicitation) = self.handlers();
        let opts = SessionOptions {
            include_partial: true,
            can_use_tool: Some(can_use_tool),
            on_elicitation: Some(on_elicitation),
            ..SessionOptions::default()
        };
        let session = match Session::adopt(saved.detached, fds, opts).await {
            Ok(session) => session,
            Err(e) => {
                tracing::warn!(session = %self.id.0, error = %e, "cannot take over the claude that kept running");
                return false;
            }
        };
        // Its environment names the seat, so only that seat's lease fits.
        self.account =
            saved
                .seat
                .as_deref()
                .and_then(|seat| match self.ctx.accounts.checkout(Some(seat)) {
                    Ok(Checkout::Account(lease)) if lease.id == seat => Some(lease),
                    _ => None,
                });
        self.last_seat = saved.seat;
        self.events = Some(Agent::new(session.clone()).watch());
        self.claude = Some(session);
        self.turn = saved.turn;
        self.tasks = saved.tasks;
        self.task_tools = saved.task_tools;
        self.interrupted = saved.interrupted;
        self.rate_limited = saved.rate_limited;
        if self.status != saved.status {
            self.set_status(saved.status, None);
        }
        self.refresh_context().await;
        self.refresh_branch().await;
        tracing::info!(session = %self.id.0, "claude kept running across the restart");
        true
    }

    fn fail_start(&mut self, kind: ErrorKind, message: String) -> bool {
        self.emit(EventKind::Error { kind, message });
        self.set_status(SessionStatus::Stopped, Some(kind));
        false
    }

    fn auto_title(&mut self, text: &str) {
        let changed = {
            let mut store = self.ctx.store();
            let auto = store
                .session(&self.id)
                .is_some_and(|r| r.info.title_source == TitleSource::Auto);
            auto && store
                .set_auto_title(&self.id, &auto_title(text))
                .unwrap_or(false)
        };
        if changed {
            self.push(ControlPush::SessionsChanged {
                project: self.project.clone(),
            });
        }
    }

    fn on_ask(&mut self, ask: Ask) {
        let request_id = RequestId(ulid::Ulid::new().to_string());
        let event = match ask {
            Ask::Tool(req, reply) => {
                let ask = match req.tool_name.as_str() {
                    "AskUserQuestion" => ToolAsk::Question,
                    "ExitPlanMode" => ToolAsk::Plan,
                    _ => ToolAsk::Permission,
                };
                let event = match ask {
                    ToolAsk::Question => EventKind::QuestionRequested {
                        request_id: request_id.clone(),
                        questions: req.input.get("questions").cloned().unwrap_or_default(),
                    },
                    ToolAsk::Plan => EventKind::PlanRequested {
                        request_id: request_id.clone(),
                        plan: req
                            .input
                            .get("plan")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    },
                    ToolAsk::Permission => EventKind::PermissionRequested {
                        request_id: request_id.clone(),
                        tool_use_id: req.tool_use_id.clone(),
                        tool_name: req.tool_name.clone(),
                        input: req.input.clone(),
                        decision_reason: req.decision_reason.clone(),
                        suggestions: req.permission_suggestions.clone().map(Value::Array),
                    },
                };
                self.pending.insert(
                    request_id,
                    Pending::Tool {
                        ask,
                        input: req.input,
                        suggestions: req.permission_suggestions,
                        reply,
                    },
                );
                event
            }
            Ask::Elicit(req, reply) => {
                self.pending
                    .insert(request_id.clone(), Pending::Elicit(reply));
                EventKind::ElicitationRequested {
                    request_id,
                    server: req.mcp_server_name,
                    message: req.message,
                    url: req.url,
                    schema: req.requested_schema,
                }
            }
        };
        self.emit(event);
        self.refresh_status();
    }

    async fn answer(
        &mut self,
        request_id: RequestId,
        answer: Answer,
        by: String,
    ) -> Result<(), SessionError> {
        let pending = self
            .pending
            .remove(&request_id)
            .ok_or_else(|| SessionError::NoSuchRequest(request_id.clone()))?;
        let mut mode_after = None;
        match (pending, answer) {
            (
                Pending::Tool {
                    ask: ToolAsk::Permission,
                    suggestions,
                    reply,
                    ..
                },
                Answer::Permission(decision),
            ) => {
                let _ = reply.send(match decision {
                    PermissionDecision::Allow => ToolDecision::allow(),
                    PermissionDecision::AllowAlways => {
                        ToolDecision::allow_and_remember(suggestions.unwrap_or_default())
                    }
                    PermissionDecision::Deny { message } => ToolDecision::deny(message),
                });
            }
            (
                Pending::Tool {
                    ask: ToolAsk::Question,
                    mut input,
                    reply,
                    ..
                },
                Answer::Question(answers),
            ) => {
                if let Some(obj) = input.as_object_mut() {
                    obj.insert("answers".into(), serde_json::json!(answers));
                }
                let _ = reply.send(ToolDecision::allow_with_input(input));
            }
            (
                Pending::Tool {
                    ask: ToolAsk::Plan,
                    reply,
                    ..
                },
                Answer::Plan {
                    approve,
                    mode_after: after,
                },
            ) => {
                if approve {
                    let _ = reply.send(ToolDecision::allow());
                    mode_after = after;
                } else {
                    let _ = reply.send(ToolDecision::deny(
                        "The user wants to keep planning. Do not exit plan mode yet.",
                    ));
                }
            }
            (Pending::Elicit(reply), Answer::Elicitation(action)) => {
                let _ = reply.send(match action {
                    ElicitationAction::Accept { content } => ElicitationResponse::accept(
                        content.as_object().cloned().unwrap_or_default(),
                    ),
                    ElicitationAction::Decline => ElicitationResponse::decline(),
                    ElicitationAction::Cancel => ElicitationResponse::cancel(),
                });
            }
            (pending, _) => {
                let kind = match &pending {
                    Pending::Tool { ask, .. } => ask.name(),
                    Pending::Elicit(_) => "elicitation",
                };
                self.pending.insert(request_id.clone(), pending);
                return Err(SessionError::WrongKind(request_id, kind));
            }
        }
        self.emit(EventKind::RequestResolved { request_id, by });
        self.refresh_status();
        if let Some(mode) = mode_after {
            self.set_mode(mode);
            if let Some(c) = &self.claude {
                c.set_permission_mode(to_sdk_mode(mode))
                    .await
                    .map_err(|e| SessionError::Claude(e.to_string()))?;
            }
        }
        Ok(())
    }

    /// Drops every open request; the CLI sees them denied or cancelled.
    /// Whether Claude waits on a question in the running turn.
    fn asked(&self) -> bool {
        self.turn.is_some()
            && self.pending.values().any(|p| {
                matches!(
                    p,
                    Pending::Tool {
                        ask: ToolAsk::Question,
                        ..
                    }
                )
            })
    }

    /// Stops the running turn as Esc does in the CLI, closing its open requests; the queue stays, so the
    /// next prompt starts when the stopped turn ends.
    async fn stop_question(&mut self) -> Result<(), SessionError> {
        let Some(c) = self.claude.clone() else {
            return Ok(());
        };
        self.interrupted = true;
        let r = c
            .interrupt()
            .await
            .map_err(|e| SessionError::Claude(e.to_string()));
        self.withdraw_pending("message");
        r
    }

    fn withdraw_pending(&mut self, by: &str) {
        for request_id in std::mem::take(&mut self.pending).into_keys() {
            self.emit(EventKind::RequestResolved {
                request_id,
                by: by.to_owned(),
            });
        }
        self.refresh_status();
    }

    async fn on_agent_event(&mut self, ev: AgentEvent) {
        if matches!(self.turn, Some(Turn::Recap { .. })) {
            return self.on_recap_event(ev).await;
        }
        if matches!(self.turn, Some(Turn::Brief { .. })) {
            return self.on_brief_event(ev).await;
        }
        if matches!(&ev, AgentEvent::System { subtype, .. } if subtype == "init")
            && self.turn.is_none()
        {
            // Every turn opens with `init`; one this session did not prompt is the CLI's own.
            self.turn = Some(Turn::Own);
            self.set_status(SessionStatus::Running, None);
        }
        if self.turn.as_ref().is_some_and(|t| t.ignores(&ev)) {
            tracing::warn!(session = %self.id.0, "dropped a result that answers none of this session's prompts");
            return;
        }
        match &ev {
            AgentEvent::System { subtype, data } if subtype == "task_started" => {
                if let (Some(task), Some(tool)) =
                    (data["task_id"].as_str(), data["tool_use_id"].as_str())
                {
                    self.task_started(task, tool);
                }
            }
            AgentEvent::System { subtype, data } if subtype == "init" => {
                if let Some(model) = data.get("model").and_then(Value::as_str) {
                    self.model = Some(model.to_owned());
                }
                // Known from the start, so a first turn cut off before its end (a crash, a host restart) still
                // resumes its conversation.
                self.remember_claude_id(
                    data.get("session_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                );
            }
            AgentEvent::Done(r) => self.remember_claude_id(r.session_id.clone()),
            AgentEvent::Error(e) => {
                self.remember_claude_id(e.result.as_ref().and_then(|r| r.session_id.clone()))
            }
            _ => {}
        }
        match &ev {
            AgentEvent::TextDelta(piece) => return self.stream_draft(DraftBlock::Text, piece),
            AgentEvent::ThinkingDelta(piece) => {
                return self.stream_draft(DraftBlock::Thinking, piece);
            }
            _ => {}
        }
        let mut mapped = match self
            .interrupted
            .then(|| map_stopped_turn_end(&ev))
            .flatten()
        {
            Some(done) => Some(done),
            None => match &ev {
                AgentEvent::Message { uuid } => {
                    self.claude_id()
                        .map(|claude_session| EventKind::ClaudeMessage {
                            uuid: uuid.clone(),
                            claude_session,
                        })
                }
                _ => map_event(&ev, &self.ctx.host_name),
            },
        };
        if matches!(mapped, Some(EventKind::RateLimited { .. })) {
            self.rate_limited = true;
        }
        // The CLI closes a refused turn with a plain error ("You've hit your weekly limit"); the
        // structured `rate_limit_event` before it is what names the cause.
        if self.rate_limited
            && let Some(EventKind::Error { kind, .. }) = &mut mapped
            && *kind == ErrorKind::Generic
        {
            *kind = ErrorKind::RateLimited;
        }
        let mut rejected = false;
        if let Some(lease) = &self.account {
            match (&ev, &mut mapped) {
                (AgentEvent::Other { data, .. }, Some(EventKind::RateLimited { .. })) => {
                    lease.rate_limited(crate::accounts::reset_at(&data["rate_limit_info"]));
                }
                (
                    _,
                    Some(EventKind::Error {
                        kind: ErrorKind::AuthExpired,
                        message,
                    }),
                ) => {
                    lease.rejected();
                    rejected = true;
                    *message = if self.account_retries < ACCOUNT_RETRIES {
                        format!(
                            "Claude rejected account `{}` on {}; resending the prompt on another account. Reconnect it in Settings → Hosts → Manage.",
                            lease.id, self.ctx.host_name
                        )
                    } else {
                        format!(
                            "Claude rejected account `{}` on {}. Reconnect it in Settings → Hosts → Manage.",
                            lease.id, self.ctx.host_name
                        )
                    };
                }
                _ => {}
            }
        }
        let reason = match &mapped {
            Some(EventKind::Error { kind, .. }) => Some(*kind),
            _ => None,
        };
        let tasks_changed = matches!(mapped, Some(EventKind::BackgroundTasks { .. }));
        let shells = self.running_shells();
        if let Some(EventKind::BackgroundTasks { tasks }) = &mut mapped {
            for t in tasks.iter_mut() {
                t.tool_use_id = self.task_tools.get(&t.id).cloned();
            }
            self.tasks.clone_from(tasks);
        }
        if let Some(kind) = mapped {
            self.emit(kind);
        }
        if tasks_changed {
            self.settle_status();
            if self.running_shells() != shells {
                self.publish_shells();
            }
        }
        if self.turn.as_mut().is_some_and(|t| t.ended_by(&ev)) {
            self.turn = None;
            self.withdraw_pending("turn ended");
            let inflight = self.inflight.take();
            if rejected
                && self.account_retries < ACCOUNT_RETRIES
                && let Some(q) = inflight
            {
                self.account_retries += 1;
                self.queue.push_front(Queued { replay: true, ..q });
            }
            // `Idle` only when nothing follows: a queued prompt or a resend starts below, and the
            // session stays `Running` through it. Subagents the turn launched keep it `Running` too.
            let next = !self.queue.is_empty() && self.disk_failure.is_none();
            if !next && !self.subagents_running() {
                self.set_status(SessionStatus::Idle, reason);
            }
            self.refresh_context().await;
            self.refresh_branch().await;
            if self.account.as_ref().is_some_and(Lease::unusable) {
                // The next prompt resumes this conversation on another account.
                self.stop_claude().await;
            }
            self.pump().await;
        }
    }

    /// The Claude session id this session's conversation has now.
    fn claude_id(&self) -> Option<String> {
        self.ctx
            .store()
            .session(&self.id)
            .and_then(|r| r.claude_session_id)
    }

    fn remember_claude_id(&mut self, id: Option<String>) {
        let Some(id) = id.filter(|s| !s.is_empty()) else {
            return;
        };
        let mut store = self.ctx.store();
        if store
            .session(&self.id)
            .is_some_and(|r| r.claude_session_id.as_deref() != Some(id.as_str()))
        {
            // A child has its own conversation now: later starts resume it, not the parent's.
            let _ = store.update_session(&self.id, |r| {
                r.claude_session_id = Some(id);
                r.fork = None;
            });
        }
    }

    async fn on_claude_exit(&mut self) {
        // `stop_claude` ends the turn, so whether one was running is read first. A recap or brief is not the owner's
        // turn.
        let mid_turn = self
            .turn
            .as_ref()
            .is_some_and(|t| !matches!(t, Turn::Recap { .. } | Turn::Brief { .. }));
        self.stop_claude().await;
        if mid_turn {
            self.emit(EventKind::Error {
                kind: ErrorKind::Generic,
                message: "Claude Code exited during the turn".into(),
            });
            self.set_status(SessionStatus::Idle, Some(ErrorKind::Generic));
        }
        self.pump().await;
    }

    async fn stop_claude(&mut self) {
        self.events = None;
        if let Some(c) = self.claude.take() {
            c.close().await;
        }
        self.account = None;
        self.clear_tasks();
        self.end_recap(Err(SessionError::Claude(
            "Claude Code stopped before the recap was ready".to_owned(),
        )));
        if self.turn.take().is_some() || self.status == SessionStatus::Running {
            self.set_status(SessionStatus::Idle, None);
        }
        if !self.pending.is_empty() {
            self.withdraw_pending("stopped");
        }
    }

    async fn on_disk_failure(&mut self, reason: String) {
        self.queue.clear();
        self.stop_claude().await;
        self.status = SessionStatus::Stopped;
        let _ = self
            .ctx
            .store()
            .update_session(&self.id, |r| r.info.status = SessionStatus::Stopped);
        self.push_status(Some(ErrorKind::Disk));
        // Not logged (the log cannot be written): sent to readers only, with the next seq.
        let _ = self.live.send(SessionEvent {
            session: self.id.clone(),
            seq: self.log.last_seq() + 1,
            at: crate::store::now_rfc3339(),
            truncated: false,
            kind: EventKind::Error {
                kind: ErrorKind::Disk,
                message: format!(
                    "cannot write the session log on {}: {reason}",
                    self.ctx.host_name
                ),
            },
        });
    }

    fn subscribe(
        &mut self,
        from: AttachFrom,
    ) -> Result<mpsc::Receiver<SessionEvent>, SessionError> {
        let backlog = match from {
            AttachFrom::Seq { seq } => self.log.read_from(seq)?,
            AttachFrom::Tail { turns } => self.log.read_tail(turns)?,
        };
        let mut last = match (backlog.last(), from) {
            (Some(e), _) => e.seq,
            (None, AttachFrom::Seq { seq }) => seq.saturating_sub(1).min(self.log.last_seq()),
            (None, AttachFrom::Tail { .. }) => self.log.last_seq(),
        };
        let mut live = self.live.subscribe();
        let draft = self.draft.as_ref().map(|d| {
            self.live_event(EventKind::Draft {
                block: d.block,
                offset: 0,
                text: d.text.clone(),
            })
        });
        let (tx, rx) = mpsc::channel(256);
        tokio::spawn(async move {
            for ev in backlog.into_iter().chain(draft) {
                if tx.send(ev).await.is_err() {
                    return;
                }
            }
            // Lagged or closed: end the stream; the reader re-attaches from its last seq.
            while let Ok(ev) = live.recv().await {
                if matches!(ev.kind, EventKind::Draft { .. }) {
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                } else if ev.seq > last {
                    last = ev.seq;
                    if tx.send(ev).await.is_err() {
                        return;
                    }
                }
            }
        });
        Ok(rx)
    }

    /// Adds `piece` to the block Claude is writing and streams it to the clients, unlogged. A piece of
    /// another kind of block starts a new draft.
    fn stream_draft(&mut self, block: DraftBlock, piece: &str) {
        if piece.is_empty() {
            return;
        }
        if self.draft.as_ref().is_some_and(|d| d.block != block) {
            self.draft = None;
        }
        let draft = self.draft.get_or_insert_with(|| Draft {
            block,
            text: String::new(),
        });
        let offset = draft.text.len() as u64;
        draft.text.push_str(piece);
        let ev = self.live_event(EventKind::Draft {
            block,
            offset,
            text: piece.to_owned(),
        });
        let _ = self.live.send(ev);
    }

    /// An unlogged event that follows the last logged one.
    fn live_event(&self, kind: EventKind) -> SessionEvent {
        let mut ev = SessionEvent {
            session: self.id.clone(),
            seq: self.log.last_seq(),
            at: crate::store::now_rfc3339(),
            truncated: false,
            kind,
        };
        cove_proto::cap_fields(&mut ev, cove_proto::MAX_FIELD);
        ev
    }

    /// Logs and broadcasts an event. False when the log could not be written.
    fn emit(&mut self, kind: EventKind) -> bool {
        if kind.ends_draft() {
            self.draft = None;
        }
        if self.disk_failure.is_some() {
            return false;
        }
        match self.log.append(kind) {
            Ok(ev) => {
                let _ = self.live.send(ev);
                true
            }
            Err(e) => {
                tracing::error!(session = %self.id, error = %e, "event log append failed");
                self.disk_failure = Some(match e {
                    StoreError::Disk(io) => io.to_string(),
                    e => e.to_string(),
                });
                false
            }
        }
    }

    /// A subagent or workflow task is running: Claude still works for the user after the turn.
    fn subagents_running(&self) -> bool {
        self.tasks.iter().any(|t| t.kind.holds_turn())
    }

    /// Between turns, the status follows the subagents: `Running` while one runs, else `Idle`.
    fn settle_status(&mut self) {
        if self.turn.is_some() || !self.pending.is_empty() || self.claude.is_none() {
            return;
        }
        let status = if self.subagents_running() {
            SessionStatus::Running
        } else {
            SessionStatus::Idle
        };
        self.set_status(status, None);
    }

    /// Links task `task` to the tool call `tool` that launched it; a listed task gets its link at once.
    fn task_started(&mut self, task: &str, tool: &str) {
        self.task_tools.insert(task.to_owned(), tool.to_owned());
        let Some(t) = self
            .tasks
            .iter_mut()
            .find(|t| t.id == task && t.tool_use_id.is_none())
        else {
            return;
        };
        t.tool_use_id = Some(tool.to_owned());
        let tasks = self.tasks.clone();
        self.emit(EventKind::BackgroundTasks { tasks });
    }

    /// Forgets the tasks of a `claude` process that is gone; readers see the list empty.
    fn clear_tasks(&mut self) {
        self.task_tools.clear();
        let shells = self.running_shells();
        if !std::mem::take(&mut self.tasks).is_empty() {
            self.emit(EventKind::BackgroundTasks { tasks: Vec::new() });
        }
        if shells != 0 {
            self.publish_shells();
        }
    }

    /// Background shells still running: they outlive the turn without holding it.
    fn running_shells(&self) -> u32 {
        let n = self
            .tasks
            .iter()
            .filter(|t| t.kind == TaskKind::Shell && t.is_running())
            .count();
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    /// Records the running shells for the session list, and tells every client.
    fn publish_shells(&self) {
        let shells = self.running_shells();
        let _ = self
            .ctx
            .store()
            .update_session(&self.id, |r| r.info.shells = shells);
        self.push(ControlPush::ShellsChanged {
            session: self.id.clone(),
            project: self.project.clone(),
            shells,
        });
    }

    async fn stop_task(&mut self, task_id: &str) -> Result<(), SessionError> {
        let Some(c) = self.claude.clone() else {
            return Ok(());
        };
        c.stop_task(task_id)
            .await
            .map_err(|e| SessionError::Claude(e.to_string()))
    }

    fn refresh_status(&mut self) {
        let status = if !self.pending.is_empty() {
            SessionStatus::WaitingForUser
        } else if self.turn.is_some() {
            SessionStatus::Running
        } else {
            return;
        };
        self.set_status(status, None);
    }

    fn set_status(&mut self, status: SessionStatus, reason: Option<ErrorKind>) {
        if self.status == status && reason.is_none() {
            return;
        }
        self.status = status;
        self.emit(EventKind::StatusChanged {
            status,
            account: self.current_account(),
        });
        let _ = self
            .ctx
            .store()
            .update_session(&self.id, |r| r.info.status = status);
        self.push_status(reason);
    }

    /// The account the running `claude` uses; `None` when none runs.
    fn current_account(&self) -> Option<cove_proto::SessionAccount> {
        self.claude.as_ref().map(|_| match &self.account {
            Some(lease) => cove_proto::SessionAccount::Seat(lease.id.clone()),
            None => cove_proto::SessionAccount::HostLogin,
        })
    }

    /// Keeps `seat` for every later `claude` start, and moves the session onto it now, so the recorded
    /// account is the one the next prompt runs on: in place when the CLI can switch, else by a restart.
    async fn set_account(&mut self, seat: Option<String>) -> Result<(), SessionError> {
        if self.turn.is_some() {
            return Err(SessionError::Account(
                "wait for the turn to finish, or stop it, before switching accounts".into(),
            ));
        }
        self.seat = seat;
        let Some(want) = self.seat.clone() else {
            return Ok(());
        };
        if self.account.as_ref().is_some_and(|l| l.id == want) {
            return Ok(());
        }
        if let Some(switched) = self.switch_in_place(&want).await {
            return switched;
        }
        self.stop_claude().await;
        if !self.spawn_claude().await {
            return Err(SessionError::Account(format!(
                "could not start Claude Code on {}",
                self.ctx.host_name
            )));
        }
        let status = SessionStatus::Idle;
        self.status = status;
        self.emit(EventKind::StatusChanged {
            status,
            account: self.current_account(),
        });
        let _ = self
            .ctx
            .store()
            .update_session(&self.id, |r| r.info.status = status);
        self.push_status(None);
        match &self.account {
            Some(lease) if lease.id == want => Ok(()),
            other => Err(SessionError::Account(format!(
                "account `{want}` is rejected, rate limited or not set up on {}; the session uses {} instead",
                self.ctx.host_name,
                other.as_ref().map_or("the host login", |l| l.id.as_str())
            ))),
        }
    }

    /// Moves the running `claude` to `want` without restarting it. Only a process already on a seat:
    /// its environment holds no competing login. `None` when that does not apply, or the CLI did not
    /// acknowledge the switch and a restart must do it.
    async fn switch_in_place(&mut self, want: &str) -> Option<Result<(), SessionError>> {
        let claude = self.claude.clone()?;
        let current = self.account.as_ref()?.id.clone();
        let lease = match self.ctx.accounts.checkout(Some(want)) {
            Ok(Checkout::Account(lease)) if lease.id == want => lease,
            _ => {
                return Some(Err(SessionError::Account(format!(
                    "account `{want}` is rejected, rate limited or not set up on {}; the session stays on {current}",
                    self.ctx.host_name
                ))));
            }
        };
        if let Err(e) = lease.switch(&claude).await {
            tracing::warn!(session = %self.id.0, account = %want, error = %e, "claude did not switch accounts in place; restarting it");
            return None;
        }
        tracing::info!(session = %self.id.0, account = %want, "claude switched account in place");
        self.last_seat = Some(lease.id.clone());
        self.account = Some(lease);
        self.emit(EventKind::StatusChanged {
            status: self.status,
            account: self.current_account(),
        });
        Some(Ok(()))
    }

    /// Keeps `mode` for the next `claude` start and the host's restart, and tells every client.
    fn set_mode(&mut self, mode: PermissionMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        let _ = self
            .ctx
            .store()
            .update_session(&self.id, |r| r.info.mode = mode);
        self.push(ControlPush::ModeChanged {
            session: self.id.clone(),
            project: self.project.clone(),
            mode,
        });
    }

    /// Keeps `model` for the next `claude` start and the host's restart, and tells every client.
    fn set_model(&mut self, model: Option<String>) {
        if self.model == model {
            return;
        }
        self.model.clone_from(&model);
        let stored = model.clone();
        let _ = self
            .ctx
            .store()
            .update_session(&self.id, |r| r.info.model = stored);
        self.push(ControlPush::ModelChanged {
            session: self.id.clone(),
            project: self.project.clone(),
            model,
        });
    }

    /// Keeps `effort` for the next `claude` start and the host's restart, and tells every client.
    fn set_effort(&mut self, effort: Option<Effort>) {
        if self.effort == effort {
            return;
        }
        self.effort = effort;
        let _ = self
            .ctx
            .store()
            .update_session(&self.id, |r| r.info.effort = effort);
        self.push(ControlPush::EffortChanged {
            session: self.id.clone(),
            project: self.project.clone(),
            effort,
        });
    }

    fn push_status(&self, reason: Option<ErrorKind>) {
        let title = self
            .ctx
            .store()
            .session(&self.id)
            .map(|r| r.info.title)
            .unwrap_or_default();
        self.push(ControlPush::StatusChanged {
            session: self.id.clone(),
            project: self.project.clone(),
            title,
            status: self.status,
            reason,
        });
    }

    fn push(&self, push: ControlPush) {
        let _ = self.ctx.pushes.send(push);
    }

    fn live(&self) -> SessionLive {
        SessionLive {
            queue: self
                .queue
                .iter()
                .map(|q| QueuedPrompt {
                    id: q.id.clone(),
                    text: q.text.clone(),
                    images: q.ids.clone(),
                    files: q.files.clone(),
                })
                .collect(),
            model: self.model.clone(),
            branch: self.branch.clone(),
            context: self.context,
            can_steer: true,
            can_attach_files: true,
        }
    }

    /// Tells clients the live state when it changed since they last heard it.
    fn sync_live(&mut self) {
        let live = self.live();
        if self.announced.as_ref() == Some(&live) {
            return;
        }
        self.push(ControlPush::Live {
            session: self.id.clone(),
            project: self.project.clone(),
            live: live.clone(),
        });
        self.announced = Some(live);
    }

    /// The context use the CLI estimates from its last answer.
    async fn refresh_context(&mut self) {
        let Some(c) = &self.claude else {
            return;
        };
        if let Ok(usage) = c.context_usage(false).await {
            self.context = context_use(&usage).or(self.context);
        }
    }

    /// Re-reads the project folder's branch.
    async fn refresh_branch(&mut self) {
        let path = self.ctx.store().project(&self.project).map(|p| p.path);
        self.branch = match path {
            Some(path) => crate::gitstate::branch(std::path::Path::new(&path)).await,
            None => None,
        };
    }
}

/// Reads the CLI's `get_context_usage` summary.
fn context_use(usage: &Value) -> Option<ContextUse> {
    let number = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| usage.get(*k).and_then(Value::as_u64))
    };
    Some(ContextUse {
        used: number(&["totalTokens", "total_tokens", "used_tokens"])?,
        window: number(&["maxTokens", "max_tokens", "context_window"]),
    })
}

/// Claude's message for a prompt: its text, then its images.
/// The turn Claude is in, from what the CLI reports: every turn opens with `init` and ends with one `result`,
/// which names the prompts it answered or, for a turn the CLI started itself, carries `origin`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
enum Turn {
    /// Prompts this session sent (`UserMessage::uuid`) that no `result` has answered yet.
    Prompted(Vec<String>),
    /// A turn the CLI started itself: a background task finished, or another session sent a message.
    Own,
    /// The host's `/recap` (`UserMessage::uuid`), and the recap text so far.
    Recap { uuid: String, text: String },
    /// A side chat's brief (`UserMessage::uuid`), the turn [`SessionHandle::brief`] starts.
    Brief { uuid: String },
}

impl Turn {
    /// A result that answers none of the prompts in flight and is not the CLI's own turn: a resumed CLI repeating
    /// an earlier turn's result.
    fn ignores(&self, ev: &AgentEvent) -> bool {
        match (self, turn_result(ev)) {
            (Turn::Prompted(uuids), Some(r)) => {
                r.origin.is_none() && !uuids.iter().any(|u| answers(r, u))
            }
            _ => false,
        }
    }

    /// Takes `ev` into the turn; whether it ends it. A prompted turn ends once every prompt in it is answered.
    /// A failure without a result frame names no prompt, so it ends the turn.
    fn ended_by(&mut self, ev: &AgentEvent) -> bool {
        if !matches!(ev, AgentEvent::Done(_) | AgentEvent::Error(_)) {
            return false;
        }
        match (self, turn_result(ev)) {
            (Turn::Prompted(uuids), Some(r)) => {
                uuids.retain(|u| !answers(r, u));
                uuids.is_empty()
            }
            _ => true,
        }
    }
}

fn turn_result(ev: &AgentEvent) -> Option<&TurnResult> {
    match ev {
        AgentEvent::Done(r) => Some(r),
        AgentEvent::Error(e) => e.result.as_ref(),
        _ => None,
    }
}

fn answers(r: &TurnResult, uuid: &str) -> bool {
    r.user_message_uuids
        .iter()
        .any(|u| u.eq_ignore_ascii_case(uuid))
}

fn user_message(q: Queued) -> UserMessage {
    let text = format!("{}{}", q.text, crate::files::attached_block(&q.attached));
    if q.images.is_empty() {
        return UserMessage::text(text);
    }
    let mut blocks = vec![ContentBlock::Text { text }];
    blocks.extend(q.images.into_iter().map(|i| ContentBlock::Image {
        source: ImageSource::Base64 {
            media_type: i.media_type,
            data: i.data_base64,
        },
    }));
    UserMessage::blocks(blocks)
}

/// `queue` with the prompts named in `ids` first, in that order, then the rest in their order.
fn reordered(queue: VecDeque<Queued>, ids: &[String]) -> VecDeque<Queued> {
    let (mut named, rest): (Vec<Queued>, Vec<Queued>) =
        queue.into_iter().partition(|q| ids.contains(&q.id));
    named.sort_by_key(|q| ids.iter().position(|id| *id == q.id));
    named.into_iter().chain(rest).collect()
}

/// The seat of the last account change in the session's last turn.
fn last_seat(log: &EventLog) -> Option<String> {
    let events = log.read_tail(1).ok()?;
    events.into_iter().rev().find_map(|ev| match ev.kind {
        EventKind::StatusChanged {
            account: Some(cove_proto::SessionAccount::Seat(seat)),
            ..
        } => Some(seat),
        _ => None,
    })
}

fn to_sdk_mode(mode: PermissionMode) -> claude_code_agent::PermissionMode {
    match mode {
        PermissionMode::Default => claude_code_agent::PermissionMode::Default,
        PermissionMode::AcceptEdits => claude_code_agent::PermissionMode::AcceptEdits,
        PermissionMode::Plan => claude_code_agent::PermissionMode::Plan,
        PermissionMode::BypassPermissions => claude_code_agent::PermissionMode::BypassPermissions,
    }
}

fn to_sdk_priority(priority: Priority) -> claude_code_agent::protocol::Priority {
    match priority {
        Priority::Later => claude_code_agent::protocol::Priority::Later,
        Priority::Next => claude_code_agent::protocol::Priority::Next,
        Priority::Now => claude_code_agent::protocol::Priority::Now,
    }
}

fn to_sdk_effort(effort: Effort) -> claude_code_agent::Effort {
    match effort {
        Effort::Low => claude_code_agent::Effort::Low,
        Effort::Medium => claude_code_agent::Effort::Medium,
        Effort::High => claude_code_agent::Effort::High,
        Effort::Xhigh => claude_code_agent::Effort::Xhigh,
        Effort::Max => claude_code_agent::Effort::Max,
    }
}

fn rfc3339(t: std::time::SystemTime) -> String {
    time::OffsetDateTime::from(t)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// The pid of a `claude` someone else has `claude_id` open in. One left behind by a stopped
/// daemon is ended first, so it does not block the session it was running.
async fn foreign_holder(scan: Arc<dyn ProcScan>, claude_id: &str) -> Option<u32> {
    let id = claude_id.to_owned();
    tokio::task::spawn_blocking(move || match scan.claude_holding(&id)? {
        Holder::Foreign(pid) => Some(pid),
        Holder::Orphan(pid) => {
            tracing::info!(pid, "ending claude left behind by a stopped daemon");
            if scan.end(pid) { None } else { Some(pid) }
        }
    })
    .await
    .unwrap_or(None)
}
