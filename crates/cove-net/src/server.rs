//! One axum router served on the unix socket (caller = local) and on the tailnet listener
//! (caller = the peer, admitted only from the host's own tailnet).
use std::collections::HashMap;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use async_trait::async_trait;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response as HttpResponse};
use axum::routing::get;
use cove_proto::{
    API_REVISION, AttachFrom, ControlPush, Envelope, ErrorCode, HostInfo, MAX_MESSAGE,
    MIN_SUPPORTED_REVISION, Request, Response, ServerMsg, SessionEvent, SessionId, decode, encode,
    revision_supported,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::tickets::Tickets;
use crate::{CONTROL_PROTOCOL, Caller, DATA_PROTOCOL, NetError, Node, PORT};

/// What the server asks of the program behind it (the host daemon, or a test double).
#[async_trait]
pub trait Handler: Send + Sync + 'static {
    /// Answers a request. `Hello` never arrives here. `Attach` arrives first so the handler can refuse an
    /// unknown session; `Response::Ok` lets the server issue the ticket. `Node*` arrive only from
    /// `Caller::Local`.
    async fn call(&self, caller: &Caller, req: Request) -> Response;
    /// Events of `session` from `from` on: the log first, then live ones. Opened when a ticket is redeemed.
    async fn open_events(
        &self,
        caller: &Caller,
        session: &SessionId,
        from: AttachFrom,
    ) -> Result<mpsc::Receiver<SessionEvent>, ErrorCode>;
    /// Pushes every control connection forwards.
    fn pushes(&self) -> broadcast::Receiver<ControlPush>;
    /// Who this host is, sent in every `Hello` reply. `None`: a handler without an identity (tests).
    fn host(&self) -> Option<HostInfo> {
        None
    }
}

struct Shared {
    handler: Arc<dyn Handler>,
    tickets: Mutex<Tickets>,
    gate: Option<Gate>,
    stop: watch::Receiver<bool>,
}

struct Gate {
    node: Arc<Node>,
    tailnet: Option<String>,
}

#[derive(Clone)]
struct Ctx {
    shared: Arc<Shared>,
    tailnet: bool,
}

pub struct ServerHandle {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl ServerHandle {
    /// Stops the listeners and closes every open connection.
    pub fn stop(self) {
        let _ = self.stop.send(true);
        for t in &self.tasks {
            t.abort();
        }
    }
}

/// Serves the control and data endpoints on `unix_path` when given and, when `node` is given, on its
/// tailnet address. A host serves the socket at once and the tailnet once its node is signed in.
/// On Windows `unix_path` names a pipe (`host_socket`) and the endpoint is that named pipe.
pub async fn serve(
    handler: Arc<dyn Handler>,
    node: Option<Arc<Node>>,
    unix_path: Option<&Path>,
) -> Result<ServerHandle, NetError> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let gate = match &node {
        Some(n) => Some(Gate {
            node: n.clone(),
            tailnet: n.tailnet().await?,
        }),
        None => None,
    };
    let shared = Arc::new(Shared {
        handler,
        tickets: Mutex::new(Tickets::new()),
        gate,
        stop: stop_rx,
    });
    let mut tasks = Vec::new();

    #[cfg(unix)]
    if let Some(unix_path) = unix_path {
        if let Some(dir) = unix_path.parent() {
            tokio::fs::create_dir_all(dir).await?;
        }
        match tokio::fs::remove_file(unix_path).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let unix = tokio::net::UnixListener::bind(unix_path)?;
        tokio::fs::set_permissions(unix_path, std::fs::Permissions::from_mode(0o600)).await?;
        let local = router(Ctx {
            shared: shared.clone(),
            tailnet: false,
        });
        tasks.push(tokio::spawn(async move {
            if let Err(e) = axum::serve(unix, local).await {
                tracing::error!(error = %e, "unix listener stopped");
            }
        }));
    }

    #[cfg(windows)]
    if let Some(pipe) = unix_path {
        let listener = crate::pipe::PipeListener::bind(&pipe.to_string_lossy()).await?;
        let local = router(Ctx {
            shared: shared.clone(),
            tailnet: false,
        });
        tasks.push(tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, local).await {
                tracing::error!(error = %e, "pipe listener stopped");
            }
        }));
    }

    if let Some(n) = node {
        let ip = n.ipv4().await?;
        let listener: tailscale::axum::Listener =
            n.device().tcp_listen((ip, PORT).into()).await?.into();
        let remote = router(Ctx {
            shared,
            tailnet: true,
        })
        .into_make_service_with_connect_info::<PeerAddr>();
        tasks.push(tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, remote).await {
                tracing::error!(error = %e, "tailnet listener stopped");
            }
        }));
        tracing::info!(%ip, port = PORT, "listening on the tailnet");
    }
    Ok(ServerHandle {
        stop: stop_tx,
        tasks,
    })
}

