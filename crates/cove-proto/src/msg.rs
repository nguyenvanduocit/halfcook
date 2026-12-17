//! Wire message types. Every enum is internally tagged with `"t"`; every variant is a unit or struct
//! variant so the tag can sit beside its fields.
use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

macro_rules! id_type {
    ($($name:ident),*) => {$(
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
        }
    )*};
}
id_type!(ProjectId, SessionId, RequestId, Ticket, ImageId, FileId, TerminalId);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub path: String,
    /// The folder no longer exists on the host.
    pub missing: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TitleSource {
    Auto,
    User,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Running,
    WaitingForUser,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub title: String,
    pub title_source: TitleSource,
    pub created_at: String,
    pub status: SessionStatus,
    pub archived: bool,
    #[serde(default)]
    pub mode: PermissionMode,
    /// The model the session runs on: a `claude --model` value; `None` is Claude's default.
    #[serde(default)]
    pub model: Option<String>,
    /// How hard the model thinks; `None` is Claude's default.
    #[serde(default)]
    pub effort: Option<Effort>,
    /// Background shells (`run_in_background`) still running: a build or a dev server that outlives the turn.
    #[serde(default)]
    pub shells: u32,
    /// Set on a side chat: the session it sits beside. A side chat is not listed in the sidebar; it opens in its
    /// parent's side panel and is archived and deleted with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<Parent>,
}

/// The session a side chat sits beside. Never changes after the side chat is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Parent {
    pub session: SessionId,
    /// The `seq` in the parent's log the side chat's conversation ends at: what it knows of the parent.
    pub at: u64,
    #[serde(default)]
    pub kind: SideChatKind,
}

/// Always `"side_chat"` on the wire: clients built while a parent could also be a fork's require the field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SideChatKind;

impl Serialize for SideChatKind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        ChildKind::SideChat.serialize(s)
    }
}

impl<'de> Deserialize<'de> for SideChatKind {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        serde::de::IgnoredAny::deserialize(d).map(|_| SideChatKind)
    }
}

/// What a session started from another session's conversation becomes. Both carry on that conversation with every
/// tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildKind {
    /// A session of its own in the sidebar: its log holds the conversation it was forked from.
    Fork,
    /// A conversation beside its parent's, for asking about its work, in the parent's side panel. It always goes
    /// with its parent.
    SideChat,
}

/// The fork or side chat a `CreateSession` makes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewChild {
    pub session: SessionId,
    /// The parent `seq` to start from: a `ClaudeMessage` marker. `None` is the latest one.
    #[serde(default)]
    pub at: Option<u64>,
    pub kind: ChildKind,
}

/// How a host behaves, set from any client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSettings {
    /// A restart of the host leaves its Claude Code processes running and takes them over again, so turns go on
    /// through it; off, a restart ends them and the next prompt resumes each conversation.
    #[serde(default = "yes")]
    pub keep_claude_on_restart: bool,
    /// A restart of the host leaves the terminals' shells running and takes them over again; off, a restart ends
    /// them.
    #[serde(default = "yes")]
    pub keep_terminals_on_restart: bool,
}

impl Default for HostSettings {
    fn default() -> Self {
        HostSettings {
            keep_claude_on_restart: true,
            keep_terminals_on_restart: true,
        }
    }
}

fn yes() -> bool {
    true
}

/// A Claude Code conversation on the host, from its transcript and the process that has it open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaudeCodeSession {
    pub claude_session: String,
    /// The folder it works in.
    pub cwd: String,
    /// `cwd` no longer exists on the host, so the conversation cannot be opened.
    #[serde(default)]
    pub missing: bool,
    /// Its name, else its first prompt.
    pub title: String,
    /// When its transcript last changed (RFC 3339).
    pub updated_at: String,
    /// The cove project for `cwd`; `None` means opening it makes one.
    pub project: Option<ProjectId>,
    /// The cove session that already holds this conversation.
    pub in_cove: Option<SessionId>,
    /// The Claude Code process that has it open, when one runs.
    pub running: Option<ClaudeCodeProcess>,
}

