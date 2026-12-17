//! Files moved through a terminal: the paths of files stored for its shell ([`crate::files::FileStore::terminals`])
//! as it reads them, downloads streamed from the host.
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use tokio::sync::mpsc;

/// Bytes of a downloaded file per message to the app.
const DOWNLOAD_CHUNK: usize = 256 * 1024;

/// `paths` as the shell reads them: each quoted and followed by a space, as Terminal.app pastes a drop, so the next
/// word typed or pasted starts a word of its own.
#[must_use]
pub fn quoted(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| format!("{} ", shell_quote(&p.to_string_lossy()))).collect()
}

/// One word for a POSIX shell: single quotes, a single quote inside written `'\''`.
#[cfg(unix)]
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// One word for cmd.exe (the terminal's default shell, `ComSpec`) and PowerShell: double quotes. Single quotes would
/// be literal in PowerShell but are no quotes at all in cmd. Inside double quotes the path stays literal in both
/// because a stored file's name has no `"`, `$`, `%` or backtick ([`crate::files::safe_name`]).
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

    #[cfg(unix)]
    #[test]
    fn quoted_paths_survive_spaces_and_quotes() {
        let paths = [PathBuf::from("/s/a b.txt"), PathBuf::from("/s/it's")];
        assert_eq!(quoted(&paths), r"'/s/a b.txt' '/s/it'\''s' ");
    }
}
