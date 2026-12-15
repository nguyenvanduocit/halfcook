//! Client side: dialing over the tailnet or the unix socket, the control connection, ticketed data
//! connections, and a reconnecting wrapper.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cove_proto::{
    API_REVISION, AttachFrom, ControlPush, Envelope, ErrorCode, MAX_MESSAGE, Request, Response,
    ServerMsg, SessionEvent, SessionId, decode, encode,
};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::{CONTROL_PROTOCOL, DATA_PROTOCOL, NetError, Node, PORT};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

type Ws = WebSocketStream<Box<dyn Io>>;

/// How to reach a host.
#[derive(Clone)]
pub enum Dialer {
    /// Through this program's own Tailscale node, to the host's Tailscale name.
    Tailnet(Arc<Node>, String),
    /// Through the host's unix socket (same machine).
    #[cfg(unix)]
    Unix(PathBuf),
    /// Through the host's named pipe (same machine): Windows' stand-in for the unix socket.
    #[cfg(windows)]
    Pipe(PathBuf),
}

impl Dialer {
    /// The same-machine endpoint `host_socket` names: the unix socket, or the named pipe on Windows.
    #[cfg(unix)]
    #[must_use]
    pub fn local(endpoint: PathBuf) -> Dialer {
        Dialer::Unix(endpoint)
    }

    /// The same-machine endpoint `host_socket` names: the unix socket, or the named pipe on Windows.
    #[cfg(windows)]
    #[must_use]
    pub fn local(endpoint: PathBuf) -> Dialer {
        Dialer::Pipe(endpoint)
    }

    async fn open(&self, path: &str, protocol: &str) -> Result<Ws, NetError> {
        let (io, authority): (Box<dyn Io>, String) = match self {
            #[cfg(unix)]
            Dialer::Unix(p) => (
                Box::new(tokio::net::UnixStream::connect(p).await?),
                "localhost".to_owned(),
            ),
            #[cfg(windows)]
            Dialer::Pipe(p) => (
                Box::new(crate::pipe::connect(p).await?),
                "localhost".to_owned(),
            ),
            Dialer::Tailnet(node, host) => {
                let started = std::time::Instant::now();
                let peer = node
                    .peer_by_name(host)
                    .await?
                    .ok_or_else(|| NetError::HostNotFound(host.clone()))?;
                tracing::debug!(%host, ip = %peer.ipv4, %path, ms = started.elapsed().as_millis(), "dial: peer found, tcp connect");
                let stream = node.device().tcp_connect((peer.ipv4, PORT).into()).await;
                tracing::debug!(%host, %path, ms = started.elapsed().as_millis(), ok = stream.is_ok(), "dial: tcp connect ended");
                let stream = stream?;
                (Box::new(stream), format!("{host}:{PORT}"))
            }
        };
        let mut req = format!("ws://{authority}{path}").into_client_request()?;
        let value = protocol
            .parse()
            .map_err(|_| NetError::Protocol(format!("bad subprotocol {protocol}")))?;
        req.headers_mut().insert("sec-websocket-protocol", value);
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (ws, resp) = tokio_tungstenite::client_async_with_config(req, io, Some(config)).await?;
        let chosen = resp
            .headers()
            .get("sec-websocket-protocol")
            .and_then(|v| v.to_str().ok());
        if chosen != Some(protocol) {
            return Err(NetError::Protocol(format!(
                "host did not accept {protocol}"
            )));
        }
        Ok(ws)
    }
}

type Pending = oneshot::Sender<Result<Response, NetError>>;

/// How often a client pings the host. A tunnel to a restarted host can stay "open" with nothing
/// behind it, so silence is the only sign it died.
pub const PING_EVERY: Duration = Duration::from_secs(10);
/// A connection that has heard nothing from the host for this long is closed (and redialed).
pub const DEAD_AFTER: Duration = Duration::from_secs(30);

/// One control connection. Requests are answered out of order by id; pushes fan out to subscribers.
pub struct Control {
    calls: mpsc::Sender<(Request, Pending)>,
    pushes: broadcast::Sender<ControlPush>,
    closed: watch::Receiver<bool>,
}

impl Control {
    /// Connects and sends `Hello`. A host outside the supported revision range is refused here.
    pub async fn connect(dialer: &Dialer) -> Result<Control, NetError> {
        let ws = dialer.open("/api/control", CONTROL_PROTOCOL).await?;
        let (calls, calls_rx) = mpsc::channel(64);
        let (pushes, _) = broadcast::channel(256);
        let (closed_tx, closed) = watch::channel(false);
        tokio::spawn(control_actor(ws, calls_rx, pushes.clone(), closed_tx));
        let control = Control {
            calls,
            pushes,
            closed,
        };
        match control
            .call(Request::Hello {
                api_revision: API_REVISION,
            })
            .await?
        {
            Response::Hello { .. } => Ok(control),
            other => Err(NetError::Protocol(format!(
                "unexpected reply to Hello: {other:?}"
            ))),
        }
    }