/// Remote address of a tailnet connection, as axum connect info.
#[derive(Debug, Clone, Copy)]
struct PeerAddr(SocketAddr);

impl
    axum::extract::connect_info::Connected<
        axum::serve::IncomingStream<'_, tailscale::axum::Listener>,
    > for PeerAddr
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, tailscale::axum::Listener>) -> Self {
        PeerAddr(*stream.remote_addr())
    }
}

fn router(ctx: Ctx) -> Router {
    if ctx.tailnet {
        Router::new()
            .route(
                "/api/control",
                get(|ConnectInfo(PeerAddr(a)): ConnectInfo<PeerAddr>, s, h, w| {
                    control(s, Some(a), h, w)
                }),
            )
            .route(
                "/api/data",
                get(
                    |ConnectInfo(PeerAddr(a)): ConnectInfo<PeerAddr>, s, h, q, w| {
                        data(s, Some(a), h, q, w)
                    },
                ),
            )
            .with_state(ctx)
    } else {
        Router::new()
            .route("/api/control", get(|s, h, w| control(s, None, h, w)))
            .route("/api/data", get(|s, h, q, w| data(s, None, h, q, w)))
            .with_state(ctx)
    }
}

/// Requested subprotocols, in order.
fn requested(headers: &HeaderMap) -> Vec<String> {
    headers
        .get_all("sec-websocket-protocol")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

async fn caller_of(ctx: &Ctx, addr: Option<SocketAddr>) -> Result<Caller, HttpResponse> {
    if !ctx.tailnet {
        return Ok(Caller::Local);
    }
    let forbidden = || (StatusCode::FORBIDDEN, "not a device of this tailnet").into_response();
    let (Some(gate), Some(addr)) = (&ctx.shared.gate, addr) else {
        return Err(forbidden());
    };
    match gate.node.peer_by_ip(addr.ip()).await {
        Ok(Some(peer)) if peer.tailnet.is_some() && peer.tailnet == gate.tailnet => {
            Ok(Caller::Tailnet {
                hostname: peer.hostname,
            })
        }
        Ok(_) => Err(forbidden()),
        Err(e) => {
            tracing::warn!(error = %e, %addr, "peer lookup failed");
            Err(forbidden())
        }
    }
}

async fn control(
    State(ctx): State<Ctx>,
    addr: Option<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> HttpResponse {
    let caller = match caller_of(&ctx, addr).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    if !requested(&headers).iter().any(|p| p == CONTROL_PROTOCOL) {
        return (
            StatusCode::BAD_REQUEST,
            "subprotocol cove.control.v1 required",
        )
            .into_response();
    }
    ws.protocols([CONTROL_PROTOCOL])
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| control_session(socket, caller, ctx.shared))
}

async fn control_session(socket: WebSocket, caller: Caller, shared: Arc<Shared>) {
    let (mut sink, mut stream) = socket.split();
    let (out, mut out_rx) = mpsc::channel::<ServerMsg>(256);
    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            let text = match encode(&msg) {
                Ok(t) => t,
                Err(e) => {
                    tracing::error!(error = %e, "dropping an unencodable message");
                    continue;
                }
            };
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
        let _ = sink.close().await;
    });

    let mut stop = shared.stop.clone();
    let mut pusher: Option<JoinHandle<()>> = None;
    loop {
        let msg = tokio::select! {
            _ = stop.changed() => break,
            msg = stream.next() => msg,
        };
        let text = match msg {
            Some(Ok(Message::Text(t))) => t,
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
            Some(Ok(_)) => continue,
        };
        let env: Envelope<Request> = match decode(text.as_str()) {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!(error = %e, caller = %caller.name(), "undecodable request");
                // A newer client may send a request this host does not know: refuse that one
                // request and keep the connection, so the client's other calls still work.
                let id = decode::<Envelope<serde_json::Value>>(text.as_str()).map(|env| env.id);
                let (Some(_), Ok(id)) = (&pusher, id) else { break };
                let body = Response::Error {
                    code: ErrorCode::Unsupported,
                    message: format!("this host does not understand the request: {e}"),
                };
                if out.send(ServerMsg::Reply { id, body }).await.is_err() {
                    break;
                }
                continue;
            }
        };
        if pusher.is_none() {
            // The first request must be Hello; nothing else is answered before it.
            let reply = hello(&env.body, shared.handler.host());
            let ok = matches!(reply, Response::Hello { .. });
            if out
                .send(ServerMsg::Reply {
                    id: env.id,
                    body: reply,
                })
                .await
                .is_err()
                || !ok
            {
                break;
            }
            let mut pushes = shared.handler.pushes();
            let out2 = out.clone();
            pusher = Some(tokio::spawn(async move {
                loop {
                    match pushes.recv().await {
                        Ok(push) => {
                            if out2.send(ServerMsg::Push { push }).await.is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            tracing::warn!(n, "control pushes lagged")
                        }
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            }));
            continue;
        }
        let (shared, caller, out) = (shared.clone(), caller.clone(), out.clone());
        tokio::spawn(async move {
            let body = dispatch(&shared, &caller, env.body).await;
            let _ = out.send(ServerMsg::Reply { id: env.id, body }).await;
        });
    }
    if let Some(p) = pusher {
        p.abort();
    }
    drop(out);
    let _ = writer.await;
}

