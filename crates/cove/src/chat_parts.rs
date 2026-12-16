//! A session's transcript as chatcn messages (pure): what the coding-agent block draws.
use chatcn::contract::{Approval, ToolPart};
use chatcn::{ChatcnMessage, ChatcnPart, Role, ToolState};
use serde_json::{Value, json};

use crate::view::{Item, PendingCard};

/// The tool part a pending question is drawn as.
pub(crate) const QUESTION_TOOL: &str = "AskUserQuestion";
/// The tool part a pending plan is drawn as.
pub(crate) const PLAN_TOOL: &str = "ExitPlanMode";
/// The tool part a pending MCP request is drawn as.
pub(crate) const ELICITATION_TOOL: &str = "mcp_elicitation";
/// A data part with the turn's cost: `{"usd": f64}`.
pub(crate) const COST_PART: &str = "cove-cost";
/// A data part with a failure: `{"kind": ErrorKind, "message": String}`.
pub(crate) const ERROR_PART: &str = "cove-error";
/// A data part saying the event before it was cut to fit.
pub(crate) const TRUNCATED_PART: &str = "cove-truncated";

pub(crate) const TEXT_PART: &str = "cove-text";
pub(crate) const COPY_PART: &str = "cove-copy";

/// The coding-agent block overrides render_text after applying our hooks.
/// Use its data slots for settled text, keeping the last streaming part on
/// the incremental Markdown renderer until it stops receiving tokens.
pub(crate) fn display_messages(items: &[Item], running: bool) -> Vec<ChatcnMessage> {
    let mut rows = messages(items, running);
    let last = rows.len().saturating_sub(1);
    for (index, row) in rows.iter_mut().enumerate() {
        let active = running && index == last && row.role == Role::Assistant;
        let tail = row.parts.len().saturating_sub(1);
        let mut has_text = false;
        for (i, part) in row.parts.iter_mut().enumerate() {
            if let ChatcnPart::Text { text, .. } = part
                && !(active && i == tail)
            {
                has_text |= !text.is_empty();
                *part = data(TEXT_PART, Value::String(std::mem::take(text)));
            }
        }
        if has_text && row.role == Role::Assistant && !active {
            row.parts.push(data(COPY_PART, Value::Null));
        }
    }
    rows
}