/// A running Claude Code process, as it registers itself in `~/.claude/sessions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClaudeCodeProcess {
    pub pid: u32,
    pub state: ClaudeCodeState,
    /// What started it, as Claude Code names it: `cli` for a terminal, `claude-vscode`, `sdk-cli`.
    pub entrypoint: Option<String>,
    pub version: Option<String>,
    /// The processes it started (shells, dev servers, MCP servers); taking it over ends them.
    pub children: Vec<ProcessInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaudeCodeState {
    Idle,
    Working,
    /// Waiting for the person: a permission or a question.
    Waiting,
}

/// How `OpenClaudeCodeSession` opens a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenHow {
    /// Continues it in cove. Refused while a process has it open.
    Resume,
    /// Ends the process that has it open, then continues it in cove.
    TakeOver,
    /// Continues a copy in cove; the original stays as it is.
    Fork,
}

/// Effort levels, as `claude --effort` takes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// A model a host offers for its sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// The `claude --model` value: an alias (`opus`), a full id, or `default` for Claude's default.
    pub id: String,
    /// The name a picker shows: `Opus 5.5`.
    pub label: String,
    /// The effort levels it takes; empty when it takes none.
    pub efforts: Vec<Effort>,
    pub source: ModelSource,
    /// Claude's default model is this one: a session with no model runs it.
    #[serde(default)]
    pub default: bool,
    /// A pinned earlier version: no alias of Claude's points to it now.
    #[serde(default)]
    pub older: bool,
}

/// The models a host offers, and when it last asked its Claude Code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostModels {
    pub models: Vec<ModelInfo>,
    /// RFC 3339; `None` until Claude Code has answered once.
    pub checked_at: Option<String>,
}

/// Where a host found a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    /// The host's Claude Code lists it.
    Claude,
    /// The host's Claude `settings.json` names it.
    Settings,
    /// A user saved its id on the host.
    Saved,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    #[default]
    Default,
    AcceptEdits,
    Plan,
    BypassPermissions,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    AllowAlways,
    Deny { message: String },
}

/// Where a data connection starts reading the session log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum AttachFrom {
    /// Every event with `seq >= seq`.
    Seq { seq: u64 },
    /// The last `turns` turns (a turn starts at a `UserPrompt`).
    Tail { turns: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInput {
    pub media_type: String,
    pub data_base64: String,
}

/// A file a prompt carries: Claude gets the path the host stored it at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInput {
    /// The file's name; the host keeps only its last component.
    pub name: String,
    pub data_base64: String,
}

/// When a prompt reaches a session that is running a turn: the Claude Agent SDK's prompt priority. An idle
/// session starts on it at once whatever its priority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Priority {
    /// Waits in the session's queue until the running turn ends.
    #[default]
    Later,
    /// Goes into the running turn: Claude reads it at its next step.
    Next,
    /// Aborts the running turn, then starts on it. Prompts already queued stay queued.
    Now,
}

impl Priority {
    pub fn is_later(&self) -> bool {
        *self == Priority::Later
    }
}

/// Who wrote a prompt that Claude Code started a turn on by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PromptFrom {
    /// Another Claude Code session sent it with `SendMessage`; `address` is where to reply.
    Peer {
        name: Option<String>,
        address: String,
    },
    /// A loop or schedule wakeup (`loop_wakeup`, `schedule_wakeup`).
    Wakeup { source: String },
    /// Any other source (Remote Control, a finished background task, …); `origin` is the kind Claude Code
    /// named, if any.
    Other { origin: Option<String> },
}

impl PromptFrom {
    /// Who sent it, for a transcript: "Message from cove-8c", "Scheduled wakeup".
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            PromptFrom::Peer { name, address } => {
                format!("Message from {}", name.as_deref().unwrap_or(address))
            }
            PromptFrom::Wakeup { .. } => "Scheduled wakeup".to_owned(),
            PromptFrom::Other { origin: Some(o) } => format!("Started by Claude Code ({o})"),
            PromptFrom::Other { origin: None } => "Started by Claude Code".to_owned(),
        }
    }
}

/// A terminal the host runs in a project's folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalInfo {
    pub id: TerminalId,
    pub project: ProjectId,
    pub title: String,
    /// The terminal's current folder on the host.
    pub folder: String,
    pub status: TerminalStatus,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum TerminalStatus {
    Running,
    /// The shell ended; `code` is `None` when a signal ended it.
    Exited {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<i32>,
        at: String,
    },
}

