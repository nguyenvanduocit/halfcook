//! Claude Code SDK events → cove wire events.
use claude_code_agent::{AgentEvent, TurnErrorKind};
use cove_proto::{ErrorKind, EventKind, TaskInfo, TaskKind};
use serde_json::Value;

/// The wire event for an SDK event, or `None` for events clients do not show.
/// `host` names this machine in messages that tell the owner where to act.
#[must_use]
pub fn map_event(e: &AgentEvent, host: &str) -> Option<EventKind> {
    Some(match e {
        AgentEvent::Text(text) => EventKind::Text { text: text.clone() },
        AgentEvent::Thinking(text) => EventKind::Thinking { text: text.clone() },
        AgentEvent::ToolUse {
            id,
            name,
            input,
            server,
        } => EventKind::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
            server: *server,
        },
        AgentEvent::ToolResult {
            tool_use_id,
            content,
            is_error,
            structured,
        } => EventKind::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: content.clone(),
            is_error: *is_error,
            structured: structured.clone(),
        },
        AgentEvent::Subagent {
            parent_tool_use_id,
            event,
        } => EventKind::Subagent {
            parent_tool_use_id: parent_tool_use_id.clone(),
            event: Box::new(map_event(event, host)?),
        },
        AgentEvent::BackgroundTasks(tasks) => EventKind::BackgroundTasks {
            tasks: tasks
                .iter()
                .filter(|t| t.ambient != Some(true))
                .map(|t| TaskInfo {
                    id: t.task_id.clone(),
                    description: t.description.clone(),
                    status: "running".into(),
                    kind: TaskKind::from_sdk(&t.task_type),
                    // Known from `task_started`; the session fills it in.
                    tool_use_id: None,
                })
                .collect(),
        },
        AgentEvent::Other { kind, data } if kind == "rate_limit_event" => {
            let info = &data["rate_limit_info"];
            if info["status"] != "rejected" {
                return None;
            }
            EventKind::RateLimited {
                resets_at: reset_time(info),
            }
        }
        AgentEvent::Done(result) => EventKind::Done {
            cost_usd: result.total_cost_usd,
        },
        AgentEvent::Error(err)
            if (err.kind == TurnErrorKind::Api && is_auth_failure(&err.message))
                || err
                    .message
                    .to_ascii_lowercase()
                    .contains("oauth token revoked") =>
        {
            EventKind::Error {
                kind: ErrorKind::AuthExpired,
                message: format!("Claude login expired: run `claude login` on {host}"),
            }
        }
        AgentEvent::Error(err) => EventKind::Error {
            kind: ErrorKind::Generic,
            message: err.message.clone(),
        },
        _ => return None,
    })
}

/// The wire event for the end of a turn the owner stopped. The CLI ends an interrupted turn with an
/// `error_during_execution` result, which is the outcome the owner asked for, so it ends as `Done`.
#[must_use]
pub fn map_stopped_turn_end(e: &AgentEvent) -> Option<EventKind> {
    match e {
        AgentEvent::Error(err) if err.kind == TurnErrorKind::Execution => Some(EventKind::Done {
            cost_usd: err.result.as_ref().and_then(|r| r.total_cost_usd),
        }),
        _ => None,
    }
}

/// The CLI reports an expired or missing login as an API error whose text asks for `/login`.
fn is_auth_failure(message: &str) -> bool {
    let m = message.to_ascii_lowercase();
    [
        "authentication_failed",
        "/login",
        "invalid api key",
        "oauth token has expired",
    ]
    .iter()
    .any(|s| m.contains(s))
}

fn reset_time(info: &Value) -> Option<String> {
    let v = ["resetsAt", "resets_at"]
        .iter()
        .map(|k| &info[*k])
        .find(|v| !v.is_null())?;
    if let Some(s) = v.as_str() {
        return Some(s.to_owned());
    }
    let t = time::OffsetDateTime::from_unix_timestamp(v.as_i64()?).ok()?;
    t.format(&time::format_description::well_known::Rfc3339)
        .ok()
}