    /// Sends a request and waits for its reply. `Response::Error` comes back as `NetError::Refused`.
    pub async fn call(&self, req: Request) -> Result<Response, NetError> {
        let (tx, rx) = oneshot::channel();
        self.calls
            .send((req, tx))
            .await
            .map_err(|_| NetError::Closed)?;
        match rx.await.map_err(|_| NetError::Closed)?? {
            Response::Error { code, message } => Err(NetError::Refused { code, message }),
            other => Ok(other),
        }
    }

    #[must_use]
    pub fn pushes(&self) -> broadcast::Receiver<ControlPush> {
        self.pushes.subscribe()
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    /// Resolves when the connection has ended.
    pub async fn closed(&self) {
        let mut c = self.closed.clone();
        let _ = c.wait_for(|closed| *closed).await;
    }
}

async fn control_actor(
    ws: Ws,
    mut calls: mpsc::Receiver<(Request, Pending)>,
    pushes: broadcast::Sender<ControlPush>,
    closed: watch::Sender<bool>,
) {
    let (mut sink, mut stream) = ws.split();
    let mut pending: HashMap<u64, Pending> = HashMap::new();
    let mut next_id: u64 = 1;
    let mut ping = tokio::time::interval(PING_EVERY);
    let mut heard = tokio::time::Instant::now();
    loop {
        tokio::select! {
            _ = ping.tick() => {
                if heard.elapsed() >= DEAD_AFTER {
                    tracing::info!("host stopped answering; closing the control connection");
                    break;
                }
                if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            call = calls.recv() => {
                let Some((req, reply)) = call else { break };
                let id = next_id;
                next_id += 1;
                let text = match encode(&Envelope { id, body: req }) {
                    Ok(t) => t,
                    Err(e) => {
                        let _ = reply.send(Err(NetError::Protocol(e.to_string())));
                        continue;
                    }
                };
                if sink.send(Message::Text(text.into())).await.is_err() {
                    let _ = reply.send(Err(NetError::Closed));
                    break;
                }
                pending.insert(id, reply);
            }
            msg = stream.next() => {
                heard = tokio::time::Instant::now();
                let text = match msg {
                    Some(Ok(Message::Text(t))) => t,
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => continue,
                };
                match decode::<ServerMsg>(text.as_str()) {
                    Ok(ServerMsg::Reply { id, body }) => {
                        let closing = matches!(&body, Response::Error { code: ErrorCode::RevisionUnsupported, .. });
                        if let Some(reply) = pending.remove(&id) {
                            let _ = reply.send(Ok(body));
                        }
                        if closing {
                            break;
                        }
                    }
                    Ok(ServerMsg::Push { push }) => {
                        let _ = pushes.send(push);
                    }
                    Err(e) => tracing::warn!(error = %e, "undecodable server message"),
                }
            }
        }
    }
    for (_, reply) in pending.drain() {
        let _ = reply.send(Err(NetError::Closed));
    }
    let _ = closed.send(true);
    let _ = sink.close().await;
}

/// A session's data connection.
pub struct Attachment;

impl Attachment {
    /// Asks for a ticket on `control`, opens the data connection with it, and streams the session's
    /// events from `from`. The receiver ends when the connection ends.
    pub async fn open(
        control: &Control,
        dialer: &Dialer,
        session: &SessionId,
        from: AttachFrom,
    ) -> Result<mpsc::Receiver<SessionEvent>, NetError> {
        let Response::Attached { ticket } = control
            .call(Request::Attach {
                session: session.clone(),
                from,
            })
            .await?
        else {
            return Err(NetError::Protocol(
                "Attach did not return a ticket".to_owned(),
            ));
        };
        let mut ws = dialer
            .open(&format!("/api/data?ticket={}", ticket.0), DATA_PROTOCOL)
            .await?;
        let (tx, rx) = mpsc::channel(1024);
        tokio::spawn(async move {
            let mut ping = tokio::time::interval(PING_EVERY);
            let mut heard = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    () = tx.closed() => break,
                    _ = ping.tick() => {
                        if heard.elapsed() >= DEAD_AFTER
                            || ws.send(Message::Ping(Vec::new().into())).await.is_err()
                        {
                            break;
                        }
                    }
                    msg = ws.next() => {
                        heard = tokio::time::Instant::now();
                        let text = match msg {
                            Some(Ok(Message::Text(t))) => t,
                            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                            Some(Ok(_)) => continue,
                        };
                        match decode::<SessionEvent>(text.as_str()) {
                            Ok(ev) => {
                                if tx.send(ev).await.is_err() {
                                    break;
                                }
                            }
                            Err(e) => tracing::warn!(error = %e, "undecodable event"),
                        }
                    }
                }
            }
            let _ = ws.close(None).await;
        });
        Ok(rx)
    }
}

