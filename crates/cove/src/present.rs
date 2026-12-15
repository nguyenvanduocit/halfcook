//! What the client shows for wire data, and the answers it sends back (pure).
use std::collections::BTreeMap;

use cove_proto::{ErrorKind, PermissionMode, SessionStatus};
use serde_json::Value;

/// One option of an AskUserQuestion question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub description: String,
}

/// One question of an AskUserQuestion call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub question: String,
    pub header: String,
    pub options: Vec<Choice>,
    pub multi: bool,
}

/// What the user picked for one question: option labels, and free text typed under "Other".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Picked {
    pub labels: Vec<String>,
    pub other: String,
}

impl Picked {
    /// Picks or unpicks `label`; a single-choice question keeps only the last pick.
    pub fn toggle(&mut self, label: &str, multi: bool) {
        if let Some(pos) = self.labels.iter().position(|l| l == label) {
            self.labels.remove(pos);
        } else {
            if !multi {
                self.labels.clear();
            }
            self.labels.push(label.to_owned());
        }
    }
}

/// The questions of a `QuestionRequested` event (AskUserQuestion's `questions` array).
#[must_use]
pub fn questions(v: &Value) -> Vec<Question> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_owned();
    v.as_array()
        .map(|qs| {
            qs.iter()
                .map(|q| Question {
                    question: s(q, "question"),
                    header: s(q, "header"),
                    options: q
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|os| os.iter().map(|o| Choice { label: s(o, "label"), description: s(o, "description") }).collect())
                        .unwrap_or_default(),
                    multi: q.get("multiSelect").and_then(Value::as_bool).unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `AnswerQuestion.answers`: question text → the chosen labels in option order, then the "Other" text, joined
/// by ", ". A question with nothing chosen is left out.
#[must_use]
pub fn answers(qs: &[Question], picked: &[Picked]) -> BTreeMap<String, String> {
    qs.iter()
        .zip(picked)
        .filter_map(|(q, p)| {
            let mut chosen: Vec<&str> =
                q.options.iter().map(|o| o.label.as_str()).filter(|l| p.labels.iter().any(|c| c == l)).collect();
            let other = p.other.trim();
            if !other.is_empty() {
                chosen.push(other);
            }
            (!chosen.is_empty()).then(|| (q.question.clone(), chosen.join(", ")))
        })
        .collect()
}

/// A session status as a glyph and a word, so it reads without color.
#[must_use]
pub fn status_mark(s: SessionStatus) -> (&'static str, &'static str) {
    match s {
        SessionStatus::Idle => ("○", "idle"),
        SessionStatus::Running => ("●", "running"),
        SessionStatus::WaitingForUser => ("◆", "waiting"),
        SessionStatus::Stopped => ("■", "stopped"),
    }
}

/// The one-line summary shown beside a tool's name.
#[must_use]
pub fn tool_summary(name: &str, input: &Value) -> String {
    let key = match name {
        "Bash" => "command",
        "Read" | "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => "file_path",
        "Grep" | "Glob" => "pattern",
        "Task" | "Agent" => "description",
        "WebFetch" => "url",
        "WebSearch" => "query",
        _ => "",
    };
    let text = input
        .get(key)
        .and_then(Value::as_str)
        .or_else(|| input.as_object().and_then(|o| o.values().find_map(Value::as_str)))
        .unwrap_or_default();
    cut(text.lines().next().unwrap_or_default(), 100)
}

/// A tool result's text: a string, or the text blocks of a content array, else the JSON.
#[must_use]
pub fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| b.get("text").and_then(Value::as_str).map_or_else(|| b.to_string(), str::to_owned))
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// What the user can do about an error, by kind.
#[must_use]
pub fn error_action(kind: ErrorKind, host: &str) -> Option<String> {
    match kind {
        ErrorKind::Generic => None,
        ErrorKind::AuthExpired => Some(format!("Run `claude login` on {host}, then send again.")),
        ErrorKind::RateLimited => Some("Rate limited: send again after the reset time.".to_owned()),
        ErrorKind::Disk => Some(format!("The disk on {host} is full: free space, then send again.")),
        ErrorKind::ProjectMissing => Some(format!("The project folder is missing on {host}: restore it or remove the project.")),
        ErrorKind::OpenElsewhere => {
            Some("Another claude process has this session open: close it, or continue there with the command above.".to_owned())
        }
    }
}

/// Permission modes as the mode select lists them: wire value, label.
pub const MODES: [(PermissionMode, &str, &str); 4] = [
    (PermissionMode::Default, "default", "Ask before edits"),
    (PermissionMode::AcceptEdits, "acceptEdits", "Accept edits"),
    (PermissionMode::Plan, "plan", "Plan"),
    (PermissionMode::BypassPermissions, "bypassPermissions", "Bypass permissions"),
];

/// The mode a select value names.
#[must_use]
pub fn mode_of(value: &str) -> Option<PermissionMode> {
    MODES.iter().find(|(_, v, _)| *v == value).map(|(m, _, _)| *m)
}

/// The client's Tailscale node name for a machine name: `cove-<machine>`, lowercased, other characters as `-`.
#[must_use]
pub fn client_node_name(machine: &str) -> String {
    let m: String = machine
        .trim()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
        .collect();
    format!("cove-{}", m.trim_matches('-'))
}

/// `s` cut to at most `max` characters, with an ellipsis when cut.
#[must_use]
pub fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", s.get(..at).unwrap_or_default()),
        None => s.to_owned(),
    }
}

