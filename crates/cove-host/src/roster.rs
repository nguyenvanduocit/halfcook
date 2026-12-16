//! Pool membership is separate from local authorization. Never deserialize OAuth fields.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

#[derive(Default, Serialize, Deserialize)]
pub struct Roster {
    pub group: Option<String>,
    pub seats: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Export {
    seats: Vec<Seat>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Seat {
    seat_id: String,
    email: String,
}

impl Roster {
    pub fn load(dir: &Path) -> Result<Self, String> {
        match std::fs::read(dir.join("pool.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|_| "invalid pool.json".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".pool-{}", ulid::Ulid::new()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut f = options.open(&tmp)?;
        let result = (|| {
            f.write_all(&serde_json::to_vec_pretty(self)?)?;
            f.sync_all()?;
            std::fs::rename(&tmp, dir.join("pool.json"))
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(tmp);
        }
        result
    }

    pub fn import(&mut self, bytes: &[u8]) -> Result<usize, String> {
        let export: Export = serde_json::from_slice(bytes).map_err(|_| "invalid seats export")?;
        let mut seats = BTreeMap::new();
        for Seat { seat_id, email } in export.seats {
            if !crate::accounts::valid_id(&seat_id)
                || !valid_email(&email)
                || seats.insert(seat_id, email).is_some()
            {
                return Err("invalid or duplicate seat".into());
            }
        }
        let n = seats.len();
        self.seats.extend(seats);
        Ok(n)
    }

    /// Adds `id` to the pool with `email` as its label, or relabels it.
    pub fn enroll(&mut self, id: &str, email: &str) -> Result<(), String> {
        if !crate::accounts::valid_id(id) || !valid_email(email) {
            return Err("invalid seat ID or email".into());
        }
        self.seats.insert(id.to_owned(), email.to_owned());
        Ok(())
    }
}

fn valid_email(email: &str) -> bool {
    email.len() <= 254
        && email.contains('@')
        && !email.chars().any(|c| c.is_control() || c.is_whitespace())
}
