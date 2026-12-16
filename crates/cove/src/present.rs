//! What the client shows for wire data, and the answers it sends back (pure).
use std::collections::BTreeMap;

use cove_proto::{Effort, ErrorKind, PermissionMode, SessionStatus};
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
    let s = |v: &Value, k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    v.as_array()
        .map(|qs| {
            qs.iter()
                .map(|q| Question {
                    question: s(q, "question"),
                    header: s(q, "header"),
                    options: q
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|os| {
                            os.iter()
                                .map(|o| Choice {
                                    label: s(o, "label"),
                                    description: s(o, "description"),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    multi: q
                        .get("multiSelect")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// One question of an answered AskUserQuestion call, with what the user picked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    pub header: String,
    pub question: String,
    /// The chosen labels and "Other" text as one line; `None` when the user gave none.
    pub answer: Option<String>,
}

/// The questions of an AskUserQuestion call's `input`, each with its answer from the tool result's structured
/// `answers` (question text → answer).
#[must_use]
pub fn asked(input: &Value, structured: Option<&Value>) -> Vec<Asked> {
    let answers = structured.and_then(|s| s.get("answers"));
    questions(input.get("questions").unwrap_or(&Value::Null))
        .into_iter()
        .map(|q| Asked {
            answer: answers
                .and_then(|a| a.get(&q.question))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_owned),
            header: q.header,
            question: q.question,
        })
        .collect()
}

/// `AnswerQuestion.answers`: question text → the chosen labels in option order, then the "Other" text, joined
/// by ", ". A question with nothing chosen is left out.
#[must_use]
pub fn answers(qs: &[Question], picked: &[Picked]) -> BTreeMap<String, String> {
    qs.iter()
        .zip(picked)
        .filter_map(|(q, p)| {
            let mut chosen: Vec<&str> = q
                .options
                .iter()
                .map(|o| o.label.as_str())
                .filter(|l| p.labels.iter().any(|c| c == l))
                .collect();
            let other = p.other.trim();
            if !other.is_empty() {
                chosen.push(other);
            }
            (!chosen.is_empty()).then(|| (q.question.clone(), chosen.join(", ")))
        })
        .collect()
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
        .or_else(|| {
            input
                .as_object()
                .and_then(|o| o.values().find_map(Value::as_str))
        })
        .unwrap_or_default();
    cut(text.lines().next().unwrap_or_default(), 100)
}

/// A tool call's input as it reads in its card: a shell command as written, else one `key: value` line per field.
#[must_use]
pub fn tool_input_text(name: &str, input: &Value) -> String {
    if let ("Bash", Some(command)) = (name, input.get("command").and_then(Value::as_str)) {
        return command.to_owned();
    }
    match input.as_object() {
        Some(fields) => fields
            .iter()
            .map(|(k, v)| match v {
                Value::String(s) => format!("{k}: {s}"),
                other => format!("{k}: {other}"),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        None => serde_json::to_string_pretty(input).unwrap_or_default(),
    }
}

/// A tool result's text: a string, or the text blocks of a content array (other blocks as JSON, images left
/// to [`result_images`]), else the JSON.
#[must_use]
pub fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| image_data(b).is_none())
            .map(|b| {
                b.get("text")
                    .and_then(Value::as_str)
                    .map_or_else(|| b.to_string(), str::to_owned)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    }
}

/// The base64 data of each image block in a tool result's content array, in order.
#[must_use]
pub fn result_images(content: &Value) -> Vec<&str> {
    content
        .as_array()
        .map(|blocks| blocks.iter().filter_map(image_data).collect())
        .unwrap_or_default()
}

/// A content block's image data: `{"type": "image", "source": {"type": "base64", "data": ...}}`.
fn image_data(block: &Value) -> Option<&str> {
    let source = block
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| *t == "image")
        .and_then(|_| block.get("source"))?;
    source
        .get("type")
        .and_then(Value::as_str)
        .filter(|t| *t == "base64")
        .and_then(|_| source.get("data"))
        .and_then(Value::as_str)
}

/// What the user can do about an error, by kind.
#[must_use]
pub fn error_action(kind: ErrorKind, host: &str) -> Option<String> {
    match kind {
        ErrorKind::Generic => None,
        ErrorKind::AuthExpired => Some(format!("Check the account on {host} in Settings → Hosts → Manage.")),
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
    (
        PermissionMode::BypassPermissions,
        "bypassPermissions",
        "Bypass permissions",
    ),
];

/// The select value naming `mode`.
#[must_use]
pub fn mode_value(mode: PermissionMode) -> &'static str {
    MODES
        .iter()
        .find(|(m, _, _)| *m == mode)
        .map_or("default", |(_, v, _)| v)
}

/// The mode a select value names.
#[must_use]
pub fn mode_of(value: &str) -> Option<PermissionMode> {
    MODES
        .iter()
        .find(|(_, v, _)| *v == value)
        .map(|(m, _, _)| *m)
}

/// Models as the model select lists them: select value, label. The values are `claude --model` aliases, which
/// follow each family's newest model; `default` leaves the choice to Claude.
pub const MODELS: [(&str, &str); 4] = [
    ("default", "Default model"),
    ("opus", "Opus"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

/// How `model` reads: a select alias by its label ("Haiku"), any other id as it is.
#[must_use]
pub fn model_name(model: &str) -> String {
    MODELS
        .iter()
        .find(|(v, _)| *v == model)
        .map_or_else(|| model.to_owned(), |(_, label)| (*label).to_owned())
}

/// The select value naming `model`.
#[must_use]
pub fn model_value(model: Option<&str>) -> String {
    model.unwrap_or("default").to_owned()
}

/// The model a select value names; `None` is Claude's default.
#[must_use]
pub fn model_of(value: &str) -> Option<String> {
    (value != "default").then(|| value.to_owned())
}

/// Effort levels as the effort select lists them: select value, label.
pub const EFFORTS: [(Option<Effort>, &str, &str); 6] = [
    (None, "default", "Default effort"),
    (Some(Effort::Low), "low", "Low"),
    (Some(Effort::Medium), "medium", "Medium"),
    (Some(Effort::High), "high", "High"),
    (Some(Effort::Xhigh), "xhigh", "Extra high"),
    (Some(Effort::Max), "max", "Max"),
];

/// The select value naming `effort`.
#[must_use]
pub fn effort_value(effort: Option<Effort>) -> &'static str {
    EFFORTS
        .iter()
        .find(|(e, _, _)| *e == effort)
        .map_or("default", |(_, v, _)| v)
}

/// The effort a select value names: `Some(None)` is Claude's default, `None` an unknown value.
#[must_use]
pub fn effort_of(value: &str) -> Option<Option<Effort>> {
    EFFORTS
        .iter()
        .find(|(_, v, _)| *v == value)
        .map(|(e, _, _)| *e)
}

/// The client's Tailscale node name for a machine name: `cove-<machine>`, lowercased, other characters as `-`.
#[must_use]
pub fn client_node_name(machine: &str) -> String {
    let m: String = machine
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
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
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_owned()
}


/// A session status in words, for the sidebar and the header.
#[must_use]
pub fn status_word(s: SessionStatus) -> &'static str {
    match s {
        SessionStatus::Idle => "idle",
        SessionStatus::Running => "running",
        SessionStatus::WaitingForUser => "waiting for you",
        SessionStatus::Stopped => "stopped",
    }
}

/// How long before `now` (Unix seconds) the RFC 3339 time `at` was, as [`ago_secs`] says it; empty when `at`
/// does not parse.
#[must_use]
pub fn ago(at: &str, now: i64) -> String {
    unix_seconds(at)
        .map(|then| ago_secs(now.saturating_sub(then)))
        .unwrap_or_default()
}

/// `s` seconds, short: `now`, `5m`, `3h`, `2d`, `4w`, `7mo`, `2y`.
#[must_use]
pub fn ago_secs(s: i64) -> String {
    match s.max(0) {
        0..60 => "now".to_owned(),
        60..3_600 => format!("{}m", s / 60),
        3_600..86_400 => format!("{}h", s / 3_600),
        86_400..604_800 => format!("{}d", s / 86_400),
        604_800..2_592_000 => format!("{}w", s / 604_800),
        2_592_000..31_536_000 => format!("{}mo", s / 2_592_000),
        _ => format!("{}y", s / 31_536_000),
    }
}

/// A token count, short: `412`, `2.7k`, `38.2k`, `929k`, `1M`.
#[must_use]
pub fn tokens(n: u64) -> String {
    #[allow(clippy::cast_precision_loss)] // display only
    let f = n as f64;
    let short = |v: f64, unit: &str| {
        let s = if v < 100.0 {
            format!("{v:.1}")
        } else {
            format!("{v:.0}")
        };
        format!("{}{unit}", s.strip_suffix(".0").unwrap_or(&s))
    };
    match n {
        0..1_000 => n.to_string(),
        1_000..999_950 => short(f / 1_000.0, "k"),
        _ => short(f / 1_000_000.0, "M"),
    }
}

/// A length of time, as a clock reads it: `38s`, `4m 02s`, `1h 14m`.
#[must_use]
pub fn duration(secs: u64) -> String {
    match secs {
        0..60 => format!("{secs}s"),
        60..3_600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3_600, secs % 3_600 / 60),
    }
}

/// A percentage with at most one decimal, `.0` dropped: `0%`, `2.7%`, `31%`.
#[must_use]
pub fn percent(p: f32) -> String {
    let s = format!("{p:.1}");
    format!("{}%", s.strip_suffix(".0").unwrap_or(&s))
}

/// Resident memory, short: `14 MB`, `1.2 GB`.
#[must_use]
pub fn memory(bytes: u64) -> String {
    const MB: u64 = 1024 * 1024;
    #[allow(clippy::cast_precision_loss)] // display only
    let gb = bytes as f64 / (1024.0 * MB as f64);
    if bytes >= 1024 * MB {
        format!("{gb:.1} GB")
    } else {
        format!("{} MB", bytes.div_ceil(MB))
    }
}

/// Seconds since the Unix epoch of an RFC 3339 time (`2026-12-15T09:08:00.123Z`, `…+07:00`).
#[must_use]
pub fn unix_seconds(at: &str) -> Option<i64> {
    let field = |from: usize, to: usize| at.get(from..to)?.parse::<i64>().ok();
    let (y, mo, d) = (field(0, 4)?, field(5, 7)?, field(8, 10)?);
    let (h, mi, s) = (field(11, 13)?, field(14, 16)?, field(17, 19)?);
    let rest = at.get(19..)?;
    let rest = rest
        .strip_prefix('.')
        .map_or(rest, |r| r.trim_start_matches(|c: char| c.is_ascii_digit()));
    let offset = match rest.chars().next()? {
        'Z' | 'z' => 0,
        sign @ ('+' | '-') => {
            let (oh, om) = (
                rest.get(1..3)?.parse::<i64>().ok()?,
                rest.get(4..6)?.parse::<i64>().ok()?,
            );
            let off = oh * 3_600 + om * 60;
            if sign == '-' { -off } else { off }
        }
        _ => return None,
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3_600 + mi * 60 + s - offset)
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The folders on the way to `path`, each as its name and its path: `/a/b` is `/`, `a`, `b`.
#[must_use]
pub fn crumbs(path: &str) -> Vec<(String, String)> {
    let mut out = vec![("/".to_owned(), "/".to_owned())];
    let mut at = String::new();
    for part in path.split('/').filter(|p| !p.is_empty()) {
        at.push('/');
        at.push_str(part);
        out.push((part.to_owned(), at.clone()));
    }
    out
}

/// `path` without surrounding spaces or a trailing `/` (`/` stays `/`).
#[must_use]
pub fn clean_path(path: &str) -> &str {
    let path = path.trim();
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() && path.starts_with('/') {
        "/"
    } else {
        trimmed
    }
}

/// Whether `path` is `root` or inside it.
#[must_use]
pub fn within(path: &str, root: &str) -> bool {
    path == root
        || root == "/" && path.starts_with('/')
        || path
            .strip_prefix(root)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// The folders the picker's columns list, left to right: `root`, then each folder down to `selected`, which lists
/// last. A `selected` outside `root` starts the columns at `/`; an empty or relative one shows `root` alone.
#[must_use]
pub fn column_paths(root: &str, selected: &str) -> Vec<String> {
    let selected = clean_path(selected);
    if !selected.starts_with('/') {
        return vec![root.to_owned()];
    }
    let base = if within(selected, root) { root } else { "/" };
    let mut out = vec![base.to_owned()];
    let rest = if base == "/" {
        selected
    } else {
        &selected[base.len()..]
    };
    let mut at = base.to_owned();
    for part in rest.split('/').filter(|p| !p.is_empty()) {
        at = child_path(&at, part);
        out.push(at.clone());
    }
    out
}

/// An arrow key in the folder picker's columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    Left,
    Right,
}

/// The folder an arrow key moves the picker to from the last folder of `chain` (its columns, see
/// [`column_paths`]), given the sub-folders `listed` knows of a folder: Up and Down move among the folder's
/// siblings, Right into its first sub-folder, Left to its parent. `None`: nowhere to go.
#[must_use]
pub fn step<'a>(
    chain: &[String],
    listed: impl Fn(&str) -> Option<&'a [String]>,
    step: Step,
) -> Option<String> {
    let picked = chain.last()?;
    let first_child = || listed(picked)?.first().map(|f| child_path(picked, f));
    let Some(parent) = chain.len().checked_sub(2).and_then(|i| chain.get(i)) else {
        // The first column's folder itself: only into it.
        return matches!(step, Step::Down | Step::Right)
            .then(first_child)
            .flatten();
    };
    let siblings = || listed(parent);
    let at = || siblings()?.iter().position(|f| *f == folder_name(picked));
    let sibling = |i: usize| siblings()?.get(i).map(|f| child_path(parent, f));
    match step {
        Step::Left => Some(parent.clone()),
        Step::Right => first_child(),
        Step::Up => sibling(at()?.checked_sub(1)?),
        Step::Down => sibling(at().map_or(0, |i| i + 1)),
    }
}

/// The path of sub-folder `name` of `parent`.
#[must_use]
pub fn child_path(parent: &str, name: &str) -> String {
    if parent.ends_with('/') {
        format!("{parent}{name}")
    } else {
        format!("{parent}/{name}")
    }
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
        assert_eq!(
            (
                folder_name("/Users/me/code/cove/"),
                child_path("/", "tmp"),
                child_path("/tmp", "a")
            ),
            ("cove".to_owned(), "/tmp".to_owned(), "/tmp/a".to_owned())
        );
        assert_eq!(
            tool_summary("Bash", &json!({"command": "ls -la\nrm x"})),
            "ls -la"
        );
        assert_eq!(
            tool_summary("Edit", &json!({"file_path": "/a/b.rs", "old_string": "x"})),
            "/a/b.rs"
        );
        assert_eq!(tool_summary("mcp__x__y", &json!({"q": "hello"})), "hello");
        assert_eq!(cut("abcdef", 3), "abc…");
        assert_eq!(
            client_node_name("Work-MacBook-Air"),
            "cove-work-macbook-air"
        );
        assert_eq!(
            result_text(&json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}])),
            "a\nb"
        );
        let read_png = json!([
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBO"}},
            {"type": "text", "text": "a screenshot"}
        ]);
        assert_eq!(
            (result_text(&read_png), result_images(&read_png)),
            ("a screenshot".to_owned(), vec!["iVBO"])
        );
        assert_eq!(mode_of("acceptEdits"), Some(PermissionMode::AcceptEdits));
        assert_eq!(
            (model_of("default"), model_of("opus"), model_value(None)),
            (None, Some("opus".to_owned()), "default".to_owned())
        );
        assert_eq!(
            (effort_of("xhigh"), effort_of("default"), effort_of("huge")),
            (Some(Some(Effort::Xhigh)), Some(None), None)
        );
    }

    #[test]
    fn times_and_crumbs() {
        let t = unix_seconds("2026-12-15T09:08:00Z").unwrap();
        assert_eq!(t, 1_797_325_680);
        assert_eq!(unix_seconds("2026-12-15T16:08:00.123456+07:00"), Some(t));
        assert_eq!(unix_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_seconds("garbage"), None);
        assert_eq!(
            (
                ago("2026-12-15T09:08:00Z", t + 30),
                ago("2026-12-15T09:08:00Z", t + 300)
            ),
            ("now".to_owned(), "5m".to_owned())
        );
        assert_eq!(
            (
                ago("2026-12-15T09:08:00Z", t + 7_200),
                ago("2026-12-15T09:08:00Z", t + 172_800)
            ),
            ("2h".to_owned(), "2d".to_owned())
        );
        assert_eq!(ago("x", t), "");
        let c = crumbs("/Users/me/code");
        assert_eq!(
            c.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(),
            ["/", "Users", "me", "code"]
        );
        assert_eq!(c.last().map(|(_, p)| p.as_str()), Some("/Users/me/code"));
        assert_eq!(crumbs("/").len(), 1);
    }
}
