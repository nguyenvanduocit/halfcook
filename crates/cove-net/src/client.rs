//! Client side: dialing over the unix socket, a direct route or the tailnet, the control connection,
//! ticketed data connections, and a reconnecting wrapper.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use cove_proto::{
    API_REVISION, AttachFrom, ControlPush, Envelope, ErrorCode, HostInfo, MAX_MESSAGE, Request, Response,
    ServerMsg, SessionEvent, SessionId, TerminalId, decode, encode,
};
use cove_term::frame::{Frame, decode as decode_frame, encode as encode_frame};
use futures_util::{SinkExt as _, StreamExt as _};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::{
    CONTROL_PROTOCOL, DATA_PROTOCOL, DOWNLOAD_PROTOCOL, DirectRoute, Duplex, FORWARD_PROTOCOL, NetError, Node, PORT,
    TERMINAL_PROTOCOL,
};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

type Ws = WebSocketStream<Box<dyn Io>>;

/// How to reach a host.
#[derive(Clone)]
pub enum Dialer {
    /// Through this program's own Tailscale node, to the host's Tailscale name.
    Tailnet(Arc<Node>, String),
    /// Straight to the host's direct listener (often behind a reverse proxy), with a token.
    Direct(Arc<DirectRoute>),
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

    /// Order among one host's routes, best first: the same-machine endpoint, a direct route, then the
    /// tailnet (whose packets may go through a relay).
    #[must_use]
    pub fn rank(&self) -> u8 {
        match self {
            Dialer::Direct(_) => 1,
            Dialer::Tailnet(..) => 2,
            #[cfg(unix)]
            Dialer::Unix(_) => 0,
            #[cfg(windows)]
            Dialer::Pipe(_) => 0,
        }
    }

    /// The route this dialer takes: the socket or pipe path, the direct address, or the host's tailnet name.
    #[must_use]
    pub fn route(&self) -> String {
        match self {
            Dialer::Tailnet(_, host) => host.clone(),
            Dialer::Direct(r) => r.address().to_owned(),
            #[cfg(unix)]
            Dialer::Unix(p) => p.display().to_string(),
            #[cfg(windows)]
            Dialer::Pipe(p) => p.display().to_string(),
        }
    }

