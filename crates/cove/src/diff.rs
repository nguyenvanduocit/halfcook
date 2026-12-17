//! Tool inputs that change files, as diffs (pure).
use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Line {
    Context(String),
    Added(String),
    Removed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hunk {
    /// `@@ -a,b +c,d @@`
    pub header: String,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FileDiff {
    pub path: String,
    pub hunks: Vec<Hunk>,
}

/// How a tool call's body is shown.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolBody {
    Diff(FileDiff),
    NewFile {
        path: String,
        text: String,
    },
    /// An AskUserQuestion call: what Claude asked and what the user picked.
    Asked(Vec<crate::present::Asked>),
    Raw(Value),
}

/// The diff an Edit, MultiEdit or Write call makes; a structured patch from the tool result wins.
#[must_use]
pub fn from_tool(name: &str, input: &Value, structured: Option<&Value>) -> Option<ToolBody> {
    let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    if let Some(patch) = structured
        .and_then(|s| s.get("structuredPatch"))
        .and_then(Value::as_array)
    {
        let path = structured
            .and_then(|s| str_of(s, "filePath"))
            .or_else(|| str_of(input, "file_path"))?;
        return Some(ToolBody::Diff(FileDiff {
            path,
            hunks: patch.iter().map(structured_hunk).collect(),
        }));
    }
    let path = str_of(input, "file_path")?;
    match name {
        "Edit" => {
            let hunks = text_hunks(&str_of(input, "old_string")?, &str_of(input, "new_string")?);
            Some(ToolBody::Diff(FileDiff { path, hunks }))
        }
        "MultiEdit" => {
            let hunks = input
                .get("edits")?
                .as_array()?
                .iter()
                .filter_map(|e| {
                    Some(text_hunks(
                        &str_of(e, "old_string")?,
                        &str_of(e, "new_string")?,
                    ))
                })
                .flatten()
                .collect();
            Some(ToolBody::Diff(FileDiff { path, hunks }))
        }
        "Write" => Some(ToolBody::NewFile {
            path,
            text: str_of(input, "content").unwrap_or_default(),
        }),
        _ => None,
    }
}

fn text_hunks(old: &str, new: &str) -> Vec<Hunk> {
    let diff = similar::TextDiff::from_lines(old, new);
    let mut unified = diff.unified_diff();
    unified.context_radius(3);
    unified
        .iter_hunks()
        .map(|h| Hunk {
            header: h.header().to_string().trim_end().to_owned(),
            lines: h
                .iter_changes()
                .map(|c| {
                    let text = c.value().trim_end_matches('\n').to_owned();
                    match c.tag() {
                        similar::ChangeTag::Equal => Line::Context(text),
                        similar::ChangeTag::Insert => Line::Added(text),
                        similar::ChangeTag::Delete => Line::Removed(text),
                    }
                })
                .collect(),
        })
        .collect()
}

fn structured_hunk(h: &Value) -> Hunk {
    let n = |k: &str| h.get(k).and_then(Value::as_u64).unwrap_or(0);
    Hunk {
        header: format!(
            "@@ -{},{} +{},{} @@",
            n("oldStart"),
            n("oldLines"),
            n("newStart"),
            n("newLines")
        ),
        lines: h
            .get("lines")
            .and_then(Value::as_array)
            .map(|lines| {
                lines
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|l| match l.split_at_checked(1) {
                        Some(("+", rest)) => Line::Added(rest.to_owned()),
                        Some(("-", rest)) => Line::Removed(rest.to_owned()),
                        Some((_, rest)) => Line::Context(rest.to_owned()),
                        None => Line::Context(String::new()),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn edit_becomes_diff() {
        let input = json!({"file_path": "/p/a.txt", "old_string": "a\nb", "new_string": "a\nc"});
        let Some(ToolBody::Diff(d)) = from_tool("Edit", &input, None) else {
            panic!("no diff")
        };
        assert_eq!(d.path, "/p/a.txt");
        assert_eq!(d.hunks.len(), 1);
        let lines = &d.hunks[0].lines;
        assert!(lines.contains(&Line::Removed("b".into())), "{lines:?}");
        assert!(lines.contains(&Line::Added("c".into())), "{lines:?}");
        assert!(lines.contains(&Line::Context("a".into())), "{lines:?}");

        let multi = json!({"file_path": "/p/m.rs", "edits": [
            {"old_string": "x", "new_string": "y"}, {"old_string": "1", "new_string": "2"}]});
        let Some(ToolBody::Diff(m)) = from_tool("MultiEdit", &multi, None) else {
            panic!("no diff")
        };
        assert_eq!(m.hunks.len(), 2);

        let write = json!({"file_path": "/p/new.md", "content": "hello"});
        assert_eq!(
            from_tool("Write", &write, None),
            Some(ToolBody::NewFile {
                path: "/p/new.md".into(),
                text: "hello".into()
            })
        );

        let patch = json!({"filePath": "/p/a.txt", "structuredPatch": [
            {"oldStart": 3, "oldLines": 2, "newStart": 3, "newLines": 2, "lines": [" a", "-b", "+c"]}]});
        let Some(ToolBody::Diff(s)) = from_tool("Edit", &input, Some(&patch)) else {
            panic!("no diff")
        };
        assert_eq!(s.hunks[0].header, "@@ -3,2 +3,2 @@");
        assert_eq!(
            s.hunks[0].lines,
            [
                Line::Context("a".into()),
                Line::Removed("b".into()),
                Line::Added("c".into())
            ]
        );

        assert_eq!(from_tool("Bash", &json!({"command": "ls"}), None), None);
    }
}
