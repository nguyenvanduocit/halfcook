//! The agents' tools as an MCP server over HTTP on loopback: `POST /mcp/{session}` acts as that
//! session of this host, `POST /mcp` as the host itself (clients that are not cove sessions).
use std::collections::HashMap;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use claude_code_agent::{SdkMcpServer, SdkTool, ToolDef, ToolResult};
use cove_proto::{
    AgentAddr, ChildKind, NewChild, PermissionMode, Priority, ProjectId, SessionId, SessionLink,
    SessionStatus,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use crate::agents::query::{Archived, LIMIT_MAX, PageRequest, ProjectQuery, SessionQuery};
use crate::agents::terminals::{TerminalAddr, WaitFor};
use crate::agents::{AgentError, Agents};
use crate::files::read_attachments;

/// MCP server name: Claude sees the tools as `mcp__cove__<tool>`.
pub const SERVER: &str = "cove";
/// Default and longest `wait`, in seconds.
const WAIT_DEFAULT_S: u64 = 60;
const WAIT_MAX_S: u64 = 600;
/// Most scrollback lines `terminal_screen` returns.
const SCROLLBACK_MAX: u32 = 10_000;
/// `terminal_wait`'s quiet time, and its default and longest wait, in milliseconds.
const QUIET_DEFAULT_MS: u64 = 500;
const TERMINAL_WAIT_DEFAULT_MS: u64 = 30_000;
const TERMINAL_WAIT_MAX_MS: u64 = 600_000;

fn arg<T: DeserializeOwned>(args: &Value, key: &str) -> Result<T, AgentError> {
    let v = args.get(key).cloned().unwrap_or(Value::Null);
    serde_json::from_value(v).map_err(|e| AgentError::BadInput(format!("argument {key}: {e}")))
}

fn opt<T: DeserializeOwned>(args: &Value, key: &str) -> Result<Option<T>, AgentError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => arg(args, key).map(Some),
    }
}

/// The session `key` names: a `<host>/<session>` address, or a `cove://` link resolved to one.
async fn addr(a: &Agents, args: &Value, key: &str) -> Result<AgentAddr, AgentError> {
    let s: String = arg(args, key)?;
    let bad = |e: cove_proto::AddrError| AgentError::BadInput(e.to_string());
    if SessionLink::is_link(&s) {
        return a.locate(&SessionLink::from_str(&s).map_err(bad)?).await;
    }
    AgentAddr::from_str(&s).map_err(bad)
}

/// The terminal `key` names: `<host>/<terminal>`.
fn terminal(args: &Value, key: &str) -> Result<TerminalAddr, AgentError> {
    arg::<String>(args, key)?.parse()
}

/// What ends a `terminal_wait`. Without `pattern`, it also ends after `QUIET_DEFAULT_MS` of quiet unless `quiet_ms`
/// says otherwise; with one, only an explicit `quiet_ms` does.
fn wait_for(args: &Value) -> Result<WaitFor, AgentError> {
    let pattern = opt::<String>(args, "pattern")?
        .map(|p| {
            regex::Regex::new(&p).map_err(|e| AgentError::BadInput(format!("argument pattern: {e}")))
        })
        .transpose()?;
    let quiet = match (opt::<u64>(args, "quiet_ms")?, &pattern) {
        (Some(ms), _) => Some(ms),
        (None, None) => Some(QUIET_DEFAULT_MS),
        (None, Some(_)) => None,
    };
    let timeout = opt::<u64>(args, "timeout_ms")?
        .unwrap_or(TERMINAL_WAIT_DEFAULT_MS)
        .clamp(1, TERMINAL_WAIT_MAX_MS);
    Ok(WaitFor {
        pattern,
        quiet: quiet.map(Duration::from_millis),
        timeout: Duration::from_millis(timeout),
    })
}

/// `archived`: `false` (default) hides archived sessions, `true` keeps only them, `"any"` keeps all.
fn archived(args: &Value) -> Result<Archived, AgentError> {
    match args.get("archived") {
        None | Some(Value::Null | Value::Bool(false)) => Ok(Archived::Exclude),
        Some(Value::Bool(true)) => Ok(Archived::Only),
        Some(Value::String(s)) if s == "any" => Ok(Archived::Include),
        Some(v) => Err(AgentError::BadInput(format!(
            "argument archived: expected true, false or \"any\", got {v}"
        ))),
    }
}

