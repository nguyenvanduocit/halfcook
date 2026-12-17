//! Pure helpers behind the read tools: a session's events as text, and the wait predicate.
use cove_proto::{EventKind, SessionEvent, SessionStatus};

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

/// How the last turn ended: its assistant text and its errors (as `error: …`), in order.
#[must_use]
pub fn turn_outcome(events: &[SessionEvent]) -> String {
    let start = events
        .iter()
        .rposition(|e| matches!(e.kind, EventKind::UserPrompt { .. }))
        .map_or(0, |i| i + 1);
    events
        .iter()
        .skip(start)
        .filter_map(|e| match &e.kind {
            EventKind::Text { text } => Some(text.clone()),
            EventKind::Error { message, .. } => Some(format!("error: {message}")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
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