/// A key typed into a terminal by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "key", content = "char", rename_all = "snake_case")]
pub enum TerminalKey {
    Enter,
    Tab,
    Esc,
    Backspace,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Ctrl(char),
    Alt(char),
}

/// A terminal's screen as text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalScreen {
    /// The scrollback lines asked for, then the visible screen; trailing blanks trimmed.
    pub lines: Vec<String>,
    pub cursor: TerminalCursor,
    pub title: String,
    /// The shell's current folder.
    pub cwd: String,
    pub status: TerminalStatus,
    pub cols: u16,
    pub rows: u16,
    /// Counts the terminal's output: it changes whenever output arrives.
    pub seq: u64,
}

/// Where a terminal's cursor is: `line` indexes [`TerminalScreen::lines`], `col` counts cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCursor {
    pub line: u32,
    pub col: u16,
    pub visible: bool,
}

/// A TCP port a terminal's processes listen on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PortInfo {
    pub port: u16,
    pub address: String,
    pub pid: u32,
    pub command: String,
}

/// A file stored with a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRef {
    pub id: FileId,
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ElicitationAction {
    Accept { content: Value },
    Decline,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Generic,
    AuthExpired,
    RateLimited,
    Disk,
    ProjectMissing,
    OpenElsewhere,
}

/// One account's token as it travels between the hosts of a pool. `Debug` hides the token.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedAccount {
    pub id: String,
    pub name: String,
    pub token: String,
    /// Unix seconds of the last `account add` for this id.
    pub updated_at: u64,
    /// The sending host has not seen the CLI reject this token.
    pub valid: bool,
    /// A removal: the id was removed at `updated_at`, and `token` is empty. Sent with `valid: false`, so a host
    /// that predates removals ignores it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub removed: bool,
}

