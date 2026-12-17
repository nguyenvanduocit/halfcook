//! A session's transcript as turns (pure): what a pane's chat draws. Each turn is a prompt or an answer. In an
//! answer, consecutive tool calls and earlier thoughts group into one run; its replies and its latest thought stay in
//! sight between runs.
use std::collections::BTreeSet;

use serde_json::Value;

use crate::view::Item;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    User,
    Assistant,
}

/// One prompt, or everything Claude did for one.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Turn {
    /// Names the turn among the others while items are appended.
    pub key: String,
    pub role: Role,
    pub parts: Vec<Part>,
    /// The answer's cost, once its turn is done and Claude reported one.
    pub cost: Option<f64>,
    /// The answer Claude is still writing: the last one while the session runs.
    pub live: bool,
    /// When the prompt was sent and when the answer ended, in unix seconds.
    pub started: Option<i64>,
    pub ended: Option<i64>,
    /// A prompt the host does not show yet: the chat shows it as on its way.
    pub sending: Option<Outgoing>,
    /// The answer's last point a fork or side chat can start from (an event seq), once Claude finished a message.
    pub fork_at: Option<u64>,
}

/// A prompt on its way to its host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Outgoing {
    pub id: u64,
    pub text: String,
    /// When it was sent, in unix seconds.
    pub since: i64,
    /// What its host is called on screen.
    pub to: String,
}

/// Prompt `o` as a turn of its own, after the transcript's.
pub(crate) fn sending_turn(o: &Outgoing) -> Turn {
    Turn {
        key: format!("sending/{}", o.id),
        role: Role::User,
        parts: vec![Part::One {
            key: "prompt".to_owned(),
            item: Box::new(Item::User {
                text: o.text.clone(),
                images: Vec::new(),
                files: Vec::new(),
                at: Some(o.since),
                from: None,
            }),
            stand: Stand::Plain,
        }],
        cost: None,
        live: false,
        started: Some(o.since),
        ended: None,
        sending: Some(o.clone()),
        fork_at: None,
    }
}

/// What a turn shows, each named by what it is (a tool call by its id), never by where it sits.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    /// One item, and how it stands: the answer's latest thought stays open.
    One {
        key: String,
        item: Box<Item>,
        stand: Stand,
    },
    /// Two or more tool calls and finished thoughts in a row, grouped into one line that opens to them.
    Run { key: String, steps: Vec<Item> },
}

/// How an item stands in its answer. The latest thought, one no later thought or reply follows, stands open:
/// the steps after it carry it out. Claude may still be writing it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stand {
    Plain,
    Open,
    Writing,
}

/// Compared whole to skip a redraw. Its only floats are costs, never NaN, so equality is total.
impl Eq for Part {}

impl Part {
    pub(crate) fn key(&self) -> &str {
        match self {
            Part::One { key, .. } | Part::Run { key, .. } => key,
        }
    }
}

/// The transcript as turns: each user prompt is one, and what follows it until the next prompt or the end of a
/// turn forms one answer. A turn Claude starts on its own is an answer of its own.
pub(crate) fn turns(items: &[Item], running: bool) -> Vec<Turn> {
    // Each answer's items with their index, and the prompt before it.
    let mut out: Vec<Turn> = Vec::new();
    let mut answer: Vec<(usize, &Item)> = Vec::new();
    let mut prompt: Option<Option<i64>> = None;
    let mut answering = false;
    for (i, item) in items.iter().enumerate() {
        if let Item::User { at, .. } = item {
            if answering {
                out.push(answer_turn(
                    out.len(),
                    &std::mem::take(&mut answer),
                    prompt.take(),
                    false,
                ));
            }
            out.push(Turn {
                key: format!("t{}", out.len()),
                role: Role::User,
                parts: vec![Part::One {
                    key: format!("user/{i}"),
                    item: Box::new(item.clone()),
                    stand: Stand::Plain,
                }],
                cost: None,
                live: false,
                started: *at,
                ended: None,
                sending: None,
                fork_at: None,
            });
            prompt = Some(*at);
            answering = false;
            continue;
        }
        answering = true;
        answer.push((i, item));
        if let Item::Done { .. } = item {
            out.push(answer_turn(
                out.len(),
                &std::mem::take(&mut answer),
                prompt.take(),
                false,
            ));
            answering = false;
        }
    }
    // A running session whose last item is a prompt (a new one, or one steered into the turn) is answering it,
    // though nothing has come back yet.
    let awaiting = running && matches!(items.last(), Some(Item::User { .. }));
    if answering || awaiting {
        out.push(answer_turn(out.len(), &answer, prompt, running));
    }
    out
}