fn page_request(args: &Value) -> Result<PageRequest, AgentError> {
    Ok(PageRequest {
        limit: opt(args, "limit")?,
        cursor: opt(args, "cursor")?,
    })
}

fn out<T: Serialize>(r: Result<T, AgentError>) -> ToolResult {
    let value =
        r.and_then(|v| serde_json::to_value(v).map_err(|e| AgentError::BadInput(e.to_string())));
    tool_result(value)
}

fn tool_result(value: Result<Value, AgentError>) -> ToolResult {
    match value {
        Ok(v) => ToolResult::from_value(v),
        Err(e) => ToolResult::error(e.to_string()),
    }
}

fn def(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        input_schema: Some(
            json!({ "type": "object", "properties": properties, "required": required }),
        ),
        ..ToolDef::default()
    }
}

/// Registers one tool whose handler gets the agents, the caller's address and the arguments.
fn tool<F, Fut, T>(agents: &Agents, me: &AgentAddr, def: ToolDef, f: F) -> SdkTool
where
    F: Fn(Agents, AgentAddr, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<T, AgentError>> + Send + 'static,
    T: Serialize,
{
    let (agents, me) = (agents.clone(), me.clone());
    let f = Arc::new(f);
    SdkTool::new(def, move |args| {
        let (agents, me, f) = (agents.clone(), me.clone(), f.clone());
        async move { out(f(agents, me, args).await) }
    })
}

/// The `cove` tool server acting as `me`.
#[must_use]
pub fn tools(agents: &Agents, me: &AgentAddr) -> SdkMcpServer {
    let host = json!({ "type": "string", "description": "A cove host name, as `hosts` lists it" });
    let target = json!({ "type": "string", "description": "A session: its address <host>/<session>, or a link cove://hosts/<host-id>/sessions/<session>" });
    let hosts = json!({ "type": "array", "items": { "type": "string" }, "description": "Only these hosts; every host when omitted" });
    let status =
        json!({ "type": "string", "enum": ["idle", "running", "waiting_for_user", "stopped"] });
    let order = json!({ "type": "string", "enum": ["asc", "desc"] });
    let limit = json!({ "type": "integer", "minimum": 1, "maximum": LIMIT_MAX });
    let cursor = json!({ "type": "string", "description": "`next_cursor` of the previous page" });
    let term = json!({ "type": "string", "description": "A terminal: its address <host>/<terminal>, as `terminals` and `open_terminal` give it" });
    SdkMcpServer::new(SERVER)
        .tool(tool(
            agents,
            me,
            def("whoami", "Your own address (<host>/<session>), host, project and title.", json!({}), &[]),
            |a, me, _| async move { a.whoami(&me).await },
        ))
        .tool(tool(
            agents,
            me,
            def("hosts", "Every cove host: this one and the others found on the tailnet, with whether each answers.", json!({}), &[]),
            |a, _, _| async move { a.hosts().await },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "query_projects",
                "Projects of every cove host (or of `hosts`), with their host, id, name and path. `query` keeps those whose name or path contains it. Sorted by `sort` (host, name or path; default host) in `order` (asc or desc). Returns `limit` items (default 50, at most 500); pass `next_cursor` back as `cursor` for the next page. Hosts that did not answer are listed in `failed_hosts`.",
                json!({
                    "hosts": hosts, "query": { "type": "string" },
                    "sort": { "type": "string", "enum": ["host", "name", "path"] },
                    "order": order, "limit": limit, "cursor": cursor
                }),
                &[],
            ),
            |a, _, args| async move {
                let q = ProjectQuery {
                    text: opt(&args, "query")?,
                    sort: opt(&args, "sort")?.unwrap_or_default(),
                    order: opt(&args, "order")?,
                };
                a.query_projects(&opt::<Vec<String>>(&args, "hosts")?.unwrap_or_default(), &q, &page_request(&args)?).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "query_sessions",
                "Sessions of every cove host (or of `hosts`), each with its address (<host>/<session>), project, title, status, creation time and, on a side chat, its `parent`. Lists top-level sessions; `parent` (a session address) lists that session's side chats instead. Filters: `projects` (ids), `status`, `archived` (false: hide archived, the default; true: only archived; \"any\"), and `query` (a substring of the title or project name). Sorted by `sort` (created_at, title, status or host; default created_at) in `order` (default: newest first for created_at, asc otherwise). Returns `limit` items (default 50, at most 500); pass `next_cursor` back as `cursor` for the next page. Hosts that did not answer are listed in `failed_hosts`.",
                json!({
                    "hosts": hosts,
                    "projects": { "type": "array", "items": { "type": "string" } },
                    "status": { "type": "array", "items": status },
                    "archived": { "oneOf": [{ "type": "boolean" }, { "type": "string", "enum": ["any"] }] },
                    "query": { "type": "string" },
                    "parent": { "type": "string" },
                    "sort": { "type": "string", "enum": ["created_at", "title", "status", "host"] },
                    "order": order, "limit": limit, "cursor": cursor
                }),
                &[],
            ),
            |a, _, args| async move {
                let parent = match args.get("parent") {
                    Some(Value::String(_)) => Some(addr(&a, &args, "parent").await?),
                    _ => None,
                };
                let hosts = match &parent {
                    Some(p) => vec![p.host.clone()],
                    None => opt::<Vec<String>>(&args, "hosts")?.unwrap_or_default(),
                };
                let q = SessionQuery {
                    parent: parent.and_then(|p| p.session),
                    projects: opt::<Vec<String>>(&args, "projects")?
                        .unwrap_or_default()
                        .into_iter()
                        .map(ProjectId)
                        .collect(),
                    status: opt(&args, "status")?.unwrap_or_default(),
                    archived: archived(&args)?,
                    text: opt(&args, "query")?,
                    sort: opt(&args, "sort")?.unwrap_or_default(),
                    order: opt(&args, "order")?,
                };
                a.query_sessions(&hosts, &q, &page_request(&args)?).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "create_project",
                "Adds a project on a host: a folder sessions work in. With `create_dir`, the folder is created when missing.",
                json!({ "host": host, "name": { "type": "string" }, "path": { "type": "string" }, "create_dir": { "type": "boolean" } }),
                &["host", "name", "path"],
            ),
            |a, _, args| async move {
                let host: String = arg(&args, "host")?;
                let name: String = arg(&args, "name")?;
                let path: String = arg(&args, "path")?;
                let create_dir = opt(&args, "create_dir")?.unwrap_or(false);
                a.create_project(&host, &name, &path, create_dir).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "delete_project",
                "Deletes a project of a host with all its sessions and their history, and closes its terminals (their shells are hung up); the folder stays. Refused while one of its sessions is running or waiting for the user.",
                json!({ "host": host, "project": { "type": "string" } }),
                &["host", "project"],
            ),
            |a, _, args| async move {
                let host: String = arg(&args, "host")?;
                a.delete_project(&host, ProjectId(arg(&args, "project")?))
                    .await
                    .map(|()| json!({ "deleted": true }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "create_session",
                "Creates a session in a project of a host and returns its address. With `parent` (a session address) it starts from that session's conversation instead, on its host and in its project, with every tool, in the parent's folder: `kind` \"side_chat\" (the default) sits beside the parent and is archived and deleted with it; \"fork\" is a session of its own whose transcript holds the parent's conversation. Either knows the parent's conversation up to `parent_at` (a seq from the parent's transcript; default its latest point), including a turn still running. Side chats are listed by `query_sessions` with `parent`.",
                json!({
                    "host": host, "project": { "type": "string" }, "title": { "type": "string" },
                    "mode": { "type": "string", "enum": ["default", "accept_edits", "plan", "bypass_permissions"] },
                    "parent": { "type": "string" },
                    "parent_at": { "type": "integer", "minimum": 1 },
                    "kind": { "type": "string", "enum": ["side_chat", "fork"] }
                }),
                &[],
            ),
            |a, _, args| async move {
                let mode = opt::<PermissionMode>(&args, "mode")?.unwrap_or_default();
                let title = opt(&args, "title")?;
                let created = match args.get("parent") {
                    Some(Value::String(_)) => {
                        let parent = addr(&a, &args, "parent").await?;
                        let session = parent
                            .session
                            .clone()
                            .ok_or_else(|| AgentError::BadInput("`parent` must name a session".into()))?;
                        let child = NewChild {
                            session,
                            at: opt(&args, "parent_at")?,
                            kind: opt(&args, "kind")?.unwrap_or(ChildKind::SideChat),
                        };
                        a.create_session(&parent.host, ProjectId(String::new()), title, mode, Some(child)).await
                    }
                    _ => {
                        let host: String = arg(&args, "host")?;
                        let project = ProjectId(arg(&args, "project")?);
                        a.create_session(&host, project, title, mode, None).await
                    }
                };
                created.map(|addr| json!({ "address": addr.to_string() }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def("rename_session", "Sets a session's title.", json!({ "target": target, "title": { "type": "string" } }), &["target", "title"]),
            |a, _, args| async move {
                let title: String = arg(&args, "title")?;
                a.rename_session(&addr(&a, &args, "target").await?, &title).await.map(|()| json!({ "renamed": true }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def("archive_session", "Archives a session and its side chats: `query_sessions` hides them unless asked. They can still be messaged and read.", json!({ "target": target }), &["target"]),
            |a, _, args| async move { a.archive_session(&addr(&a, &args, "target").await?, true).await.map(|()| json!({ "archived": true })) },
        ))
        .tool(tool(
            agents,
            me,
            def("unarchive_session", "Restores an archived session.", json!({ "target": target }), &["target"]),
            |a, _, args| async move { a.archive_session(&addr(&a, &args, "target").await?, false).await.map(|()| json!({ "archived": false })) },
        ))
        .tool(tool(
            agents,
            me,
            def("delete_session", "Stops a session and deletes it with its history, and its side chats with it.", json!({ "target": target }), &["target"]),
            |a, _, args| async move { a.delete_session(&addr(&a, &args, "target").await?).await.map(|()| json!({ "deleted": true })) },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "send",
                "Sends a message to a session on any host. It arrives as a new prompt starting with `From: <your address>`, at once if the session is idle. Into a running turn it goes as `priority` says: `later` (default) waits until the turn ends, `next` goes into the turn and Claude reads it at its next step, `now` aborts the turn and starts on the message (prompts already queued stay queued). Returns only that it was accepted. With `watch`, you get notices as prompts (from your own host) until the session next has nothing running: when it finishes (with how its last turn closed, or one line when it already messaged you since your last notice), ends with an error, waits for an answer, stops, or its host's connection drops and comes back.",
                json!({
                    "to": target, "text": { "type": "string" }, "watch": { "type": "boolean" },
                    "priority": { "type": "string", "enum": ["later", "next", "now"], "description": "How the message enters a running turn; `later` when omitted" },
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Paths on your host to attach (absolute or ~/), at most 12 MB in total. They arrive as paths the receiver can read." }
                }),
                &["to", "text"],
            ),
            |a, me, args| async move {
                let to = addr(&a, &args, "to").await?;
                let text: String = arg(&args, "text")?;
                let watch = opt(&args, "watch")?.unwrap_or(false);
                let priority = opt::<Priority>(&args, "priority")?.unwrap_or_default();
                let files = read_attachments(&opt::<Vec<String>>(&args, "files")?.unwrap_or_default())?;
                a.send(&me, &to, &text, &files, priority, watch).await.map(|()| json!({ "accepted": true }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "self_improve",
                "Reports a problem with Cove itself (a cove tool or the Cove app misbehaving) to the agent that works on Cove's code: opens a new session in its project with your `text`, this host's log, metrics and your recent transcript attached, plus `files` (paths on your host), signed with your address so it can reply with `send`. Describe what you did, what you expected and what happened. Returns the new session's address.",
                json!({
                    "text": { "type": "string", "description": "What went wrong, in your own words" },
                    "title": { "type": "string", "description": "A short title; the first line of `text` when omitted" },
                    "files": { "type": "array", "items": { "type": "string" }, "description": "Paths on your host to attach (absolute or ~/)" }
                }),
                &["text"],
            ),
            |a, me, args| async move {
                let text: String = arg(&args, "text")?;
                let files = opt::<Vec<String>>(&args, "files")?.unwrap_or_default();
                a.self_improve(&me, &text, opt(&args, "title")?, &files)
                    .await
                    .map(|addr| json!({ "address": addr.to_string() }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "restart_host",
                "Restarts cove-host on `host` (this host when omitted), so a newly installed cove-host takes over. It runs its program again; every Claude process on it keeps running and its turn goes on (macOS, Linux), yours too when it is your host, unless the host's owner turned that off in its settings. `fresh: true` stops them instead, for a Claude Code that must start again (a new `claude` version, changed MCP config or environment); a host on Windows or one that predates this always stops them. Once it is back it sends you a message with the old and new pid and the program it now runs; every session it cut off mid-turn is told to continue. Returns as soon as the host accepted.",
                json!({ "host": host, "fresh": { "type": "boolean", "description": "Stop every Claude process instead of keeping it running." } }),
                &[],
            ),
            |a, me, args| async move {
                let host = match opt::<String>(&args, "host")? {
                    Some(h) => h,
                    None => a.self_name().await?,
                };
                let fresh = opt::<bool>(&args, "fresh")?.unwrap_or(false);
                a.restart_host(&me, &host, fresh).await.map(|()| json!({ "restarting": host }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "watch",
                "Watches a session on any host until `unwatch`: you get a notice as a prompt (from your own host) each time it finishes (with how its last turn closed, or one line when it already messaged you since your last notice), ends with an error, waits for an answer or stops, and when its host's connection drops and comes back. Watching again replaces the earlier watch. Returns the session's status now.",
                json!({ "target": target }),
                &["target"],
            ),
            |a, me, args| async move { a.watch(&me, &addr(&a, &args, "target").await?).await },
        ))
        .tool(tool(
            agents,
            me,
            def("unwatch", "Stops watching a session. `stopped` is false when you were not watching it.", json!({ "target": target }), &["target"]),
            |a, me, args| async move { a.unwatch(&me, &addr(&a, &args, "target").await?).map(|stopped| json!({ "stopped": stopped })) },
        ))
        .tool(tool(
            agents,
            me,
            def("status", "A session's status (idle, running, waiting_for_user, stopped), title and project.", json!({ "target": target }), &["target"]),
            |a, _, args| async move { a.status(&addr(&a, &args, "target").await?).await },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "wait",
                "Returns when the session's status is one of `until` (default: anything but running), or after `timeout_s` seconds (default 60, at most 600).",
                json!({
                    "target": target,
                    "until": { "type": "array", "items": status },
                    "timeout_s": { "type": "integer", "minimum": 1 }
                }),
                &["target"],
            ),
            |a, _, args| async move {
                let target = addr(&a, &args, "target").await?;
                let until = opt::<Vec<SessionStatus>>(&args, "until")?.unwrap_or_default();
                let secs = opt::<u64>(&args, "timeout_s")?.unwrap_or(WAIT_DEFAULT_S).clamp(1, WAIT_MAX_S);
                a.wait(&target, until, Duration::from_secs(secs)).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def("result", "The assistant text of a session's last turn.", json!({ "target": target }), &["target"]),
            |a, _, args| async move { a.result(&addr(&a, &args, "target").await?).await },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "transcript",
                "A session's recent turns as text. Pass the returned `before_seq` back for older turns.",
                json!({ "target": target, "turns": { "type": "integer", "minimum": 1 }, "before_seq": { "type": "integer" } }),
                &["target"],
            ),
            |a, _, args| async move {
                let turns = opt::<u32>(&args, "turns")?.unwrap_or(1).max(1);
                a.transcript(&addr(&a, &args, "target").await?, turns, opt(&args, "before_seq")?).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "terminals",
                "The terminals of every cove host (or of `host`), of every project (or of `project`), each with its address (<host>/<terminal>), project, title, folder, status and creation time. They are the terminals people see in a project's sidebar. Hosts that did not answer are listed in `failed_hosts`.",
                json!({ "host": host, "project": { "type": "string" } }),
                &[],
            ),
            |a, _, args| async move {
                a.terminals(opt(&args, "host")?, opt::<String>(&args, "project")?.map(ProjectId)).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "open_terminal",
                "Opens a terminal in a project of a host: a login shell in the project's folder, or in `folder` (absolute, or relative to the project's folder). Returns its address. It shows in the project's sidebar like any terminal: people can watch it and type along, and it runs until `close_terminal` or until someone closes it.",
                json!({ "host": host, "project": { "type": "string" }, "folder": { "type": "string" } }),
                &["host", "project"],
            ),
            |a, _, args| async move {
                let host: String = arg(&args, "host")?;
                let project = ProjectId(arg(&args, "project")?);
                a.open_terminal(&host, project, opt(&args, "folder")?)
                    .await
                    .map(|addr| json!({ "address": addr.to_string() }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "terminal_input",
                "Types into a terminal: `text` as typed (a \\n is Enter), then `keys` by name: enter, tab, esc, backspace, up, down, left, right, home, end, pageup, pagedown, delete, ctrl-<letter>, alt-<character>. Keys are sent the way the program in the terminal expects them. Returns as soon as the input is written; read the result with `terminal_wait` or `terminal_screen`. Refused once the shell has ended.",
                json!({
                    "terminal": term,
                    "text": { "type": "string" },
                    "keys": { "type": "array", "items": { "type": "string" } }
                }),
                &["terminal"],
            ),
            |a, _, args| async move {
                let target = terminal(&args, "terminal")?;
                let keys = opt::<Vec<String>>(&args, "keys")?
                    .unwrap_or_default()
                    .iter()
                    .map(|k| crate::agents::terminals::key(k))
                    .collect::<Result<Vec<_>, _>>()?;
                let text = opt(&args, "text")?.unwrap_or_default();
                a.terminal_input(&target, text, keys).await.map(|()| json!({ "typed": true }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "terminal_screen",
                "A terminal's screen as text: `lines` (trailing blanks trimmed), the `cursor` (its line in `lines` and its column), the `title`, the shell's folder (`cwd`), `status`, and the size (`cols`, `rows`). `scrollback` adds up to that many lines from above the screen (default 0, at most 10000). `seq` changes whenever output arrives.",
                json!({ "terminal": term, "scrollback": { "type": "integer", "minimum": 0, "maximum": SCROLLBACK_MAX } }),
                &["terminal"],
            ),
            |a, _, args| async move {
                let target = terminal(&args, "terminal")?;
                let scrollback = opt::<u32>(&args, "scrollback")?.unwrap_or(0).min(SCROLLBACK_MAX);
                a.terminal_screen(&target, scrollback).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "terminal_wait",
                "Waits on a terminal, then answers like `terminal_screen` plus `reason`: `matched` when the screen's lines as `terminal_screen` gives them (trailing blanks trimmed), joined by newlines, match the regular expression `pattern`; `quiet` when no output came for `quiet_ms` milliseconds, counted from the start of the call, so a command slow to print can end the wait (default 500 without `pattern`; with `pattern` there is no default: the wait ends on a match, the shell's exit or the timeout unless `quiet_ms` is given); `exited` when the shell ended; `timeout` after `timeout_ms` (default 30000, at most 600000). The screen includes the echo of what was typed and earlier output, so write a `pattern` that only the new output matches.",
                json!({
                    "terminal": term,
                    "pattern": { "type": "string" },
                    "quiet_ms": { "type": "integer", "minimum": 0 },
                    "timeout_ms": { "type": "integer", "minimum": 1, "maximum": TERMINAL_WAIT_MAX_MS }
                }),
                &["terminal"],
            ),
            |a, _, args| async move {
                let target = terminal(&args, "terminal")?;
                a.terminal_wait(&target, &wait_for(&args)?).await
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "terminal_processes",
                "A terminal's shell (depth 0) and every process under it: pid, depth, name, args, CPU, memory and how long each has run.",
                json!({ "terminal": term }),
                &["terminal"],
            ),
            |a, _, args| async move {
                a.terminal_processes(&terminal(&args, "terminal")?).await.map(|p| json!({ "processes": p }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def(
                "kill_terminal_process",
                "Ends a process under a terminal's shell: SIGTERM, then a kill after 5 seconds (Windows terminates it). Refused for the shell itself (close the terminal instead) and for a pid that is not under it.",
                json!({ "terminal": term, "pid": { "type": "integer", "minimum": 1 } }),
                &["terminal", "pid"],
            ),
            |a, me, args| async move {
                let target = terminal(&args, "terminal")?;
                a.kill_terminal_process(&me, &target, arg(&args, "pid")?).await.map(|()| json!({ "killed": true }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def("close_terminal", "Closes a terminal: its shell is hung up and it leaves the sidebar.", json!({ "terminal": term }), &["terminal"]),
            |a, me, args| async move {
                a.close_terminal(&me, &terminal(&args, "terminal")?).await.map(|()| json!({ "closed": true }))
            },
        ))
        .tool(tool(
            agents,
            me,
            def("interrupt", "Stops a session's running turn. Its queued prompts, including messages others sent it, are dropped.", json!({ "target": target }), &["target"]),
            |a, _, args| async move { a.interrupt(&addr(&a, &args, "target").await?).await.map(|()| json!({ "interrupted": true })) },
        ))
}

#[derive(Clone)]
struct Endpoint {
    agents: Agents,
    /// One server per caller address, so `notifications/cancelled` reaches the call it names.
    servers: Arc<Mutex<HashMap<AgentAddr, SdkMcpServer>>>,
}

impl Endpoint {
    fn server(&self, me: &AgentAddr) -> SdkMcpServer {
        let mut servers = self
            .servers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        servers
            .entry(me.clone())
            .or_insert_with(|| tools(&self.agents, me))
            .clone()
    }

    async fn answer(&self, me: AgentAddr, message: Value) -> Response {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        tracing::debug!(%me, method, "mcp request");
        let reply = self.server(&me).handle(&message).await;
        if message.get("id").is_none() {
            return StatusCode::ACCEPTED.into_response();
        }
        Json(reply).into_response()
    }
}

async fn host_route(State(ep): State<Endpoint>, Json(message): Json<Value>) -> Response {
    match ep.agents.self_name().await {
        Ok(host) => {
            ep.answer(
                AgentAddr {
                    host,
                    session: None,
                },
                message,
            )
            .await
        }
        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
    }
}

async fn session_route(
    State(ep): State<Endpoint>,
    Path(session): Path<String>,
    Json(message): Json<Value>,
) -> Response {
    let host = match ep.agents.self_name().await {
        Ok(h) => h,
        Err(e) => return (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
    };
    let me = AgentAddr {
        host,
        session: Some(SessionId(session)),
    };
    match ep.agents.status(&me).await {
        Ok(_) => ep.answer(me, message).await,
        Err(AgentError::NotFound(m)) => (StatusCode::NOT_FOUND, m).into_response(),
        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
    }
}

/// Whether `host` (a `Host` header, or the authority of an `Origin`) names this machine's loopback.
fn is_loopback(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.split(':').next().unwrap_or(""),
    };
    matches!(name, "127.0.0.1" | "localhost" | "::1")
}

/// Refuses requests a web page could send after rebinding a name to 127.0.0.1: a `Host` that is not
/// loopback, or an `Origin` that is not. Local programs (Claude Code, curl) send neither.
fn local_request(headers: &axum::http::HeaderMap) -> bool {
    let header = |name| headers.get(name).and_then(|v| v.to_str().ok());
    let host_ok = header("host").is_none_or(is_loopback);
    let origin_ok = header("origin").is_none_or(|o| {
        o.split_once("://")
            .is_some_and(|(_, rest)| is_loopback(rest.trim_end_matches('/')))
    });
    host_ok && origin_ok
}

async fn local_only(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    if !local_request(req.headers()) {
        return (
            StatusCode::FORBIDDEN,
            "only local programs may use this endpoint",
        )
            .into_response();
    }
    next.run(req).await
}

/// Logs every HTTP request with its answer, including ones refused before a handler runs.
async fn log_request(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let (method, path) = (req.method().clone(), req.uri().path().to_owned());
    let resp = next.run(req).await;
    tracing::debug!(%method, path, status = resp.status().as_u16(), "mcp http");
    resp
}

/// Binds the endpoint's listener, so its address is known before the daemon starts sessions.
pub async fn bind(addr: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(addr).await
}

/// Serves the endpoint on `listener`; returns the bound address and the server task.
pub fn serve(
    listener: tokio::net::TcpListener,
    agents: Agents,
) -> std::io::Result<(SocketAddr, JoinHandle<()>)> {
    let ep = Endpoint {
        agents,
        servers: Arc::new(Mutex::new(HashMap::new())),
    };
    let app = axum::Router::new()
        .route("/mcp", post(host_route))
        .route("/mcp/{session}", post(session_route))
        .with_state(ep)
        .layer(axum::middleware::from_fn(local_only))
        .layer(axum::middleware::from_fn(log_request));
    let bound = listener.local_addr()?;
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(error = %e, "the agents' MCP endpoint stopped");
        }
    });
    tracing::info!(%bound, "agents' MCP endpoint listening");
    Ok((bound, task))
}
