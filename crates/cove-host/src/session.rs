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
    EventKind, FileInput, FileRef, ImageId, ImageInput, PermissionDecision, PermissionMode, ProjectId, QueuedPrompt,
    RequestId, SessionEvent, SessionId, SessionLive, SessionStatus, TaskInfo, TitleSource,
    auto_title,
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
use cove_proto::MAX_FILES;
use crate::images::{ImageStore, MAX_IMAGES_PER_PROMPT};
use crate::launcher::Launcher;
use crate::mapping::{map_event, map_stopped_turn_end};
use crate::procscan::{DAEMON_PID_VAR, Holder, ProcScan};
use crate::store::{SessionRecord, Store, StoreError};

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
}

/// A session's running `claude` process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliProcess {
    /// `None` for a CLI without a process of its own (a replay).
    pub pid: Option<u32>,
    pub version: Option<String>,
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
    /// The running `claude` process, if any.
    Claude(oneshot::Sender<Option<Session>>),
    Status(oneshot::Sender<(SessionStatus, bool)>),
    Shutdown(oneshot::Sender<()>),
}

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
    /// back `Stopped`: its process did not survive the host restart.
    #[must_use]
    pub fn spawn(ctx: Arc<HostCtx>, record: SessionRecord, log: EventLog) -> SessionHandle {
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
        };
        tokio::spawn(async move {
            if actor.status != status {
                actor.set_status(status, None);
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

    /// Queues a prompt; it is sent when the running turn (if any) ends.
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
        Ok(self.claude().await?.map(|c| CliProcess {
            pid: c.pid(),
            version: c.cli_version().map(str::to_owned),
        }))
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
                    self.stop_claude().await;
                    let _ = reply.send(());
                    break;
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
        self.stop_claude().await;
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
                reply,
            } => {
                let queued = self.accept_prompt(text, images, &files);
                let ok = queued.is_ok();
                let _ = reply.send(queued);
                if ok {
                    self.pump().await;
                }
            }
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
                let r = self.steer(&id).await;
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
            Cmd::Claude(reply) => {
                let _ = reply.send(self.claude.clone());
            }
            Cmd::Status(reply) => {
                let _ = reply.send((self.status, self.claude.is_some()));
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
    ) -> Result<(), SessionError> {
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
            let (r, path) = self.ctx.files.put(&self.id, file).map_err(|e| match e {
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
        self.queue.push_back(Queued {
            id: ulid::Ulid::new().to_string(),
            text,
            ids,
            images,
            files: refs,
            attached,
            replay: false,
        });
        Ok(())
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
        if !q.replay {
            let first = self.log.turns() == 0;
            if !self.emit(EventKind::UserPrompt {
                text: q.text.clone(),
                images: q.ids.clone(),
                files: q.files.clone(),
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
        let message = user_message(q);
        self.turn = Some(Turn::Prompted(vec![message.uuid.clone()]));
        self.interrupted = false;
        self.rate_limited = false;
        self.set_status(SessionStatus::Running, None);
        let sent = match &self.claude {
            Some(c) => c.send_prompt(&message).await.map_err(|e| e.to_string()),
            None => Err("Claude Code is not running".to_owned()),
        };
        if let Err(e) = sent {
            self.turn = None;
            self.emit(EventKind::Error {
                kind: ErrorKind::Generic,
                message: format!("could not send the prompt: {e}"),
            });
            self.stop_claude().await;
            self.set_status(SessionStatus::Idle, Some(ErrorKind::Generic));
        }
    }

    /// Sends queued prompt `id` now. Into a running turn it goes straight to Claude, which reads it at its next
    /// step; with none running it goes first in the queue and starts.
    async fn steer(&mut self, id: &str) -> Result<(), SessionError> {
        let Some(q) = self
            .queue
            .iter()
            .position(|q| q.id == id)
            .and_then(|at| self.queue.remove(at))
        else {
            return Err(SessionError::NoSuchQueued(id.to_owned()));
        };
        let Some(claude) = self.claude.as_ref().filter(|_| self.turn.is_some()) else {
            self.queue.push_front(q);
            self.pump().await;
            return Ok(());
        };
        let (text, images, files) = (q.text.clone(), q.ids.clone(), q.files.clone());
        let message = user_message(q);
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
        });
        Ok(())
    }

    /// Starts `claude` for this session. On failure the error is logged and the session is `Stopped`.
    async fn spawn_claude(&mut self) -> bool {
        let (project, resume) = {
            let store = self.ctx.store();
            (
                store.project(&self.project),
                store.session(&self.id).and_then(|r| r.claude_session_id),
            )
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
            None => map_event(&ev, &self.ctx.host_name),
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

    fn remember_claude_id(&mut self, id: Option<String>) {
        let Some(id) = id.filter(|s| !s.is_empty()) else {
            return;
        };
        let mut store = self.ctx.store();
        if store
            .session(&self.id)
            .is_some_and(|r| r.claude_session_id.as_deref() != Some(id.as_str()))
        {
            let _ = store.update_session(&self.id, |r| r.claude_session_id = Some(id));
        }
    }

    async fn on_claude_exit(&mut self) {
        // `stop_claude` ends the turn, so whether one was running is read first.
        let mid_turn = self.turn.is_some();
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
        if !std::mem::take(&mut self.tasks).is_empty() {
            self.emit(EventKind::BackgroundTasks { tasks: Vec::new() });
        }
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
#[derive(Debug, Clone, PartialEq)]
enum Turn {
    /// Prompts this session sent (`UserMessage::uuid`) that no `result` has answered yet.
    Prompted(Vec<String>),
    /// A turn the CLI started itself: a background task finished, or another session sent a message.
    Own,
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