    async fn open(&self, path: &str, protocol: &str) -> Result<Ws, NetError> {
        let (io, url): (Box<dyn Io>, String) = match self {
            #[cfg(unix)]
            Dialer::Unix(p) => (
                Box::new(tokio::net::UnixStream::connect(p).await?),
                format!("ws://localhost{path}"),
            ),
            #[cfg(windows)]
            Dialer::Pipe(p) => (
                Box::new(crate::pipe::connect(p).await?),
                format!("ws://localhost{path}"),
            ),
            Dialer::Direct(r) => (r.connect().await?, r.endpoint(path)),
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
                (Box::new(stream), format!("ws://{host}:{PORT}{path}"))
            }
        };
        let mut req = url.into_client_request()?;
        let value = protocol
            .parse()
            .map_err(|_| NetError::Protocol(format!("bad subprotocol {protocol}")))?;
        req.headers_mut().insert("sec-websocket-protocol", value);
        if let Dialer::Direct(r) = self {
            let bearer = format!("Bearer {}", r.token())
                .parse()
                .map_err(|_| NetError::Protocol("the token is not a valid header value".to_owned()))?;
            req.headers_mut().insert("authorization", bearer);
        }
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
/// How long a binary link's closing handshake may take. A peer gone silent while the send buffer is
/// full never takes the close frame, so the link would never end and the app would never reattach.
pub(crate) const CLOSE_WITHIN: Duration = Duration::from_secs(5);

/// One control connection. Requests are answered out of order by id; pushes fan out to subscribers.
pub struct Control {
    calls: mpsc::Sender<(Request, Pending)>,
    pushes: broadcast::Sender<ControlPush>,
    closed: watch::Receiver<bool>,
    dialer: Dialer,
    host: Option<HostInfo>,
}

impl Control {
    /// Connects and sends `Hello`. A host outside the supported revision range is refused here.
    pub async fn connect(dialer: &Dialer) -> Result<Control, NetError> {
        let ws = dialer.open("/api/control", CONTROL_PROTOCOL).await?;
        let (calls, calls_rx) = mpsc::channel(64);
        let (pushes, _) = broadcast::channel(256);
        let (closed_tx, closed) = watch::channel(false);
        tokio::spawn(control_actor(ws, calls_rx, pushes.clone(), closed_tx));
        let mut control = Control {
            calls,
            pushes,
            closed,
            dialer: dialer.clone(),
            host: None,
        };
        match control
            .call(Request::Hello {
                api_revision: API_REVISION,
            })
            .await?
        {
            Response::Hello { host, .. } => {
                control.host = host;
                Ok(control)
            }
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

    /// Who answered `Hello`; `None` from a host older than host IDs.
    #[must_use]
    pub fn host(&self) -> Option<&HostInfo> {
        self.host.as_ref()
    }

    /// The route this connection took.
    #[must_use]
    pub fn dialer(&self) -> &Dialer {
        &self.dialer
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
                    Err(e) => {
                        tracing::warn!(error = %e, "undecodable server message");
                        // A reply this build cannot read still ends its request: the caller hears why instead of
                        // waiting forever.
                        if let Some(reply) = reply_id(text.as_str()).and_then(|id| pending.remove(&id)) {
                            let _ = reply.send(Err(NetError::Protocol(e.to_string())));
                        }
                    }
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

/// The request id of server message `text` when it is a reply, read without decoding its body.
fn reply_id(text: &str) -> Option<u64> {
    let msg: serde_json::Value = serde_json::from_str(text).ok()?;
    if msg.get("t")?.as_str()? != "reply" {
        return None;
    }
    msg.get("id")?.as_u64()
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

/// A terminal's data connection: the host's frames, and the app's `Input` frames back.
pub struct TerminalLink {
    pub frames: mpsc::Receiver<Frame>,
    pub input: mpsc::Sender<Frame>,
}

impl TerminalLink {
    /// Asks for a ticket on `control` and opens the terminal's data connection. Frames reach `frames`
    /// only once the snapshot is complete: everything up to `SnapshotEnd` is held, then released in
    /// order. A connection that ends before `SnapshotEnd` yields nothing from this attach, so the
    /// receiver ends empty and the app reattaches. A frame that cannot be decoded ends the link.
    pub async fn open(
        control: &Control,
        dialer: &Dialer,
        terminal: &TerminalId,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalLink, NetError> {
        let ws = open_ticketed(
            control,
            dialer,
            Request::AttachTerminal {
                terminal: terminal.clone(),
                cols,
                rows,
            },
            TERMINAL_PROTOCOL,
        )
        .await?;
        let Duplex { rx: mut bytes, tx: wire } = pump(ws, true);
        let (frames_tx, frames) = mpsc::channel(1024);
        let (input, mut input_rx) = mpsc::channel::<Frame>(256);
        // Input goes out on its own task, so a paste waiting for room never stops the frames coming in.
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = wire.closed() => break,
                    frame = input_rx.recv() => {
                        let Some(frame) = frame else { break };
                        if wire.send(encode_frame(&frame)).await.is_err() {
                            break;
                        }
                    }
                }
            }
        });
        tokio::spawn(async move {
            let mut held = Vec::new();
            let mut live = false;
            loop {
                tokio::select! {
                    () = frames_tx.closed() => break,
                    chunk = bytes.recv() => {
                        let Some(chunk) = chunk else { break };
                        let frame = match decode_frame(&chunk) {
                            Ok(f) => f,
                            Err(e) => {
                                tracing::warn!(error = %e, "undecodable terminal frame");
                                break;
                            }
                        };
                        if live {
                            if frames_tx.send(frame).await.is_err() {
                                break;
                            }
                            continue;
                        }
                        let end = frame == Frame::SnapshotEnd;
                        held.push(frame);
                        if end {
                            live = true;
                            for f in held.drain(..) {
                                if frames_tx.send(f).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        });
        Ok(TerminalLink { frames, input })
    }
}

/// Opens a connection to `port` of the host through the terminal.
pub async fn forward(
    control: &Control,
    dialer: &Dialer,
    terminal: &TerminalId,
    port: u16,
) -> Result<Duplex, NetError> {
    let ws = open_ticketed(
        control,
        dialer,
        Request::OpenForward {
            terminal: terminal.clone(),
            port,
        },
        FORWARD_PROTOCOL,
    )
    .await?;
    Ok(pump(ws, true))
}

/// A download in progress: the file is `len` bytes, which arrive on `chunks`. The receiver ends after the last byte;
/// a stream that ends short or runs long yields an error as its last item instead.
pub struct Download {
    pub len: u64,
    pub chunks: mpsc::Receiver<Result<Vec<u8>, NetError>>,
}

/// Streams the regular file at `path` (relative to the terminal's folder) per [`DOWNLOAD_PROTOCOL`].
pub async fn download(
    control: &Control,
    dialer: &Dialer,
    terminal: &TerminalId,
    path: &str,
) -> Result<Download, NetError> {
    let ws = open_ticketed(
        control,
        dialer,
        Request::Download {
            terminal: terminal.clone(),
            path: path.to_owned(),
        },
        DOWNLOAD_PROTOCOL,
    )
    .await?;
    let mut bytes = pump(ws, false).rx;
    let header = bytes.recv().await.ok_or(NetError::Closed)?;
    let len = <[u8; 8]>::try_from(header.as_slice())
        .map(u64::from_be_bytes)
        .map_err(|_| NetError::Protocol("a download did not start with its length".to_owned()))?;
    let (tx, chunks) = mpsc::channel(4);
    tokio::spawn(async move {
        let mut got: u64 = 0;
        while let Some(chunk) = bytes.recv().await {
            got = got.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if got > len {
                let _ = tx
                    .send(Err(NetError::Protocol(format!(
                        "the download ran past its {len} bytes"
                    ))))
                    .await;
                return;
            }
            if tx.send(Ok(chunk)).await.is_err() {
                return;
            }
        }
        if got < len {
            let _ = tx
                .send(Err(NetError::Protocol(format!(
                    "the download ended after {got} of {len} bytes"
                ))))
                .await;
        }
    });
    Ok(Download { len, chunks })
}

/// Sends `request` (answered with a ticket) on `control` and opens the data connection it names.
async fn open_ticketed(
    control: &Control,
    dialer: &Dialer,
    request: Request,
    protocol: &str,
) -> Result<Ws, NetError> {
    let Response::Attached { ticket } = control.call(request).await? else {
        return Err(NetError::Protocol("the request did not return a ticket".to_owned()));
    };
    dialer
        .open(&format!("/api/data?ticket={}", ticket.0), protocol)
        .await
}

/// Runs a binary data connection: messages from the host arrive on the returned `rx`, messages sent
/// into `tx` go to the host (when `send` is false, nothing is sent and `tx` is unused). Each direction
/// runs on its own, so a slow reader of `rx` never stops `tx` and the reverse. Ends when either
/// direction ends, `rx` is dropped, or nothing arrives from the host for [`DEAD_AFTER`].
fn pump(ws: Ws, send: bool) -> Duplex {
    let (in_tx, rx) = mpsc::channel::<Vec<u8>>(1024);
    let (tx, mut out_rx) = mpsc::channel::<Vec<u8>>(256);
    tokio::spawn(async move {
        let (mut sink, mut stream) = ws.split();
        let write = async {
            let mut ping = tokio::time::interval(PING_EVERY);
            loop {
                let msg = tokio::select! {
                    _ = ping.tick() => Message::Ping(Vec::new().into()),
                    bytes = out_rx.recv(), if send => {
                        let Some(bytes) = bytes else { break };
                        Message::Binary(bytes.into())
                    }
                };
                if sink.send(msg).await.is_err() {
                    break;
                }
            }
        };
        let read = async {
            while let Ok(Some(Ok(msg))) = tokio::time::timeout(DEAD_AFTER, stream.next()).await {
                match msg {
                    Message::Binary(b) => {
                        if in_tx.send(b.to_vec()).await.is_err() {
                            break;
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        };
        tokio::select! {
            () = in_tx.closed() => {}
            () = write => {}
            () = read => {}
        }
        let _ = tokio::time::timeout(CLOSE_WITHIN, sink.close()).await;
    });
    Duplex { rx, tx }
}

/// Wait before reconnect attempt `attempt` (0-based): 0.5 s doubling, capped at 10 s.
#[must_use]
pub fn backoff(attempt: u32) -> Duration {
    let ms = 500u64.saturating_mul(1u64 << attempt.min(16));
    Duration::from_millis(ms.min(10_000))
}

/// How often a connection on a worse route tries the better ones.
pub const UPGRADE_EVERY: Duration = Duration::from_secs(5);
/// How long one route may take to answer `Hello`. A tailnet dial to an offline peer never ends on its own.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Whether a host answers, as a person should see it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Up,
    /// Not connected now, reconnecting; also before the first connection.
    Retrying,
    /// Every route failed twice in a row.
    Down,
}

/// One host's routes, best first.
#[derive(Default)]
struct Routes {
    list: std::sync::Mutex<Vec<Dialer>>,
    added: tokio::sync::Notify,
}

impl Routes {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Dialer>> {
        self.list.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn add(&self, dialer: Dialer) {
        let mut list = self.lock();
        let route = dialer.route();
        if list.iter().any(|d| d.route() == route) {
            return;
        }
        list.push(dialer);
        list.sort_by_key(Dialer::rank);
        drop(list);
        self.added.notify_one();
    }

    fn remove(&self, route: &str) {
        self.lock().retain(|d| d.route() != route);
    }

    fn snapshot(&self) -> Vec<Dialer> {
        self.lock().clone()
    }

    fn better_than(&self, rank: u8) -> Vec<Dialer> {
        self.lock().iter().filter(|d| d.rank() < rank).cloned().collect()
    }
}

/// What the supervisor publishes.
struct Outputs {
    control: watch::Sender<Option<Arc<Control>>>,
    pushes: broadcast::Sender<ControlPush>,
    host: watch::Sender<Option<HostInfo>>,
    link: watch::Sender<Link>,
    detached: mpsc::UnboundedSender<Dialer>,
}

/// Keeps a control connection to one host alive over its best working route, and re-attaches open
/// sessions after a drop. The first `Hello` fixes the host's ID: a route answering with another ID is
/// dropped and reported on `detached`.
#[derive(Clone)]
pub struct Resilient {
    routes: Arc<Routes>,
    control: watch::Receiver<Option<Arc<Control>>>,
    pushes: broadcast::Sender<ControlPush>,
    host: watch::Receiver<Option<HostInfo>>,
    link: watch::Receiver<Link>,
    detached: Arc<std::sync::Mutex<Option<mpsc::UnboundedReceiver<Dialer>>>>,
}

impl Resilient {
    /// Starts connecting in the background over `dialer`; `add_route` gives it more.
    #[must_use]
    pub fn start(dialer: Dialer) -> Resilient {
        let routes = Arc::new(Routes::default());
        routes.add(dialer);
        let (control_tx, control) = watch::channel(None);
        let (pushes, _) = broadcast::channel(256);
        let (host_tx, host) = watch::channel(None);
        let (link_tx, link) = watch::channel(Link::Retrying);
        let (detached_tx, detached) = mpsc::unbounded_channel();
        let out = Outputs {
            control: control_tx,
            pushes: pushes.clone(),
            host: host_tx,
            link: link_tx,
            detached: detached_tx,
        };
        tokio::spawn(supervise(routes.clone(), out));
        Resilient {
            routes,
            control,
            pushes,
            host,
            link,
            detached: Arc::new(std::sync::Mutex::new(Some(detached))),
        }
    }

    /// Another route to the same host; one already held is ignored.
    pub fn add_route(&self, dialer: Dialer) {
        self.routes.add(dialer);
    }

    /// Drops `route` (as [`Dialer::route`] names it); a connection already open on it stays until it ends.
    pub fn remove_route(&self, route: &str) {
        self.routes.remove(route);
    }

    /// Who the host is, once a route has answered.
    #[must_use]
    pub fn host(&self) -> watch::Receiver<Option<HostInfo>> {
        self.host.clone()
    }

    /// Whether the host answers, with the drops a person should not see smoothed out.
    #[must_use]
    pub fn link(&self) -> watch::Receiver<Link> {
        self.link.clone()
    }

    /// Routes dropped because another host answered on them. The receiver is handed out once.
    #[must_use]
    pub fn detached(&self) -> Option<mpsc::UnboundedReceiver<Dialer>> {
        self.detached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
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

    /// Sends a request that is safe to send twice, such as a read, and sends it again on the next connection
    /// whenever the one it went out on drops before the reply: a reconnect delays it instead of failing it.
    pub async fn call_until_answered(&self, req: Request) -> Result<Response, NetError> {
        loop {
            let c = self.control().await?;
            match c.call(req.clone()).await {
                Err(NetError::Closed) => {
                    // The supervisor publishes the next connection once this one is replaced.
                    let mut rx = self.control.clone();
                    rx.wait_for(|n| n.as_ref().is_some_and(|n| !Arc::ptr_eq(n, &c)))
                        .await
                        .map_err(|_| NetError::Closed)?;
                }
                answered => return answered,
            }
        }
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
                    Ok(c) => Attachment::open(&c, c.dialer(), &session, start).await,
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

async fn supervise(routes: Arc<Routes>, out: Outputs) {
    // Ends as soon as the last `Resilient` handle is gone, also while connected or waiting to
    // reconnect, so the connection and the dialers (which may hold a tailnet node) go with it.
    tokio::select! {
        () = out.control.closed() => {}
        () = keep_connected(&routes, &out) => {}
    }
}

/// Connects over `dialer` and checks the host is the one this `Resilient` is for. A route that
/// answers with another ID leaves `routes` and goes to `detached`.
async fn connect_checked(
    dialer: &Dialer,
    routes: &Routes,
    out: &Outputs,
) -> Result<Control, NetError> {
    let c = tokio::time::timeout(CONNECT_TIMEOUT, Control::connect(dialer))
        .await
        .map_err(|_| NetError::Protocol(format!("{} did not answer", dialer.route())))??;
    let expected = out.host.borrow().as_ref().map(|h| h.id.clone());
    match (expected, c.host()) {
        (Some(want), Some(got)) if got.id != want => {
            let route = dialer.route();
            tracing::warn!(%route, want, got = %got.id, "route now reaches another host; dropped");
            routes.remove(&route);
            let _ = out.detached.send(dialer.clone());
            Err(NetError::Protocol(format!("{route} is host {}, not {want}", got.id)))
        }
        (None, Some(got)) => {
            let _ = out.host.send(Some(got.clone()));
            Ok(c)
        }
        _ => Ok(c),
    }
}

async fn keep_connected(routes: &Routes, out: &Outputs) {
    let mut failed_rounds: u32 = 0;
    loop {
        let mut connected = None;
        for dialer in routes.snapshot() {
            match connect_checked(&dialer, routes, out).await {
                Ok(c) => {
                    connected = Some(c);
                    break;
                }
                Err(e) => tracing::debug!(route = %dialer.route(), error = %e, "control connect failed"),
            }
        }
        let Some(c) = connected else {
            failed_rounds = failed_rounds.saturating_add(1);
            if failed_rounds >= 2 {
                let _ = out.link.send(Link::Down);
            }
            tokio::select! {
                () = tokio::time::sleep(backoff(failed_rounds.saturating_sub(1))) => {}
                () = routes.added.notified() => {}
            }
            continue;
        };
        failed_rounds = 0;
        serve(Arc::new(c), routes, out).await;
        let _ = out.control.send(None);
        let _ = out.link.send(Link::Retrying);
        // A host that accepts and then drops at once must not be redialed in a tight loop.
        tokio::time::sleep(backoff(0)).await;
    }
}

/// Publishes `c` until it closes, moving to a better route whenever one answers for the same host.
async fn serve(mut c: Arc<Control>, routes: &Routes, out: &Outputs) {
    loop {
        let mut rx = c.pushes();
        let fwd = out.pushes.clone();
        let forward = tokio::spawn(async move {
            while let Ok(p) = rx.recv().await {
                let _ = fwd.send(p);
            }
        });
        let _ = out.control.send(Some(c.clone()));
        let _ = out.link.send(Link::Up);
        let better = loop {
            let rank = c.dialer().rank();
            tokio::select! {
                () = c.closed() => break None,
                // A route added now may be better than this one: look again.
                () = routes.added.notified() => {}
                () = tokio::time::sleep(UPGRADE_EVERY), if !routes.better_than(rank).is_empty() => {
                    let mut found = None;
                    for dialer in routes.better_than(rank) {
                        if let Ok(n) = connect_checked(&dialer, routes, out).await {
                            found = Some(n);
                            break;
                        }
                    }
                    if let Some(n) = found {
                        break Some(n);
                    }
                }
            }
        };
        forward.abort();
        match better {
            Some(n) => {
                tracing::info!(route = %n.dialer().route(), "moved to a better route");
                c = Arc::new(n);
            }
            None => return,
        }
    }
}
