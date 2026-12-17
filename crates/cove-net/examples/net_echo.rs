//! Checks the network path end to end.
//!
//!   net_echo serve <state_dir> [--no-tailnet]   echo host: every Prompt comes back as a Text event
//!   net_echo ping  <state_dir> <host|unix:PATH> <n>   sends n prompts, prints delivery and latency
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use cove_net::{Attachment, AuthState, Caller, Control, Dialer, Handler, Node, serve};
use cove_proto::{
    AttachFrom, ControlPush, ErrorCode, EventKind, Request, Response, SessionEvent, SessionId,
};
use tokio::sync::{broadcast, mpsc};

#[derive(Default)]
struct Log {
    events: Vec<SessionEvent>,
    live: Vec<mpsc::Sender<SessionEvent>>,
}

struct Echo {
    sessions: Mutex<HashMap<SessionId, Log>>,
    pushes: broadcast::Sender<ControlPush>,
}

#[async_trait]
impl Handler for Echo {
    async fn call(&self, _caller: &Caller, req: Request) -> Response {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        match req {
            Request::Attach { session, .. } => {
                sessions.entry(session).or_default();
                Response::Ok
            }
            Request::Prompt { session, text, .. } => {
                let log = sessions.entry(session.clone()).or_default();
                let ev = SessionEvent {
                    session,
                    seq: log.events.len() as u64 + 1,
                    at: String::new(),
                    truncated: false,
                    kind: EventKind::Text { text },
                };
                log.events.push(ev.clone());
                log.live.retain(|tx| tx.try_send(ev.clone()).is_ok());
                Response::Ok
            }
            _ => Response::Error {
                code: ErrorCode::NotFound,
                message: "echo host".into(),
            },
        }
    }

    async fn open_events(
        &self,
        _c: &Caller,
        session: &SessionId,
        from: AttachFrom,
    ) -> Result<mpsc::Receiver<SessionEvent>, ErrorCode> {
        let mut sessions = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        let log = sessions.entry(session.clone()).or_default();
        let (tx, rx) = mpsc::channel(4096);
        let start = match from {
            AttachFrom::Seq { seq } => seq,
            AttachFrom::Tail { .. } => 0,
        };
        for ev in log.events.iter().filter(|e| e.seq >= start) {
            let _ = tx.try_send(ev.clone());
        }
        log.live.push(tx);
        Ok(rx)
    }

    fn pushes(&self) -> broadcast::Receiver<ControlPush> {
        self.pushes.subscribe()
    }
}

fn machine() -> String {
    std::process::Command::new("hostname")
        .arg("-s")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_lowercase())
        .unwrap_or_else(|| "unknown".into())
}

async fn node(
    state: &std::path::Path,
    name: &str,
) -> Result<Arc<Node>, Box<dyn std::error::Error>> {
    let node = Node::start(state, name, std::env::var("TS_AUTH_KEY").ok()).await?;
    if let AuthState::NeedsLogin(url) = node.auth_state().await? {
        println!("sign in {name}: {url}");
        node.wait_authorized(Duration::from_secs(2)).await?;
    }
    println!("{name} on the tailnet as {}", node.ipv4().await?);
    Ok(Arc::new(node))
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let args: Vec<String> = std::env::args().collect();
    let arg = |i: usize| {
        args.get(i)
            .cloned()
            .ok_or("usage: net_echo serve <dir> [--no-tailnet] | ping <dir> <host|unix:PATH> <n>")
    };
    let state = PathBuf::from(arg(2)?);
    match arg(1)?.as_str() {
        "serve" => {
            let n = if args.iter().any(|a| a == "--no-tailnet") {
                None
            } else {
                Some(node(&state, &format!("cove-echo-{}", machine())).await?)
            };
            let (pushes, _) = broadcast::channel(16);
            let echo = Arc::new(Echo {
                sessions: Mutex::new(HashMap::new()),
                pushes,
            });
            let sock = cove_net::host_socket(&state);
            let mut endpoints = vec![cove_net::Endpoint::Local(sock.clone())];
            endpoints.extend(n.map(cove_net::Endpoint::Tailnet));
            let _server = serve(echo, endpoints).await?;
            println!("serving; unix socket {}", sock.display());
            tokio::signal::ctrl_c().await?;
        }
        "ping" => {
            let host = arg(3)?;
            let count: usize = arg(4)?.parse()?;
            let dialer = match host.strip_prefix("unix:") {
                Some(p) => Dialer::local(p.into()),
                None => Dialer::Tailnet(
                    node(&state, &format!("cove-echo-client-{}", machine())).await?,
                    host,
                ),
            };
            let t0 = Instant::now();
            let control = Control::connect(&dialer).await?;
            println!("control connected in {:?}", t0.elapsed());
            let mut rtt = Vec::new();
            for _ in 0..20 {
                let t = Instant::now();
                let _ = control.call(Request::ListProjects).await;
                rtt.push(t.elapsed());
            }
            rtt.sort();
            println!(
                "control round trip: p50 {:?} min {:?}",
                rtt.get(10).copied().unwrap_or_default(),
                rtt.first().copied().unwrap_or_default()
            );
            let session = SessionId(format!("ping-{}", std::process::id()));
            let mut events =
                Attachment::open(&control, &dialer, &session, AttachFrom::Seq { seq: 1 }).await?;
            let mut lat = Vec::with_capacity(count);
            for i in 0..count {
                let sent = Instant::now();
                control
                    .call(Request::Prompt {
                        session: session.clone(),
                        text: format!("ping {i}"),
                        images: vec![],
                        files: vec![],
                    })
                    .await?;
                let ev = tokio::time::timeout(Duration::from_secs(10), events.recv())
                    .await?
                    .ok_or("data connection closed")?;
                if ev.seq != i as u64 + 1 {
                    return Err(format!("expected seq {}, got {}", i + 1, ev.seq).into());
                }
                lat.push(sent.elapsed());
            }
            lat.sort();
            let pct = |p: usize| {
                lat.get(lat.len().saturating_sub(1) * p / 100)
                    .copied()
                    .unwrap_or_default()
            };
            println!(
                "received {}/{count} in order; p50 {:?} p95 {:?} max {:?}",
                lat.len(),
                pct(50),
                pct(95),
                pct(100)
            );
        }
        other => return Err(format!("unknown command {other}").into()),
    }
    Ok(())
}