/// One answer from its items; `prompt` is the time of the prompt it answers, if one started it.
fn answer_turn(
    n: usize,
    items: &[(usize, &Item)],
    prompt: Option<Option<i64>>,
    live: bool,
) -> Turn {
    let mut parts: Vec<Part> = Vec::new();
    let (mut cost, mut ended, mut fork_at) = (None, None, None);
    // The grouped steps waiting for the next item that is not one.
    let mut steps: Vec<(String, Item)> = Vec::new();
    let last = items.len().saturating_sub(1);
    // The latest thought: the last thought or reply, when it is a thought.
    let latest = items
        .iter()
        .rposition(|(_, it)| matches!(it, Item::Thinking { .. } | Item::Assistant { .. }))
        .filter(|&pos| matches!(items.get(pos), Some((_, Item::Thinking { .. }))));
    for (pos, (i, item)) in items.iter().enumerate() {
        let stand = match latest {
            Some(l) if l == pos && live && pos == last => Stand::Writing,
            Some(l) if l == pos => Stand::Open,
            _ => Stand::Plain,
        };
        match item {
            Item::Done { usd, at } => {
                cost = *usd;
                ended = *at;
                continue;
            }
            Item::ForkPoint { seq } => {
                fork_at = Some(*seq);
                continue;
            }
            // A launched agent is content, as a reply is: it ends a group of steps rather than joining one.
            Item::Tool { id, name, .. } if !is_content(name) => {
                steps.push((format!("tool/{id}"), (*item).clone()));
                continue;
            }
            Item::Thinking { .. } if stand == Stand::Plain => {
                steps.push((format!("thinking/{i}"), (*item).clone()));
                continue;
            }
            _ => {}
        }
        flush(&mut parts, &mut steps);
        parts.push(Part::One {
            key: item_key(*i, item),
            item: Box::new((*item).clone()),
            stand,
        });
    }
    flush(&mut parts, &mut steps);
    Turn {
        key: format!("t{n}"),
        role: Role::Assistant,
        parts,
        cost,
        live,
        started: prompt.flatten(),
        ended,
        sending: None,
        fork_at,
    }
}

/// Ends a group: one step stands alone, more form a run named after the first.
fn flush(parts: &mut Vec<Part>, steps: &mut Vec<(String, Item)>) {
    match steps.len() {
        0 => {}
        1 => {
            if let Some((key, item)) = steps.pop() {
                parts.push(Part::One {
                    key,
                    item: Box::new(item),
                    stand: Stand::Plain,
                });
            }
        }
        _ => {
            let key = steps
                .first()
                .map(|(k, _)| format!("run/{k}"))
                .unwrap_or_default();
            parts.push(Part::Run {
                key,
                steps: std::mem::take(steps).into_iter().map(|(_, i)| i).collect(),
            });
        }
    }
}

fn item_key(i: usize, item: &Item) -> String {
    match item {
        Item::Pending { request_id, .. } => format!("pending/{}", request_id.0),
        Item::Assistant { .. } => format!("text/{i}"),
        Item::Thinking { .. } => format!("thinking/{i}"),
        Item::Error { .. } => format!("error/{i}"),
        Item::Tool { id, .. } => format!("tool/{id}"),
        _ => format!("item/{i}"),
    }
}

