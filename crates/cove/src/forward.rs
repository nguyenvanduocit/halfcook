//! A port of a terminal's host, reachable on this machine: a listener on `127.0.0.1`, and for each connection it
//! accepts one forward stream over cove's connection to the host, which connects to the port on the host's loopback.
use cove_net::{Duplex, Resilient};
use cove_proto::TerminalId;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

/// A listener on `127.0.0.1:port` when that port is free here, else on a port the system picks. A port something
/// on this machine answers on over IPv4 or IPv6 is taken, even when `127.0.0.1` alone could still be bound: on a host
/// that is this machine, the host's own server is there, and the host's connect would reach this listener instead.
pub(crate) async fn listen(port: u16) -> std::io::Result<TcpListener> {
    let answers = |addr: (&'static str, u16)| async move { TcpStream::connect(addr).await.is_ok() };
    if answers(("127.0.0.1", port)).await || answers(("::1", port)).await {
        return TcpListener::bind(("127.0.0.1", 0)).await;
    }
    match TcpListener::bind(("127.0.0.1", port)).await {
        Ok(l) => Ok(l),
        Err(_) => TcpListener::bind(("127.0.0.1", 0)).await,
    }
}

/// Accepts connections on `listener` and carries each to `port` of `terminal`'s host, until the task is aborted.
/// The connections are this task's own: aborting it (Stop, the terminal closing) ends those still open too.
pub(crate) async fn serve(listener: TcpListener, r: Resilient, terminal: TerminalId, port: u16) {
    let mut open = tokio::task::JoinSet::new();
    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(e) => {
                    tracing::warn!(error = %e, port, "forward: accept failed");
                    return;
                }
            },
            // Ended connections are reaped as they end, so the set holds only open ones.
            Some(_) = open.join_next(), if !open.is_empty() => continue,
        };
        let (r, terminal) = (r.clone(), terminal.clone());
        open.spawn(async move {
            if let Err(e) = carry(stream, &r, &terminal, port).await {
                tracing::info!(error = %e, port, "forward: connection ended");
            }
        });
    }
}

/// One connection: bytes from the local client go up the forward stream, the host's bytes come back down. It ends
/// when the host's side ends; the client closing its sending half does not cut the answer still coming.
async fn carry(
    stream: TcpStream,
    r: &Resilient,
    terminal: &TerminalId,
    port: u16,
) -> Result<(), cove_net::NetError> {
    let control = r.control().await?;
    let Duplex { mut rx, tx } = cove_net::forward(&control, control.dialer(), terminal, port).await?;
    let (mut read, mut write) = stream.into_split();
    let up = async {
        let mut buf = vec![0_u8; 64 * 1024];
        loop {
            let n = match read.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            let Some(chunk) = buf.get(..n) else { return };
            if tx.send(chunk.to_vec()).await.is_err() {
                return;
            }
        }
    };
    let down = async {
        while let Some(chunk) = rx.recv().await {
            if write.write_all(&chunk).await.is_err() {
                return;
            }
        }
        let _ = write.shutdown().await;
    };
    tokio::select! {
        () = down => {}
        () = async { up.await; std::future::pending::<()>().await } => {}
    }
    Ok(())
}
