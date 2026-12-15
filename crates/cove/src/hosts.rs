//! Hosts the client knows and the session it had open, remembered across launches.
use std::path::{Path, PathBuf};

use cove_proto::SessionId;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Remembered {
    /// Tailscale names of hosts, e.g. `cove-host-mac-mini`.
    pub hosts: Vec<String>,
    /// Host and session open when the app last quit.
    pub last_session: Option<(String, SessionId)>,
}

impl Remembered {
    /// Loads the file; a missing or unreadable file is an empty list.
    #[must_use]
    pub fn load(path: &Path) -> Remembered {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }

    /// Adds a host once; returns whether it was new.
    pub fn add_host(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() || name == THIS_MAC || self.hosts.iter().any(|h| h == name) {
            return false;
        }
        self.hosts.push(name.to_owned());
        true
    }
}

/// The host on this Mac, reached through its unix socket. Always listed, never stored.
pub const THIS_MAC: &str = "This Mac";

/// The client's state directory.
#[must_use]
pub fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    home.join("Library/Application Support/cove/client")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.json");
        assert_eq!(Remembered::load(&path), Remembered::default());
        let mut r = Remembered::default();
        assert!(r.add_host(" cove-host-a "));
        assert!(!r.add_host("cove-host-a"));
        r.last_session = Some(("cove-host-a".into(), SessionId("s1".into())));
        r.save(&path).unwrap();
        assert_eq!(Remembered::load(&path), r);
    }
}
