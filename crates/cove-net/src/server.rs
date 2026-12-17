//! One axum router served on each of a host's endpoints: the unix socket (caller = local), the tailnet
//! listener (caller = the peer, admitted only from the host's own tailnet) and the direct listener
//! (caller = the holder of a token, for a reverse proxy in front).
use std::collections::HashMap;
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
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
    MIN_SUPPORTED_REVISION, Request, Response, ServerMsg, SessionEvent, SessionId, TerminalId, decode, encode,
    revision_supported,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::tickets::{Target, Tickets};
use crate::{
    CONTROL_PROTOCOL, Caller, DATA_PROTOCOL, DOWNLOAD_PROTOCOL, FORWARD_PROTOCOL, NetError, Node, PORT,
    TERMINAL_PROTOCOL, Tokens,
};

/// A binary data connection seen from the program behind the server: `rx` is what it sends to the
/// peer, `tx` what the peer sent to it. Each item is one binary message.
pub struct Duplex {
    pub rx: mpsc::Receiver<Vec<u8>>,
    pub tx: mpsc::Sender<Vec<u8>>,
}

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
    /// The terminal's byte stream (`cove_term::frame::Frame`s), sized `cols` x `rows`. Opened when a
    /// ticket is redeemed. Default: `Unsupported`.
    async fn open_terminal(
        &self,
        _caller: &Caller,
        _terminal: &TerminalId,
        _cols: u16,
        _rows: u16,
    ) -> Result<Duplex, ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    /// A connection to `port` of the host, for the terminal. Opened when a ticket is redeemed.
    /// Default: `Unsupported`.
    async fn open_forward(
        &self,
        _caller: &Caller,
        _terminal: &TerminalId,
        _port: u16,
    ) -> Result<Duplex, ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
    /// The bytes of the regular file `path` names, a relative path taken from the terminal's folder: any file the
    /// host's user can read, as a shell in the terminal could. Opened when a ticket is redeemed.
    /// Default: `Unsupported`.
    async fn open_download(
        &self,
        _caller: &Caller,
        _terminal: &TerminalId,
        _path: &str,
    ) -> Result<mpsc::Receiver<Vec<u8>>, ErrorCode> {
        Err(ErrorCode::Unsupported)
    }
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
    stop: watch::Receiver<bool>,
}

/// Where a host listens.
#[derive(Clone)]
pub enum Endpoint {
    /// The unix socket at this path (on Windows, the named pipe `host_socket` names): same machine, same user.
    Local(PathBuf),
    /// The node's tailnet address, port [`PORT`]: devices of the node's own tailnet.
    Tailnet(Arc<Node>),
    /// Plain HTTP on `addr` for a reverse proxy that terminates TLS: callers holding a token from `tokens`
    /// (read on every connection, so issuing and revoking need no restart).
    Direct { addr: SocketAddr, tokens: PathBuf },
}

/// How one endpoint tells who is calling.
#[derive(Clone)]
enum Admit {
    Local,
    Tailnet {
        node: Arc<Node>,
        tailnet: Option<String>,
    },
    Direct {
        tokens: Arc<PathBuf>,
    },
}