/// Wait before reconnect attempt `attempt` (0-based): 0.5 s doubling, capped at 10 s.
#[must_use]
pub fn backoff(attempt: u32) -> Duration {
    let ms = 500u64.saturating_mul(1u64 << attempt.min(16));
    Duration::from_millis(ms.min(10_000))
}

/// Keeps a control connection to one host alive and re-attaches open sessions after a drop.
#[derive(Clone)]
pub struct Resilient {
    dialer: Dialer,
    control: watch::Receiver<Option<Arc<Control>>>,
    pushes: broadcast::Sender<ControlPush>,
}

impl Resilient {
    /// Starts connecting in the background.
    #[must_use]
    pub fn start(dialer: Dialer) -> Resilient {
        let (control_tx, control) = watch::channel(None);
        let (pushes, _) = broadcast::channel(256);
        tokio::spawn(supervise(dialer.clone(), control_tx, pushes.clone()));
        Resilient {
            dialer,
            control,
            pushes,
        }
    }

    /// The current control connection, waiting for one when disconnected.
    pub async fn control(&self) -> Result<Arc<Control>, NetError> {
        let mut rx = self.control.clone();
        let c = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| NetError::Closed)?;
        c.clone().ok_or(NetError::Closed)
    }

    /// Whether a control connection is up now; changes as it drops and comes back.
    #[must_use]
    pub fn connected(&self) -> watch::Receiver<Option<Arc<Control>>> {
        self.control.clone()
    }

    pub async fn call(&self, req: Request) -> Result<Response, NetError> {
        self.control().await?.call(req).await
    }

    #[must_use]
    pub fn pushes(&self) -> broadcast::Receiver<ControlPush> {
        self.pushes.subscribe()
    }

    /// Streams a session's events across reconnects: after a drop it re-attaches from the last seq + 1
    /// and drops anything already delivered. Ends when the receiver is dropped or the session is gone.
    #[must_use]
    pub fn attach(&self, session: SessionId, from: AttachFrom) -> mpsc::Receiver<SessionEvent> {
        let (tx, rx) = mpsc::channel(1024);
        let this = self.clone();
        tokio::spawn(async move {
            let mut last: Option<u64> = None;
            let mut attempt: u32 = 0;
            loop {
                let start = last.map_or(from, |s| AttachFrom::Seq { seq: s + 1 });
                let opened = match this.control().await {
                    Ok(c) => Attachment::open(&c, &this.dialer, &session, start).await,
                    Err(e) => Err(e),
                };
                match opened {
                    Ok(mut events) => {
                        attempt = 0;
                        loop {
                            tokio::select! {
                                () = tx.closed() => return,
                                ev = events.recv() => {
                                    let Some(ev) = ev else { break };
                                    if last.is_some_and(|l| ev.seq <= l) {
                                        continue;
                                    }
                                    last = Some(ev.seq);
                                    if tx.send(ev).await.is_err() {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    Err(NetError::Refused {
                        code: ErrorCode::NotFound,
                        ..
                    }) => return,
                    Err(e) => tracing::debug!(error = %e, "attach failed"),
                }
                if tx.is_closed() {
                    return;
                }
                tokio::time::sleep(backoff(attempt)).await;
                attempt = attempt.saturating_add(1);
            }
        });
        rx
    }
}

async fn supervise(
    dialer: Dialer,
    control: watch::Sender<Option<Arc<Control>>>,
    pushes: broadcast::Sender<ControlPush>,
) {
    // Ends as soon as the last `Resilient` handle is gone, also while connected or waiting to
    // reconnect, so the connection and the dialer (which may hold a tailnet node) go with it.
    tokio::select! {
        () = control.closed() => {}
        () = keep_connected(&dialer, &control, &pushes) => {}
    }
}

async fn keep_connected(
    dialer: &Dialer,
    control: &watch::Sender<Option<Arc<Control>>>,
    pushes: &broadcast::Sender<ControlPush>,
) {
    let mut attempt: u32 = 0;
    loop {
        let started = std::time::Instant::now();
        tracing::debug!(attempt, "control connect: start");
        let connected = Control::connect(dialer).await;
        tracing::debug!(
            attempt,
            ms = started.elapsed().as_millis(),
            ok = connected.is_ok(),
            "control connect: end"
        );
        match connected {
            Ok(c) => {
                attempt = 0;
                let c = Arc::new(c);
                let mut rx = c.pushes();
                let fwd = pushes.clone();
                let forward = tokio::spawn(async move {
                    while let Ok(p) = rx.recv().await {
                        let _ = fwd.send(p);
                    }
                });
                let _ = control.send(Some(c.clone()));
                c.closed().await;
                forward.abort();
                let _ = control.send(None);
            }
            Err(e) => tracing::debug!(error = %e, "control connect failed"),
        }
        tokio::time::sleep(backoff(attempt)).await;
        attempt = attempt.saturating_add(1);
    }
}