impl std::fmt::Debug for SharedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedAccount")
            .field("id", &self.id)
            .field("updated_at", &self.updated_at)
            .field("valid", &self.valid)
            .field("removed", &self.removed)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Request {
    Hello {
        api_revision: u32,
    },
    ListProjects,
    SyncPool {
        group: Option<String>,
        seats: Vec<String>,
        peers: BTreeMap<String, u32>,
    },
    /// The host's account tokens, for a caller that names the host's pool group.
    ExportAccounts {
        group: String,
    },
    /// Accounts from the other hosts of `group`; the host keeps the better token per id.
    ImportAccounts {
        group: String,
        accounts: Vec<SharedAccount>,
    },
    CreateProject {
        name: String,
        path: String,
        create_dir: bool,
    },
    DeleteProject {
        project: ProjectId,
    },
    ListSessions {
        project: ProjectId,
        include_archived: bool,
    },
    CreateSession {
        project: ProjectId,
        title: Option<String>,
        /// The mode the session starts in.
        #[serde(default)]
        mode: PermissionMode,
        /// The model the session starts on; `None` is Claude's default.
        #[serde(default)]
        model: Option<String>,
        /// The effort the session starts with; `None` is Claude's default.
        #[serde(default)]
        effort: Option<Effort>,
        /// Makes a fork or side chat of this session; `project` is then the session's, and mode, model and effort
        /// default to it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<NewChild>,
    },
    RenameSession {
        session: SessionId,
        title: String,
    },
    ArchiveSession {
        session: SessionId,
        archived: bool,
    },
    DeleteSession {
        session: SessionId,
    },
    Attach {
        session: SessionId,
        from: AttachFrom,
    },
    LoadBefore {
        session: SessionId,
        before_seq: u64,
        turns: u32,
    },
    GetImage {
        session: SessionId,
        image: ImageId,
    },
    /// An image file on the host that a reply shows: `path` absolute, `~/`-relative or relative to the session's
    /// project. Answered with `Image` (or `Named` for a bare name several files have), only for PNG, JPEG,
    /// GIF or WebP.
    ReadImage {
        session: SessionId,
        path: String,
    },
    /// A text file on the host that a reply cites, `path` as for `ReadImage`. Answered with `Text` (or `Named`
    /// for a bare name several files have), refused unless it is UTF-8; an older host refuses it as `Unsupported`.
    ReadFile {
        session: SessionId,
        path: String,
    },
    Prompt {
        session: SessionId,
        text: String,
        images: Vec<ImageInput>,
        /// Only for a host whose live state says `can_attach_files`; an older one ignores them.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<FileInput>,
    },
    /// The project this host takes Cove problem reports in (`cove-host self-improve`). Answered with
    /// `SelfImproveTarget`; an older host refuses it as `Unsupported`.
    SelfImproveTarget,
    /// A file a prompt carried. Answered with `File`.
    GetFile {
        session: SessionId,
        file: FileId,
    },
    Interrupt {
        session: SessionId,
    },
    /// A message from another agent: a prompt that starts with `From: <from>`, taken in as `priority` says. A
    /// host older than `priority` ignores it and queues the message.
    Deliver {
        session: SessionId,
        from: crate::AgentAddr,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<FileInput>,
        #[serde(default, skip_serializing_if = "Priority::is_later")]
        priority: Priority,
    },
    /// What fills the session's context window, counted exactly by its CLI. Answered with `ContextDetail`; an
    /// older host refuses it as `Unsupported`, a session whose CLI is not running as `NotFound`.
    GetContextDetail {
        session: SessionId,
    },
    /// The session's CLI process and every process under it. Answered with `Processes` (empty while no CLI runs);
    /// an older host refuses it as `Unsupported`.
    GetProcesses {
        session: SessionId,
    },
    /// The project's terminals. Answered with `Terminals`; an older host refuses it as `Unsupported`, as it does
    /// every terminal request below.
    ListTerminals {
        project: ProjectId,
    },
    /// Starts a terminal in the project's folder, or in `folder` (absolute, or relative to the project's folder).
    /// Answered with `Terminal`.
    OpenTerminal {
        project: ProjectId,
        cols: u16,
        rows: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<String>,
    },
    /// Answered with `Attached`: the ticket opens the terminal's byte stream.
    AttachTerminal {
        terminal: TerminalId,
        cols: u16,
        rows: u16,
    },
    CloseTerminal {
        terminal: TerminalId,
    },
    /// The terminal's shell and every process under it. Answered with `Processes`.
    TerminalProcesses {
        terminal: TerminalId,
    },
    /// The ports the terminal's processes listen on. Answered with `Ports`.
    TerminalPorts {
        terminal: TerminalId,
    },
    /// Ends one process under the terminal's shell: SIGTERM, then a kill after a grace period (Windows terminates
    /// it). The shell itself is refused (`Forbidden`, `CloseTerminal` ends it), a pid outside its tree as `NotFound`.
    /// An older host refuses it as `Unsupported`.
    KillTerminalProcess {
        terminal: TerminalId,
        pid: u32,
    },
    /// Stores files in the terminal's folder.
    UploadToTerminal {
        terminal: TerminalId,
        files: Vec<FileInput>,
    },
    /// A regular file; a relative path resolves against the terminal's folder. Answered with `Attached`: the ticket
    /// opens its byte stream (`cove_net::DOWNLOAD_PROTOCOL` describes its frames).
    Download {
        terminal: TerminalId,
        path: String,
    },
    /// Forwards a port of the host. Answered with `Attached`: the ticket opens its byte stream.
    OpenForward {
        terminal: TerminalId,
        port: u16,
    },
    /// Types into the terminal's shell: `text` (a `\n` is Enter), then `keys`, each encoded for the modes the program
    /// in it has set. It makes no app the size owner; it counts as typing only while no app is attached. Refused as
    /// `NotFound` for a terminal whose shell has ended. An older host refuses it as `Unsupported`.
    TerminalInput {
        terminal: TerminalId,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keys: Vec<TerminalKey>,
    },
    /// The terminal's screen as text, with `scrollback` lines above it. Answered with `TerminalScreen`; an older host
    /// refuses it as `Unsupported`.
    TerminalScreen {
        terminal: TerminalId,
        #[serde(default)]
        scrollback: u32,
    },
    /// Ends the session's CLI process; the session stays, and its next prompt starts a fresh CLI that resumes it.
    /// An older host refuses it as `Unsupported`.
    RestartCli {
        session: SessionId,
    },
    /// Asks the session's CLI for a recap; it is logged as an `EventKind::Recap`, and the answer comes once it is.
    /// Answered `Ok` without one when the session never finished a turn. Without `owner` (the app asks on its own)
    /// it is also answered `Ok` without one while a turn runs, when no CLI runs (its prompt cache may be cold), or
    /// when the newest recap already follows the last turn. With `owner` (the owner pressed the button) it starts
    /// the CLI when none runs, recaps even after an earlier recap, and fails while a turn runs. An older host
    /// refuses it as `Unsupported`.
    Recap {
        session: SessionId,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        owner: bool,
    },
    /// Restarts the host: it answers, then runs its program again, so a newly installed cove-host takes over. On
    /// macOS and Linux every session's CLI keeps running and the new program takes it over, its turn going on;
    /// `fresh` stops them instead, as Windows always does. Once back, it messages `notify` (a session, on any
    /// host) and every session the restart cut off. A tailnet caller may only name a session of its own host. An
    /// older host refuses it as `Unsupported`, and one that predates `fresh` stops every CLI.
    RestartHost {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notify: Option<crate::AgentAddr>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        fresh: bool,
    },
    /// Ends one process under the session's CLI: SIGTERM, then a kill after a grace period. The CLI itself is
    /// refused (`Forbidden`, `RestartCli` ends it), a pid outside its tree as `NotFound`. An older host refuses it
    /// as `Unsupported`.
    KillProcess {
        session: SessionId,
        pid: u32,
    },
    /// Stops one background task of the session.
    StopTask {
        session: SessionId,
        task_id: String,
    },
    AnswerPermission {
        session: SessionId,
        request_id: RequestId,
        decision: PermissionDecision,
    },
    /// Question text → chosen label(s), as AskUserQuestion expects.
    AnswerQuestion {
        session: SessionId,
        request_id: RequestId,
        answers: BTreeMap<String, String>,
    },
    AnswerPlan {
        session: SessionId,
        request_id: RequestId,
        approve: bool,
        mode_after: Option<PermissionMode>,
    },
    AnswerElicitation {
        session: SessionId,
        request_id: RequestId,
        action: ElicitationAction,
    },
    SetPermissionMode {
        session: SessionId,
        mode: PermissionMode,
    },
    SetModel {
        session: SessionId,
        model: Option<String>,
    },
    SetEffort {
        session: SessionId,
        effort: Option<Effort>,
    },
    /// Runs the session on `seat` from now on (`None`: the pool picks). Refused while a turn runs.
    SetAccount {
        session: SessionId,
        seat: Option<String>,
    },
    /// Replace the text of a prompt still waiting in the session's queue.
    EditQueued {
        session: SessionId,
        id: String,
        text: String,
    },
    /// Drop a prompt still waiting in the session's queue.
    RemoveQueued {
        session: SessionId,
        id: String,
    },
    /// Send a prompt waiting in the session's queue now: during a turn Claude reads it at its next step, with
    /// none running it starts the next one. Only for a host whose live state says `can_steer`.
    SteerQueued {
        session: SessionId,
        id: String,
    },
    /// Put the queue in this order; waiting prompts not named keep their order after the named ones.
    ReorderQueue {
        session: SessionId,
        ids: Vec<String>,
    },
    /// Replaces the model ids saved on the host; answered with the models it offers now. Only for a host whose
    /// `Projects` reply carries `models`: an older host drops the connection on a request it does not know.
    SetSavedModels {
        ids: Vec<String>,
    },
    /// Asks the host's Claude Code for its models now; answered with the models the host offers then. Only for a
    /// host whose `Projects` reply carries `models`.
    ScanModels,
    /// Sub-folders of `path` on the host (its home folder when `None`), for the project picker.
    ListFolders {
        path: Option<String>,
    },
    /// Replaces the host's settings; answered with `HostSettings`. Only for a host whose `Projects` reply carries
    /// `settings`.
    SetHostSettings {
        settings: HostSettings,
    },
    /// The Claude Code conversations on the host that cove did not start, newest first. Answered with
    /// `ClaudeCodeSessions`.
    ListClaudeCodeSessions,
    /// Opens a Claude Code conversation as a cove session, in the project for its folder (made when missing).
    /// Answered with `Session`.
    OpenClaudeCodeSession {
        claude_session: String,
        how: OpenHow,
    },
    /// Local (unix socket) callers only.
    NodeStatus,
    /// Local callers only. The key travels inside the socket, never on argv.
    NodeLogin {
        auth_key: Option<String>,
    },
    /// Local callers only.
    NodeLogout,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope<T> {
    pub id: u64,
    pub body: T,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    RevisionUnsupported,
    NotFound,
    InvalidPath,
    InvalidImage,
    Forbidden,
    /// The host does not know this request; it comes from a newer client.
    Unsupported,
    Internal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeAuth {
    Authorized,
    NeedsLogin,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeState {
    pub state: NodeAuth,
    pub hostname: String,
    pub tailnet: Option<String>,
    pub login_url: Option<String>,
    pub key_expiry_hint: String,
}

/// Who a host is, whatever route reached it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostInfo {
    /// Created once in the host's state dir; the same on every route.
    pub id: String,
    /// The machine's name, for display.
    pub name: String,
    /// The host's tailnet node name, when it serves the tailnet.
    #[serde(default)]
    pub tailnet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Response {
    Ok,
    Hello {
        revision: u32,
        min_supported: u32,
        /// Who answered; absent from a host older than host IDs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<HostInfo>,
    },
    Pool {
        #[serde(default)]
        platform: String,
        #[serde(default)]
        unavailable: BTreeMap<String, ErrorKind>,
        local: BTreeMap<String, u32>,
        configured: usize,
        pending: usize,
        group: Option<String>,
        seats: Vec<String>,
    },
    Accounts {
        accounts: Vec<SharedAccount>,
    },
    Projects {
        #[serde(default)]
        pool_sync: bool,
        projects: Vec<Project>,
        /// The models the host offers; `None` from a host older than model lists.
        #[serde(default)]
        models: Option<HostModels>,
        /// The host's settings; `None` from a host older than host settings.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<HostSettings>,
    },
    /// The host's settings now, the answer to `SetHostSettings`.
    HostSettings {
        settings: HostSettings,
    },
    Project {
        project: Project,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    Session {
        session: SessionInfo,
    },
    Attached {
        ticket: Ticket,
    },
    Events {
        #[serde(deserialize_with = "crate::codec::known_events")]
        events: Vec<SessionEvent>,
    },
    Image {
        media_type: String,
        data_base64: String,
    },
    File {
        name: String,
        data_base64: String,
    },
    /// A text file's content; `truncated`: the host sent only its start.
    Text {
        text: String,
        truncated: bool,
    },
    /// The answer to `ReadImage` or `ReadFile` for a bare file name several files in the project have: their
    /// paths, relative to the project.
    Named {
        paths: Vec<String>,
    },
    SelfImproveTarget {
        project: Option<ProjectId>,
    },
    Node {
        node: NodeState,
    },
    Models {
        models: HostModels,
    },
    ContextDetail {
        detail: ContextDetail,
    },
    Processes {
        processes: SessionProcesses,
    },
    Terminals {
        terminals: Vec<TerminalInfo>,
    },
    Terminal {
        terminal: TerminalInfo,
    },
    Ports {
        ports: Vec<PortInfo>,
    },
    TerminalScreen {
        screen: TerminalScreen,
    },
    ClaudeCodeSessions {
        sessions: Vec<ClaudeCodeSession>,
        /// How many conversations the host has; `sessions` holds the newest of them.
        total: u32,
    },
    Folders {
        /// The folder listed, absolute.
        path: String,
        parent: Option<String>,
        /// Names of its sub-folders, sorted; hidden ones left out.
        folders: Vec<String>,
        /// Folders already used with Claude Code on the host, newest first (only when `path` was `None`).
        recent: Vec<String>,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ControlPush {
    SessionsChanged {
        project: ProjectId,
    },
    StatusChanged {
        session: SessionId,
        project: ProjectId,
        title: String,
        status: SessionStatus,
        reason: Option<ErrorKind>,
    },
    ModeChanged {
        session: SessionId,
        project: ProjectId,
        mode: PermissionMode,
    },
    ModelChanged {
        session: SessionId,
        project: ProjectId,
        model: Option<String>,
    },
    EffortChanged {
        session: SessionId,
        project: ProjectId,
        effort: Option<Effort>,
    },
    /// The number of the session's running background shells changed. An older app skips it.
    ShellsChanged {
        session: SessionId,
        project: ProjectId,
        shells: u32,
    },
    /// The project's terminals changed. An older app skips it.
    TerminalsChanged {
        project: ProjectId,
    },
    /// The models the host offers changed: sent whole, to every client.
    ModelsChanged {
        models: HostModels,
    },
    /// The session's live state changed: sent whole, to every client.
    Live {
        session: SessionId,
        project: ProjectId,
        live: SessionLive,
    },
}

/// What a session is now, beside its event log: kept by the host, never logged.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionLive {
    /// Prompts waiting for the running turn to end, oldest first.
    #[serde(default)]
    pub queue: Vec<QueuedPrompt>,
    /// The model the agent runs.
    #[serde(default)]
    pub model: Option<String>,
    /// The checked-out branch; `None` when detached or not a git repo.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub context: Option<ContextUse>,
    /// The host takes `SteerQueued`; an older one drops the connection on it.
    #[serde(default)]
    pub can_steer: bool,
    /// The host stores a prompt's `files`; an older one ignores them.
    #[serde(default)]
    pub can_attach_files: bool,
}

/// A prompt waiting in a session's queue.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QueuedPrompt {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub images: Vec<ImageId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<FileRef>,
}

/// What fills a session's context window, from the CLI's `get_context_usage` with `detail: "full"`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContextDetail {
    /// The model the CLI counted for, as it names it (`claude-opus-5-5`).
    #[serde(default)]
    pub model: Option<String>,
    /// Tokens in use: every request's share plus the conversation's.
    pub used: u64,
    /// The context window.
    pub window: u64,
    /// Tokens kept free for autocompaction; 0 when autocompact is off.
    #[serde(default)]
    pub autocompact_buffer: u64,
    /// Sent with every request: system prompt, built-in tools, memory files, skills, custom agents, slash
    /// commands, MCP tools; in the CLI's order, empty ones included.
    #[serde(default)]
    pub every_request: Vec<ContextCategory>,
    /// The conversation so far: your prompts, Claude's replies, tool calls, tool results, attachments.
    #[serde(default)]
    pub conversation: Vec<ContextCategory>,
    /// Known to the CLI but not sent until used (deferred tools).
    #[serde(default)]
    pub not_loaded: Vec<ContextCategory>,
}

/// One part of the context window and what is in it.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContextCategory {
    /// The CLI's id (`memory_files`) or, for a conversation part, cove's (`user_messages`).
    pub id: String,
    pub name: String,
    pub tokens: u64,
    /// Its items, largest first; empty when the CLI does not list them.
    #[serde(default)]
    pub items: Vec<ContextItem>,
}

/// One item inside a context category: a memory file, a skill, an agent, a tool, an attachment type.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContextItem {
    pub name: String,
    /// Where it comes from, for a second muted line (`~/.claude/CLAUDE.md · User`); empty when nothing to say.
    #[serde(default)]
    pub detail: String,
    pub tokens: u64,
}

/// A session's CLI and every process under it, read on the host.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SessionProcesses {
    /// The CLI first, then its descendants depth first; empty while no CLI runs for the session.
    #[serde(default)]
    pub processes: Vec<ProcessInfo>,
}

