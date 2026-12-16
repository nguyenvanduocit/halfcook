//! Hosts the client knows and the session it had open, remembered across launches.
use std::path::{Path, PathBuf};

use cove_proto::{Effort, PermissionMode, SessionId};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Remembered {
    /// Tailscale names of hosts, e.g. `cove-host-mac-mini`.
    pub hosts: Vec<String>,
    /// Host and session open when the app last quit.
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
    /// How panes move, take focus and share the window (Settings › Panes).
    #[serde(default)]
    pub panes: crate::panes::PanePrefs,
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

    /// Adds a host once; returns whether it was new.
    pub fn add_host(&mut self, name: &str) -> bool {
        let Ok(name) = self.check_name(name) else {
            return false;
        };
        self.hosts.push(name);
        true
    }

    /// `name` trimmed, when it can be added: not empty, not this Mac, not listed yet; else why not.
    pub fn check_name(&self, name: &str) -> Result<String, &'static str> {
        let name = name.trim();
        if name.is_empty() {
            Err("Enter the host's Tailscale name.")
        } else if name == THIS_MAC {
            Err("This Mac is always listed.")
        } else if self.hosts.iter().any(|h| h == name) {
            Err("This host is already listed.")
        } else {
            Ok(name.to_owned())
        }
    }
}

/// The host on this Mac, reached through its unix socket. Always listed, never stored.
pub const THIS_MAC: &str = "This Mac";

/// The client's state directory.
#[must_use]
pub fn state_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join("Library/Application Support/cove/client")
}

/// Which installed app this is (`COVE_CHANNEL`, set by `scripts/install-app.sh`). Both apps share the hosts they
/// know, and each runs its own Tailscale node: two processes signed in with one node key push each other off the
/// tailnet, so cove.app and cove Dev.app could not run side by side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Channel {
    Release,
    Dev,
}

impl Channel {
    /// `dev` is the Dev app; anything else, or nothing, is the release app.
    #[must_use]
    pub fn parse(value: Option<&std::ffi::OsStr>) -> Self {
        if value == Some(std::ffi::OsStr::new("dev")) {
            Self::Dev
        } else {
            Self::Release
        }
    }

    /// Where this app's Tailscale node keeps its keys.
    #[must_use]
    pub fn node_dir(self) -> PathBuf {
        match self {
            Self::Release => state_dir(),
            Self::Dev => state_dir().join("dev"),
        }
    }

    /// This app's node name on the tailnet, from the client's `name`.
    #[must_use]
    pub fn node_name(self, name: String) -> String {
        match self {
            Self::Release => name,
            Self::Dev => format!("{name}-dev"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dev_app_has_a_node_of_its_own() {
        assert_eq!(
            Channel::parse(Some(std::ffi::OsStr::new("dev"))),
            Channel::Dev
        );
        assert_eq!(Channel::parse(None), Channel::Release);
        assert_ne!(Channel::Dev.node_dir(), Channel::Release.node_dir());
        assert_eq!(Channel::Dev.node_name("cove-mac".into()), "cove-mac-dev");
        assert_eq!(Channel::Release.node_name("cove-mac".into()), "cove-mac");
    }

    #[test]
    fn hosts_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("hosts.json");
        assert_eq!(Remembered::load(&path), Remembered::default());
        let mut r = Remembered::default();
        assert!(r.add_host(" cove-host-a "));
        assert!(!r.add_host("cove-host-a"));
        assert!(r.check_name(" This Mac ").is_err() && r.check_name("").is_err());
        r.last_session = Some(("cove-host-a".into(), SessionId("s1".into())));
        r.save(&path).unwrap();
        assert_eq!(Remembered::load(&path), r);
    }
}
