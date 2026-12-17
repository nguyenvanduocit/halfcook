//! Two daemons in one process, each finding the other through `Discovery::Fixed`, driven through
//! `Agents` the way the MCP tools drive it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use claude_code_agent::simulator::{Script, Simulator, Turn};
use claude_code_agent::{Initialize, Session, SessionOptions};
use cove_host::agents::query::{Archived, PageRequest, ProjectQuery, SessionQuery};
use cove_host::agents::{AgentError, Agents};
use cove_host::daemon::{DaemonConfig, DaemonHandle};
use cove_host::launcher::{LaunchError, Launcher};
use cove_host::peers::Discovery;
use cove_host::procscan::{Holder, ProcScan};
use cove_net::{Dialer, Resilient};
use cove_proto::{
    AgentAddr, AttachFrom, EventKind, PermissionMode, Priority, Request, Response, SessionEvent,
    SessionStatus,
};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::mpsc;

/// The hosts here talk over local sockets, so a peer that has not answered in a second is gone.
const REACH: Duration = Duration::from_secs(1);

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

/// Takes a while to start Claude, like the real CLI.
struct SlowLauncher(Simulator, Duration);

#[async_trait]
impl Launcher for SlowLauncher {
    async fn launch(&self, opts: SessionOptions) -> Result<Session, LaunchError> {
        tokio::time::sleep(self.1).await;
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

struct Host {
    name: &'static str,
    _state: TempDir,
    work: TempDir,
    daemon: DaemonHandle,
    client: Resilient,
}

async fn host(name: &'static str, peer: (&str, &Path), script: Script) -> Host {
    host_in(tempfile::tempdir().unwrap(), name, peer, script).await
}

/// Hosts A and B; both state dirs exist first so each can name the other's socket.
async fn pair(a: Script, b: Script) -> (Host, Host) {
    let sa = tempfile::tempdir().unwrap();
    let sb = tempfile::tempdir().unwrap();
    let (pa, pb) = (sa.path().to_owned(), sb.path().to_owned());
    let ha = host_in(sa, "A", ("B", &pb), a).await;
    let hb = host_in(sb, "B", ("A", &pa), b).await;
    (ha, hb)
}

async fn host_in(state: TempDir, name: &'static str, peer: (&str, &Path), script: Script) -> Host {
    host_with(
        state,
        name,
        peer,
        Arc::new(SimLauncher(Simulator::new(script))),
    )
    .await
}

async fn host_with(
    state: TempDir,
    name: &'static str,
    peer: (&str, &Path),
    launcher: Arc<dyn Launcher>,
) -> Host {
    let daemon = cove_host::daemon::start(DaemonConfig {
        state_dir: state.path().to_owned(),
        launcher,
        procscan: Arc::new(NoScan),
        env: vec![],
        idle: Duration::from_secs(3600),
        host_name: name.into(),
        node_name: None,
        direct: None,
        discovery: Discovery::Fixed(vec![(
            peer.0.to_owned(),
            Dialer::local(cove_net::host_socket(peer.1)),
        )]),
        reach_timeout: REACH,
        mcp_addr: None,
    })
    .await
    .unwrap();
    let client = Resilient::start(Dialer::local(cove_net::host_socket(state.path())));
    Host {
        name,
        _state: state,
        work: tempfile::tempdir().unwrap(),
        daemon,
        client,
    }
}

impl Host {
    fn agents(&self) -> Agents {
        self.daemon.agents()
    }

    async fn new_session(&self) -> AgentAddr {
        let Response::Project { project } = self
            .client
            .call(Request::CreateProject {
                name: "app".into(),
                path: self.work.path().to_str().unwrap().into(),
                create_dir: false,
            })
            .await
            .unwrap()
        else {
            panic!("no project")
        };
        let Response::Session { session } = self
            .client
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
        AgentAddr {
            host: self.name.into(),
            session: Some(session.id),
        }
    }

    fn attach(&self, addr: &AgentAddr) -> mpsc::Receiver<SessionEvent> {
        self.client
            .attach(addr.session.clone().unwrap(), AttachFrom::Seq { seq: 1 })
    }
}

async fn prompt_text(rx: &mut mpsc::Receiver<SessionEvent>) -> String {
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

async fn wait_idle(agents: &Agents, addr: &AgentAddr) {
    let out = agents
        .wait(addr, vec![SessionStatus::Idle], Duration::from_secs(10))
        .await
        .unwrap();
    assert!(!out.timed_out, "{out:?}");
}

#[tokio::test]
async fn send_reaches_a_session_on_another_host() {
    let (a, b) = pair(Script::new(), Script::new().turn(Turn::reply("ok"))).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let mut rx = b.attach(&s2);
    a.agents()
        .send(&s1, &s2, "hi", &[], Priority::Later, false)
        .await
        .unwrap();
    assert_eq!(prompt_text(&mut rx).await, format!("From: {s1}\n\nhi"));
}

#[tokio::test]
async fn send_with_files_reaches_the_other_host() {
    let (a, b) = pair(Script::new(), Script::new().turn(Turn::reply("ok"))).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let mut rx = b.attach(&s2);
    let log = a.work.path().join("a.log");
    std::fs::write(&log, "line\n").unwrap();
    let files = cove_host::files::read_attachments(&[log.to_str().unwrap().to_owned()]).unwrap();
    a.agents()
        .send(&s1, &s2, "see log", &files, Priority::Later, false)
        .await
        .unwrap();
    let refs = loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("event in time")
            .expect("stream open");
        if let EventKind::UserPrompt { files, .. } = ev.kind {
            break files;
        }
    };
    assert_eq!(refs.len(), 1);
    assert_eq!((refs[0].name.as_str(), refs[0].size), ("a.log", 5));
    let stored = b
        ._state
        .path()
        .join("sessions")
        .join(s2.session.as_ref().unwrap().0.as_str())
        .join("files")
        .join(&refs[0].id.0)
        .join("a.log");
    assert_eq!(std::fs::read(stored).unwrap(), b"line\n");

    let missing = a.work.path().join("gone.txt");
    let err =
        cove_host::files::read_attachments(&[missing.to_str().unwrap().to_owned()]).unwrap_err();
    assert!(err.to_string().contains("gone.txt"), "{err}");
}

#[tokio::test]
async fn send_to_a_running_session_is_accepted_at_once() {
    let (a, b) = pair(
        Script::new(),
        Script::new()
            .turn(Turn::reply("slow").delay(Duration::from_secs(3)))
            .turn(Turn::reply("second")),
    )
    .await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let mut rx = b.attach(&s2);
    a.agents()
        .send(&s1, &s2, "first", &[], Priority::Later, false)
        .await
        .unwrap();
    assert_eq!(prompt_text(&mut rx).await, format!("From: {s1}\n\nfirst"));
    let started = Instant::now();
    a.agents()
        .send(&s1, &s2, "again", &[], Priority::Later, false)
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(prompt_text(&mut rx).await, format!("From: {s1}\n\nagain"));
}

#[tokio::test]
async fn wait_returns_when_the_turn_ends() {
    let (a, b) = pair(
        Script::new(),
        Script::new().turn(Turn::reply("slow").delay(Duration::from_secs(1))),
    )
    .await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    a.agents()
        .send(&s1, &s2, "go", &[], Priority::Later, false)
        .await
        .unwrap();
    let out = a
        .agents()
        .wait(&s2, vec![SessionStatus::Idle], Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(out.status, SessionStatus::Idle);
    assert!(!out.timed_out);
}

#[tokio::test]
async fn wait_on_idle_returns_at_once() {
    let (a, b) = pair(Script::new(), Script::new()).await;
    let s2 = b.new_session().await;
    let started = Instant::now();
    let out = a
        .agents()
        .wait(&s2, vec![], Duration::from_secs(10))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(!out.timed_out);
    assert_ne!(out.status, SessionStatus::Running);
}

#[tokio::test]
async fn wait_errors_when_the_peer_goes_away() {
    let (a, b) = pair(
        Script::new(),
        Script::new().turn(Turn::reply("slow").delay(Duration::from_secs(30))),
    )
    .await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    a.agents()
        .send(&s1, &s2, "go", &[], Priority::Later, false)
        .await
        .unwrap();
    let agents = a.agents();
    let target = s2.clone();
    let waiting = tokio::spawn(async move {
        agents
            .wait(&target, vec![SessionStatus::Idle], Duration::from_secs(60))
            .await
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    b.daemon.stop().await;
    let r = tokio::time::timeout(Duration::from_secs(10), waiting)
        .await
        .expect("wait ends within 10 s")
        .unwrap();
    assert!(matches!(r, Err(AgentError::Unreachable(_))), "{r:?}");
}

#[tokio::test]
async fn unreachable_host_fails_fast() {
    let ghost = tempfile::tempdir().unwrap();
    let a = host("A", ("ghost", ghost.path()), Script::new()).await;
    let s1 = a.new_session().await;
    let to: AgentAddr = "ghost/01X".parse().unwrap();
    let started = Instant::now();
    let r = a
        .agents()
        .send(&s1, &to, "hi", &[], Priority::Later, false)
        .await;
    assert!(matches!(r, Err(AgentError::Unreachable(_))), "{r:?}");
    assert!(started.elapsed() < REACH * 2);
}

#[tokio::test]
async fn result_and_transcript_read_a_remote_session() {
    let (a, b) = pair(Script::new(), Script::new().turn(Turn::reply("done: 42"))).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    a.agents()
        .send(&s1, &s2, "work", &[], Priority::Later, false)
        .await
        .unwrap();
    wait_idle(&a.agents(), &s2).await;
    assert_eq!(a.agents().result(&s2).await.unwrap(), "done: 42");
    let t = a.agents().transcript(&s2, 1, None).await.unwrap();
    assert!(t.text.contains("user: From:"), "{}", t.text);
    assert!(t.text.contains("assistant: done: 42"), "{}", t.text);
}

#[tokio::test]
async fn hosts_lists_self_and_peer() {
    let (a, _b) = pair(Script::new(), Script::new()).await;
    let hosts = a.agents().hosts().await.unwrap();
    let names: Vec<(&str, bool)> = hosts.iter().map(|h| (h.name.as_str(), h.is_self)).collect();
    assert_eq!(names, [("A", true), ("B", false)]);
}

#[tokio::test]
async fn unknown_session_is_not_found() {
    let (a, _b) = pair(Script::new(), Script::new()).await;
    let r = a.agents().status(&"B/nope".parse().unwrap()).await;
    assert!(matches!(r, Err(AgentError::NotFound(_))), "{r:?}");
}

#[tokio::test]
async fn send_then_wait_waits_for_the_turn() {
    let sa = tempfile::tempdir().unwrap();
    let sb = tempfile::tempdir().unwrap();
    let (pa, pb) = (sa.path().to_owned(), sb.path().to_owned());
    let a = host_in(sa, "A", ("B", &pb), Script::new()).await;
    let slow = SlowLauncher(
        Simulator::new(Script::new().turn(Turn::reply("answer"))),
        Duration::from_secs(1),
    );
    let b = host_with(sb, "B", ("A", &pa), Arc::new(slow)).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    a.agents()
        .send(&s1, &s2, "question", &[], Priority::Later, false)
        .await
        .unwrap();
    wait_idle(&a.agents(), &s2).await;
    assert_eq!(a.agents().result(&s2).await.unwrap(), "answer");
}

// Claude can take longer to start than a peer is given to answer an ordinary request.
#[tokio::test]
async fn send_to_a_slow_starting_session_is_not_reported_unreachable() {
    let sa = tempfile::tempdir().unwrap();
    let sb = tempfile::tempdir().unwrap();
    let (pa, pb) = (sa.path().to_owned(), sb.path().to_owned());
    let a = host_in(sa, "A", ("B", &pb), Script::new()).await;
    let slow = SlowLauncher(
        Simulator::new(Script::new().turn(Turn::reply("late"))),
        REACH * 2,
    );
    let b = host_with(sb, "B", ("A", &pa), Arc::new(slow)).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    a.agents()
        .send(&s1, &s2, "hello", &[], Priority::Later, false)
        .await
        .unwrap();
}

fn all_sessions() -> SessionQuery {
    SessionQuery {
        archived: Archived::Include,
        ..SessionQuery::default()
    }
}

#[tokio::test]
async fn query_sessions_spans_every_host() {
    let (a, b) = pair(Script::new(), Script::new()).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let page = a
        .agents()
        .query_sessions(&[], &all_sessions(), &PageRequest::default())
        .await
        .unwrap();
    let mut got: Vec<String> = page.items.iter().map(|s| s.address.clone()).collect();
    got.sort();
    assert_eq!(got, [s1.to_string(), s2.to_string()]);
    assert_eq!(page.total, 2);
    assert!(page.failed_hosts.is_empty(), "{:?}", page.failed_hosts);
    assert!(page.items.iter().all(|s| s.project_name == "app"));

    let only_b = a
        .agents()
        .query_sessions(&["B".into()], &all_sessions(), &PageRequest::default())
        .await
        .unwrap();
    assert_eq!(only_b.items.len(), 1);
    assert_eq!(only_b.items[0].address, s2.to_string());
}

#[tokio::test]
async fn query_names_a_failed_host_and_returns_the_rest() {
    let ghost = tempfile::tempdir().unwrap();
    let a = host("A", ("ghost", ghost.path()), Script::new()).await;
    let s1 = a.new_session().await;
    let page = a
        .agents()
        .query_sessions(&[], &all_sessions(), &PageRequest::default())
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].address, s1.to_string());
    let failed: Vec<&str> = page.failed_hosts.iter().map(|f| f.host.as_str()).collect();
    assert_eq!(failed, ["ghost"]);
    let projects = a
        .agents()
        .query_projects(&[], &ProjectQuery::default(), &PageRequest::default())
        .await
        .unwrap();
    assert_eq!(projects.items.len(), 1);
    assert_eq!(projects.failed_hosts.len(), 1);
}

#[tokio::test]
async fn manage_projects_and_sessions_on_another_host() {
    let (a, b) = pair(Script::new(), Script::new()).await;
    let agents = a.agents();
    let project = agents
        .create_project("B", "remote", b.work.path().to_str().unwrap(), false)
        .await
        .unwrap();
    assert_eq!(project.host, "B");
    let listed = agents
        .query_projects(
            &["B".into()],
            &ProjectQuery::default(),
            &PageRequest::default(),
        )
        .await
        .unwrap();
    assert_eq!(listed.items, std::slice::from_ref(&project));

    let s = agents
        .create_session(
            "B",
            project.project.id.clone(),
            None,
            PermissionMode::Default,
            None,
        )
        .await
        .unwrap();
    agents.rename_session(&s, "renamed").await.unwrap();
    assert_eq!(agents.status(&s).await.unwrap().title, "renamed");

    agents.archive_session(&s, true).await.unwrap();
    let visible = agents
        .query_sessions(&[], &SessionQuery::default(), &PageRequest::default())
        .await
        .unwrap();
    assert_eq!(visible.total, 0);
    let archived = SessionQuery {
        archived: Archived::Only,
        ..SessionQuery::default()
    };
    let hidden = agents
        .query_sessions(&[], &archived, &PageRequest::default())
        .await
        .unwrap();
    assert_eq!(hidden.items[0].address, s.to_string());
    agents.archive_session(&s, false).await.unwrap();
    assert!(!agents.status(&s).await.unwrap().archived);

    agents.delete_session(&s).await.unwrap();
    let r = agents.status(&s).await;
    assert!(matches!(r, Err(AgentError::NotFound(_))), "{r:?}");

    agents
        .delete_project("B", project.project.id.clone())
        .await
        .unwrap();
    let after = agents
        .query_projects(
            &["B".into()],
            &ProjectQuery::default(),
            &PageRequest::default(),
        )
        .await
        .unwrap();
    assert!(after.items.is_empty(), "{:?}", after.items);
}

#[tokio::test]
async fn query_sessions_pages_through_every_host() {
    let (a, b) = pair(Script::new(), Script::new()).await;
    a.new_session().await;
    b.new_session().await;
    b.new_session().await;
    let mut seen = vec![];
    let mut cursor = None;
    loop {
        let page = a
            .agents()
            .query_sessions(
                &[],
                &all_sessions(),
                &PageRequest {
                    limit: Some(2),
                    cursor,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.total, 3);
        seen.extend(page.items.into_iter().map(|s| s.address));
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 3);
}

#[tokio::test]
async fn send_with_watch_notifies_when_the_turn_ends() {
    let (a, b) = pair(
        Script::new().turn(Turn::reply("noted")),
        Script::new().turn(Turn::reply("done")),
    )
    .await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let mut rx = a.attach(&s1);
    a.agents()
        .send(&s1, &s2, "go", &[], Priority::Later, true)
        .await
        .unwrap();
    assert_eq!(
        prompt_text(&mut rx).await,
        format!("From: A\n\n{s2} finished.\n\ndone")
    );
}

/// The watched session answers with `send` to the watcher, then sums up for its own user: the watcher has the answer
/// already, so the notice is one line.
#[tokio::test]
async fn send_with_watch_after_a_reply_by_send_is_one_line() {
    // B sends its answer to the address A's message names (`$prompt`: A's message is its own address).
    let b_script = Script::new().turn(
        Turn::new()
            .emit(json!({
                "type": "assistant", "session_id": "$session_id", "parent_tool_use_id": null,
                "message": { "role": "assistant", "content": [{
                    "type": "tool_use", "id": "tu-send", "name": "mcp__cove__send",
                    "input": { "to": "$prompt", "text": "the answer" }
                }] }
            }))
            .emit(json!({
                "type": "user", "session_id": "$session_id", "parent_tool_use_id": null,
                "message": { "role": "user", "content": [{
                    "type": "tool_result", "tool_use_id": "tu-send", "content": "accepted", "is_error": false
                }] }
            }))
            .text("I sent the answer; summary for my user."),
    );
    let (a, b) = pair(Script::new().turn(Turn::reply("noted")), b_script).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let mut rx = a.attach(&s1);
    a.agents()
        .send(&s1, &s2, &s1.to_string(), &[], Priority::Later, true)
        .await
        .unwrap();
    assert_eq!(
        prompt_text(&mut rx).await,
        format!(
            "From: A\n\n{s2} finished. It already messaged you; `result` on {s2} gives its last turn's text."
        )
    );
}

#[tokio::test]
async fn send_with_watch_to_a_busy_session_waits_for_its_queue() {
    let (a, b) = pair(
        Script::new().turn(Turn::reply("noted")),
        Script::new()
            .turn(Turn::reply("first done").delay(Duration::from_secs(1)))
            .turn(Turn::reply("second done")),
    )
    .await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let mut rx = a.attach(&s1);
    a.agents()
        .send(&s1, &s2, "first", &[], Priority::Later, false)
        .await
        .unwrap();
    a.agents()
        .send(&s1, &s2, "second", &[], Priority::Later, true)
        .await
        .unwrap();
    // No notice between the two turns: the session stays running until its queue is empty.
    assert_eq!(
        prompt_text(&mut rx).await,
        format!("From: A\n\n{s2} finished.\n\nsecond done")
    );
}

#[tokio::test]
async fn watch_notifies_a_lost_connection() {
    let (a, b) = pair(
        Script::new().turn(Turn::reply("noted")),
        Script::new().turn(Turn::reply("slow").delay(Duration::from_secs(30))),
    )
    .await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    a.agents()
        .send(&s1, &s2, "go", &[], Priority::Later, false)
        .await
        .unwrap();
    let mut rx = a.attach(&s1);
    let w = a.agents().watch(&s1, &s2).await.unwrap();
    assert_eq!(w.status, SessionStatus::Running);
    b.daemon.stop().await;
    assert!(
        prompt_text(&mut rx)
            .await
            .starts_with("From: A\n\nLost the connection to B."),
    );
    assert!(a.agents().unwatch(&s1, &s2).unwrap());
}

/// The first prompt of `rx`'s session: its text and the names and sizes of its files.
async fn first_prompt_with_files(
    rx: &mut mpsc::Receiver<SessionEvent>,
) -> (String, Vec<(String, u64)>) {
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("event in time")
            .expect("stream open");
        if let EventKind::UserPrompt { text, files, .. } = ev.kind {
            return (text, files.into_iter().map(|f| (f.name, f.size)).collect());
        }
    }
}

#[tokio::test]
async fn self_improve_opens_a_report_session() {
    let (a, b) = pair(Script::new(), Script::new().fallback(Turn::reply("ok"))).await;
    let s1 = a.new_session().await;
    let s2 = b.new_session().await;
    let note = a.work.path().join("note.txt");
    std::fs::write(&note, "seen at 23:00").unwrap();
    let paths = [note.to_str().unwrap().to_owned()];

    // Nobody takes reports yet.
    let err = a
        .agents()
        .self_improve(&s1, "send hangs", None, &paths)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("cove-host self-improve"), "{err}");

    // B takes them in its project.
    let b_project = b.agents().status(&s2).await.unwrap().project_id;
    cove_host::improve::save(b._state.path(), Some(&b_project)).unwrap();
    let to = a
        .agents()
        .self_improve(&s1, "send hangs\nmore detail", None, &paths)
        .await
        .unwrap();
    assert_eq!(to.host, "B");
    let info = b.agents().status(&to).await.unwrap();
    assert_eq!(info.title, "self-improve: send hangs");
    assert_eq!(info.mode, PermissionMode::BypassPermissions);
    let (text, files) = first_prompt_with_files(&mut b.attach(&to)).await;
    assert!(
        text.starts_with(&format!("From: {s1}\n\nsend hangs")),
        "{text}"
    );
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    for want in [
        "host.txt",
        "cove-host.log",
        "session.json",
        "transcript.txt",
        "metrics.json",
        "note.txt",
    ] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    assert!(!names.contains(&"trimmed.txt"), "{names:?}");

    // A caller's file that nearly fills a message leaves the host's log too little room: it is cut, and the report
    // says so.
    let line = "2026-12-16T23:00:00Z INFO a log line that repeats\n";
    std::fs::write(a._state.path().join("cove-host.log"), line.repeat(4000)).unwrap();
    let big = a.work.path().join("big.bin");
    std::fs::write(&big, vec![b'x'; cove_proto::FILE_BUDGET - 64 * 1024]).unwrap();
    let to = a
        .agents()
        .self_improve(&s1, "big file", None, &[big.to_str().unwrap().to_owned()])
        .await
        .unwrap();
    let (_, files) = first_prompt_with_files(&mut b.attach(&to)).await;
    let total: u64 = files.iter().map(|(_, s)| s).sum();
    assert!(total <= cove_proto::FILE_BUDGET as u64, "{total}");
    assert!(files.iter().any(|(n, _)| n == "trimmed.txt"), "{files:?}");

    // Two hosts taking reports is refused, naming both.
    let a_project = a.agents().status(&s1).await.unwrap().project_id;
    cove_host::improve::save(a._state.path(), Some(&a_project)).unwrap();
    let err = a
        .agents()
        .self_improve(&s1, "x", None, &paths)
        .await
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains('A') && msg.contains('B') && msg.contains("more than one"),
        "{msg}"
    );
}
