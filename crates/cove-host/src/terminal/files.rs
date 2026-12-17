//! Files moved through a terminal: uploads stored for its shell, downloads streamed from the host.
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

use base64::Engine as _;
use cove_proto::FileInput;
use tokio::sync::mpsc;

/// Bytes of a downloaded file per message to the app.
const DOWNLOAD_CHUNK: usize = 256 * 1024;

/// Stores `files` in `dir` under their [`upload_name`]s, never replacing a file already there: a taken name gets `-1`,
/// `-2`... before its extension. Returns the stored paths in order.
pub fn store_uploads(dir: &Path, files: &[FileInput]) -> io::Result<Vec<PathBuf>> {
    let decoded = files
        .iter()
        .map(|f| {
            base64::engine::general_purpose::STANDARD
                .decode(&f.data_base64)
                .map(|bytes| (upload_name(&f.name), bytes))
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

/// Characters replaced in an upload's name. `<>:"|?*` are reserved on Windows (`C:x` would name a path outside the
/// uploads folder, `x:y` an alternate data stream). `$`, `%` and the backtick would be live inside the double quotes
/// a Windows paste uses (PowerShell subexpressions and escapes, cmd variables).
const REPLACED: [char; 10] = ['<', '>', ':', '"', '|', '?', '*', '$', '%', '`'];

/// Names Windows keeps for devices, whatever the extension.
const DEVICES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// The name an upload is stored under, the same on every host: [`crate::files::safe_name`] (last component, no
/// leading dots, no control characters), with [`REPLACED`] characters as `_`, no trailing dots or spaces, and a
/// Windows device name (`CON`, `com1.txt`) prefixed with `_`. `file` when nothing is left.
#[must_use]
pub fn upload_name(name: &str) -> String {
    let safe: String = crate::files::safe_name(name)
        .chars()
        .map(|c| if REPLACED.contains(&c) { '_' } else { c })
        .collect();
    let trimmed = safe.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        return "file".to_owned();
    }
    let stem = trimmed.split('.').next().unwrap_or_default().trim_end();
    let numbered = |prefix: &str| {
        stem.len() == 4
            && stem
                .get(..3)
                .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
            && stem.as_bytes().get(3).is_some_and(u8::is_ascii_digit)
    };
    let device =
        DEVICES.iter().any(|d| stem.eq_ignore_ascii_case(d)) || numbered("COM") || numbered("LPT");
    if device {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

/// Writes `bytes` to a new file in `dir` named `name`, or `name` with a number when it is taken. Refuses a name
/// whose path would not sit directly in `dir`.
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
        if path.parent() != Some(dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{name} is not a plain file name"),
            ));
        }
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

/// One word for cmd.exe (the terminal's default shell, `ComSpec`) and PowerShell: double quotes. Single quotes would
/// be literal in PowerShell but are no quotes at all in cmd. Inside double quotes the path stays literal in both
/// because an upload's name has no `"`, `$`, `%` or backtick ([`upload_name`]).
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

/// Streams the regular file at `path` (from `download_path`) per `cove_net::DOWNLOAD_PROTOCOL`: its length as a
/// big-endian u64, then its bytes in chunks. A read that fails, or a file that shrank, ends the stream short, which
/// the app sees as a failed download. Blocks while it opens the file: call it off the runtime.
pub fn stream_file(path: &Path) -> io::Result<mpsc::Receiver<Vec<u8>>> {
    let file = open_regular(path)?;
    let len = file.metadata()?.len();
    let (tx, rx) = mpsc::channel(4);
    let shown = path.display().to_string();
    std::thread::Builder::new()
        .name("term-download".to_owned())
        .spawn(move || {
            if tx.blocking_send(len.to_be_bytes().to_vec()).is_err() {
                return;
            }
            // At most the length announced: a file that grew meanwhile is cut there.
            let mut file = file.take(len);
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

/// Opens `path` for reading only if it is a regular file, checked on the open handle. On Unix the open neither
/// follows a symlink nor waits (a fifo swapped in after `download_path` would block until a writer came).
fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    let file = {
        use rustix::fs::{Mode, OFlags};
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = rustix::fs::open(path, flags, Mode::empty())?;
        // Back to blocking reads: the download thread waits for the disk.
        rustix::fs::fcntl_setfl(&fd, rustix::fs::fcntl_getfl(&fd)? - OFlags::NONBLOCK)?;
        std::fs::File::from(fd)
    };
    #[cfg(windows)]
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_names_stay_plain_file_names() {
        assert_eq!(upload_name("C:evil.txt"), "C_evil.txt");
        assert_eq!(upload_name(".."), "file");
        assert_eq!(upload_name("a/b"), "b");
        assert_eq!(upload_name(r"a\b"), "b");
        assert_eq!(upload_name("CON"), "_CON");
        assert_eq!(upload_name("com1.txt"), "_com1.txt");
        assert_eq!(
            upload_name("it's $(x) `y` %z%.txt. "),
            "it's _(x) _y_ _z_.txt"
        );
        let dir = Path::new("uploads");
        assert_eq!(dir.join(upload_name("C:evil.txt")).parent(), Some(dir));
    }

    #[cfg(unix)]
    #[test]
    fn quoted_paths_survive_spaces_and_quotes() {
        let paths = [PathBuf::from("/s/a b.txt"), PathBuf::from("/s/it's")];
        assert_eq!(quoted(&paths), r"'/s/a b.txt' '/s/it'\''s'");
    }
}
