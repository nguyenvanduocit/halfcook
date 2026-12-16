//! The host's own ID: created once in the state dir, the same on every route that reaches the host.
use std::io::Write;
use std::path::Path;

const FILE: &str = "host-id";

/// The ID in `state_dir/host-id`, written as a new ULID only when the file is missing. Any other
/// failure to read it, or an empty file, is an error: the host never changes identity by accident.
pub fn load_or_create(state_dir: &Path) -> std::io::Result<String> {
    let path = state_dir.join(FILE);
    match std::fs::read_to_string(&path) {
        Ok(s) if !s.trim().is_empty() => return Ok(s.trim().to_owned()),
        Ok(_) => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{} is empty", path.display()),
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::create_dir_all(state_dir)?;
    let id = ulid::Ulid::new().to_string();
    let tmp = state_dir.join(format!(".{FILE}-{id}"));
    let written = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(id.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_once_then_kept() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let first = load_or_create(dir.path())?;
        assert_eq!(load_or_create(dir.path())?, first);
        std::fs::remove_file(dir.path().join(FILE))?;
        std::fs::create_dir(dir.path().join(FILE))?;
        assert!(load_or_create(dir.path()).is_err());
        Ok(())
    }
}
