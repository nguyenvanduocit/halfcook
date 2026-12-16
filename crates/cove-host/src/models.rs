//! The models a host offers its sessions: what its Claude Code lists when a session starts, what its Claude
//! `settings.json` names, and the ids a user saved on it. The listing is pure; [`read_settings`] is the one read.
use std::path::PathBuf;

use cove_proto::{Effort, ModelInfo, ModelSource};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A model as the host's Claude Code described it in its answer to `initialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaudeModel {
    /// The `--model` value: `default`, `opus`, …
    pub id: String,
    /// The full model id it stands for: `claude-opus-5-5`.
    pub resolved: Option<String>,
    pub label: String,
    pub efforts: Vec<Effort>,
}

/// Effort levels offered for a model Claude Code does not describe.
const UNKNOWN_EFFORTS: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Max];

/// The `settings.json` env keys that name a model.
const SETTINGS_ENV: [&str; 6] = [
    "ANTHROPIC_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_FABLE_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
];

/// The aliases offered before any session has started on the host, when Claude Code has listed nothing yet.
const FALLBACK: [(&str, &str); 4] = [
    ("default", "Default"),
    ("opus", "Opus"),
    ("sonnet", "Sonnet"),
    ("haiku", "Haiku"),
];

/// Claude Code's models in its answer to `initialize`; empty when it lists none.
#[must_use]
pub fn from_initialize(init: &Value) -> Vec<ClaudeModel> {
    let Some(models) = init.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    models.iter().filter_map(claude_model).collect()
}

fn claude_model(m: &Value) -> Option<ClaudeModel> {
    let text = |key: &str| {
        m.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let id = text("value")?.to_owned();
    // Older CLIs name the model in the description, before the dot ("Opus 5.5 · Best for …") and call it "Opus";
    // newer ones put "Opus 5.5" in displayName and only the purpose in the description.
    let label = text("description")
        .and_then(|d| d.split_once(" · ").map(|(name, _)| name))
        .or_else(|| text("displayName"))
        .unwrap_or(&id)
        .to_owned();
    let efforts = if m.get("supportsEffort").and_then(Value::as_bool) == Some(false) {
        Vec::new()
    } else {
        m.get("supportedEffortLevels")
            .and_then(Value::as_array)
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(|l| serde_json::from_value::<Effort>(l.clone()).ok())
                    .collect()
            })
            .unwrap_or_else(|| UNKNOWN_EFFORTS.to_vec())
    };
    Some(ClaudeModel {
        id,
        resolved: text("resolvedModel").map(str::to_owned),
        label,
        efforts,
    })
}

/// Claude Code's latest answer, then the models it listed before and left out this time: its answer depends on
/// remote settings it may not have loaded, so a shorter list is not a sign a model went away.
#[must_use]
pub fn merge(latest: Vec<ClaudeModel>, kept: &[ClaudeModel]) -> Vec<ClaudeModel> {
    let mut out = latest;
    for m in kept {
        if !out.iter().any(|x| x.id == m.id) {
            out.push(m.clone());
        }
    }
    out
}

/// The models a host offers: Claude Code's (or the fallback aliases while it has listed none), then those
/// `settings` names, then `saved`; each id once, in that order.
#[must_use]
pub fn offered(claude: &[ClaudeModel], settings: &Value, saved: &[String]) -> Vec<ModelInfo> {
    let mut out: Vec<ModelInfo> = if claude.is_empty() {
        FALLBACK
            .iter()
            .map(|(id, label)| ModelInfo {
                id: (*id).to_owned(),
                label: (*label).to_owned(),
                efforts: UNKNOWN_EFFORTS.to_vec(),
                source: ModelSource::Claude,
                default: false,
                older: false,
            })
            .collect()
    } else {
        // Claude's `default` entry is another name for one of its models: that model carries the mark instead.
        let default = claude
            .iter()
            .find(|m| m.id == "default")
            .and_then(|m| m.resolved.clone());
        // An alias (`opus`) follows its family's newest model; a full id (`claude-opus-4-8`) no alias points to is
        // an earlier version.
        let current: Vec<&str> = claude
            .iter()
            .filter(|m| !m.id.starts_with("claude-"))
            .filter_map(|m| m.resolved.as_deref())
            .collect();
        let mut marked = false;
        claude
            .iter()
            .filter(|m| m.id != "default")
            .map(|m| {
                let is_default = !marked && default.is_some() && m.resolved == default;
                marked |= is_default;
                ModelInfo {
                    id: m.id.clone(),
                    label: m.label.clone(),
                    efforts: m.efforts.clone(),
                    source: ModelSource::Claude,
                    default: is_default,
                    older: m.id.starts_with("claude-")
                        && !m.resolved.as_deref().is_some_and(|r| current.contains(&r)),
                }
            })
            .collect()
    };
    let efforts = |id: &str| {
        claude
            .iter()
            .find(|m| m.resolved.as_deref() == Some(id))
            .map_or_else(|| UNKNOWN_EFFORTS.to_vec(), |m| m.efforts.clone())
    };
    for id in settings_models(settings) {
        if !out.iter().any(|m| m.id == id) {
            out.push(ModelInfo {
                label: id.clone(),
                efforts: efforts(&id),
                source: ModelSource::Settings,
                default: false,
                older: false,
                id,
            });
        }
    }
    for id in saved {
        if !out.iter().any(|m| m.id == *id) {
            out.push(ModelInfo {
                id: id.clone(),
                label: id.clone(),
                efforts: efforts(id),
                source: ModelSource::Saved,
                default: false,
                older: false,
            });
        }
    }
    out
}

/// The model ids `settings` names.
fn settings_models(settings: &Value) -> Vec<String> {
    let named = |v: Option<&Value>| {
        v.and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let mut out = Vec::new();
    if let Some(id) = named(settings.get("model")) {
        out.push(id);
    }
    for key in SETTINGS_ENV {
        if let Some(id) = named(settings.get("env").and_then(|e| e.get(key))) {
            out.push(id);
        }
    }
    out
}

/// Ids worth saving: trimmed, not empty, each once, in the order given.
#[must_use]
pub fn clean_ids(ids: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in ids {
        let id = id.trim().to_owned();
        if !id.is_empty() && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// The host's Claude `settings.json` (in `CLAUDE_CONFIG_DIR`, else `~/.claude`); `Null` when it cannot be read.
/// `env` is the environment `claude` runs with; empty means it inherits the daemon's.
#[must_use]
pub fn read_settings(env: &[(String, String)], home: PathBuf) -> Value {
    let configured = if env.is_empty() {
        std::env::var("CLAUDE_CONFIG_DIR").ok()
    } else {
        env.iter()
            .find(|(k, _)| k == "CLAUDE_CONFIG_DIR")
            .map(|(_, v)| v.clone())
    };
    let dir = configured.map_or_else(|| home.join(".claude"), PathBuf::from);
    std::fs::read(dir.join("settings.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or(Value::Null)
}
