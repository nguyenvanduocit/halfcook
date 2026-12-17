//! The TCP ports a terminal's processes listen on, and forwarding a connection to one of the host's ports.
use std::collections::HashSet;
use std::io;

use cove_net::Duplex;
use cove_proto::PortInfo;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

/// Bytes read from a forwarded connection per message to the app.
const FORWARD_CHUNK: usize = 64 * 1024;

/// The TCP ports that any of `pids` listens on, by port then address. Blocks while it reads the process table.
pub fn listening(pids: &[u32]) -> io::Result<Vec<PortInfo>> {
    let wanted: HashSet<u32> = pids.iter().copied().collect();
    let all = listeners::get_all().map_err(|e| io::Error::other(e.to_string()))?;
    let mut ports: Vec<PortInfo> = all
        .into_iter()
        .filter(|l| {
            l.protocol == listeners::Protocol::TCP
                && l.state == listeners::SocketState::Listen
                && wanted.contains(&l.process.pid)
        })
        .map(|l| PortInfo {
            port: l.socket.port(),
            address: l.socket.ip().to_string(),
            pid: l.process.pid,
            command: l.process.name,
        })
        .collect();
    ports.sort_by(|a, b| (a.port, &a.address, a.pid).cmp(&(b.port, &b.address, b.pid)));
    Ok(ports)
}

/// A connection to `port` on this host's loopback (`127.0.0.1`, then `::1`), piped both ways: the returned `rx`
/// carries what the port sends, what is sent into `tx` goes to the port. Ends when either side closes.
pub async fn forward(port: u16) -> io::Result<Duplex> {
    let stream = match TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).await {
        Ok(s) => s,
        Err(_) => TcpStream::connect((std::net::Ipv6Addr::LOCALHOST, port)).await?,
    };
    let (mut reader, mut writer) = stream.into_split();
    let (to_app, rx) = mpsc::channel::<Vec<u8>>(16);
    let (tx, mut from_app) = mpsc::channel::<Vec<u8>>(16);
    tokio::spawn(async move {
        let mut buf = vec![0u8; FORWARD_CHUNK];
        loop {
            // The app's stream may end while the port is silent: stop reading then, which closes the connection.
            let read = tokio::select! {
                () = to_app.closed() => break,
                read = reader.read(&mut buf) => read,
            };
            let n = match read {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let Some(bytes) = buf.get(..n) else { break };
            if to_app.send(bytes.to_vec()).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(bytes) = from_app.recv().await {
            if writer.write_all(&bytes).await.is_err() {
                return;
            }
        }
        // The app's side ended: the port sees end of input and may still answer.
        let _ = writer.shutdown().await;
    });
    Ok(Duplex { rx, tx })
}