#[derive(Clone)]
struct Ctx {
    shared: Arc<Shared>,
    admit: Admit,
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

/// Serves the control and data endpoints on every one of `endpoints`. A ticket issued on one endpoint is
/// redeemed by the same caller, so the endpoints share one ticket book.
pub async fn serve(
    handler: Arc<dyn Handler>,
    endpoints: Vec<Endpoint>,
) -> Result<ServerHandle, NetError> {
    let (stop_tx, stop_rx) = watch::channel(false);
    let shared = Arc::new(Shared {
        handler,
        tickets: Mutex::new(Tickets::new()),
        stop: stop_rx,
    });
    let mut tasks = Vec::new();
    for endpoint in endpoints {
        tasks.push(listen(shared.clone(), endpoint).await?);
    }
    Ok(ServerHandle {
        stop: stop_tx,
        tasks,
    })
}

async fn listen(shared: Arc<Shared>, endpoint: Endpoint) -> Result<JoinHandle<()>, NetError> {
    match endpoint {
        #[cfg(unix)]
        Endpoint::Local(path) => {
            if let Some(dir) = path.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            match tokio::fs::remove_file(&path).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            let unix = tokio::net::UnixListener::bind(&path)?;
            tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).await?;
            let app = router(Ctx {
                shared,
                admit: Admit::Local,
            });
            Ok(tokio::spawn(async move {
                if let Err(e) = axum::serve(unix, app).await {
                    tracing::error!(error = %e, "unix listener stopped");
                }
            }))
        }
        #[cfg(windows)]
        Endpoint::Local(pipe) => {
            let listener = crate::pipe::PipeListener::bind(&pipe.to_string_lossy()).await?;
            let app = router(Ctx {
                shared,
                admit: Admit::Local,
            });
            Ok(tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, app).await {
                    tracing::error!(error = %e, "pipe listener stopped");
                }
            }))
        }
        Endpoint::Tailnet(node) => {
            let ip = node.ipv4().await?;
            let tailnet = node.tailnet().await?;
            let listener: tailscale::axum::Listener =
                node.device().tcp_listen((ip, PORT).into()).await?.into();
            let app = router(Ctx {
                shared,
                admit: Admit::Tailnet { node, tailnet },
            })
            .into_make_service_with_connect_info::<PeerAddr>();
            tracing::info!(%ip, port = PORT, "listening on the tailnet");
            Ok(tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, app).await {
                    tracing::error!(error = %e, "tailnet listener stopped");
                }
            }))
        }
        Endpoint::Direct { addr, tokens } => {
            let listener = tokio::net::TcpListener::bind(addr).await?;
            let app = router(Ctx {
                shared,
                admit: Admit::Direct {
                    tokens: Arc::new(tokens),
                },
            });
            tracing::info!(%addr, "listening for direct connections");
            Ok(tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, app).await {
                    tracing::error!(error = %e, "direct listener stopped");
                }
            }))
        }
    }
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
    match ctx.admit {
        Admit::Tailnet { .. } => Router::new()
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
            .with_state(ctx),
        Admit::Local | Admit::Direct { .. } => Router::new()
            .route("/api/control", get(|s, h, w| control(s, None, h, w)))
            .route("/api/data", get(|s, h, q, w| data(s, None, h, q, w)))
            .with_state(ctx),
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

async fn caller_of(
    ctx: &Ctx,
    addr: Option<SocketAddr>,
    headers: &HeaderMap,
) -> Result<Caller, HttpResponse> {
    match &ctx.admit {
        Admit::Local => Ok(Caller::Local),
        Admit::Tailnet { node, tailnet } => {
            let forbidden =
                || (StatusCode::FORBIDDEN, "not a device of this tailnet").into_response();
            let Some(addr) = addr else {
                return Err(forbidden());
            };
            match node.peer_by_ip(addr.ip()).await {
                Ok(Some(peer)) if peer.tailnet.is_some() && peer.tailnet == *tailnet => {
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
        Admit::Direct { tokens } => {
            let unauthorized =
                |why: &'static str| (StatusCode::UNAUTHORIZED, why).into_response();
            let Some(token) = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("Bearer "))
            else {
                return Err(unauthorized("a bearer token is required"));
            };
            let known = Tokens::load(tokens).map_err(|e| {
                tracing::error!(error = %e, path = %tokens.display(), "cannot read the tokens");
                (StatusCode::INTERNAL_SERVER_ERROR, "cannot read the tokens").into_response()
            })?;
            match known.name_of(token.trim()) {
                Some(name) => Ok(Caller::Token {
                    name: name.to_owned(),
                }),
                None => Err(unauthorized("unknown or revoked token")),
            }
        }
    }
}

async fn control(
    State(ctx): State<Ctx>,
    addr: Option<SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> HttpResponse {
    let caller = match caller_of(&ctx, addr, &headers).await {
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
                    tracing::error!(error = %e, "cannot encode a message");
                    // A reply still answers its request, so the caller sees the failure instead of waiting forever.
                    let ServerMsg::Reply { id, .. } = msg else { continue };
                    let body = Response::Error {
                        code: ErrorCode::Internal,
                        message: format!("the host's reply is too large to send: {e}"),
                    };
                    match encode(&ServerMsg::Reply { id, body }) {
                        Ok(t) => t,
                        Err(_) => continue,
                    }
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
        other => {
            let target = target_of(&other);
            let reply = shared.handler.call(caller, other).await;
            match (reply, target) {
                (Response::Ok, Some(target)) => {
                    let ticket = shared
                        .tickets
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .issue(caller.clone(), target, Instant::now());
                    Response::Attached { ticket }
                }
                (reply, _) => reply,
            }
        }
    }
}

/// What `req` opens when the handler accepts it: the requests answered with a ticket.
fn target_of(req: &Request) -> Option<Target> {
    match req {
        Request::Attach { session, from } => Some(Target::Events {
            session: session.clone(),
            from: *from,
        }),
        Request::AttachTerminal {
            terminal,
            cols,
            rows,
        } => Some(Target::Terminal {
            terminal: terminal.clone(),
            cols: *cols,
            rows: *rows,
        }),
        Request::OpenForward { terminal, port } => Some(Target::Forward {
            terminal: terminal.clone(),
            port: *port,
        }),
        Request::Download { terminal, path } => Some(Target::Download {
            terminal: terminal.clone(),
            path: path.clone(),
        }),
        _ => None,
    }
}

async fn data(
    State(ctx): State<Ctx>,
    addr: Option<SocketAddr>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    ws: WebSocketUpgrade,
) -> HttpResponse {
    let caller = match caller_of(&ctx, addr, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let Some(protocol) = requested(&headers).into_iter().next() else {
        return (StatusCode::BAD_REQUEST, "a cove.data.* subprotocol required").into_response();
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
    let target = match redeemed {
        Ok(v) => v,
        Err(e) => return (StatusCode::FORBIDDEN, e.to_string()).into_response(),
    };
    let handler = &ctx.shared.handler;
    let stop = ctx.shared.stop.clone();
    let not_found = |code: ErrorCode| (StatusCode::NOT_FOUND, format!("{code:?}")).into_response();
    match target {
        Target::Events { session, from } => {
            let events = match handler.open_events(&caller, &session, from).await {
                Ok(rx) => rx,
                Err(code) => return not_found(code),
            };
            ws.protocols([DATA_PROTOCOL])
                .max_message_size(MAX_MESSAGE)
                .on_upgrade(move |socket| data_session(socket, events, stop))
        }
        Target::Terminal {
            terminal,
            cols,
            rows,
        } => {
            let duplex = match handler.open_terminal(&caller, &terminal, cols, rows).await {
                Ok(d) => d,
                Err(code) => return not_found(code),
            };
            ws.protocols([TERMINAL_PROTOCOL])
                .max_message_size(MAX_MESSAGE)
                .on_upgrade(move |socket| binary_session(socket, duplex.rx, Some(duplex.tx), stop))
        }
        Target::Forward { terminal, port } => {
            let duplex = match handler.open_forward(&caller, &terminal, port).await {
                Ok(d) => d,
                Err(code) => return not_found(code),
            };
            ws.protocols([FORWARD_PROTOCOL])
                .max_message_size(MAX_MESSAGE)
                .on_upgrade(move |socket| binary_session(socket, duplex.rx, Some(duplex.tx), stop))
        }
        Target::Download { terminal, path } => {
            let rx = match handler.open_download(&caller, &terminal, &path).await {
                Ok(rx) => rx,
                Err(code) => return not_found(code),
            };
            ws.protocols([DOWNLOAD_PROTOCOL])
                .max_message_size(MAX_MESSAGE)
                .on_upgrade(move |socket| binary_session(socket, rx, None, stop))
        }
    }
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

/// Binary messages both ways: `out` goes to the peer, the peer's messages go to `incoming` (a download
/// has none, so what the peer sends is dropped). Each direction runs on its own, so a full `incoming`
/// never stops `out` and the reverse. Ends when either direction ends or `stop` fires.
async fn binary_session(
    socket: WebSocket,
    mut out: mpsc::Receiver<Vec<u8>>,
    incoming: Option<mpsc::Sender<Vec<u8>>>,
    mut stop: watch::Receiver<bool>,
) {
    let (mut sink, mut stream) = socket.split();
    let write = async {
        while let Some(bytes) = out.recv().await {
            if sink.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    };
    let read = async {
        while let Some(Ok(msg)) = stream.next().await {
            match msg {
                Message::Binary(bytes) => {
                    if let Some(tx) = &incoming
                        && tx.send(bytes.to_vec()).await.is_err()
                    {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! {
        _ = stop.changed() => {}
        () = write => {}
        () = read => {}
    }
    let _ = tokio::time::timeout(crate::client::CLOSE_WITHIN, sink.close()).await;
}