/// A folder's last component: the default project name for it.
#[must_use]
pub fn folder_name(path: &str) -> String {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or_default().to_owned()
}

/// The path of sub-folder `name` of `parent`.
#[must_use]
pub fn child_path(parent: &str, name: &str) -> String {
    if parent.ends_with('/') { format!("{parent}{name}") } else { format!("{parent}/{name}") }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn question_answers_join_labels() {
        let qs = questions(&json!([
            {"question": "Which db?", "header": "DB", "multiSelect": false,
             "options": [{"label": "Postgres", "description": "sql"}, {"label": "Mongo", "description": "doc"}]},
            {"question": "Which features?", "header": "F", "multiSelect": true,
             "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}, {"label": "C", "description": ""}]},
            {"question": "Skipped?", "header": "S", "multiSelect": false, "options": [{"label": "x", "description": ""}]}
        ]));
        assert_eq!(qs.len(), 3);
        assert!(qs[1].multi && !qs[0].multi);
        let mut db = Picked::default();
        db.toggle("Postgres", false);
        db.toggle("Mongo", false);
        let mut f = Picked::default();
        f.toggle("C", true);
        f.toggle("A", true);
        f.other = " D ".into();
        let a = answers(&qs, &[db, f, Picked::default()]);
        assert_eq!(a.len(), 2);
        assert_eq!(a["Which db?"], "Mongo");
        assert_eq!(a["Which features?"], "A, C, D");
    }

    #[test]
    fn summaries_and_names() {
        assert_eq!((folder_name("/Users/me/code/cove/"), child_path("/", "tmp"), child_path("/tmp", "a")), ("cove".to_owned(), "/tmp".to_owned(), "/tmp/a".to_owned()));
        assert_eq!(tool_summary("Bash", &json!({"command": "ls -la\nrm x"})), "ls -la");
        assert_eq!(tool_summary("Edit", &json!({"file_path": "/a/b.rs", "old_string": "x"})), "/a/b.rs");
        assert_eq!(tool_summary("mcp__x__y", &json!({"q": "hello"})), "hello");
        assert_eq!(cut("abcdef", 3), "abc…");
        assert_eq!(client_node_name("Work-MacBook-Air"), "cove-work-macbook-air");
        assert_eq!(result_text(&json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}])), "a\nb");
        assert_eq!(mode_of("acceptEdits"), Some(PermissionMode::AcceptEdits));
    }
}