/// One process in a session's tree.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    /// Steps below the CLI: 0 for the CLI itself.
    pub depth: u8,
    /// The executable's name (`claude`, `node`).
    pub name: String,
    /// Its arguments after the executable, joined by spaces.
    #[serde(default)]
    pub args: String,
    /// CPU use since the host last sampled it, in percent of one core.
    pub cpu_percent: f32,
    /// Resident memory.
    pub memory_bytes: u64,
    /// How long it has run, measured on the host.
    pub running_secs: u64,
}

/// How much of the context window the last answer used, in tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ContextUse {
    pub used: u64,
    #[serde(default)]
    pub window: Option<u64>,
}

/// One message from server to client on the control connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerMsg {
    Reply { id: u64, body: Response },
    Push { push: ControlPush },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: String,
    pub description: String,
    pub status: String,
    #[serde(default)]
    pub kind: TaskKind,
    /// The `Agent`/`Task` tool call that launched it; its transcript nests under that call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
}

/// What a background task runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    Agent,
    Workflow,
    Shell,
    #[default]
    Other,
}

impl TaskKind {
    /// The SDK's `task_type`.
    #[must_use]
    pub fn from_sdk(task_type: &str) -> TaskKind {
        match task_type {
            "local_agent" => TaskKind::Agent,
            "local_workflow" => TaskKind::Workflow,
            "local_bash" => TaskKind::Shell,
            _ => TaskKind::Other,
        }
    }

