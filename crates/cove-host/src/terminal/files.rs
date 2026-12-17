//! Files moved through a terminal: uploads stored for its shell, downloads streamed from the host.
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use cove_proto::FileInput;
use tokio::sync::mpsc;

/// Bytes of a downloaded file per message to the app.
const DOWNLOAD_CHUNK: usize = 256 * 1024;

/// Stores `files` in `dir` under their safe names (`crate::files::safe_name`), never replacing a file already there:
/// a taken name gets `-1`, `-2`... before its extension. Returns the stored paths in order.
pub fn store_uploads(dir: &Path, files: &[FileInput]) -> io::Result<Vec<PathBuf>> {
    let decoded = files
        .iter()
        .map(|f| {
            base64::engine::general_purpose::STANDARD
                .decode(&f.data_base64)
                .map(|bytes| (crate::files::safe_name(&f.name), bytes))
                .map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("bad data for {}: {e}", f.name),
                    )
                })
        })
        .collect::<io::Result<Vec<_>>>()?;
    std::fs::create_dir_all(dir)?;
    decoded
        .iter()
        .map(|(name, bytes)| store_new(dir, name, bytes))
        .collect()
}

/// Writes `bytes` to a new file in `dir` named `name`, or `name` with a number when it is taken.
fn store_new(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    for n in 0u32.. {
        let candidate = match (n, ext) {
            (0, _) => name.to_owned(),
            (n, Some(ext)) => format!("{stem}-{n}.{ext}"),
            (n, None) => format!("{stem}-{n}"),
        };
        let path = dir.join(candidate);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(bytes)?;
                return Ok(path);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(format!("no free name for {name}")))
}

/// `paths` as the shell reads them: each quoted, separated by spaces.
#[must_use]
pub fn quoted(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| shell_quote(&p.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// One word for a POSIX shell: single quotes, a single quote inside written `'\''`.
#[cfg(unix)]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// One word for cmd.exe and PowerShell: double quotes (a Windows file name has none inside).
#[cfg(windows)]
fn shell_quote(s: &str) -> String {
    format!("\"{s}\"")
}

/// The regular file `path` names, with symlinks resolved: a relative path is taken from `cwd`. Anything else (a
/// folder, a device, a fifo, a socket) is refused as `InvalidInput`.
pub fn download_path(cwd: &Path, path: &str) -> io::Result<PathBuf> {
    let resolved = std::fs::canonicalize(cwd.join(path))?;
    if !std::fs::metadata(&resolved)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", resolved.display()),
        ));
    }
    Ok(resolved)
}

/// Streams the regular file at `path` (from `download_path`) in chunks; the receiver ends with the file. A read that
/// fails ends it early.
pub fn stream_file(path: &Path) -> io::Result<mpsc::Receiver<Vec<u8>>> {
    let mut file = std::fs::File::open(path)?;
    // Checked again on the open file: the path may name something else by now.
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    let (tx, rx) = mpsc::channel(4);
    let shown = path.display().to_string();
    std::thread::Builder::new()
        .name("term-download".to_owned())
        .spawn(move || {
            let mut buf = vec![0u8; DOWNLOAD_CHUNK];
            loop {
                let n = match file.read(&mut buf) {
                    Ok(0) => return,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        tracing::warn!(path = %shown, error = %e, "cannot read a download");
                        return;
                    }
                };
                let Some(chunk) = buf.get(..n) else { return };
                if tx.blocking_send(chunk.to_vec()).is_err() {
                    return;
                }
            }
        })?;
    Ok(rx)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn quoted_paths_survive_spaces_and_quotes() {
        let paths = [PathBuf::from("/s/a b.txt"), PathBuf::from("/s/it's")];
        assert_eq!(quoted(&paths), r"'/s/a b.txt' '/s/it'\''s'");
    }
}
