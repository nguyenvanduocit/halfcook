//! JSON codec: one WebSocket text message = one JSON value.
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

use serde_json::Value;

use crate::msg::{EventKind, SessionEvent};

/// Largest message either side sends or accepts.
pub const MAX_MESSAGE: usize = 16 * 1024 * 1024;
/// Most raw bytes of files and images one message carries together. Base64 makes 11 MiB about 14.7 MiB, which leaves
/// [`MAX_MESSAGE`] room for the prompt text and the JSON around it.
pub const FILE_BUDGET: usize = 11 * 1024 * 1024;
/// Most files one message carries.
pub const MAX_FILES: usize = 20;
/// Largest string or JSON field kept in an event; longer ones are cut.
pub const MAX_FIELD: usize = 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("message is {0} bytes, over the {MAX_MESSAGE} byte limit")]
    TooLarge(usize),
    #[error("invalid message: {0}")]
    Json(#[from] serde_json::Error),
}

pub fn encode<T: Serialize>(msg: &T) -> Result<String, CodecError> {
    let text = serde_json::to_string(msg)?;
    if text.len() > MAX_MESSAGE {
        return Err(CodecError::TooLarge(text.len()));
    }
    Ok(text)
}

pub fn decode<T: DeserializeOwned>(text: &str) -> Result<T, CodecError> {
    if text.len() > MAX_MESSAGE {
        return Err(CodecError::TooLarge(text.len()));
    }
    Ok(serde_json::from_str(text)?)
}

/// A list of events, leaving out each one this build cannot read (a kind a newer host added), as the live event
/// stream does: one unknown event costs only itself, not the whole list.
pub(crate) fn known_events<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<SessionEvent>, D::Error> {
    Ok(Vec::<Value>::deserialize(d)?
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

/// Cuts every string or JSON field of `ev` longer than `max` bytes and marks the event truncated.
pub fn cap_fields(ev: &mut SessionEvent, max: usize) {
    if cap_kind(&mut ev.kind, max) {
        ev.truncated = true;
    }
}

fn cap_kind(kind: &mut EventKind, max: usize) -> bool {
    match kind {
        EventKind::UserPrompt { text, .. }
        | EventKind::Text { text }
        | EventKind::Thinking { text }
        | EventKind::Draft { text, .. }
        | EventKind::Recap { text }
        | EventKind::Error { message: text, .. }
        | EventKind::PlanRequested { plan: text, .. } => cap_string(text, max),
        EventKind::ToolUse { input, .. } | EventKind::PermissionRequested { input, .. } => {
            cap_value(input, max)
        }
        EventKind::QuestionRequested { questions, .. } => cap_value(questions, max),
        EventKind::ToolResult {
            content,
            structured,
            ..
        } => {
            let a = cap_value(content, max);
            let b = structured.as_mut().is_some_and(|s| cap_value(s, max));
            a || b
        }
        EventKind::Subagent { event, .. } => cap_kind(event, max),
        _ => false,
    }
}

fn cap_string(s: &mut String, max: usize) -> bool {
    if s.len() <= max {
        return false;
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
    true
}

/// A string value is cut in place; any other value over the limit becomes the start of its JSON text.
fn cap_value(v: &mut Value, max: usize) -> bool {
    if let Value::String(s) = v {
        return cap_string(s, max);
    }
    let mut text = v.to_string();
    if !cap_string(&mut text, max) {
        return false;
    }
    *v = Value::String(text);
    true
}

/// Session title from its first prompt: the first non-empty line, at most 60 characters.
#[must_use]
pub fn auto_title(prompt: &str) -> String {
    let line = prompt
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    if line.is_empty() {
        return "New session".to_owned();
    }
    line.chars().take(60).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::*;
    use crate::revision_supported;
    use serde_json::json;

    fn ev(kind: EventKind) -> SessionEvent {
        SessionEvent {
            session: SessionId("s1".into()),
            seq: 7,
            at: "2026-12-15T00:00:00Z".into(),
            truncated: false,
            kind,
        }
    }

    #[test]
    fn roundtrip_request_and_nested_event() {
        let req = Envelope {
            id: 3,
            body: Request::Prompt {
                session: SessionId("s1".into()),
                text: "hi".into(),
                images: vec![ImageInput {
                    media_type: "image/png".into(),
                    data_base64: "AA==".into(),
                }],
                files: vec![FileInput {
                    name: "a.log".into(),
                    data_base64: "AA==".into(),
                }],
            },
        };
        let text = encode(&req).unwrap();
        assert!(text.contains(r#""t":"prompt""#), "{text}");
        assert_eq!(decode::<Envelope<Request>>(&text).unwrap(), req);

        let nested = ev(EventKind::Subagent {
            parent_tool_use_id: "tu1".into(),
            event: Box::new(EventKind::ToolUse {
                id: "x".into(),
                name: "Read".into(),
                input: json!({"file_path": "/a"}),
                server: false,
            }),
        });
        let text = encode(&nested).unwrap();
        assert_eq!(decode::<SessionEvent>(&text).unwrap(), nested);

        let push = ServerMsg::Push {
            push: ControlPush::SessionsChanged {
                project: ProjectId("p".into()),
            },
        };
        assert_eq!(decode::<ServerMsg>(&encode(&push).unwrap()).unwrap(), push);
    }

    #[test]
    fn too_large_rejected() {
        let big = ev(EventKind::Text {
            text: "x".repeat(MAX_MESSAGE + 1),
        });
        assert!(matches!(encode(&big), Err(CodecError::TooLarge(n)) if n > MAX_MESSAGE));
        let huge = format!("\"{}\"", "y".repeat(MAX_MESSAGE + 1));
        assert!(matches!(
            decode::<String>(&huge),
            Err(CodecError::TooLarge(_))
        ));
    }

    #[test]
    fn revision_range() {
        assert!(revision_supported(1));
        assert!(!revision_supported(0));
        assert!(!revision_supported(2));
    }

    #[test]
    fn cap_fields_marks_truncated() {
        let mut e = ev(EventKind::ToolResult {
            tool_use_id: "t".into(),
            content: json!("z".repeat(2 * 1024 * 1024)),
            is_error: false,
            structured: Some(json!({"stdout": "w".repeat(2 * 1024 * 1024), "code": 0})),
        });
        cap_fields(&mut e, MAX_FIELD);
        assert!(e.truncated);
        let EventKind::ToolResult {
            content,
            structured,
            ..
        } = &e.kind
        else {
            panic!("kind changed")
        };
        assert!(content.as_str().unwrap().len() <= MAX_FIELD);
        assert!(serde_json::to_string(structured).unwrap().len() <= MAX_FIELD + 64);

        let mut small = ev(EventKind::Text {
            text: "short".into(),
        });
        cap_fields(&mut small, MAX_FIELD);
        assert!(!small.truncated);
        assert_eq!(
            small.kind,
            EventKind::Text {
                text: "short".into()
            }
        );
    }

    #[test]
    fn auto_title_first_line_60() {
        assert_eq!(auto_title("fix login\nmore"), "fix login");
        assert_eq!(
            auto_title("\n\n  why does it fail  \nx"),
            "why does it fail"
        );
        assert_eq!(auto_title(&"a".repeat(80)).chars().count(), 60);
        assert_eq!(auto_title(&"ư".repeat(80)).chars().count(), 60);
        assert_eq!(auto_title("   "), "New session");
    }
}
