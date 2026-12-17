#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! A host that stops answering (a restarted peer behind a stale tunnel) is noticed by the client.
use std::time::Duration;

use std::sync::Arc;

use async_trait::async_trait;
use cove_net::{Attachment, Caller, Control, Dialer, Handler, serve};
use cove_proto::Response;
#[cfg(unix)]
use cove_proto::{API_REVISION, ServerMsg, encode};
use cove_proto::{AttachFrom, ControlPush, ErrorCode, Request as Req, SessionEvent, SessionId};
#[cfg(unix)]
use futures_util::{SinkExt as _, StreamExt as _};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::sync::{broadcast, mpsc};
#[cfg(unix)]
use tokio_tungstenite::tungstenite::Message;
#[cfg(unix)]
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response as HsResponse};

/// Accepts one control connection, answers Hello, then never reads again.
#[cfg(unix)]
async fn silent_host(listener: UnixListener) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut ws =
        tokio_tungstenite::accept_hdr_async(stream, |_: &Request, mut resp: HsResponse| {
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                cove_net::CONTROL_PROTOCOL.parse().unwrap(),
            );
            Ok(resp)
        })
        .await
        .unwrap();
    let _hello = ws.next().await;
    let reply = ServerMsg::Reply {
        id: 1,
        body: Response::Hello {
            revision: API_REVISION,
            min_supported: API_REVISION,
            host: None,
        },
    };
    ws.send(Message::Text(encode(&reply).unwrap().into()))
        .await
        .unwrap();
    std::future::pending::<()>().await;
    drop(ws);
}

// Needs a raw listener to play a host that stops answering; unix sockets only.
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn silent_host_closes_the_control_connection() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("h.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    tokio::spawn(silent_host(listener));
    let control = Control::connect(&Dialer::Unix(sock)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(120), control.closed())
        .await
        .expect("a host that never answers pings must close the connection");
}

/// A host that is up but has nothing to say.
struct Quiet {
    pushes: broadcast::Sender<ControlPush>,
    held: std::sync::Mutex<Vec<mpsc::Sender<SessionEvent>>>,
}

#[async_trait]
impl Handler for Quiet {
    async fn call(&self, _c: &Caller, _req: Req) -> Response {
        Response::Ok
    }
    async fn open_events(
        &self,
        _c: &Caller,
        _s: &SessionId,
        _f: AttachFrom,
    ) -> Result<mpsc::Receiver<SessionEvent>, ErrorCode> {
        let (tx, rx) = mpsc::channel(1);
        self.held.lock().unwrap().push(tx);
        Ok(rx)
    }
    fn pushes(&self) -> broadcast::Receiver<ControlPush> {
        self.pushes.subscribe()
    }
}

#[tokio::test(start_paused = true)]
async fn quiet_host_keeps_both_connections_open() {
    let dir = tempfile::tempdir().unwrap();
    let sock = cove_net::host_socket(dir.path());
    let quiet = Quiet {
        pushes: broadcast::channel(4).0,
        held: std::sync::Mutex::new(Vec::new()),
    };
    let _server = serve(Arc::new(quiet), vec![cove_net::Endpoint::Local(sock.clone())])
        .await
        .unwrap();
    let dialer = Dialer::local(sock);
    let control = Control::connect(&dialer).await.unwrap();
    let mut events = Attachment::open(
        &control,
        &dialer,
        &SessionId("s".into()),
        AttachFrom::Seq { seq: 1 },
    )
    .await
    .unwrap();
    let waited = tokio::time::timeout(Duration::from_secs(120), events.recv()).await;
    assert!(
        waited.is_err(),
        "the data connection ended while the host was only quiet"
    );
    assert!(
        !control.is_closed(),
        "the control connection ended while the host was only quiet"
    );
}

/// Accepts one control connection, answers Hello, then reports when the client closes it.
#[cfg(unix)]
async fn watching_host(listener: UnixListener, closed: tokio::sync::oneshot::Sender<()>) {
    let (stream, _) = listener.accept().await.unwrap();
    let mut ws =
        tokio_tungstenite::accept_hdr_async(stream, |_: &Request, mut resp: HsResponse| {
            resp.headers_mut().insert(
                "sec-websocket-protocol",
                cove_net::CONTROL_PROTOCOL.parse().unwrap(),
            );
            Ok(resp)
        })
        .await
        .unwrap();
    let _hello = ws.next().await;
    let reply = ServerMsg::Reply {
        id: 1,
        body: Response::Hello {
            revision: API_REVISION,
            min_supported: API_REVISION,
            host: None,
        },
    };
    ws.send(Message::Text(encode(&reply).unwrap().into()))
        .await
        .unwrap();
    while let Some(Ok(m)) = ws.next().await {
        if m.is_close() {
            break;
        }
    }
    let _ = closed.send(());
}

// The kept-alive connection (and the dialer, which may hold a tailnet node) must go away with the
// last handle, also while connected.
#[cfg(unix)]
#[tokio::test]
async fn dropping_the_last_handle_closes_the_connection() {
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("h.sock");
    let listener = UnixListener::bind(&sock).unwrap();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(watching_host(listener, tx));
    let r = cove_net::Resilient::start(Dialer::Unix(sock));
    drop(r.control().await.unwrap());
    drop(r);
    tokio::time::timeout(Duration::from_secs(5), rx)
        .await
        .expect("the connection must close once no handle is left")
        .unwrap();
}
