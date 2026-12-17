//! What the client remembers across launches: the session it had open and the choices last made.
use std::path::{Path, PathBuf};

use cove_net::DirectRoute;
use cove_proto::{Effort, PermissionMode, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Remembered {
    /// Host (its ID) and session open when the app last quit.
    pub last_session: Option<(String, SessionId)>,
    /// The permission mode last picked; new sessions start in it.
    #[serde(default)]
    pub last_mode: PermissionMode,
    /// The model last picked (`None`: Claude's default); new sessions start on it.
    #[serde(default)]
    pub last_model: Option<String>,
    /// The effort last picked (`None`: Claude's default); new sessions start with it.
    #[serde(default)]
    pub last_effort: Option<Effort>,
}

impl Remembered {
    /// Loads the file; a missing or unreadable file is an empty list.
    #[must_use]
    pub fn load(path: &Path) -> Remembered {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?,
        )?;
        std::fs::rename(tmp, path)
    }
}

/// The direct routes added with a connect link. Each carries a token, so the file is 0600.
#[must_use]
pub fn direct_file() -> PathBuf {
    state_dir().join("direct.json")
}

/// Reads the direct routes; a missing or unreadable file holds none.
#[must_use]
pub fn load_direct(path: &Path) -> Vec<DirectRoute> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// Writes the direct routes through a rename, readable by this user only.
pub fn save_direct(path: &Path, routes: &[DirectRoute]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    let bytes = serde_json::to_vec_pretty(routes).map_err(std::io::Error::other)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&tmp)?, &bytes)?;
    std::fs::rename(tmp, path)
}

/// The client's state directory.
#[must_use]
pub fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Application Support/cove/client")
}

/// Which installed app this is (`COVE_CHANNEL`, set by `scripts/install-app.sh`). All apps share `hosts.json`,
/// and each runs its own Tailscale node: two processes signed in with one node key push each other off the
/// tailnet. The two dev apps take turns: you use one while the other is rebuilt and replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Release,
    DevA,
    DevB,
}

impl Channel {
    /// `dev-a` and `dev-b` are the dev apps; anything else, or nothing, is the release app.
    #[must_use]
    pub fn parse(value: Option<&std::ffi::OsStr>) -> Self {
        match value.and_then(std::ffi::OsStr::to_str) {
            Some("dev-a") => Self::DevA,
            Some("dev-b") => Self::DevB,
            _ => Self::Release,
        }
    }

    /// Where this app's Tailscale node keeps its keys.
    #[must_use]
    pub fn node_dir(self) -> PathBuf {
        match self {
            Self::Release => state_dir(),
            Self::DevA => state_dir().join("dev-a"),
            Self::DevB => state_dir().join("dev-b"),
        }
    }

    /// This app's node name on the tailnet, from the client's `name`.
    #[must_use]
    pub fn node_name(self, name: String) -> String {
        match self {
            Self::Release => name,
            Self::DevA => format!("{name}-dev-a"),
            Self::DevB => format!("{name}-dev-b"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_dev_app_has_a_node_of_its_own() {
        let dev_a = Channel::parse(Some(std::ffi::OsStr::new("dev-a")));
        let dev_b = Channel::parse(Some(std::ffi::OsStr::new("dev-b")));
        assert_eq!((dev_a, dev_b), (Channel::DevA, Channel::DevB));
        assert_eq!(Channel::parse(None), Channel::Release);
        let [release, a, b] = [Channel::Release, dev_a, dev_b].map(Channel::node_dir);
        assert!(release != a && release != b && a != b);
        assert_eq!(dev_a.node_name("cove-mac".into()), "cove-mac-dev-a");
        assert_eq!(dev_b.node_name("cove-mac".into()), "cove-mac-dev-b");
        assert_eq!(Channel::Release.node_name("cove-mac".into()), "cove-mac");
    }

    #[test]
    fn hosts_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.json");
        assert_eq!(Remembered::load(&path), Remembered::default());
        let r = Remembered {
            last_session: Some(("01HOST".into(), SessionId("s1".into()))),
            ..Remembered::default()
        };
        r.save(&path).unwrap();
        assert_eq!(Remembered::load(&path), r);
    }
}
