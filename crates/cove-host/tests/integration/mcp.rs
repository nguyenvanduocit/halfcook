//! The agents' MCP endpoint over real HTTP, the way Claude Code's `http` transport calls it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use claude_code_agent::simulator::{Script, Simulator, Turn};
use claude_code_agent::{Initialize, Session, SessionOptions};
use cove_host::daemon::{DaemonConfig, DaemonHandle};
use cove_host::launcher::{LaunchError, Launcher};
use cove_host::peers::Discovery;
use cove_host::procscan::{Holder, ProcScan};
use cove_net::{Dialer, Resilient};
use cove_proto::{AttachFrom, EventKind, PermissionMode, Request, Response, SessionId};
use serde_json::{Value, json};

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

async fn start(state: &Path, script: Script) -> (DaemonHandle, SocketAddr) {
    let daemon = cove_host::daemon::start(DaemonConfig {
        state_dir: state.to_owned(),
        launcher: Arc::new(SimLauncher(Simulator::new(script))),
        procscan: Arc::new(NoScan),
        env: vec![],
        idle: Duration::from_secs(3600),
        host_name: "testhost".into(),
        node_name: None,
        direct: None,
        discovery: Discovery::Fixed(vec![]),
        reach_timeout: cove_host::peers::REACH_TIMEOUT,
        mcp_addr: Some(([127, 0, 0, 1], 0).into()),
    })
    .await
    .unwrap();
    let addr = daemon.mcp_addr().expect("mcp endpoint");
    (daemon, addr)
}

async fn new_session(client: &Resilient, work: &Path) -> SessionId {
    let Response::Project { project } = client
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
    let Response::Session { session } = client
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

async fn post(url: &str, body: Value) -> (u16, Option<Value>) {
    let r = reqwest::Client::new()
        .post(url)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    (status, serde_json::from_str(&text).ok())
}

fn call(id: u64, tool: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":tool,"arguments":args}})
}

async fn first_prompt(client: &Resilient, session: &SessionId) -> String {
    let mut rx = client.attach(session.clone(), AttachFrom::Seq { seq: 1 });
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("event in time")
            .expect("stream open");
        if let EventKind::UserPrompt { text, .. } = ev.kind {
            return text;
        }
    }
}

struct Fixture {
    _state: tempfile::TempDir,
    _work: tempfile::TempDir,
    daemon: DaemonHandle,
    base: String,
    client: Resilient,
    s1: SessionId,
    s2: SessionId,
}

async fn fixture() -> Fixture {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let (daemon, addr) = start(state.path(), Script::new().fallback(Turn::reply("ok"))).await;
    let client = Resilient::start(Dialer::local(cove_net::host_socket(state.path())));
    let s1 = new_session(&client, work.path()).await;
    let s2 = new_session(&client, work.path()).await;
    Fixture {
        _state: state,
        _work: work,
        daemon,
        base: format!("http://{addr}/mcp"),
        client,
        s1,
        s2,
    }
}

#[tokio::test]
async fn lists_all_tools() {
    let f = fixture().await;
    let url = format!("{}/{}", f.base, f.s1);
    let (code, body) = post(
        &url,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(body.unwrap()["result"]["serverInfo"]["name"], "cove");
    let (_, body) = post(&url, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).await;
    let mut names: Vec<String> = body.unwrap()["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "archive_session",
            "close_terminal",
            "create_project",
            "create_session",
            "delete_project",
            "delete_session",
            "hosts",
            "interrupt",
            "kill_terminal_process",
            "open_terminal",
            "query_projects",
            "query_sessions",
            "rename_session",
            "restart_host",
            "result",
            "self_improve",
            "send",
            "status",
            "terminal_input",
            "terminal_processes",
            "terminal_screen",
            "terminal_wait",
            "terminals",
            "transcript",
            "unarchive_session",
            "unwatch",
            "wait",
            "watch",
            "whoami"
        ]
    );
    f.daemon.stop().await;
}

#[tokio::test]
async fn send_through_mcp_stamps_the_session() {
    let f = fixture().await;
    let url = format!("{}/{}", f.base, f.s1);
    let (code, body) = post(
        &url,
        call(
            1,
            "send",
            json!({"to": format!("testhost/{}", f.s2), "text": "hi"}),
        ),
    )
    .await;
    assert_eq!(code, 200);
    assert_ne!(body.unwrap()["result"]["isError"], true);
    assert_eq!(
        first_prompt(&f.client, &f.s2).await,
        format!("From: testhost/{}\n\nhi", f.s1)
    );
    f.daemon.stop().await;
}

