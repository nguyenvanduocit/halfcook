//! Projects and session records in `state.json` (written whole: temp file, then rename).
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use cove_proto::{
    Effort, HostSettings, Parent, PermissionMode, Project, ProjectId, SessionId, SessionInfo,
    SessionStatus, TitleSource,
};
use serde::{Deserialize, Serialize};

use crate::models::ClaudeModel;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("{path}: {reason}")]
    InvalidPath { path: String, reason: String },
    #[error("{0}")]
    InvalidImage(String),
    #[error("{0}")]
    InvalidFile(String),
    #[error("{0} not found")]
    NotFound(String),
    /// Writing the event log failed (disk full, permissions): the session cannot continue.
    #[error("cannot write the session log: {0}")]
    Disk(std::io::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("corrupt state: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectRecord {
    pub id: ProjectId,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionRecord {
    #[serde(flatten)]
    pub info: SessionInfo,
    pub claude_session_id: Option<String>,
    /// A child's first start: the parent's Claude conversation to fork, until the child has its own id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkStart>,
}

/// The Claude conversation a child forks on its first start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForkStart {
    /// The parent's Claude session id.
    pub claude_session: String,
    /// The assistant message to fork at (`--resume-session-at`); `None` forks the latest state.
    pub uuid: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    projects: BTreeMap<ProjectId, ProjectRecord>,
    sessions: BTreeMap<SessionId, SessionRecord>,
    /// What Claude Code listed when a session last started.
    #[serde(default)]
    claude_models: Vec<ClaudeModel>,
    /// Model ids a user saved on this host.
    #[serde(default)]
    saved_models: Vec<String>,
    /// When Claude Code last answered with its models (RFC 3339).
    #[serde(default)]
    models_checked_at: Option<String>,
    #[serde(default)]
    settings: HostSettings,
}

pub struct Store {
    dir: PathBuf,
    state: State,
}

pub(crate) fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

impl Store {
    pub fn open(dir: &Path) -> Result<Store, StoreError> {
        std::fs::create_dir_all(dir)?;
        let file = dir.join("state.json");
        let state = match std::fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Store {
            dir: dir.to_owned(),
            state,
        })
    }

    fn save(&self) -> Result<(), StoreError> {
        let tmp = self.dir.join("state.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.state)?)?;
        std::fs::rename(&tmp, self.dir.join("state.json"))?;
        Ok(())
    }

    #[must_use]
    pub fn claude_models(&self) -> &[ClaudeModel] {
        &self.state.claude_models
    }

    #[must_use]
    pub fn models_checked_at(&self) -> Option<&str> {
        self.state.models_checked_at.as_deref()
    }

    /// Keeps what Claude Code listed, checked now.
    pub fn set_claude_models(&mut self, models: Vec<ClaudeModel>) -> Result<(), StoreError> {
        self.state.claude_models = models;
        self.state.models_checked_at = Some(now_rfc3339());
        self.save()
    }

    #[must_use]
    pub fn saved_models(&self) -> &[String] {
        &self.state.saved_models
    }

    #[must_use]
    pub fn settings(&self) -> HostSettings {
        self.state.settings
    }

    pub fn set_settings(&mut self, settings: HostSettings) -> Result<(), StoreError> {
        self.state.settings = settings;
        self.save()
    }

    pub fn set_saved_models(&mut self, ids: Vec<String>) -> Result<(), StoreError> {
        self.state.saved_models = ids;
        self.save()
    }

    pub fn create_project(
        &mut self,
        name: &str,
        path: &str,
        create_dir: bool,
    ) -> Result<Project, StoreError> {
        let invalid = |reason: &str| StoreError::InvalidPath {
            path: path.to_owned(),
            reason: reason.to_owned(),
        };
        if path.starts_with('~') {
            return Err(invalid("use an absolute path, e.g. /Users/<you>/..."));
        }
        let dir = Path::new(path);
        if !dir.is_absolute() {
            return Err(invalid("the path must be absolute"));
        }
        if !dir.exists() {
            if !create_dir {
                return Err(invalid(
                    "does not exist (allow creating it to make the folder)",
                ));
            }
            std::fs::create_dir_all(dir)?;
        } else if !dir.is_dir() {
            return Err(invalid("not a directory"));
        }
        let name = match name.trim() {
            "" => dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path)
                .to_owned(),
            n => n.to_owned(),
        };
        let record = ProjectRecord {
            id: ProjectId(ulid::Ulid::new().to_string()),
            name,
            path: path.to_owned(),
        };
        self.state
            .projects
            .insert(record.id.clone(), record.clone());
        self.save()?;
        Ok(to_project(&record))
    }

    #[must_use]
    pub fn projects(&self) -> Vec<Project> {
        self.state.projects.values().map(to_project).collect()
    }

    #[must_use]
    pub fn project(&self, id: &ProjectId) -> Option<Project> {
        self.state.projects.get(id).map(to_project)
    }

    /// Forgets the project and its sessions (records and logs). The project folder is never touched.
    pub fn delete_project(&mut self, id: &ProjectId) -> Result<(), StoreError> {
        if self.state.projects.remove(id).is_none() {
            return Err(StoreError::NotFound(format!("project {id}")));
        }
        let gone: Vec<SessionId> = self
            .state
            .sessions
            .values()
            .filter(|s| &s.info.project_id == id)
            .map(|s| s.info.id.clone())
            .collect();
        for s in &gone {
            self.state.sessions.remove(s);
            self.remove_session_files(s)?;
        }
        self.save()
    }

    pub fn create_session(
        &mut self,
        project: &ProjectId,
        title: Option<String>,
        mode: PermissionMode,
        model: Option<String>,
        effort: Option<Effort>,
        child: Option<(ForkStart, Option<Parent>)>,
    ) -> Result<SessionRecord, StoreError> {
        if !self.state.projects.contains_key(project) {
            return Err(StoreError::NotFound(format!("project {project}")));
        }
        let (fork, parent) = child.unzip();
        let parent = parent.flatten();
        let untitled = match (&fork, &parent) {
            (None, _) => "New session",
            (Some(_), None) => "Fork",
            (Some(_), Some(_)) => "Side chat",
        };
        let (title, title_source) =
            match title.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) {
                Some(t) => (t, TitleSource::User),
                None => (untitled.to_owned(), TitleSource::Auto),
            };
        let record = SessionRecord {
            info: SessionInfo {
                id: SessionId(ulid::Ulid::new().to_string()),
                project_id: project.clone(),
                title,
                title_source,
                created_at: now_rfc3339(),
                status: SessionStatus::Idle,
                archived: false,
                mode,
                model,
                effort,
                shells: 0,
                parent,
            },
            claude_session_id: None,
            fork,
        };
        self.state
            .sessions
            .insert(record.info.id.clone(), record.clone());
        self.save()?;
        Ok(record)
    }

    #[must_use]
    pub fn sessions(&self, project: &ProjectId, include_archived: bool) -> Vec<SessionRecord> {
        self.state
            .sessions
            .values()
            .filter(|s| &s.info.project_id == project && (include_archived || !s.info.archived))
            .cloned()
            .collect()
    }

    /// The side chats of `id`, not their own.
    #[must_use]
    pub fn children(&self, id: &SessionId) -> Vec<SessionRecord> {
        self.state
            .sessions
            .values()
            .filter(|s| s.info.parent.as_ref().is_some_and(|p| &p.session == id))
            .cloned()
            .collect()
    }

    /// `id` and every side chat beside it, side chats before their parent.
    #[must_use]
    pub fn family(&self, id: &SessionId) -> Vec<SessionId> {
        let mut out = vec![];
        for child in self.children(id) {
            out.extend(self.family(&child.info.id));
        }
        out.push(id.clone());
        out
    }

    #[must_use]
    pub fn all_sessions(&self) -> Vec<SessionRecord> {
        self.state.sessions.values().cloned().collect()
    }

    #[must_use]
    pub fn session(&self, id: &SessionId) -> Option<SessionRecord> {
        self.state.sessions.get(id).cloned()
    }

    pub fn update_session(
        &mut self,
        id: &SessionId,
        f: impl FnOnce(&mut SessionRecord),
    ) -> Result<SessionRecord, StoreError> {
        let record = self
            .state
            .sessions
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(format!("session {id}")))?;
        f(record);
        let out = record.clone();
        self.save()?;
        Ok(out)
    }

    /// Sets an automatic title; a title the user chose is never replaced. Returns whether it changed.
    pub fn set_auto_title(&mut self, id: &SessionId, title: &str) -> Result<bool, StoreError> {
        let record = self
            .state
            .sessions
            .get_mut(id)
            .ok_or_else(|| StoreError::NotFound(format!("session {id}")))?;
        if record.info.title_source == TitleSource::User || record.info.title == title {
            return Ok(false);
        }
        record.info.title = title.to_owned();
        self.save()?;
        Ok(true)
    }

    pub fn delete_session(&mut self, id: &SessionId) -> Result<(), StoreError> {
        if self.state.sessions.remove(id).is_none() {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        self.remove_session_files(id)?;
        self.save()
    }

    fn remove_session_files(&self, id: &SessionId) -> Result<(), StoreError> {
        let sessions = self.dir.join("sessions");
        for r in [
            std::fs::remove_file(sessions.join(format!("{id}.jsonl"))),
            std::fs::remove_dir_all(sessions.join(id.0.as_str())),
        ] {
            match r {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

fn to_project(r: &ProjectRecord) -> Project {
    Project {
        id: r.id.clone(),
        name: r.name.clone(),
        path: r.path.clone(),
        missing: !Path::new(&r.path).is_dir(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn project_path_rules() {
        let state = tmp();
        let work = tmp();
        let mut s = Store::open(state.path()).unwrap();

        let e = s.create_project("x", "~/x", false).unwrap_err().to_string();
        assert!(
            e.contains("~/x") && e.contains("use an absolute path, e.g. /Users/<you>/"),
            "{e}"
        );
        let e = s
            .create_project("x", "proj/x", false)
            .unwrap_err()
            .to_string();
        assert!(e.contains("proj/x") && e.contains("absolute"), "{e}");

        let missing = work.path().join("new-app");
        let missing_s = missing.to_str().unwrap();
        let e = s
            .create_project("x", missing_s, false)
            .unwrap_err()
            .to_string();
        assert!(e.contains(missing_s) && e.contains("does not exist"), "{e}");
        assert!(!missing.exists());

        let p = s.create_project("app", missing_s, true).unwrap();
        assert!(missing.is_dir());
        assert_eq!(
            (p.name.as_str(), p.path.as_str(), p.missing),
            ("app", missing_s, false)
        );

        let file = work.path().join("f.txt");
        std::fs::write(&file, "x").unwrap();
        let e = s
            .create_project("f", file.to_str().unwrap(), true)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not a directory"), "{e}");
    }

    #[test]
    fn missing_project_flagged() {
        let state = tmp();
        let work = tmp();
        let dir = work.path().join("gone");
        std::fs::create_dir(&dir).unwrap();
        let mut s = Store::open(state.path()).unwrap();
        let p = s
            .create_project("gone", dir.to_str().unwrap(), false)
            .unwrap();
        assert!(!s.projects()[0].missing);
        std::fs::remove_dir(&dir).unwrap();
        assert!(s.projects()[0].missing);
        assert!(s.project(&p.id).unwrap().missing);
    }

    #[test]
    fn state_survives_reopen() {
        let state = tmp();
        let work = tmp();
        let (pid, sid) = {
            let mut s = Store::open(state.path()).unwrap();
            let p = s
                .create_project("w", work.path().to_str().unwrap(), false)
                .unwrap();
            let auto = s
                .create_session(&p.id, None, PermissionMode::Default, None, None, None)
                .unwrap();
            assert_eq!(
                (auto.info.title.as_str(), auto.info.title_source),
                ("New session", TitleSource::Auto)
            );
            let named = s
                .create_session(
                    &p.id,
                    Some("mine".into()),
                    PermissionMode::Default,
                    None,
                    None,
                    None,
                )
                .unwrap();
            assert_eq!(named.info.title_source, TitleSource::User);
            assert!(!s.set_auto_title(&named.info.id, "other").unwrap());
            assert!(s.set_auto_title(&auto.info.id, "fix login").unwrap());
            s.update_session(&auto.info.id, |r| {
                r.claude_session_id = Some("c-1".into());
                r.info.archived = true;
                r.info.mode = PermissionMode::BypassPermissions;
            })
            .unwrap();
            (p.id, auto.info.id)
        };
        let s = Store::open(state.path()).unwrap();
        let r = s.session(&sid).unwrap();
        assert_eq!(r.info.title, "fix login");
        assert_eq!(r.claude_session_id.as_deref(), Some("c-1"));
        assert_eq!(r.info.mode, PermissionMode::BypassPermissions);
        assert_eq!(s.sessions(&pid, false).len(), 1);
        assert_eq!(s.sessions(&pid, true).len(), 2);
        assert_eq!(s.projects().len(), 1);
        assert!(state.path().join("state.json").is_file());
        assert_eq!(r.info.status, SessionStatus::Idle);
    }
}
