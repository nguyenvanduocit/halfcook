#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
//! A terminal's data connection: the app sees frames only once the snapshot is complete, and its input
//! reaches the host.
use std::sync::Arc;

use async_trait::async_trait;
use cove_net::{Caller, Control, Dialer, Duplex, Handler, TerminalLink, serve};
use cove_proto::{ControlPush, ErrorCode, Request, Response, TerminalId};
use cove_term::frame::{Frame, decode, encode};
use tokio::sync::{broadcast, mpsc};

/// Attaching `done` sends a whole snapshot then echoes input back as output; any other terminal sends
/// half a snapshot and hangs up.
struct Shell {
    pushes: broadcast::Sender<ControlPush>,
}

#[async_trait]
impl Handler for Shell {
    async fn call(&self, _c: &Caller, _req: Request) -> Response {
        Response::Ok
    }
    async fn open_events(
        &self,
        _c: &Caller,
        _s: &cove_proto::SessionId,
        _f: cove_proto::AttachFrom,
    ) -> Result<mpsc::Receiver<cove_proto::SessionEvent>, ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    async fn open_terminal(
        &self,
        _c: &Caller,
        terminal: &TerminalId,
        cols: u16,
        rows: u16,
    ) -> Result<Duplex, ErrorCode> {
        let (out, rx) = mpsc::channel(16);
        let (tx, mut input) = mpsc::channel::<Vec<u8>>(16);
        let complete = terminal.0 == "done";
        tokio::spawn(async move {
            let begin = Frame::SnapshotBegin { seq: 3, cols, rows };
            let _ = out.send(encode(&begin)).await;
            let _ = out.send(encode(&Frame::SnapshotChunk(b"hi".to_vec()))).await;
            if !complete {
                return;
            }
            let _ = out.send(encode(&Frame::SnapshotEnd)).await;
            while let Some(bytes) = input.recv().await {
                if let Ok(Frame::Input(b)) = decode(&bytes) {
                    let _ = out.send(encode(&Frame::Output { seq: 4, bytes: b })).await;
                }
            }
        });
        Ok(Duplex { rx, tx })
    }
    fn pushes(&self) -> broadcast::Receiver<ControlPush> {
        self.pushes.subscribe()
    }
}

async fn connect() -> (tempfile::TempDir, cove_net::ServerHandle, Dialer, Control) {
    let dir = tempfile::tempdir().unwrap();
    let sock = cove_net::host_socket(dir.path());
    let shell = Shell {
        pushes: broadcast::channel(4).0,
    };
    let server = serve(Arc::new(shell), vec![cove_net::Endpoint::Local(sock.clone())])
        .await
        .unwrap();
    let dialer = Dialer::local(sock);
    let control = Control::connect(&dialer).await.unwrap();
    (dir, server, dialer, control)
}

#[tokio::test]
async fn snapshot_then_live_frames_and_input() {
    let (_dir, _server, dialer, control) = connect().await;
    let mut link = TerminalLink::open(&control, &dialer, &TerminalId("done".into()), 80, 24)
        .await
        .unwrap();
    assert_eq!(
        link.frames.recv().await,
        Some(Frame::SnapshotBegin {
            seq: 3,
            cols: 80,
            rows: 24
        })
    );
    assert_eq!(link.frames.recv().await, Some(Frame::SnapshotChunk(b"hi".to_vec())));
    assert_eq!(link.frames.recv().await, Some(Frame::SnapshotEnd));
    link.input.send(Frame::Input(b"ls".to_vec())).await.unwrap();
    assert_eq!(
        link.frames.recv().await,
        Some(Frame::Output {
            seq: 4,
            bytes: b"ls".to_vec()
        })
    );
}

#[tokio::test]
async fn an_attach_cut_before_snapshot_end_yields_nothing() {
    let (_dir, _server, dialer, control) = connect().await;
    let mut link = TerminalLink::open(&control, &dialer, &TerminalId("cut".into()), 80, 24)
        .await
        .unwrap();
    assert_eq!(link.frames.recv().await, None);
}
