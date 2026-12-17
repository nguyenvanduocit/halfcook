//! Claude Code SDK events → cove wire events.
use claude_code_agent::{AgentEvent, TurnErrorKind};
use cove_proto::{
    ContextCategory, ContextDetail, ContextItem, ErrorKind, EventKind, PromptFrom, TaskInfo,
    TaskKind,
};
use serde::Deserialize;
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
        // A turn Claude Code started on a prompt the owner did not send: shown as that prompt, with its sender.
        AgentEvent::IncomingPrompt(p) => {
            let (text, from) = match &p.peer {
                Some(peer) => (
                    peer.body.clone(),
                    PromptFrom::Peer {
                        name: peer.from_name.clone(),
                        address: peer.from.clone(),
                    },
                ),
                None => (
                    p.content.clone(),
                    match &p.wakeup_source {
                        Some(source) => PromptFrom::Wakeup {
                            source: source.clone(),
                        },
                        None => PromptFrom::Other {
                            origin: p
                                .origin
                                .as_ref()
                                .and_then(|o| o.get("kind"))
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        },
                    },
                ),
            };
            EventKind::UserPrompt {
                text,
                images: vec![],
                files: vec![],
                from: Some(from),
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

/// What fills the context window, from the CLI's `get_context_usage` reply with `detail: "full"`. Missing or null
/// keys read as empty; a key of the wrong type is an error. `home` is shown as `~` in paths.
pub fn context_detail(usage: &Value, home: &str) -> Result<ContextDetail, serde_json::Error> {
    let raw = RawUsage::deserialize(usage)?;
    let items_of = |id: &str| -> Vec<ContextItem> {
        let mut items: Vec<ContextItem> = match id {
            "memory_files" => raw
                .memory_files
                .iter()
                .map(|e| {
                    let path = e.path.as_deref().unwrap_or_default();
                    let name = std::path::Path::new(path)
                        .file_name()
                        .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned());
                    item(
                        name,
                        &[&tilde(path, home), e.kind.as_deref().unwrap_or_default()],
                        e.tokens,
                    )
                })
                .collect(),
            "skills" => raw
                .skills
                .skill_frontmatter
                .iter()
                .map(|e| sourced(e, e.name.as_deref(), home))
                .collect(),
            "custom_agents" => raw
                .agents
                .iter()
                .map(|e| sourced(e, e.agent_type.as_deref(), home))
                .collect(),
            "system_prompt" => named(&raw.system_prompt_sections),
            "system_tools" => named(&raw.system_tools),
            // With tool search on, the CLI splits MCP tools into `mcp_tools` (loaded) and `mcp_tools_deferred`;
            // with it off, every tool is in `mcp_tools` and none is marked loaded.
            "mcp_tools" | "mcp_tools_deferred" => raw
                .mcp_tools
                .iter()
                .filter(|e| {
                    let split = raw.categories.iter().any(|c| c.id == "mcp_tools_deferred");
                    let loaded = e.is_loaded.unwrap_or(false);
                    !split || loaded == (id == "mcp_tools")
                })
                .map(|e| {
                    let name = e.name.clone().unwrap_or_default();
                    item(
                        name,
                        &[e.server_name.as_deref().unwrap_or_default()],
                        e.tokens,
                    )
                })
                .collect(),
            _ => Vec::new(),
        };
        items.sort_by_key(|i| std::cmp::Reverse(i.tokens));
        items
    };
    let of_kind = |kind: &str| -> Vec<ContextCategory> {
        raw.categories
            .iter()
            .filter(|c| c.kind == kind && c.id != "messages")
            .map(|c| ContextCategory {
                id: c.id.clone(),
                name: c.name.clone(),
                tokens: c.tokens,
                items: items_of(&c.id),
            })
            .collect()
    };
    let b = &raw.message_breakdown;
    let by_type = |entries: &[RawEntry], tokens: fn(&RawEntry) -> Option<u64>| {
        let mut items: Vec<ContextItem> = entries
            .iter()
            .filter_map(|e| Some(item(e.name.clone().unwrap_or_default(), &[], tokens(e)?)))
            .collect();
        items.sort_by_key(|i| std::cmp::Reverse(i.tokens));
        items
    };
    let part = |id: &str, name: &str, tokens: u64, items: Vec<ContextItem>| ContextCategory {
        id: id.to_owned(),
        name: name.to_owned(),
        tokens,
        items,
    };
    let conversation = vec![
        part(
            "user_messages",
            "Your prompts",
            b.user_message_tokens,
            Vec::new(),
        ),
        part(
            "assistant_messages",
            "Claude's replies",
            b.assistant_message_tokens,
            Vec::new(),
        ),
        part(
            "tool_calls",
            "Tool calls",
            b.tool_call_tokens,
            by_type(&b.tool_calls_by_type, |e| e.call_tokens.or(Some(e.tokens))),
        ),
        part(
            "tool_results",
            "Tool results",
            b.tool_result_tokens,
            by_type(&b.tool_calls_by_type, |e| e.result_tokens),
        ),
        part(
            "attachments",
            "Attachments",
            b.attachment_tokens,
            by_type(&b.attachments_by_type, |e| Some(e.tokens)),
        ),
    ];
    let in_window = raw
        .categories
        .iter()
        .filter(|c| c.id == "messages")
        .map(|c| c.tokens)
        .sum();
    Ok(ContextDetail {
        model: raw.model.clone(),
        used: raw.total_tokens,
        window: raw.max_tokens,
        autocompact_buffer: raw
            .categories
            .iter()
            .filter(|c| c.kind == "buffer")
            .map(|c| c.tokens)
            .sum(),
        every_request: of_kind("used"),
        conversation: fit_to(conversation, in_window),
        not_loaded: of_kind("deferred"),
    })
}

fn item(name: String, details: &[&str], tokens: u64) -> ContextItem {
    let detail = details
        .iter()
        .filter(|d| !d.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" · ");
    ContextItem {
        name,
        detail,
        tokens,
    }
}

/// Items that carry only a name and a size: system prompt sections, built-in tools.
fn named(entries: &[RawEntry]) -> Vec<ContextItem> {
    entries
        .iter()
        .map(|e| item(e.name.clone().unwrap_or_default(), &[], e.tokens))
        .collect()
}

/// An item that comes from a file and a source: a skill, a custom agent.
fn sourced(e: &RawEntry, name: Option<&str>, home: &str) -> ContextItem {
    let path = tilde(e.path.as_deref().unwrap_or_default(), home);
    item(
        name.unwrap_or_default().to_owned(),
        &[&path, e.source.as_deref().unwrap_or_default()],
        e.tokens,
    )
}

/// `path` with a leading `home` written as `~`.
fn tilde(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with(['/', '\\'])) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

/// A key the CLI sends as `null` reads as empty, like a missing one.
fn nullable<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawUsage {
    #[serde(deserialize_with = "nullable")]
    categories: Vec<RawCategory>,
    #[serde(deserialize_with = "nullable")]
    total_tokens: u64,
    #[serde(deserialize_with = "nullable")]
    max_tokens: u64,
    model: Option<String>,
    #[serde(deserialize_with = "nullable")]
    memory_files: Vec<RawEntry>,
    #[serde(deserialize_with = "nullable")]
    skills: RawSkills,
    #[serde(deserialize_with = "nullable")]
    agents: Vec<RawEntry>,
    #[serde(deserialize_with = "nullable")]
    mcp_tools: Vec<RawEntry>,
    #[serde(deserialize_with = "nullable")]
    system_tools: Vec<RawEntry>,
    #[serde(deserialize_with = "nullable")]
    system_prompt_sections: Vec<RawEntry>,
    #[serde(deserialize_with = "nullable")]
    message_breakdown: RawBreakdown,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawCategory {
    #[serde(deserialize_with = "nullable")]
    id: String,
    #[serde(deserialize_with = "nullable")]
    name: String,
    #[serde(deserialize_with = "nullable")]
    tokens: u64,
    /// `used`, `deferred`, `buffer` or `free`.
    #[serde(deserialize_with = "nullable")]
    kind: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawSkills {
    #[serde(deserialize_with = "nullable")]
    skill_frontmatter: Vec<RawEntry>,
}

/// One entry of any of the CLI's detail lists; each list fills the keys it has.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawEntry {
    name: Option<String>,
    agent_type: Option<String>,
    path: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    source: Option<String>,
    server_name: Option<String>,
    is_loaded: Option<bool>,
    #[serde(deserialize_with = "nullable")]
    tokens: u64,
    call_tokens: Option<u64>,
    result_tokens: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RawBreakdown {
    #[serde(deserialize_with = "nullable")]
    tool_call_tokens: u64,
    #[serde(deserialize_with = "nullable")]
    tool_result_tokens: u64,
    #[serde(deserialize_with = "nullable")]
    attachment_tokens: u64,
    #[serde(deserialize_with = "nullable")]
    assistant_message_tokens: u64,
    #[serde(deserialize_with = "nullable")]
    user_message_tokens: u64,
    #[serde(deserialize_with = "nullable")]
    tool_calls_by_type: Vec<RawEntry>,
    #[serde(deserialize_with = "nullable")]
    attachments_by_type: Vec<RawEntry>,
}

/// `parts` scaled to add up to `total`, keeping their shares. The CLI's `messageBreakdown` estimates each part on
/// its own and overshoots the `messages` category it counts for the window (2.1.348: 2891 against 1782 in a fresh
/// session, 1.6M against 189k in a long one), so only its proportions are kept. Parts that already fit, or a
/// `total` of 0, stay as they are.
fn fit_to(parts: Vec<ContextCategory>, total: u64) -> Vec<ContextCategory> {
    let sum: u64 = parts.iter().map(|c| c.tokens).sum();
    if total == 0 || sum <= total {
        return parts;
    }
    let scale = |n: u64| {
        u64::try_from(u128::from(n).saturating_mul(u128::from(total)) / u128::from(sum))
            .unwrap_or(n)
    };
    parts
        .into_iter()
        .map(|c| ContextCategory {
            tokens: scale(c.tokens),
            items: c
                .items
                .into_iter()
                .map(|i| ContextItem {
                    tokens: scale(i.tokens),
                    ..i
                })
                .collect(),
            ..c
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_detail_reads_the_cli_full_reply() {
        let usage: Value =
            serde_json::from_str(include_str!("../tests/fixtures/context_full.json")).unwrap();
        let d = context_detail(&usage, "/Users/me").unwrap();
        assert_eq!(d.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            (d.used, d.window, d.autocompact_buffer),
            (38205, 1_000_000, 33000)
        );
        let ids: Vec<&str> = d.every_request.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "system_prompt",
                "system_tools",
                "custom_agents",
                "memory_files",
                "skills"
            ]
        );
        let memory = &d.every_request[3];
        assert_eq!(
            memory.items,
            [ContextItem {
                name: "CLAUDE.md".into(),
                detail: "~/.claude/CLAUDE.md · User".into(),
                tokens: 7351,
            }]
        );
        let skills: Vec<(&str, u64)> = d.every_request[4]
            .items
            .iter()
            .map(|i| (i.name.as_str(), i.tokens))
            .collect();
        assert_eq!(
            skills,
            [
                ("clean-slate", 453),
                ("aio-make-it-work", 167),
                ("agent-browser-cloak", 151)
            ]
        );
        assert_eq!(
            d.every_request[4].items[0].detail,
            "~/.claude/skills/clean-slate/SKILL.md · userSettings"
        );
        assert_eq!(
            d.every_request[2].items[0].name,
            "feature-dev:code-architect"
        );
        let ids: Vec<&str> = d.not_loaded.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["system_tools_deferred"]);
        let attachments = &d.conversation[4];
        assert_eq!(
            (attachments.id.as_str(), attachments.tokens),
            ("attachments", 1782),
            "the breakdown's 2891 is scaled to the counted messages category"
        );
        assert_eq!(attachments.items[0].name, "hook_success");
        assert_eq!(attachments.items[0].tokens, 1978 * 1782 / 2891);
        assert_eq!(context_detail(&serde_json::json!({}), "").unwrap().used, 0);
        // Shape seen from Claude Code 2.1.348 with tool search on.
        let mcp = serde_json::json!({
            "categories": [{"id": "mcp_tools_deferred", "name": "MCP tools (deferred)", "tokens": 263, "kind": "deferred"}],
            "mcpTools": [
                {"name": "mcp__cove__send", "serverName": "cove", "tokens": 111, "isLoaded": false},
                {"name": "mcp__cove__wait", "serverName": "cove", "tokens": 152, "isLoaded": false},
            ],
        });
        let d = context_detail(&mcp, "").unwrap();
        let items: Vec<(&str, &str)> = d.not_loaded[0]
            .items
            .iter()
            .map(|i| (i.name.as_str(), i.detail.as_str()))
            .collect();
        assert_eq!(
            items,
            [("mcp__cove__wait", "cove"), ("mcp__cove__send", "cove")]
        );
    }
}