/// How long a turn took, as "3s", "3m 5s" or "2h 4m": its two largest units, a zero one left out.
pub(crate) fn duration(seconds: i64) -> String {
    let s = seconds.max(0);
    let (h, m, sec) = (s / 3600, s % 3600 / 60, s % 60);
    let unit = |n: i64, u: &str| (n > 0).then(|| format!("{n}{u}"));
    let parts: Vec<String> = if h > 0 {
        [unit(h, "h"), unit(m, "m")].into_iter().flatten().collect()
    } else if m > 0 {
        [unit(m, "m"), unit(sec, "s")]
            .into_iter()
            .flatten()
            .collect()
    } else {
        vec![format!("{sec}s")]
    };
    parts.join(" ")
}

/// A turn's words: a prompt's text, or an answer's text blocks one after another.
pub(crate) fn turn_text(turn: &Turn) -> String {
    turn.parts
        .iter()
        .filter_map(|p| match p {
            Part::One { item, .. } => match item.as_ref() {
                Item::User { text, .. } | Item::Assistant { markdown: text } => Some(text.trim()),
                _ => None,
            },
            Part::Run { .. } => None,
        })
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Whether a prompt carries images or files: it cannot be sent again as it was, a transcript id is no upload.
pub(crate) fn has_attachments(turn: &Turn) -> bool {
    turn.parts.iter().any(|p| match p {
        Part::One { item, .. } => matches!(
            item.as_ref(),
            Item::User { images, files, .. } if !images.is_empty() || !files.is_empty()
        ),
        Part::Run { .. } => false,
    })
}

/// A run's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RunState {
    Running,
    Failed,
    Cancelled,
    Done,
}

/// Running while a call has no result and the answer is live, cancelled when it will not get one; failed when a
/// call failed.
pub(crate) fn run_state(tools: &[Item], live: bool) -> RunState {
    let results = tools.iter().map(|t| match t {
        Item::Tool { result, .. } => result.as_ref().map(|r| r.is_error),
        _ => Some(false),
    });
    let (mut unfinished, mut failed) = (false, false);
    for r in results {
        match r {
            None => unfinished = true,
            Some(true) => failed = true,
            Some(false) => {}
        }
    }
    match (unfinished, live, failed) {
        (true, true, _) => RunState::Running,
        (true, false, _) => RunState::Cancelled,
        (false, _, true) => RunState::Failed,
        (false, _, false) => RunState::Done,
    }
}