#[tokio::test]
async fn bare_endpoint_stamps_host_only() {
    let f = fixture().await;
    let (code, _) = post(
        &f.base,
        call(
            1,
            "send",
            json!({"to": format!("testhost/{}", f.s2), "text": "hi"}),
        ),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(first_prompt(&f.client, &f.s2).await, "From: testhost\n\nhi");
    f.daemon.stop().await;
}

#[tokio::test]
async fn bad_input_is_a_tool_error() {
    let f = fixture().await;
    let url = format!("{}/{}", f.base, f.s1);
    for args in [
        json!({"to": "nope/", "text": "x"}),
        json!({"to": "testhost/missing", "text": "x"}),
        json!({"text": "x"}),
    ] {
        let (code, body) = post(&url, call(1, "send", args.clone())).await;
        assert_eq!(code, 200, "{args}");
        assert_eq!(body.unwrap()["result"]["isError"], true, "{args}");
    }
    let (code, body) = post(&url, call(2, "no_such_tool", json!({}))).await;
    assert_eq!(code, 200);
    assert_eq!(body.unwrap()["error"]["code"], -32602);
    f.daemon.stop().await;
}

#[tokio::test]
async fn notification_gets_202() {
    let f = fixture().await;
    let (code, body) = post(
        &f.base,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    assert_eq!(code, 202);
    assert!(body.is_none());
    f.daemon.stop().await;
}

#[tokio::test]
async fn unknown_session_route_is_404() {
    let f = fixture().await;
    let (code, _) = post(
        &format!("{}/nope", f.base),
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    assert_eq!(code, 404);
    f.daemon.stop().await;
}

async fn post_with(url: &str, headers: &[(&str, &str)]) -> u16 {
    let mut req = reqwest::Client::new()
        .post(url)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    req.send().await.unwrap().status().as_u16()
}

// A web page reaching 127.0.0.1 through DNS rebinding sends its own Host, or an Origin.
#[tokio::test]
async fn web_pages_are_refused() {
    let f = fixture().await;
    assert_eq!(post_with(&f.base, &[]).await, 200);
    assert_eq!(
        post_with(&f.base, &[("host", "evil.example:7444")]).await,
        403
    );
    assert_eq!(
        post_with(&f.base, &[("origin", "https://evil.example")]).await,
        403
    );
    assert_eq!(
        post_with(&f.base, &[("origin", "http://localhost:3000")]).await,
        200
    );
    f.daemon.stop().await;
}

#[tokio::test]
async fn a_taken_port_leaves_the_host_running() {
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = taken.local_addr().unwrap();
    let state = tempfile::tempdir().unwrap();
    let daemon = cove_host::daemon::start(DaemonConfig {
        state_dir: state.path().to_owned(),
        launcher: Arc::new(SimLauncher(Simulator::new(Script::new()))),
        procscan: Arc::new(NoScan),
        env: vec![],
        idle: Duration::from_secs(3600),
        host_name: "testhost".into(),
        node_name: None,
        direct: None,
        discovery: Discovery::Fixed(vec![]),
        reach_timeout: cove_host::peers::REACH_TIMEOUT,
        mcp_addr: Some(addr),
    })
    .await
    .expect("the host starts without its MCP endpoint");
    assert_eq!(daemon.mcp_addr(), None);
    daemon.stop().await;
}

/// The JSON a tool returned, from its text content.
async fn tool_value(url: &str, tool: &str, args: Value) -> Value {
    let (code, body) = post(url, call(1, tool, args.clone())).await;
    assert_eq!(code, 200, "{tool} {args}");
    let result = &body.unwrap()["result"];
    assert_ne!(result["isError"], true, "{tool} {args}: {result}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn query_sessions_filters_and_pages_through_mcp() {
    let f = fixture().await;
    let url = format!("{}/{}", f.base, f.s1);
    let s2 = format!("testhost/{}", f.s2);
    tool_value(&url, "archive_session", json!({"target": s2})).await;

    let visible = tool_value(&url, "query_sessions", json!({})).await;
    assert_eq!(visible["total"], 1, "{visible}");
    assert_eq!(visible["items"][0]["address"], format!("testhost/{}", f.s1));

    let all = tool_value(
        &url,
        "query_sessions",
        json!({"archived": "any", "limit": 1, "sort": "title", "order": "desc"}),
    )
    .await;
    assert_eq!(all["total"], 2, "{all}");
    assert_eq!(all["items"].as_array().unwrap().len(), 1);
    let next = all["next_cursor"].as_str().unwrap().to_owned();
    let rest = tool_value(
        &url,
        "query_sessions",
        json!({"archived": "any", "limit": 1, "cursor": next}),
    )
    .await;
    assert_eq!(rest["next_cursor"], Value::Null, "{rest}");

    let (_, body) = post(
        &url,
        call(2, "query_sessions", json!({"archived": "maybe"})),
    )
    .await;
    assert_eq!(body.unwrap()["result"]["isError"], true);
    f.daemon.stop().await;
}
