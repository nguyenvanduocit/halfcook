//! Who may use a host's direct listener: named bearer tokens, kept as SHA-256 hashes in
//! `<state_dir>/tokens.json` (0600). The token itself is shown once, in the connect link.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use sha2::{Digest as _, Sha256};

/// The token file under a host's state directory.
#[must_use]
pub fn tokens_file(state_dir: &Path) -> PathBuf {
    state_dir.join("tokens.json")
}

/// Token names to the hex SHA-256 of each token.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Tokens(BTreeMap<String, String>);

impl Tokens {
    /// The name `token` was issued to, if it is still valid.
    #[must_use]
    pub fn name_of(&self, token: &str) -> Option<&str> {
        let hash = hash(token);
        self.0
            .iter()
            .find(|(_, h)| **h == hash)
            .map(|(name, _)| name.as_str())
    }

    /// Issues a new token to `name`, replacing the one it had. Returns the token.
    pub fn issue(&mut self, name: &str) -> String {
        let bytes: [u8; 32] = rand::random();
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes);
        self.0.insert(name.to_owned(), hash(&token));
        token
    }

    /// Revokes `name`'s token; `false` when it had none.
    pub fn revoke(&mut self, name: &str) -> bool {
        self.0.remove(name).is_some()
    }

    /// The names holding a token.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.0.keys().map(String::as_str)
    }

    /// Reads the file; a missing file holds no tokens.
    pub fn load(path: &Path) -> std::io::Result<Tokens> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(std::io::Error::other),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Tokens::default()),
            Err(e) => Err(e),
        }
    }

    /// Writes the file (0600 on unix) through a rename, so a reader never sees half of it.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("tmp");
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(&tmp)?, &bytes)?;
        std::fs::rename(tmp, path)
    }
}

fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
