//! The daemon behind the unix socket, driven with the real cove-net client and the simulator.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use claude_code_agent::simulator::{Script, Simulator, Turn};
use claude_code_agent::{Initialize, Session, SessionOptions};
use cove_host::daemon::{DaemonConfig, DaemonHandle};
use cove_host::launcher::{LaunchError, Launcher};
use cove_host::procscan::{Holder, ProcScan};
use cove_net::{Attachment, Control, Dialer, Resilient};
use cove_proto::{
    AttachFrom, Envelope, ErrorCode, EventKind, PermissionMode, Priority, Request, Response,
    ServerMsg, SessionEvent, SessionId,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::mpsc;

struct SimLauncher(Simulator);

#[async_trait]
impl Launcher for SimLauncher {
    async fn launch(&self, opts: SessionOptions) -> Result<Session, LaunchError> {
        self.0
            .connect(opts, Initialize::default())
            .await
            .map_err(|e| LaunchError(e.to_string()))
    }
}

struct NoScan;

impl ProcScan for NoScan {
    fn claude_holding(&self, _claude_session_id: &str) -> Option<Holder> {
        None
    }

    fn end(&self, _pid: u32) -> bool {
        true
    }
}

async fn start(state: &Path, sim: &Simulator) -> DaemonHandle {
    cove_host::daemon::start(DaemonConfig {
        state_dir: state.to_owned(),
        launcher: Arc::new(SimLauncher(sim.clone())),
        procscan: Arc::new(NoScan),
        env: vec![],
        idle: Duration::from_secs(3600),
        host_name: "testhost".into(),
        node_name: None,
        direct: None,
        discovery: cove_host::peers::Discovery::Fixed(vec![]),
        reach_timeout: cove_host::peers::REACH_TIMEOUT,
        mcp_addr: None,
    })
    .await
    .unwrap()
}

async fn new_session(control: &Control, work: &Path) -> SessionId {
    let Response::Project { project } = control
        .call(Request::CreateProject {
            name: "app".into(),
            path: work.to_str().unwrap().into(),
            create_dir: false,
        })
        .await
        .unwrap()
    else {
        panic!("no project")
    };
    let Response::Session { session } = control
        .call(Request::CreateSession {
            project: project.id,
            title: None,
            mode: PermissionMode::Default,
            model: None,
            effort: None,
            parent: None,
        })
        .await
        .unwrap()
    else {
        panic!("no session")
    };
    session.id
}

async fn next(rx: &mut mpsc::Receiver<SessionEvent>) -> SessionEvent {
    tokio::time::timeout(Duration::from_secs(10), rx.recv())
        .await
        .expect("event in time")
        .expect("stream open")
}

#[tokio::test]
async fn reconnect_replays_from_last_seq() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let sim = Simulator::new(
        Script::new()
            .turn(Turn::reply("one"))
            .turn(Turn::reply("two")),
    );
    let daemon = start(state.path(), &sim).await;
    let client = Resilient::start(Dialer::local(cove_net::host_socket(state.path())));
    let session = new_session(&client.control().await.unwrap(), work.path()).await;
    let mut rx = client.attach(session.clone(), AttachFrom::Seq { seq: 1 });
    client
        .call(Request::Prompt {
            session: session.clone(),
            text: "a".into(),
            images: vec![],
            files: vec![],
        })
        .await
        .unwrap();
    let mut seen = vec![];
    loop {
        let ev = next(&mut rx).await;
        let text = matches!(ev.kind, EventKind::Text { .. });
        seen.push(ev);
        if text {
            break;
        }
    }
    daemon.stop().await;
    let daemon = start(state.path(), &sim).await;
    client
        .call(Request::Prompt {
            session: session.clone(),
            text: "b".into(),
            images: vec![],
            files: vec![],
        })
        .await
        .unwrap();
    loop {
        let ev = next(&mut rx).await;
        let done = ev.kind == EventKind::Text { text: "two".into() };
        seen.push(ev);
        if done {
            break;
        }
    }
    let seqs: Vec<u64> = seen.iter().map(|e| e.seq).collect();
    assert_eq!(
        seqs,
        (1..=seqs.len() as u64).collect::<Vec<_>>(),
        "{seen:?}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn revision_out_of_range_refused() {
    let state = tempfile::tempdir().unwrap();
    let sim = Simulator::new(Script::new());
    let daemon = start(state.path(), &sim).await;
    #[cfg(unix)]
    let stream = tokio::net::UnixStream::connect(state.path().join("cove.sock"))
        .await
        .unwrap();
    #[cfg(windows)]
    let stream = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(cove_net::host_socket(state.path()))
        .unwrap();
    let mut req = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
        "ws://localhost/api/control",
    )
    .unwrap();
    req.headers_mut().insert(
        "Sec-WebSocket-Protocol",
        cove_net::CONTROL_PROTOCOL.parse().unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::client_async(req, stream).await.unwrap();
    let hello = cove_proto::encode(&Envelope {
        id: 1,
        body: Request::Hello { api_revision: 99 },
    })
    .unwrap();
    ws.send(tokio_tungstenite::tungstenite::Message::text(hello))
        .await
        .unwrap();
    let reply = loop {
        match ws.next().await.unwrap().unwrap() {
            tokio_tungstenite::tungstenite::Message::Text(t) => {
                break cove_proto::decode::<ServerMsg>(t.as_str()).unwrap();
            }
            _ => continue,
        }
    };
    let ServerMsg::Reply {
        body: Response::Error { code, message },
        ..
    } = reply
    else {
        panic!("{reply:?}")
    };
    assert_eq!(code, ErrorCode::RevisionUnsupported);
    assert!(message.contains("99"), "{message}");
    daemon.stop().await;
}

#[tokio::test]
async fn attach_tail_then_load_before() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let sim = Simulator::new(Script::new().fallback(Turn::reply("ok")));
    let daemon = start(state.path(), &sim).await;
    let dialer = Dialer::local(cove_net::host_socket(state.path()));
    let control = Control::connect(&dialer).await.unwrap();
    let session = new_session(&control, work.path()).await;
    let mut all = Attachment::open(&control, &dialer, &session, AttachFrom::Seq { seq: 1 })
        .await
        .unwrap();
    for i in 1..=30 {
        control
            .call(Request::Prompt {
                session: session.clone(),
                text: format!("p{i}"),
                images: vec![],
                files: vec![],
            })
            .await
            .unwrap();
    }
    let mut dones = 0;
    while dones < 30 {
        if matches!(next(&mut all).await.kind, EventKind::Done { .. }) {
            dones += 1;
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;

    let mut tail = Attachment::open(&control, &dialer, &session, AttachFrom::Tail { turns: 20 })
        .await
        .unwrap();
    let mut tail_events = vec![];
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(300), tail.recv()).await {
        tail_events.push(ev);
    }
    let prompts = |evs: &[SessionEvent]| {
        evs.iter()
            .filter_map(|e| match &e.kind {
                EventKind::UserPrompt { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        prompts(&tail_events),
        (11..=30).map(|i| format!("p{i}")).collect::<Vec<_>>()
    );
    assert!(matches!(tail_events[0].kind, EventKind::UserPrompt { .. }));
    let first = tail_events[0].seq;

    let Response::Events { events } = control
        .call(Request::LoadBefore {
            session: session.clone(),
            before_seq: first,
            turns: 10,
        })
        .await
        .unwrap()
    else {
        panic!("no events")
    };
    assert_eq!(
        prompts(&events),
        (1..=10).map(|i| format!("p{i}")).collect::<Vec<_>>()
    );
    assert_eq!(events.first().unwrap().seq, 1);
    assert_eq!(
        events.last().unwrap().seq,
        first - 1,
        "no gap and no overlap"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn deliver_queues_a_prompt_with_from_line() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let sim = Simulator::new(Script::new().turn(Turn::reply("ok")));
    let daemon = start(state.path(), &sim).await;
    let client = Resilient::start(Dialer::local(cove_net::host_socket(state.path())));
    let session = new_session(&client.control().await.unwrap(), work.path()).await;
    let mut rx = client.attach(session.clone(), AttachFrom::Seq { seq: 1 });
    let r = client
        .call(Request::Deliver {
            session: session.clone(),
            from: "other/01X".parse().unwrap(),
            text: "hi".into(),
            files: vec![],
            priority: Priority::Later,
        })
        .await
        .unwrap();
    assert_eq!(r, Response::Ok);
    loop {
        if let EventKind::UserPrompt { text, .. } = next(&mut rx).await.kind {
            assert_eq!(text, "From: other/01X\n\nhi");
            break;
        }
    }
    let missing = client
        .call(Request::Deliver {
            session: SessionId("nope".into()),
            from: "other/01X".parse().unwrap(),
            text: "hi".into(),
            files: vec![],
            priority: Priority::Later,
        })
        .await;
    assert!(
        matches!(
            missing,
            Err(cove_net::NetError::Refused {
                code: ErrorCode::NotFound,
                ..
            })
        ),
        "{missing:?}"
    );
    daemon.stop().await;
}

/// Records every `SessionOptions` it launches with, then runs the simulator.
struct Recording(Simulator, Arc<std::sync::Mutex<Vec<SessionOptions>>>);

#[async_trait]
impl Launcher for Recording {
    async fn launch(&self, opts: SessionOptions) -> Result<Session, LaunchError> {
        self.1.lock().unwrap().push(opts.clone());
        self.0
            .connect(opts, Initialize::default())
            .await
            .map_err(|e| LaunchError(e.to_string()))
    }
}

async fn launched_with(mcp_addr: Option<std::net::SocketAddr>) -> (SessionId, SessionOptions) {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(vec![]));
    let sim = Simulator::new(Script::new().turn(Turn::reply("ok")));
    let daemon = cove_host::daemon::start(DaemonConfig {
        state_dir: state.path().to_owned(),
        launcher: Arc::new(Recording(sim, seen.clone())),
        procscan: Arc::new(NoScan),
        env: vec![],
        idle: Duration::from_secs(3600),
        host_name: "testhost".into(),
        node_name: None,
        direct: None,
        discovery: cove_host::peers::Discovery::Fixed(vec![]),
        reach_timeout: cove_host::peers::REACH_TIMEOUT,
        mcp_addr,
    })
    .await
    .unwrap();
    let client = Resilient::start(Dialer::local(cove_net::host_socket(state.path())));
    let session = new_session(&client.control().await.unwrap(), work.path()).await;
    let mut rx = client.attach(session.clone(), AttachFrom::Seq { seq: 1 });
    client
        .call(Request::Prompt {
            session: session.clone(),
            text: "a".into(),
            images: vec![],
            files: vec![],
        })
        .await
        .unwrap();
    while !matches!(next(&mut rx).await.kind, EventKind::Text { .. }) {}
    let opts = seen.lock().unwrap().first().cloned().expect("launched");
    daemon.stop().await;
    (session, opts)
}

#[tokio::test]
async fn sessions_get_the_cove_mcp_server() {
    let (session, opts) = launched_with(Some(([127, 0, 0, 1], 0).into())).await;
    let at = opts
        .extra_args
        .iter()
        .position(|a| a == "--mcp-config")
        .expect("--mcp-config");
    let config: serde_json::Value = serde_json::from_str(&opts.extra_args[at + 1]).unwrap();
    assert_eq!(config["mcpServers"]["cove"]["type"], "http");
    let url = config["mcpServers"]["cove"]["url"].as_str().unwrap();
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(url.ends_with(&format!("/mcp/{session}")), "{url}");
    assert!(
        opts.allowed_tools.iter().any(|t| t == "mcp__cove"),
        "{:?}",
        opts.allowed_tools
    );

    let (_, opts) = launched_with(None).await;
    assert!(!opts.extra_args.iter().any(|a| a == "--mcp-config"));
    assert!(!opts.allowed_tools.iter().any(|t| t == "mcp__cove"));
}

#[tokio::test]
async fn read_image_serves_project_images_only() {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let sim = Simulator::new(Script::new());
    let _daemon = start(state.path(), &sim).await;
    let client = Resilient::start(Dialer::local(cove_net::host_socket(state.path())));
    let session = new_session(&client.control().await.unwrap(), work.path()).await;
    let png = b"\x89PNG\r\n\x1a\nrest";
    std::fs::create_dir(work.path().join("shots")).unwrap();
    std::fs::write(work.path().join("shots/a.png"), png).unwrap();
    std::fs::write(work.path().join("notes.txt"), "secret").unwrap();
    let read = |path: &str| {
        client.call(Request::ReadImage {
            session: session.clone(),
            path: path.into(),
        })
    };

    let Response::Image {
        media_type,
        data_base64,
    } = read("shots/a.png").await.unwrap()
    else {
        panic!("no image")
    };
    assert_eq!(media_type, "image/png");
    assert_eq!(
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data_base64).unwrap(),
        png
    );
    let absolute = work.path().join("shots/a.png");
    assert!(matches!(
        read(absolute.to_str().unwrap()).await,
        Ok(Response::Image { .. })
    ));
    assert!(
        read("notes.txt")
            .await
            .unwrap_err()
            .to_string()
            .contains("not PNG")
    );
    assert!(read("missing.png").await.is_err());
}