    /// Claude is still working for the user while it runs, so the session reads `Running`.
    /// A shell (a dev server, a watcher) may run forever and does not.
    #[must_use]
    pub fn holds_turn(self) -> bool {
        matches!(self, TaskKind::Agent | TaskKind::Workflow)
    }
}

impl TaskInfo {
    /// A task still holds the session open while its status is not terminal.
    #[must_use]
    pub fn is_running(&self) -> bool {
        !matches!(
            self.status.as_str(),
            "completed" | "failed" | "killed" | "stopped" | "cancelled"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEvent {
    pub session: SessionId,
    pub seq: u64,
    pub at: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    pub kind: EventKind,
}

/// Account used by the running CLI. Only a seat ID is recorded in session history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionAccount {
    HostLogin,
    Seat(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum EventKind {
    UserPrompt {
        text: String,
        images: Vec<ImageId>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<FileRef>,
        /// Set when the owner did not write this prompt: Claude Code started the turn on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<PromptFrom>,
    },
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
        server: bool,
    },
    ToolResult {
        tool_use_id: String,
        content: Value,
        is_error: bool,
        structured: Option<Value>,
    },
    Subagent {
        parent_tool_use_id: String,
        event: Box<EventKind>,
    },
    Done {
        cost_usd: Option<f64>,
    },
    Error {
        message: String,
        kind: ErrorKind,
    },
    PermissionRequested {
        request_id: RequestId,
        /// The tool call it gates, to pair the request with its tool part.
        #[serde(default)]
        tool_use_id: Option<String>,
        tool_name: String,
        input: Value,
        decision_reason: Option<String>,
        suggestions: Option<Value>,
    },
    QuestionRequested {
        request_id: RequestId,
        questions: Value,
    },
    PlanRequested {
        request_id: RequestId,
        plan: String,
    },
    ElicitationRequested {
        request_id: RequestId,
        server: String,
        message: String,
        url: Option<String>,
        schema: Option<Value>,
    },
    RequestResolved {
        request_id: RequestId,
        by: String,
    },
    BackgroundTasks {
        tasks: Vec<TaskInfo>,
    },
    RateLimited {
        resets_at: Option<String>,
    },
    StatusChanged {
        status: SessionStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account: Option<SessionAccount>,
    },
    /// Live only, never logged: a piece of the text or thinking block Claude is writing now.
    /// `offset` is the block's byte length before `text`. It lasts until an event that
    /// `ends_draft` is logged; the block's own `Text`/`Thinking` event replaces it. Its `seq` is
    /// the last logged event's.
    Draft {
        block: DraftBlock,
        offset: u64,
        text: String,
    },
    /// Where the session stands, in under 40 words, from the CLI's `/recap`: made for an owner who was away when
    /// a turn ended. Not part of the conversation; the newest one stands until a later turn.
    Recap {
        text: String,
    },
    /// Claude's id for the assistant message logged just before, in Claude session `claude_session`: a point a
    /// child session can fork from. Not shown.
    ClaudeMessage {
        uuid: String,
        claude_session: String,
    },
    /// The first event of a fork or side chat's own: where it came from.
    ForkedFrom {
        session: SessionId,
        at: u64,
        kind: ChildKind,
    },
}

impl EventKind {
    /// Logging this event ends the `Draft` being streamed: the whole block arrived, or the turn
    /// moved on without it.
    #[must_use]
    pub fn ends_draft(&self) -> bool {
        matches!(
            self,
            EventKind::UserPrompt { .. }
                | EventKind::Text { .. }
                | EventKind::Thinking { .. }
                | EventKind::Done { .. }
                | EventKind::Error { .. }
        )
    }
}

/// The kind of block a `Draft` streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftBlock {
    Text,
    Thinking,
}