fn hello(req: &Request, host: Option<HostInfo>) -> Response {
    match req {
        Request::Hello { api_revision } if revision_supported(*api_revision) => Response::Hello {
            revision: API_REVISION,
            min_supported: MIN_SUPPORTED_REVISION,
            host,
        },
        Request::Hello { api_revision } => Response::Error {
            code: ErrorCode::RevisionUnsupported,
            message: format!(
                "client API revision {api_revision} is not supported; this host accepts {MIN_SUPPORTED_REVISION}..={API_REVISION}"
            ),
        },
        _ => Response::Error {
            code: ErrorCode::Forbidden,
            message: "send Hello first".to_owned(),
        },
    }
}

async fn dispatch(shared: &Shared, caller: &Caller, req: Request) -> Response {
    match req {
        Request::Hello { .. } => hello(&req, shared.handler.host()),
        Request::NodeStatus | Request::NodeLogin { .. } | Request::NodeLogout
            if *caller != Caller::Local =>
        {
            Response::Error {
                code: ErrorCode::Forbidden,
                message: "node commands work only on the host itself".to_owned(),
            }
        }
        Request::Attach { ref session, from } => {
            let session = session.clone();
            match shared.handler.call(caller, req).await {
                Response::Ok => {
                    let ticket = shared
                        .tickets
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .issue(caller.clone(), session, from, Instant::now());
                    Response::Attached { ticket }
                }
                other => other,
            }
        }
        other => shared.handler.call(caller, other).await,
    }
}

async fn data(
    State(ctx): State<Ctx>,
    addr: Option<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> HttpResponse {
    let caller = match caller_of(&ctx, addr).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Some(protocol) = requested(&headers).into_iter().next() else {
        return (
            StatusCode::BAD_REQUEST,
            "subprotocol cove.data.events.v1 required",
        )
            .into_response();
    };
    let Some(ticket) = query.get("ticket") else {
        return (StatusCode::BAD_REQUEST, "ticket required").into_response();
    };
    let redeemed = ctx
        .shared
        .tickets
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .redeem(
            &cove_proto::Ticket(ticket.clone()),
            &caller,
            &protocol,
            Instant::now(),
        );
    let (session, from) = match redeemed {
        Ok(v) => v,
        Err(e) => return (StatusCode::FORBIDDEN, e.to_string()).into_response(),
    };
    let events = match ctx
        .shared
        .handler
        .open_events(&caller, &session, from)
        .await
    {
        Ok(rx) => rx,
        Err(code) => return (StatusCode::NOT_FOUND, format!("{code:?}")).into_response(),
    };
    let stop = ctx.shared.stop.clone();
    ws.protocols([DATA_PROTOCOL])
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| data_session(socket, events, stop))
}

async fn data_session(
    socket: WebSocket,
    mut events: mpsc::Receiver<SessionEvent>,
    mut stop: watch::Receiver<bool>,
) {
    let (mut sink, mut stream) = socket.split();
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            ev = events.recv() => {
                let Some(ev) = ev else { break };
                let text = match encode(&ev) {
                    Ok(t) => t,
                    Err(e) => {
                        tracing::error!(error = %e, seq = ev.seq, "dropping an unencodable event");
                        continue;
                    }
                };
                if sink.send(Message::Text(text.into())).await.is_err() {
                    break;
                }
            }
            msg = stream.next() => match msg {
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
        }
    }
    let _ = sink.close().await;
}
