//! The PTY on Windows: ConPTY through `portable-pty`. A restart starts a new process there, so there is no hand-over.
use std::io::{self, Read, Write as _};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize};

use super::{Ended, TERM_ENV};

/// The user's shell (`ComSpec`) running in a pseudoconsole.
pub struct Pty {
    /// The pseudoconsole; `None` once the shell has exited. Its output pipe reaches end of file only when the
    /// pseudoconsole closes, so `watch_exit` drops it as the shell exits.
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    writer: Mutex<Box<dyn io::Write + Send>>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
    pid: u32,
}

/// How often `watch_exit` asks whether the shell has exited.
const EXIT_POLL: Duration = Duration::from_millis(100);

/// Reads what the shell writes. A blocking read.
pub struct PtyReader(Box<dyn Read + Send>);

impl Read for PtyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Pty {
    /// Starts the user's shell in `folder` on a new `cols`×`rows` pseudoconsole. `env` is the shell's whole
    /// environment; `TERM` and `COLORTERM` are set on top.
    pub fn spawn(folder: &Path, cols: u16, rows: u16, env: &[(String, String)]) -> io::Result<Pty> {
        let pair = portable_pty::native_pty_system()
            .openpty(size(cols, rows))
            .map_err(io::Error::other)?;
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.env_clear();
        for (k, v) in env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .chain(TERM_ENV)
        {
            cmd.env(k, v);
        }
        cmd.cwd(folder);
        let child = pair.slave.spawn_command(cmd).map_err(io::Error::other)?;
        let pid = child
            .process_id()
            .ok_or_else(|| io::Error::other("the shell has no process id"))?;
        let writer = pair.master.take_writer().map_err(io::Error::other)?;
        // The slave holds the pseudoconsole too: only the master may keep it open from here.
        drop(pair.slave);
        let master = Arc::new(Mutex::new(Some(pair.master)));
        let child = Arc::new(Mutex::new(child));
        watch_exit(master.clone(), child.clone())?;
        Ok(Pty {
            master,
            writer: Mutex::new(writer),
            child,
            pid,
        })
    }

    /// A reader of the shell's output.
    pub fn reader(&self) -> io::Result<PtyReader> {
        lock(&self.master)
            .as_ref()
            .ok_or_else(closed)?
            .try_clone_reader()
            .map(PtyReader)
            .map_err(io::Error::other)
    }

    /// Types `bytes` into the pseudoconsole.
    pub fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        let mut writer = lock(&self.writer);
        writer.write_all(bytes)?;
        writer.flush()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        lock(&self.master)
            .as_ref()
            .ok_or_else(closed)?
            .resize(size(cols, rows))
            .map_err(io::Error::other)
    }

    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Windows has no process groups: the shell's own id.
    #[must_use]
    pub fn pgid(&self) -> u32 {
        self.pid
    }

    /// How the shell ended if it has exited, without blocking. Windows always has an exit code.
    pub fn wait(&self) -> io::Result<Option<Ended>> {
        Ok(lock(&self.child).try_wait()?.map(|status| Ended {
            code: Some(i32::from_ne_bytes(status.exit_code().to_ne_bytes())),
        }))
    }

    /// Ends the shell at once: Windows has no hang-up signal to give it a grace period with.
    pub fn hangup(&self) {
        if let Err(e) = lock(&self.child).kill() {
            tracing::debug!("pty: cannot end shell {}: {e}", self.pid);
        }
    }
}

/// Closes the pseudoconsole once the shell exits (after `hangup` too), so the output reader reads end of file.
fn watch_exit(
    master: Arc<Mutex<Option<Box<dyn MasterPty + Send>>>>,
    child: Arc<Mutex<Box<dyn Child + Send + Sync>>>,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name("pty-exit".to_owned())
        .spawn(move || {
            loop {
                std::thread::sleep(EXIT_POLL);
                // An error asking means the process handle is unusable: nothing will report its exit either.
                if !matches!(lock(&child).try_wait(), Ok(None)) {
                    break;
                }
            }
            lock(&master).take();
        })
        .map(|_| ())
}

fn closed() -> io::Error {
    io::Error::other("the pseudoconsole is closed")
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

fn lock<T: ?Sized>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
