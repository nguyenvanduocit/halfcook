//! The local control endpoint on Windows: a named pipe in place of the unix socket. Tokio has no unix
//! sockets on Windows, and the CLI (`status`, `login`, `logout`) still needs a same-machine channel
//! that only reaches this host.
use std::io;
use std::path::Path;
use std::time::Duration;

use tokio::net::windows::named_pipe::{
    ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions,
};

/// `ERROR_PIPE_BUSY`: every instance of the pipe is taken; the server creates the next one at once.
const ERROR_PIPE_BUSY: i32 = 231;
/// How long a client waits for a busy pipe before giving up.
const BUSY_RETRIES: u32 = 50;
const BUSY_WAIT: Duration = Duration::from_millis(20);
/// How long `bind` waits for the instances of a host that is stopping to close.
const BIND_WAIT: Duration = Duration::from_secs(5);

/// Pipe name for a state directory. Pipes share one machine-wide namespace, so the name is derived from
/// the state directory: two hosts with different state directories (tests, another user) never collide.
/// Windows paths are case-insensitive, so the key is lowercased.
#[must_use]
pub fn name_for(state_dir: &Path) -> String {
    let key = state_dir.to_string_lossy().to_lowercase();
    format!(r"\\.\pipe\cove-host-{:016x}", fnv1a(key.as_bytes()))
}

/// FNV-1a: stable across builds and platforms, unlike `DefaultHasher`.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Accepts connections on a named pipe, one pipe instance per connection.
pub struct PipeListener {
    name: String,
    next: Option<NamedPipeServer>,
}

impl PipeListener {
    /// Creates the first instance. Fails when a pipe of that name stays open, i.e. another host serves
    /// this state directory: unlike a unix socket file, a live pipe cannot be replaced. A host that is
    /// stopping (a restart, in this process or just before) closes its connections' instances within
    /// moments, so access-denied is retried for a short while first.
    pub async fn bind(name: &str) -> io::Result<PipeListener> {
        let started = std::time::Instant::now();
        loop {
            match ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(name)
            {
                Ok(first) => {
                    return Ok(PipeListener {
                        name: name.to_owned(),
                        next: Some(first),
                    });
                }
                Err(e)
                    if e.kind() == io::ErrorKind::PermissionDenied
                        && started.elapsed() < BIND_WAIT =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("{name}: {e} (is another cove-host running?)"),
                    ));
                }
            }
        }
    }

    fn create(&self) -> io::Result<NamedPipeServer> {
        ServerOptions::new()
            .reject_remote_clients(true)
            .create(&self.name)
    }
}

impl axum::serve::Listener for PipeListener {
    type Io = NamedPipeServer;
    type Addr = ();

    async fn accept(&mut self) -> (NamedPipeServer, ()) {
        loop {
            let server = match self.next.take() {
                Some(s) => s,
                None => match self.create() {
                    Ok(s) => s,
                    Err(e) => {
                        tracing::warn!(error = %e, pipe = %self.name, "cannot create a pipe instance");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                        continue;
                    }
                },
            };
            match server.connect().await {
                Ok(()) => {
                    // The next instance exists before this one is handed out, so a client dialing
                    // right now finds the pipe instead of "not found".
                    self.next = match self.create() {
                        Ok(s) => Some(s),
                        Err(e) => {
                            tracing::warn!(error = %e, pipe = %self.name, "cannot create the next pipe instance");
                            None
                        }
                    };
                    return (server, ());
                }
                // This instance is unusable (the client left mid-connect); the loop makes another.
                Err(e) => tracing::debug!(error = %e, pipe = %self.name, "pipe connect failed"),
            }
        }
    }

    fn local_addr(&self) -> io::Result<()> {
        Ok(())
    }
}

/// Opens the host's pipe, waiting briefly while every instance is busy.
pub async fn connect(name: &Path) -> io::Result<NamedPipeClient> {
    for _ in 0..BUSY_RETRIES {
        match ClientOptions::new().open(name) {
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                tokio::time::sleep(BUSY_WAIT).await
            }
            other => return other,
        }
    }
    ClientOptions::new().open(name)
}

#[cfg(test)]
mod tests {
    #[test]
    fn pipe_name_follows_the_state_dir() {
        let a = super::name_for(r"C:\Users\A\AppData\Roaming\cove\host".as_ref());
        assert!(a.starts_with(r"\\.\pipe\cove-host-"));
        assert_eq!(
            a,
            super::name_for(r"c:\users\a\appdata\roaming\cove\host".as_ref())
        );
        assert_ne!(
            a,
            super::name_for(r"C:\Users\B\AppData\Roaming\cove\host".as_ref())
        );
    }
}