pub(crate) fn display_text(message: &ChatcnMessage) -> String {
    message
        .parts
        .iter()
        .filter_map(|p| match p {
            ChatcnPart::Data { name, data, .. } if name == TEXT_PART => data.as_str(),
            ChatcnPart::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The transcript as messages: each user prompt starts one, and what follows it until the next forms one answer.
/// While the session is not `running`, a call with no result shows as cancelled: it will not finish.
pub(crate) fn messages(items: &[Item], running: bool) -> Vec<ChatcnMessage> {
    let mut out: Vec<ChatcnMessage> = Vec::new();
    for item in items {
        if let Item::User { text, images } = item {
            let mut m = ChatcnMessage::new(format!("u{}", out.len()), Role::User)
                .part(ChatcnPart::text(text.clone()));
            for id in images {
                m = m.part(ChatcnPart::File {
                    media_type: "image/*".to_owned(),
                    filename: None,
                    url: format!("cove-image:{}", id.0),
                });
            }
            out.push(m);
            continue;
        }
        if out.last().is_none_or(|m| m.role != Role::Assistant) {
            out.push(ChatcnMessage::new(
                format!("a{}", out.len()),
                Role::Assistant,
            ));
        }
        if let Some(answer) = out.last_mut() {
            add(answer, item, running);
        }
    }
    out
}

fn add(answer: &mut ChatcnMessage, item: &Item, running: bool) {
    match item {
        Item::User { .. } => {}
        Item::Assistant { markdown } => answer.parts.push(ChatcnPart::text(markdown.clone())),
        Item::Thinking { text } => answer.parts.push(ChatcnPart::reasoning(text.clone())),
        Item::Tool { .. } => answer
            .parts
            .push(ChatcnPart::Tool(Box::new(tool_part(item, running)))),
        Item::Pending { request_id, card } => {
            let ask = Approval::new(request_id.0.clone());
            if let PendingCard::Permission {
                tool_use_id: Some(id),
                ..
            } = card
                && let Some(part) = answer.parts.iter_mut().find_map(|p| match p {
                    ChatcnPart::Tool(t) if t.tool_call_id == *id => Some(t),
                    _ => None,
                })
            {
                part.state = ToolState::ApprovalRequested;
                part.approval = Some(ask);
                return;
            }
            let (name, input) = match card {
                PendingCard::Permission {
                    tool_name,
                    input,
                    decision_reason,
                    ..
                } => {
                    let mut ask = ask.clone();
                    ask.reason.clone_from(decision_reason);
                    let mut t = ToolPart::new(request_id.0.clone(), tool_name.clone());
                    t.state = ToolState::ApprovalRequested;
                    t.input = Some(input.clone());
                    t.approval = Some(ask);
                    answer.parts.push(ChatcnPart::Tool(Box::new(t)));
                    return;
                }
                PendingCard::Question { questions } => {
                    (QUESTION_TOOL, json!({ "questions": questions }))
                }
                PendingCard::Plan { plan } => (PLAN_TOOL, json!({ "plan": plan })),
                PendingCard::Elicitation {
                    server,
                    message,
                    url,
                } => (
                    ELICITATION_TOOL,
                    json!({ "server": server, "message": message, "url": url }),
                ),
            };
            let mut t = ToolPart::new(request_id.0.clone(), name);
            t.state = ToolState::ApprovalRequested;
            t.input = Some(input);
            t.approval = Some(ask);
            answer.parts.push(ChatcnPart::Tool(Box::new(t)));
        }
        Item::Cost { usd } => answer.parts.push(data(COST_PART, json!({ "usd": usd }))),
        Item::Error { kind, message } => {
            answer.parts.push(data(
                ERROR_PART,
                json!({ "kind": kind, "message": message }),
            ));
        }
        Item::Truncated => answer.parts.push(data(TRUNCATED_PART, Value::Null)),
    }
}

/// A tool call; a subagent's own calls go in `output.children`, its last words in `output.summary`.
fn tool_part(item: &Item, running: bool) -> ToolPart {
    let Item::Tool {
        id,
        name,
        input,
        result,
        children,
        ..
    } = item
    else {
        return ToolPart::new("", "");
    };
    let mut t = ToolPart::new(id.clone(), name.clone());
    t.input = Some(input.clone());
    t.state = match result {
        Some(r) if r.is_error => ToolState::OutputError,
        Some(_) => ToolState::OutputAvailable,
        None => ToolState::InputAvailable,
    };
    t.cancelled = result.is_none() && !running;
    if let Some(r) = result.as_ref().filter(|r| r.is_error) {
        t.error_text = Some(text_of(&r.content));
    }
    let content = result.as_ref().map_or(Value::Null, |r| r.content.clone());
    t.output = if children.is_empty() {
        result.as_ref().map(|_| content)
    } else {
        let calls: Vec<Value> = children
            .iter()
            .filter_map(|c| match c {
                Item::Tool {
                    id,
                    name,
                    input,
                    result,
                    ..
                } => Some(json!({
                    "id": id,
                    "name": name,
                    "input": input,
                    "done": result.is_some(),
                    "is_error": result.as_ref().is_some_and(|r| r.is_error),
                })),
                _ => None,
            })
            .collect();
        let summary = children.iter().rev().find_map(|c| match c {
            Item::Assistant { markdown } => Some(markdown.clone()),
            _ => None,
        });
        Some(
            json!({ "tool_use_id": id, "content": content, "children": calls, "summary": summary }),
        )
    };
    t
}

/// A tool result's text: a string, or the text blocks of a content array.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        other => other.to_string(),
    }
}

fn data(name: &str, data: Value) -> ChatcnPart {
    ChatcnPart::Data {
        name: name.to_owned(),
        id: None,
        data,
    }
}

#[cfg(test)]
mod tests {
    use cove_proto::RequestId;
    use serde_json::json;

    use super::*;
    use crate::view::ToolBody;

    #[test]
    fn selectable_messages_keep_edit_copy_and_streaming_text() {
        let items = [
            Item::User {
                text: "hỏi".into(),
                images: vec![],
            },
            Item::Assistant {
                markdown: "**một**".into(),
            },
            tool("step"),
            Item::Assistant {
                markdown: "hai".into(),
            },
        ];
        let live = display_messages(&items, true);
        assert_eq!(live.last().map(ChatcnMessage::text).as_deref(), Some("hai"));
        let done = display_messages(&items, false);
        let [prompt, reply] = done.as_slice() else { return assert_eq!(done.len(), 2) };
        assert_eq!(display_text(prompt), "hỏi");
        assert_eq!(display_text(reply), "**một**\n\nhai");
        assert!(
            matches!(reply.parts.last(), Some(ChatcnPart::Data { name, .. }) if name == COPY_PART)
        );
    }

    fn tool(id: &str) -> Item {
        Item::Tool {
            id: id.to_owned(),
            name: "Bash".to_owned(),
            input: json!({ "command": "ls" }),
            body: ToolBody::Raw(Value::Null),
            result: None,
            children: vec![],
        }
    }

    #[test]
    fn permission_marks_its_tool_call_or_stands_alone() {
        let ask = |id: Option<&str>| Item::Pending {
            request_id: RequestId("r1".to_owned()),
            card: PendingCard::Permission {
                tool_use_id: id.map(str::to_owned),
                tool_name: "Bash".to_owned(),
                input: json!({}),
                decision_reason: None,
                can_always: false,
            },
        };
        let user = Item::User {
            text: "go".to_owned(),
            images: vec![],
        };
        let paired = messages(&[user.clone(), tool("t1"), ask(Some("t1"))], true);
        assert_eq!(paired.len(), 2);
        let parts = paired.last().map(|m| m.parts.clone()).unwrap_or_default();
        assert!(matches!(parts.as_slice(), [ChatcnPart::Tool(t)]
            if t.state == ToolState::ApprovalRequested && t.approval.as_ref().is_some_and(|a| a.id == "r1")));
        let alone = messages(&[user, ask(Some("gone"))], true);
        let parts = alone.last().map(|m| m.parts.clone()).unwrap_or_default();
        assert!(matches!(parts.as_slice(), [ChatcnPart::Tool(t)] if t.tool_call_id == "r1"));
    }
}
