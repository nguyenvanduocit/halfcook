//! The PTY on macOS and Linux, over `rustix`.
//!
//! The shell is started through cove-host itself (`cove-host pty-exec`): that process makes the PTY its controlling
//! terminal (`setsid`, `TIOCSCTTY`) and then `exec`s the login shell, so no `unsafe` `pre_exec` hook is needed.
use std::fs::File;
use std::io::{self, Read, Write as _};
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, PoisonError};

use rustix::event::{PollFd, PollFlags};
use rustix::fs::{Mode, OFlags};
use rustix::io::{Errno, FdFlags};
use rustix::process::{Pid, Signal, WaitOptions};
use rustix::termios::Winsize;

use super::{Ended, HANGUP_GRACE, TERM_ENV};

/// A login shell running in a pseudoterminal; cove-host holds the master side.
pub struct Pty {
    master: File,
    pid: u32,
    pgid: u32,
    /// How the shell ended once [`Pty::wait`] has reaped it; the lock also keeps two callers from reaping at once.
    exit: Mutex<Option<Ended>>,
    /// The reader's other end: dropping it stops the reader ([`Pty::stop_reading`]).
    stop: Mutex<Option<UnixStream>>,
}

/// Reads what the shell writes. A blocking read; it returns 0 once no process has the terminal open, or once
/// [`Pty::stop_reading`] was called (the output then stays in the terminal for whoever reads it next).
pub struct PtyReader {
    master: File,
    stop: UnixStream,
}

impl Read for PtyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let mut fds = [
                PollFd::new(&self.master, PollFlags::IN),
                PollFd::new(&self.stop, PollFlags::IN),
            ];
            match rustix::event::poll(&mut fds, None) {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            let [master, stop] = &fds;
            // Checked first: once asked to stop, no more output is taken from the terminal.
            if !stop.revents().is_empty() {
                return Ok(0);
            }
            if !master.revents().is_empty() {
                break;
            }
        }
        match self.master.read(buf) {
            // Linux reports a master whose terminal side is closed with EIO rather than end of file.
            Err(e) if Errno::from_io_error(&e) == Some(Errno::IO) => Ok(0),
            other => other,
        }
    }
}

impl Pty {
    /// Starts the user's login shell (`$SHELL` as `envcap` sees it) in `folder` on a new `cols`×`rows` terminal.
    /// `env` is the shell's whole environment (the captured login environment); `TERM` and `COLORTERM` are set on top.
    pub fn spawn(folder: &Path, cols: u16, rows: u16, env: &[(String, String)]) -> io::Result<Pty> {
        let program = crate::restart::program_path()
            .ok_or_else(|| io::Error::other("cannot tell which program runs"))?;
        let shell = crate::envcap::login_shell().unwrap_or_else(|| "/bin/sh".to_owned());
        let master = open_master()?;
        let name = rustix::pty::ptsname(&master, Vec::new())?;
        let terminal = rustix::fs::open(
            name.as_c_str(),
            OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        // macOS refuses the size (ENOTTY) until the terminal side has been opened.
        set_size(master.as_fd(), cols, rows)?;
        // The command, and with it the terminal side's three fds, is dropped at the end of this statement: the
        // shell then holds the only ones, so the master reads end of file once it and its children exit.
        let child = Command::new(program)
            .arg("pty-exec")
            .arg("--folder")
            .arg(folder)
            .arg("--")
            .arg(&shell)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .envs(TERM_ENV)
            .stdin(Stdio::from(terminal.try_clone()?))
            .stdout(Stdio::from(terminal.try_clone()?))
            .stderr(Stdio::from(terminal))
            .spawn()?;
        // `pty-exec` calls `setsid`, so the shell leads its own process group. It is reaped through `waitpid` in
        // `wait`, the same way as an adopted shell.
        let pid = child.id();
        Ok(Pty::adopted(master, pid, pid))
    }

    /// Takes over a shell a previous cove-host started, from the master it handed over across its `exec`.
    pub fn adopt(master: OwnedFd, pid: u32, pgid: u32) -> io::Result<Pty> {
        rustix::io::fcntl_setfd(&master, FdFlags::CLOEXEC)?;
        Ok(Pty::adopted(master, pid, pgid))
    }

    fn adopted(master: OwnedFd, pid: u32, pgid: u32) -> Pty {
        Pty {
            master: File::from(master),
            pid,
            pgid,
            exit: Mutex::new(None),
            stop: Mutex::new(None),
        }
    }

    /// The master side, for the restart hand-over.
    #[must_use]
    pub fn master(&self) -> BorrowedFd<'_> {
        self.master.as_fd()
    }

    /// A reader of the shell's output on its own copy of the master. One reader per PTY: a second one replaces the
    /// first's stop.
    pub fn reader(&self) -> io::Result<PtyReader> {
        let (stop, stopped) = UnixStream::pair()?;
        let reader = PtyReader {
            master: self.master.try_clone()?,
            stop: stopped,
        };
        *self.stop.lock().unwrap_or_else(PoisonError::into_inner) = Some(stop);
        Ok(reader)
    }

    /// Makes the reader return 0 without taking more output, for a restart that hands the terminal over.
    pub fn stop_reading(&self) {
        self.stop
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }

    /// Types `bytes` into the terminal. Blocks while the terminal's input queue is full.
    pub fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        (&self.master).write_all(bytes)
    }

    /// Sets the window size; the kernel sends `SIGWINCH` to the foreground process group.
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        set_size(self.master.as_fd(), cols, rows)
    }

    #[must_use]
    pub fn pid(&self) -> u32 {
        self.pid
    }

    #[must_use]
    pub fn pgid(&self) -> u32 {
        self.pgid
    }

    /// How the shell ended if it has exited, without blocking.
    ///
    /// Keep a [`PtyReader`] draining the output until it reads end of file, after [`Pty::hangup`] too: on macOS a
    /// shell whose output nobody reads cannot finish exiting, and this stays `None`.
    pub fn wait(&self) -> io::Result<Option<Ended>> {
        let mut exit = self.exit.lock().unwrap_or_else(PoisonError::into_inner);
        if exit.is_none() {
            let Some((_, status)) =
                rustix::process::waitpid(Some(pid(self.pid)?), WaitOptions::NOHANG)?
            else {
                return Ok(None);
            };
            // A signal leaves no exit code.
            *exit = Some(Ended {
                code: status.exit_status(),
            });
        }
        Ok(*exit)
    }

    /// Hangs the terminal up, returning at once: `SIGHUP` now, then 3 s later `SIGKILL` to whichever of those groups
    /// is still alive. The groups are the shell's and the terminal's foreground job's (a job-control shell runs each
    /// job in its own group), so a foreground job that ignores `SIGHUP` still ends. A background job that ignores it
    /// is not reached.
    ///
    /// Keep a [`PtyReader`] draining the output until end of file: on macOS a killed shell whose output nobody reads
    /// cannot finish exiting.
    pub fn hangup(&self) {
        let shell = match pid(self.pgid) {
            Ok(group) => group,
            Err(e) => return tracing::warn!("pty: no process group to hang up: {e}"),
        };
        let mut groups = vec![shell];
        add_foreground(&mut groups, self.master.as_fd());
        for &group in &groups {
            // ESRCH: the group is already gone.
            let _ = rustix::process::kill_process_group(group, Signal::HUP);
        }
        // The foreground group is read again at the deadline (the shell may have started another job by then), so
        // the thread keeps its own copy of the master.
        let master = self.master.as_fd().try_clone_to_owned();
        let killer = std::thread::Builder::new()
            .name("pty-hangup".to_owned())
            .spawn(move || {
                std::thread::sleep(HANGUP_GRACE);
                if let Ok(master) = &master {
                    add_foreground(&mut groups, master.as_fd());
                }
                kill_groups(&groups);
            });
        if let Err(e) = killer {
            tracing::warn!("pty: cannot schedule SIGKILL for group {}: {e}", self.pgid);
        }
    }

    /// `SIGKILL` now to the shell's group and the terminal's foreground job's: [`Pty::hangup`]'s deadline, for a caller
    /// that cannot wait for it (a restart about to `exec`).
    pub fn kill(&self) {
        let Ok(shell) = pid(self.pgid) else {
            return;
        };
        let mut groups = vec![shell];
        add_foreground(&mut groups, self.master.as_fd());
        kill_groups(&groups);
    }
}

/// `SIGKILL` to each group that still has a member: one that emptied has no process to end.
fn kill_groups(groups: &[Pid]) {
    for &group in groups {
        if rustix::process::test_kill_process_group(group).is_ok() {
            let _ = rustix::process::kill_process_group(group, Signal::KILL);
        }
    }
}

/// Adds the terminal's foreground process group to `groups` unless it is there already.
fn add_foreground(groups: &mut Vec<Pid>, master: BorrowedFd<'_>) {
    if let Ok(group) = rustix::termios::tcgetpgrp(master)
        && !groups.contains(&group)
    {
        groups.push(group);
    }
}

/// `cove-host pty-exec`: runs with the new terminal as stdin, stdout and stderr; makes it the controlling terminal of
/// a new session, enters `folder` and `exec`s `shell` as a login shell (argv0 `-<name>`). Returns only on failure.
pub fn pty_exec(folder: &Path, shell: &Path) -> io::Error {
    if let Err(e) = rustix::process::setsid() {
        return io::Error::new(e.kind(), format!("setsid: {e}"));
    }
    if let Err(e) = rustix::process::ioctl_tiocsctty(rustix::stdio::stdin()) {
        return io::Error::new(e.kind(), format!("TIOCSCTTY: {e}"));
    }
    if let Err(e) = std::env::set_current_dir(folder) {
        return io::Error::new(e.kind(), format!("{}: {e}", folder.display()));
    }
    let name = shell.file_name().unwrap_or(shell.as_os_str());
    let mut argv0 = std::ffi::OsString::from("-");
    argv0.push(name);
    let e = Command::new(shell).arg0(argv0).exec();
    io::Error::new(e.kind(), format!("{}: {e}", shell.display()))
}

/// A new master, close-on-exec from the moment it opens so no program another thread starts holds it. `/dev/ptmx`
/// is opened directly because macOS's `posix_openpt` takes no close-on-exec flag.
fn open_master() -> io::Result<OwnedFd> {
    let master = rustix::fs::open(
        "/dev/ptmx",
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    rustix::pty::grantpt(&master)?;
    rustix::pty::unlockpt(&master)?;
    Ok(master)
}

fn set_size(master: BorrowedFd<'_>, cols: u16, rows: u16) -> io::Result<()> {
    let size = Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    Ok(rustix::termios::tcsetwinsize(master, size)?)
}

fn pid(raw: u32) -> io::Result<Pid> {
    i32::try_from(raw)
        .ok()
        .and_then(Pid::from_raw)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("not a pid: {raw}")))
}
