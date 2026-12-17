//! Pure helpers behind the read tools: a session's events as text, what a watch notice says, and the wait predicate.
use cove_proto::{EventKind, SessionEvent, SessionId, SessionStatus};
use serde_json::Value;

use super::notice::Outcome;

/// The `send` tool as Claude names it: `mcp__<server>__<tool>` with `crate::mcp::SERVER`.
const SEND_TOOL: &str = "mcp__cove__send";

/// The assistant text of the last turn: every `Text` after the last `UserPrompt`, one per line.
#[must_use]
pub fn last_result(events: &[SessionEvent]) -> String {
    let start = events
        .iter()
        .rposition(|e| matches!(e.kind, EventKind::UserPrompt { .. }))
        .map_or(0, |i| i + 1);
    events
        .iter()
        .skip(start)
        .filter_map(|e| match &e.kind {
            EventKind::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a notice tells `watcher` about `window`, the watched session's events since the watcher's last notice:
/// `Sent` when they hold a `send` to `watcher` that went through, else how its last turn closed: the assistant text
/// after that turn's last tool call, then the turn's errors. Turns before it in the window (another prompt queued
/// ahead) are not the watcher's to read.
#[must_use]
pub fn notice_outcome(window: &[SessionEvent], watcher: &SessionId) -> Outcome {
    let sent = window.iter().any(|e| match &e.kind {
        EventKind::ToolUse { id, name, input, .. } if name == SEND_TOOL && names(input, watcher) => {
            window.iter().any(|r| {
                matches!(&r.kind, EventKind::ToolResult { tool_use_id, is_error: false, .. } if tool_use_id == id)
            })
        }
        _ => false,
    });
    if sent {
        return Outcome::Sent;
    }
    let after = |is: fn(&EventKind) -> bool| {
        window
            .iter()
            .rposition(|e| is(&e.kind))
            .map_or(0, |i| i + 1)
    };
    let turn = after(|k| matches!(k, EventKind::UserPrompt { .. }));
    let closing_at = turn.max(after(|k| matches!(k, EventKind::ToolUse { .. })));
    let closing = window
        .iter()
        .skip(closing_at)
        .filter_map(|e| match &e.kind {
            EventKind::Text { text } => Some(text.clone()),
            _ => None,
        });
    let errors = window.iter().skip(turn).filter_map(|e| match &e.kind {
        EventKind::Error { message, .. } => Some(format!("error: {message}")),
        _ => None,
    });
    Outcome::Closing(closing.chain(errors).collect::<Vec<_>>().join("\n"))
}

/// Whether a `send` call's input is addressed to session `to`. Session ids are unique across hosts, so its id ending
/// the address or link is enough. An input cut to the start of its JSON text (`cove_proto::cap_fields`) is searched.
fn names(input: &Value, to: &SessionId) -> bool {
    match input.get("to") {
        Some(Value::String(addr)) => addr.trim_end_matches('/').ends_with(to.0.as_str()),
        _ => matches!(input, Value::String(cut) if cut.contains(to.0.as_str())),
    }
}

/// The conversation as `role: text` lines: prompts, assistant text, tool calls and errors.
#[must_use]
pub fn transcript(events: &[SessionEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::UserPrompt {
                text, from: None, ..
            } => Some(format!("user: {text}")),
            EventKind::UserPrompt {
                text,
                from: Some(from),
                ..
            } => Some(format!("{}: {text}", from.label())),
            EventKind::Text { text } => Some(format!("assistant: {text}")),
            EventKind::ToolUse { name, .. } => Some(format!("tool: {name}")),
            EventKind::Error { message, .. } => Some(format!("error: {message}")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether `status` is one a waiter asked for; an empty `until` means "anything but Running".
#[must_use]
pub fn reached(status: SessionStatus, until: &[SessionStatus]) -> bool {
    if until.is_empty() {
        status != SessionStatus::Running
    } else {
        until.contains(&status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cove_proto::{EventKind, SessionEvent, SessionId, SessionStatus};
    use serde_json::json;

    fn ev(seq: u64, kind: EventKind) -> SessionEvent {
        SessionEvent {
            session: SessionId("s".into()),
            seq,
            at: String::new(),
            truncated: false,
            kind,
        }
    }

    fn prompt(t: &str) -> EventKind {
        EventKind::UserPrompt {
            text: t.into(),
            images: vec![],
            files: vec![],
            from: None,
        }
    }

    fn text(t: &str) -> EventKind {
        EventKind::Text { text: t.into() }
    }

    fn tool(name: &str) -> EventKind {
        EventKind::ToolUse {
            id: "t".into(),
            name: name.into(),
            input: json!({}),
            server: false,
        }
    }

    #[test]
    fn last_result_joins_text_after_last_prompt() {
        let events = [
            ev(1, prompt("old")),
            ev(2, text("stale")),
            ev(3, prompt("new")),
            ev(4, text("a")),
            ev(5, tool("Bash")),
            ev(6, text("b")),
            ev(7, EventKind::Done { cost_usd: None }),
        ];
        assert_eq!(last_result(&events), "a\nb");
    }

    #[test]
    fn notice_outcome_counts_only_a_send_that_reached_the_watcher() {
        let watcher = SessionId("01AAAAAAAAAAAAAAAAAAAAAAAA".into());
        let send = |id: &str| EventKind::ToolUse {
            id: id.into(),
            name: SEND_TOOL.into(),
            input: json!({ "to": "cove://hosts/h-01/sessions/01AAAAAAAAAAAAAAAAAAAAAAAA", "text": "reply" }),
            server: false,
        };
        let result = |id: &str, is_error: bool| EventKind::ToolResult {
            tool_use_id: id.into(),
            content: json!("ok"),
            is_error,
            structured: None,
        };
        let failed = [
            ev(1, prompt("From: A\n\nquestion")),
            ev(2, text("Writing it:")),
            ev(3, send("s1")),
            ev(4, result("s1", true)),
            ev(5, text("answer")),
        ];
        assert_eq!(
            notice_outcome(&failed, &watcher),
            Outcome::Closing("answer".into())
        );
        let sent = [
            ev(1, send("s2")),
            ev(2, result("s2", false)),
            ev(3, text("summary for my user")),
        ];
        assert_eq!(notice_outcome(&sent, &watcher), Outcome::Sent);
    }

    #[test]
    fn transcript_labels_roles() {
        let events = [ev(1, prompt("hi")), ev(2, text("yo")), ev(3, tool("Read"))];
        assert_eq!(transcript(&events), "user: hi\nassistant: yo\ntool: Read");
    }

    #[test]
    fn reached() {
        assert!(super::reached(SessionStatus::Idle, &[]));
        assert!(!super::reached(SessionStatus::Running, &[]));
        assert!(super::reached(
            SessionStatus::Running,
            &[SessionStatus::Running]
        ));
        assert!(!super::reached(
            SessionStatus::Idle,
            &[SessionStatus::Stopped]
        ));
    }
}