/// What a run of tool calls did: "Edited 2 files, ran 3 commands, and read 4 files". A file edited or read twice
/// counts once; thoughts count for nothing, and a run of thoughts alone is "Thought".
pub(crate) fn run_title(tools: &[Item]) -> String {
    let (mut edited, mut read) = (BTreeSet::new(), BTreeSet::new());
    let (mut commands, mut searches, mut agents, mut other) = (0_usize, 0_usize, 0_usize, 0_usize);
    for t in tools {
        let Item::Tool {
            id, name, input, ..
        } = t
        else {
            continue;
        };
        let path = || {
            ["file_path", "notebook_path"]
                .iter()
                .find_map(|k| input.get(*k).and_then(Value::as_str))
                .unwrap_or(id)
                .to_owned()
        };
        match name.as_str() {
            "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
                edited.insert(path());
            }
            "Read" => {
                read.insert(path());
            }
            "Bash" => commands = commands.saturating_add(1),
            "Grep" | "Glob" | "WebSearch" => searches = searches.saturating_add(1),
            n if crate::view::is_agent(n) => agents = agents.saturating_add(1),
            _ => other = other.saturating_add(1),
        }
    }
    let counted = |n: usize, verb: &str, one: &str, many: &str| {
        (n > 0).then(|| format!("{verb} {n} {}", if n == 1 { one } else { many }))
    };
    let said: Vec<String> = [
        counted(edited.len(), "edited", "file", "files"),
        counted(commands, "ran", "command", "commands"),
        counted(read.len(), "read", "file", "files"),
        counted(searches, "searched", "time", "times"),
        counted(agents, "ran", "subagent", "subagents"),
        counted(other, "used", "other tool", "other tools"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let thought = tools.iter().any(|t| matches!(t, Item::Thinking { .. }));
    let joined = match said.as_slice() {
        [] if thought => "thought".to_owned(),
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    };
    let mut chars = joined.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// One entry of Claude's todo list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Todo {
    pub text: String,
    pub state: TodoState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TodoState {
    Pending,
    Active,
    Done,
}

/// The todos of the newest TodoWrite call, if Claude made one: the active one named by its `activeForm`.
pub(crate) fn latest_todos(items: &[Item]) -> Vec<Todo> {
    let Some(input) = items.iter().rev().find_map(|i| match i {
        Item::Tool { name, input, .. } if name.eq_ignore_ascii_case("TodoWrite") => Some(input),
        _ => None,
    }) else {
        return Vec::new();
    };
    input
        .get("todos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|t| {
            let field = |k: &str| t.get(k).and_then(Value::as_str);
            let state = match field("status") {
                Some("completed") => TodoState::Done,
                Some("in_progress") => TodoState::Active,
                _ => TodoState::Pending,
            };
            let text = match state {
                TodoState::Active => field("activeForm").or_else(|| field("content")),
                _ => field("content"),
            }?;
            Some(Todo {
                text: text.to_owned(),
                state,
            })
        })
        .collect()
}

/// A tool call shown as content, as a reply is: an agent launch, words sent to one, or a question put to the user.
pub(crate) fn is_content(tool: &str) -> bool {
    crate::view::is_agent(tool) || matches!(tool, "SendMessage" | "AskUserQuestion")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::view::ToolBody;

    fn tool(id: &str) -> Item {
        Item::Tool {
            id: id.to_owned(),
            name: "Bash".to_owned(),
            input: json!({ "command": "ls" }),
            body: ToolBody::Raw(Value::Null),
            result: None,
            children: vec![],
            at: None,
        }
    }

    fn said(s: &str) -> Item {
        Item::Assistant {
            markdown: s.to_owned(),
        }
    }

    #[test]
    fn turns_group_steps_and_end_at_done() {
        let thought = || Item::Thinking { text: "hm".into() };
        let items = [
            Item::User {
                text: "go".into(),
                images: vec![],
                files: vec![],
                at: Some(100),
                from: None,
            },
            thought(),
            said("one"),
            tool("a"),
            thought(),
            tool("b"),
            said("two"),
            Item::Done {
                usd: Some(0.5),
                at: Some(285),
            },
            // A turn Claude starts on its own, with no prompt, still thinking.
            said("three"),
            tool("c"),
            thought(),
        ];
        let t = turns(&items, true);
        let keys: Vec<Vec<&str>> = t
            .iter()
            .map(|t| t.parts.iter().map(Part::key).collect())
            .collect();
        assert_eq!(
            keys,
            [
                vec!["user/0"],
                vec!["thinking/1", "text/2", "run/tool/a", "text/6"],
                vec!["text/8", "tool/c", "thinking/10"]
            ]
        );
        let [_, done, live] = t.as_slice() else {
            return assert_eq!(t.len(), 3);
        };
        assert_eq!(
            (done.cost, done.started, done.ended, done.live),
            (Some(0.5), Some(100), Some(285), false)
        );
        assert_eq!(turn_text(done), "one\n\ntwo");
        assert!(live.live);
        assert!(matches!(
            live.parts.last(),
            Some(Part::One {
                stand: Stand::Writing,
                ..
            })
        ));
        // Steps after the latest thought carry it out: it stays open beside them, out of their run.
        let mut acting = items.to_vec();
        acting.extend([tool("d"), tool("e")]);
        let stands: Vec<(String, Option<Stand>)> = turns(&acting, true)
            .last()
            .map(|t| {
                t.parts
                    .iter()
                    .map(|p| match p {
                        Part::One { key, stand, .. } => (key.clone(), Some(*stand)),
                        Part::Run { key, .. } => (key.clone(), None),
                    })
                    .collect()
            })
            .unwrap_or_default();
        assert_eq!(
            stands,
            [
                ("text/8".to_owned(), Some(Stand::Plain)),
                ("tool/c".to_owned(), Some(Stand::Plain)),
                ("thinking/10".to_owned(), Some(Stand::Open)),
                ("run/tool/d".to_owned(), None)
            ]
        );
        assert_eq!(duration(185), "3m 5s");
        assert_eq!(duration(180), "3m");
        assert_eq!(duration(7440), "2h 4m");
    }
}
