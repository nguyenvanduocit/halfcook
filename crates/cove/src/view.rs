//! A session's transcript, built from its events (pure).
use cove_proto::{
    DraftBlock, ErrorKind, EventKind, ImageId, RequestId, SessionEvent, SessionStatus, TaskInfo,
};
use serde_json::Value;

pub use crate::diff::ToolBody;

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub content: Value,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PendingCard {
    Permission {
        tool_use_id: Option<String>,
        tool_name: String,
        input: Value,
        decision_reason: Option<String>,
        can_always: bool,
    },
    Question {
        questions: Value,
    },
    Plan {
        plan: String,
    },
    Elicitation {
        server: String,
        message: String,
        url: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    User {
        text: String,
        images: Vec<ImageId>,
        files: Vec<cove_proto::FileRef>,
        /// When it was sent, in unix seconds; `None` when the event's time does not parse.
        at: Option<i64>,
        /// Who wrote it when the owner did not: Claude Code started the turn on it.
        from: Option<cove_proto::PromptFrom>,
    },
    Assistant {
        markdown: String,
    },
    Thinking {
        text: String,
    },
    Tool {
        id: String,
        name: String,
        input: Value,
        body: ToolBody,
        result: Option<ToolResult>,
        children: Vec<Item>,
        /// When it was called, in unix seconds; `None` when the event's time does not parse.
        at: Option<i64>,
    },
    Pending {
        request_id: RequestId,
        card: PendingCard,
    },
    /// The end of a turn: its cost when Claude reported one, and when it ended in unix seconds.
    Done {
        usd: Option<f64>,
        at: Option<i64>,
    },
    Error {
        kind: ErrorKind,
        message: String,
    },
    /// The event before this one was cut to fit the size limit.
    Truncated,
    /// Where a fork or side chat can start: Claude's conversation as of event `seq`, right after one of its messages.
    ForkPoint {
        seq: u64,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Header {
    pub status: Option<SessionStatus>,
    pub account: Option<cove_proto::SessionAccount>,
    pub running_tasks: Vec<TaskInfo>,
    pub rate_limit_until: Option<String>,
    pub last_error: Option<(ErrorKind, String)>,
    /// The newest recap; it stays until a newer one replaces it.
    pub recap: Option<Recap>,
}

/// Where the session stood when a recap was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recap {
    pub text: String,
    /// When it was made, RFC 3339.
    pub at: String,
    /// A prompt came after it, so it tells of an earlier point than now.
    pub stale: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Transcript {
    items: Vec<Item>,
    header: Header,
    first_seq: Option<u64>,
    last_seq: u64,
    /// The last item is the block Claude is writing; it stays last until an event that `ends_draft`.
    drafting: bool,
}

impl Transcript {
    /// Adds an event; one at or before the last applied seq is ignored. A `Draft` counts only right
    /// after the event it follows.
    pub fn apply(&mut self, ev: SessionEvent) {
        if let EventKind::Draft {
            block,
            offset,
            text,
        } = ev.kind
        {
            if ev.seq == self.last_seq {
                self.apply_draft(block, offset, &text);
            }
            return;
        }
        if ev.seq <= self.last_seq {
            return;
        }
        let draft = if self.drafting {
            self.items.pop()
        } else {
            None
        };
        self.drafting = draft.is_some() && !ev.kind.ends_draft();
        self.last_seq = ev.seq;
        self.first_seq.get_or_insert(ev.seq);
        match ev.kind {
            EventKind::BackgroundTasks { tasks } => {
                self.header.running_tasks =
                    tasks.into_iter().filter(TaskInfo::is_running).collect();
            }
            EventKind::RateLimited { resets_at } => self.header.rate_limit_until = resets_at,
            EventKind::Recap { text } => {
                self.header.recap = Some(Recap {
                    text,
                    at: ev.at.clone(),
                    stale: false,
                });
            }
            EventKind::StatusChanged { status, account } => {
                if account.is_some() {
                    self.header.account = account;
                }
                if status == SessionStatus::Stopped {
                    // No claude process, so none of its background tasks either.
                    self.header.running_tasks.clear();
                }
                self.header.status = Some(status);
            }
            EventKind::ClaudeMessage { .. } => self.items.push(Item::ForkPoint { seq: ev.seq }),
            EventKind::RequestResolved { request_id, .. } => {
                self.items.retain(
                    |i| !matches!(i, Item::Pending { request_id: r, .. } if *r == request_id),
                );
            }
            kind => {
                let sent = sent_to(&kind);
                match &kind {
                    EventKind::UserPrompt { .. } => {
                        self.header.account = None;
                        self.header.last_error = None;
                        if let Some(r) = &mut self.header.recap {
                            r.stale = true;
                        }
                        self.header.rate_limit_until = None;
                    }
                    EventKind::Error { kind, message } => {
                        self.header.last_error = Some((*kind, message.clone()))
                    }
                    _ => {}
                }
                let at = crate::present::unix_seconds(&ev.at);
                apply_to(&mut self.items, kind, at);
                // Words the main session sent an agent are the agent's next prompt, at the point they arrived.
                if let Some((to, text)) = sent
                    && let Some(tool) = self.agent_tool_id(&to)
                    && let Some(Item::Tool { children, .. }) = find_tool(&mut self.items, &tool)
                {
                    children.push(Item::User {
                        text,
                        images: Vec::new(),
                        files: Vec::new(),
                        at,
                        from: None,
                    });
                }
                if ev.truncated {
                    self.items.push(Item::Truncated);
                }
            }
        }
        if self.drafting {
            self.items.extend(draft);
        }
    }

    /// Writes `text` at byte `offset` of the draft. Offset 0 starts a new draft; a piece past the
    /// draft's end waits for the logged block.
    fn apply_draft(&mut self, block: DraftBlock, offset: u64, text: &str) {
        let Ok(offset) = usize::try_from(offset) else {
            return;
        };
        let current = match (self.drafting, self.items.last_mut(), block) {
            (true, Some(Item::Assistant { markdown: t }), DraftBlock::Text)
            | (true, Some(Item::Thinking { text: t }), DraftBlock::Thinking) => Some(t),
            _ => None,
        };
        match current {
            Some(t) if offset <= t.len() && t.is_char_boundary(offset) => {
                t.truncate(offset);
                t.push_str(text);
            }
            Some(_) => {}
            None if offset == 0 => {
                if self.drafting {
                    self.items.pop();
                }
                self.items.push(match block {
                    DraftBlock::Text => Item::Assistant {
                        markdown: text.to_owned(),
                    },
                    DraftBlock::Thinking => Item::Thinking {
                        text: text.to_owned(),
                    },
                });
                self.drafting = true;
            }
            None => {}
        }
    }

    /// Puts older events (a `LoadBefore` page) in front. A page holds whole turns, so nothing in it
    /// refers to the events already shown.
    pub fn prepend(&mut self, older: Vec<SessionEvent>) {
        let before = self.first_seq.unwrap_or(u64::MAX);
        let mut page = Transcript::default();
        for ev in older.into_iter().filter(|e| e.seq < before) {
            page.apply(ev);
        }
        if let Some(first) = page.first_seq {
            page.items.append(&mut self.items);
            self.items = page.items;
            self.first_seq = Some(first);
            if self.last_seq == 0 {
                self.last_seq = page.last_seq;
                self.header = page.header;
            }
        }
    }

    #[must_use]
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    #[must_use]
    pub fn header(&self) -> &Header {
        &self.header
    }

    /// The tool call with `id`, including subagent calls; `None` when it is not in the loaded history.
    pub fn tool(&self, id: &str) -> Option<&Item> {
        let mut items = self.items.as_slice();
        loop {
            let item = items.iter().rev().find(|i| holds_tool(i, id))?;
            match item {
                Item::Tool { id: tid, .. } if tid == id => return Some(item),
                Item::Tool { children, .. } => items = children,
                _ => return None,
            }
        }
    }

    /// The name a peer session at `address` gave when it last wrote to this one.
    pub fn peer_name(&self, address: &str) -> Option<&str> {
        self.items.iter().rev().find_map(|i| match i {
            Item::User {
                from:
                    Some(cove_proto::PromptFrom::Peer {
                        name: Some(name),
                        address: a,
                    }),
                ..
            } if a == address => Some(name.as_str()),
            _ => None,
        })
    }

    /// The `Agent`/`Task` call that launched the agent with id `agent` (its task id while it runs, else the id its
    /// launch result names).
    pub fn agent(&self, agent: &str) -> Option<&Item> {
        self.tool(&self.agent_tool_id(agent)?)
    }

    fn agent_tool_id(&self, agent: &str) -> Option<String> {
        if let Some(id) = self
            .header
            .running_tasks
            .iter()
            .find(|t| t.id == agent)
            .and_then(|t| t.tool_use_id.clone())
        {
            return Some(id);
        }
        self.items.iter().rev().find_map(|i| match i {
            Item::Tool {
                id,
                name,
                result: Some(r),
                ..
            } if is_agent(name) && named_agent(&r.content).as_deref() == Some(agent) => {
                Some(id.clone())
            }
            _ => None,
        })
    }

    /// Seq of the oldest event shown; `LoadBefore` asks for turns before it.
    #[must_use]
    pub fn first_seq(&self) -> Option<u64> {
        self.first_seq
    }

    #[cfg(test)]
    #[must_use]
    pub fn last_seq(&self) -> u64 {
        self.last_seq
    }
}

/// Adds one event's item to `items` (the top level, or a tool's children); `at` is the event's time.
fn apply_to(items: &mut Vec<Item>, kind: EventKind, at: Option<i64>) {
    match kind {
        EventKind::UserPrompt {
            text,
            images,
            files,
            from,
        } => items.push(Item::User {
            text,
            images,
            files,
            at,
            from,
        }),
        EventKind::Text { text } => match items.last_mut() {
            Some(Item::Assistant { markdown }) => markdown.push_str(&text),
            _ => items.push(Item::Assistant { markdown: text }),
        },
        EventKind::Thinking { text } => match items.last_mut() {
            Some(Item::Thinking { text: t }) => t.push_str(&text),
            // The model may omit its thinking yet still stream an empty delta; that is no item.
            _ if text.trim().is_empty() => {}
            _ => items.push(Item::Thinking { text }),
        },
        EventKind::ToolUse {
            id, name, input, ..
        } => {
            let body = crate::diff::from_tool(&name, &input, None)
                .unwrap_or_else(|| ToolBody::Raw(input.clone()));
            items.push(Item::Tool {
                id,
                name,
                input,
                body,
                result: None,
                children: vec![],
                at,
            });
        }
        EventKind::ToolResult {
            tool_use_id,
            content,
            is_error,
            structured,
        } => {
            if let Some(Item::Tool {
                name,
                input,
                body,
                result,
                ..
            }) = find_tool(items, &tool_use_id)
            {
                if name == "AskUserQuestion" {
                    *body = ToolBody::Asked(crate::present::asked(input, structured.as_ref()));
                } else if let Some(b) = crate::diff::from_tool(name, input, structured.as_ref()) {
                    *body = b;
                }
                *result = Some(ToolResult { content, is_error });
            }
        }
        EventKind::Subagent {
            parent_tool_use_id,
            event,
        } => {
            if let Some(Item::Tool { children, .. }) = find_tool(items, &parent_tool_use_id) {
                apply_to(children, *event, at);
            }
        }
        EventKind::Done { cost_usd } => items.push(Item::Done { usd: cost_usd, at }),
        EventKind::Error { kind, message } => items.push(Item::Error { kind, message }),
        EventKind::PermissionRequested {
            request_id,
            tool_use_id,
            tool_name,
            input,
            decision_reason,
            suggestions,
        } => {
            let can_always = suggestions
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|s| !s.is_empty());
            items.push(Item::Pending {
                request_id,
                card: PendingCard::Permission {
                    tool_use_id,
                    tool_name,
                    input,
                    decision_reason,
                    can_always,
                },
            });
        }
        EventKind::QuestionRequested {
            request_id,
            questions,
        } => {
            items.push(Item::Pending {
                request_id,
                card: PendingCard::Question { questions },
            });
        }
        EventKind::PlanRequested { request_id, plan } => {
            items.push(Item::Pending {
                request_id,
                card: PendingCard::Plan { plan },
            });
        }
        EventKind::ElicitationRequested {
            request_id,
            server,
            message,
            url,
            ..
        } => {
            items.push(Item::Pending {
                request_id,
                card: PendingCard::Elicitation {
                    server,
                    message,
                    url,
                },
            });
        }
        EventKind::RequestResolved { .. }
        | EventKind::BackgroundTasks { .. }
        | EventKind::RateLimited { .. }
        | EventKind::StatusChanged { .. }
        | EventKind::Draft { .. }
        | EventKind::Recap { .. }
        | EventKind::ClaudeMessage { .. }
        | EventKind::ForkedFrom { .. } => {}
    }
}

/// A tool call that launches an agent, whose work nests under it.
pub(crate) fn is_agent(tool: &str) -> bool {
    matches!(tool, "Task" | "Agent")
}

/// The id after `agentId:` in a background agent's launch result.
pub(crate) fn named_agent(content: &Value) -> Option<String> {
    let text = match content {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let rest = text.split("agentId:").nth(1)?;
    let id: String = rest
        .trim_start()
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .collect();
    (!id.is_empty()).then_some(id)
}

/// The recipient and words of a main-session `SendMessage` call.
fn sent_to(kind: &EventKind) -> Option<(String, String)> {
    let EventKind::ToolUse { name, input, .. } = kind else {
        return None;
    };
    if name != "SendMessage" {
        return None;
    }
    Some((
        input.get("to")?.as_str()?.to_owned(),
        input.get("message")?.as_str()?.to_owned(),
    ))
}

/// The tool call with `id`, searched newest first, including subagent calls.
fn find_tool<'a>(items: &'a mut [Item], id: &str) -> Option<&'a mut Item> {
    let pos = items.iter().rposition(|i| holds_tool(i, id))?;
    let item = items.get_mut(pos)?;
    if matches!(item, Item::Tool { id: tid, .. } if tid == id) {
        return Some(item);
    }
    match item {
        Item::Tool { children, .. } => find_tool(children, id),
        _ => None,
    }
}

fn holds_tool(item: &Item, id: &str) -> bool {
    match item {
        Item::Tool {
            id: tid, children, ..
        } => tid == id || children.iter().any(|c| holds_tool(c, id)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use cove_proto::{SessionId, TaskKind};
    use serde_json::json;

    use super::*;

    fn ev(seq: u64, kind: EventKind) -> SessionEvent {
        SessionEvent {
            session: SessionId("s".into()),
            seq,
            at: String::new(),
            truncated: false,
            kind,
        }
    }

    fn text(t: &str) -> EventKind {
        EventKind::Text { text: t.into() }
    }

    fn tool(id: &str) -> EventKind {
        EventKind::ToolUse {
            id: id.into(),
            name: "Task".into(),
            input: json!({}),
            server: false,
        }
    }

    #[test]
    fn empty_thinking_is_no_item() {
        let thinking = |t: &str| EventKind::Thinking { text: t.into() };
        let mut t = Transcript::default();
        t.apply(ev(1, thinking("")));
        t.apply(ev(2, tool("a")));
        t.apply(ev(3, thinking("")));
        t.apply(ev(4, thinking("Checks passed.\n\n")));
        assert!(
            matches!(t.items(), [Item::Tool { .. }, Item::Thinking { text }] if text == "Checks passed.\n\n")
        );
    }

    #[test]
    fn deltas_merge_into_one_message() {
        let mut t = Transcript::default();
        t.apply(ev(
            1,
            EventKind::UserPrompt {
                text: "hi".into(),
                images: vec![],
                files: vec![],
                from: None,
            },
        ));
        t.apply(ev(2, text("Hel")));
        t.apply(ev(3, text("lo")));
        assert_eq!(
            t.items(),
            [
                Item::User {
                    text: "hi".into(),
                    images: vec![],
                    files: vec![],
                    at: None,
                    from: None
                },
                Item::Assistant {
                    markdown: "Hello".into()
                },
            ]
        );
    }

    #[test]
    fn subagent_nests_under_tool() {
        let mut t = Transcript::default();
        t.apply(ev(1, tool("t1")));
        t.apply(ev(
            2,
            EventKind::Subagent {
                parent_tool_use_id: "t1".into(),
                event: Box::new(text("inside")),
            },
        ));
        t.apply(ev(
            3,
            EventKind::Subagent {
                parent_tool_use_id: "t1".into(),
                event: Box::new(tool("t2")),
            },
        ));
        t.apply(ev(
            4,
            EventKind::ToolResult {
                tool_use_id: "t2".into(),
                content: json!("ok"),
                is_error: false,
                structured: None,
            },
        ));
        t.apply(ev(5, text("after")));
        assert_eq!(t.items().len(), 2);
        let Item::Tool { children, .. } = &t.items()[0] else {
            panic!("{:?}", t.items())
        };
        assert_eq!(
            children[0],
            Item::Assistant {
                markdown: "inside".into()
            }
        );
        let Item::Tool { id, result, .. } = &children[1] else {
            panic!("{children:?}")
        };
        assert_eq!(
            (id.as_str(), result.as_ref().map(|r| r.is_error)),
            ("t2", Some(false))
        );
        assert_eq!(
            t.items()[1],
            Item::Assistant {
                markdown: "after".into()
            }
        );
        assert!(
            matches!(t.tool("t2"), Some(Item::Tool { id, .. }) if id == "t2"),
            "a subagent's call is found"
        );
        assert!(t.tool("missing").is_none());
    }

    #[test]
    fn stopped_session_has_no_running_tasks() {
        let mut t = Transcript::default();
        let task = TaskInfo {
            id: "t1".into(),
            description: "server".into(),
            status: "running".into(),
            kind: TaskKind::Shell,
            tool_use_id: None,
        };
        t.apply(ev(1, EventKind::BackgroundTasks { tasks: vec![task] }));
        assert_eq!(t.header().running_tasks.len(), 1);
        t.apply(ev(
            2,
            EventKind::StatusChanged {
                status: SessionStatus::Stopped,
                account: None,
            },
        ));
        assert!(
            t.header().running_tasks.is_empty(),
            "claude is gone, and its tasks with it"
        );
    }

    #[test]
    fn resolved_card_disappears() {
        let mut t = Transcript::default();
        let rid = RequestId("r1".into());
        t.apply(ev(
            1,
            EventKind::PermissionRequested {
                request_id: rid.clone(),
                tool_use_id: None,
                tool_name: "Bash".into(),
                input: json!({"command": "ls"}),
                decision_reason: None,
                suggestions: None,
            },
        ));
        assert!(matches!(
            t.items()[0],
            Item::Pending {
                card: PendingCard::Permission { .. },
                ..
            }
        ));
        t.apply(ev(
            2,
            EventKind::RequestResolved {
                request_id: rid,
                by: "mac".into(),
            },
        ));
        assert!(t.items().is_empty());
    }

    #[test]
    fn duplicate_seq_ignored() {
        let mut t = Transcript::default();
        t.apply(ev(1, text("a")));
        t.apply(ev(2, text("b")));
        t.apply(ev(2, text("b")));
        t.apply(ev(1, text("a")));
        assert_eq!(
            t.items(),
            [Item::Assistant {
                markdown: "ab".into()
            }]
        );
        assert_eq!(t.last_seq(), 2);
    }

    #[test]
    fn prepend_keeps_order() {
        let mut t = Transcript::default();
        t.apply(ev(
            3,
            EventKind::UserPrompt {
                text: "two".into(),
                images: vec![],
                files: vec![],
                from: None,
            },
        ));
        t.apply(ev(4, text("B")));
        t.prepend(vec![
            ev(
                1,
                EventKind::UserPrompt {
                    text: "one".into(),
                    images: vec![],
                    files: vec![],
                    from: None,
                },
            ),
            ev(2, text("A")),
        ]);
        assert_eq!(
            t.items(),
            [
                Item::User {
                    text: "one".into(),
                    images: vec![],
                    files: vec![],
                    at: None,
                    from: None
                },
                Item::Assistant {
                    markdown: "A".into()
                },
                Item::User {
                    text: "two".into(),
                    images: vec![],
                    files: vec![],
                    at: None,
                    from: None
                },
                Item::Assistant {
                    markdown: "B".into()
                },
            ]
        );
        assert_eq!((t.first_seq(), t.last_seq()), (Some(1), 4));
        t.apply(ev(
            5,
            EventKind::Done {
                cost_usd: Some(0.5),
            },
        ));
        assert!(matches!(
            t.items().last(),
            Some(Item::Done { usd: Some(0.5), .. })
        ));
    }
}
