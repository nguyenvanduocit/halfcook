//! Cove problem reports: the project a host takes them in (`cove-host self-improve`), and the report an agent files
//! with the `self_improve` tool.
use std::path::{Path, PathBuf};

use cove_proto::ProjectId;
use serde::{Deserialize, Serialize};

use crate::store::{Store, StoreError};

pub mod collect;
pub mod report;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Setting {
    project: ProjectId,
}

fn file(state_dir: &Path) -> PathBuf {
    state_dir.join("self-improve.json")
}

/// The project this host takes reports in, when it still exists.
pub fn load(state_dir: &Path, store: &Store) -> Result<Option<ProjectId>, StoreError> {
    let bytes = match std::fs::read(file(state_dir)) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let setting: Setting = serde_json::from_slice(&bytes)?;
    Ok(store.project(&setting.project).map(|p| p.id))
}

/// Takes reports in `project` from now on; `None` stops taking them.
pub fn save(state_dir: &Path, project: Option<&ProjectId>) -> Result<(), StoreError> {
    let path = file(state_dir);
    match project {
        None => match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        },
        Some(project) => {
            let tmp = state_dir.join("self-improve.json.tmp");
            let bytes = serde_json::to_vec_pretty(&Setting {
                project: project.clone(),
            })?;
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, &path)?;
            Ok(())
        }
    }
}

/// The project of `store` whose folder is `path` (compared after resolving links and `..`).
#[must_use]
pub fn project_at(store: &Store, path: &Path) -> Option<ProjectId> {
    let want = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    store
        .projects()
        .into_iter()
        .find(|p| std::fs::canonicalize(&p.path).unwrap_or_else(|_| PathBuf::from(&p.path)) == want)
        .map(|p| p.id)
}
