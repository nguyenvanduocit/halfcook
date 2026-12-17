//! Session supervisor behavior, driven through the scripted Claude Code simulator.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use claude_code_agent::simulator::{Script, Simulator, Turn};
use claude_code_agent::{Initialize, Session, SessionOptions};
use cove_host::eventlog::{EventLog, LogSink};
use cove_host::images::ImageStore;
use cove_host::launcher::{LaunchError, Launcher};
use cove_host::procscan::{Holder, ProcScan};
use cove_host::session::{HostCtx, SessionHandle};
use cove_host::store::Store;
use cove_proto::{
    AttachFrom, ControlPush, ElicitationAction, ErrorKind, EventKind, PermissionDecision,
    PermissionMode, ProjectId, SessionEvent, SessionId, SessionStatus, TaskKind,
};
use serde_json::json;
use tokio::sync::{broadcast, mpsc};

const LONG: Duration = Duration::from_secs(3600);

struct SimLauncher {
    sim: Simulator,
    calls: AtomicUsize,
    fail: Option<String>,
    /// `CLAUDE_CODE_OAUTH_TOKEN` of each launch.
    tokens: Mutex<Vec<Option<String>>>,
}

#[async_trait]
impl Launcher for SimLauncher {
    async fn launch(&self, opts: SessionOptions) -> Result<Session, LaunchError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let token = opts
            .env
            .iter()
            .find(|(k, _)| k == "CLAUDE_CODE_OAUTH_TOKEN");
        self.tokens
            .lock()
            .unwrap()
            .push(token.map(|(_, v)| v.clone()));
        if let Some(f) = &self.fail {
            return Err(LaunchError(f.clone()));
        }
        self.sim
            .connect(opts, Initialize::default())
            .await
            .map_err(|e| LaunchError(e.to_string()))
    }
}

struct Scan(Option<u32>);

impl ProcScan for Scan {
    fn claude_holding(&self, _claude_session_id: &str) -> Option<Holder> {
        self.0.map(Holder::Foreign)
    }

    fn end(&self, _pid: u32) -> bool {
        true
    }
}

struct FullDisk;

impl LogSink for FullDisk {
    fn append_line(&mut self, _line: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("No space left on device"))
    }
}

struct Fixture {
    state: tempfile::TempDir,
    _work: tempfile::TempDir,
    ctx: Arc<HostCtx>,
    project: ProjectId,
    launcher: Arc<SimLauncher>,
    pushes: broadcast::Receiver<ControlPush>,
}

fn fixture(sim: &Simulator, fail: Option<&str>, scan: Option<u32>, idle: Duration) -> Fixture {
    let state = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut store = Store::open(state.path()).unwrap();
    let project = store
        .create_project("app", work.path().to_str().unwrap(), false)
        .unwrap()
        .id;
    let launcher = Arc::new(SimLauncher {
        sim: sim.clone(),
        calls: AtomicUsize::new(0),
        fail: fail.map(str::to_owned),
        tokens: Mutex::default(),
    });
    let (pushes_tx, pushes) = broadcast::channel(64);
    let ctx = Arc::new(HostCtx {
        store: Arc::new(Mutex::new(store)),
        images: ImageStore::new(state.path()),
        files: cove_host::files::FileStore::new(state.path()),
        accounts: cove_host::accounts::AccountPool::new(state.path()),
        launcher: launcher.clone(),
        procscan: Arc::new(Scan(scan)),
        env: vec![],
        idle,
        host_name: "testhost".into(),
        pushes: pushes_tx,
        mcp_base: None,
    });
    Fixture {
        state,
        _work: work,
        ctx,
        project,
        launcher,
        pushes,
    }
}

impl Fixture {
    fn record(
        &self,
        title: Option<&str>,
        claude_id: Option<&str>,
    ) -> cove_host::store::SessionRecord {
        let mut store = self.ctx.store.lock().unwrap();
        let r = store
            .create_session(
                &self.project,
                title.map(str::to_owned),
                PermissionMode::Default,
                None,
                None,
                None,
            )
            .unwrap();
        store
            .update_session(&r.info.id, |r| {
                r.claude_session_id = claude_id.map(str::to_owned)
            })
            .unwrap()
    }

    fn start(&self, record: cove_host::store::SessionRecord) -> SessionHandle {
        let log = EventLog::open(self.state.path(), &record.info.id).unwrap();
        SessionHandle::spawn(self.ctx.clone(), record, log, None)
    }

    fn session(&self, title: Option<&str>) -> (SessionId, SessionHandle) {
        let r = self.record(title, None);
        (r.info.id.clone(), self.start(r))
    }

    fn title(&self, id: &SessionId) -> String {
        self.ctx
            .store
            .lock()
            .unwrap()
            .session(id)
            .unwrap()
            .info
            .title
    }
}

async fn until(
    rx: &mut mpsc::Receiver<SessionEvent>,
    stop: impl Fn(&EventKind) -> bool,
) -> Vec<EventKind> {
    let mut seen = vec![];
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out; seen {seen:?}"))
            .unwrap_or_else(|| panic!("stream ended; seen {seen:?}"));
        let done = stop(&ev.kind);
        seen.push(ev.kind);
        if done {
            return seen;
        }
    }
}

fn idle(k: &EventKind) -> bool {
    matches!(
        k,
        EventKind::StatusChanged {
            status: SessionStatus::Idle,
            ..
        }
    )
}

fn tag(k: &EventKind) -> String {
    serde_json::to_value(k).unwrap()["t"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn request_id(k: &EventKind) -> Option<cove_proto::RequestId> {
    match k {
        EventKind::PermissionRequested { request_id, .. }
        | EventKind::QuestionRequested { request_id, .. }
        | EventKind::ElicitationRequested { request_id, .. } => Some(request_id.clone()),
        _ => None,
    }
}

#[tokio::test]
async fn prompt_streams_and_logs() {
    let sim = Simulator::new(Script::new().turn(Turn::reply("hello")));
    let f = fixture(&sim, None, None, LONG);
    let (id, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("hi".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut rx, idle).await;
    assert_eq!(
        kinds.iter().map(tag).collect::<Vec<_>>(),
        [
            "user_prompt",
            "status_changed",
            "text",
            "done",
            "status_changed"
        ]
    );
    assert_eq!(
        kinds[0],
        EventKind::UserPrompt {
            text: "hi".into(),
            images: vec![],
            files: vec![],
            from: None,
        }
    );
    assert_eq!(
        kinds[2],
        EventKind::Text {
            text: "hello".into()
        }
    );
    let logged = EventLog::open(f.state.path(), &id)
        .unwrap()
        .read_from(1)
        .unwrap();
    assert_eq!(
        logged.iter().map(|e| e.kind.clone()).collect::<Vec<_>>(),
        kinds
    );
    assert_eq!(s.status().await.unwrap().0, SessionStatus::Idle);
}

#[tokio::test]
async fn first_answer_wins() {
    let sim = Simulator::new(Script::new().turn(
        Turn::new().request(json!({"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"}})).text("ran"),
    ));
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("go".into(), vec![], vec![]).await.unwrap();
    let seen = until(&mut rx, |k| {
        matches!(k, EventKind::PermissionRequested { .. })
    })
    .await;
    let rid = request_id(seen.last().unwrap()).unwrap();
    assert_eq!(s.status().await.unwrap().0, SessionStatus::WaitingForUser);
    s.answer_permission(rid.clone(), PermissionDecision::Allow, "mac".into())
        .await
        .unwrap();
    assert!(
        s.answer_permission(
            rid.clone(),
            PermissionDecision::Deny {
                message: "no".into()
            },
            "phone".into()
        )
        .await
        .is_err()
    );
    let rest = until(&mut rx, idle).await;
    let resolved: Vec<_> = rest
        .iter()
        .filter(|k| matches!(k, EventKind::RequestResolved { .. }))
        .collect();
    assert_eq!(
        resolved,
        [&EventKind::RequestResolved {
            request_id: rid,
            by: "mac".into()
        }]
    );
    assert!(rest.contains(&EventKind::Text { text: "ran".into() }));
    assert_eq!(sim.report().responses[0]["response"]["behavior"], "allow");
}

#[tokio::test]
async fn ask_user_question_returns_answers() {
    let questions = json!([{"question": "Color?", "header": "Color", "multiSelect": false,
        "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}]}]);
    let sim = Simulator::new(Script::new().turn(
        Turn::new()
            .request(json!({"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": questions}}))
            .text("got it"),
    ));
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("ask me".into(), vec![], vec![]).await.unwrap();
    let seen = until(&mut rx, |k| {
        matches!(k, EventKind::QuestionRequested { .. })
    })
    .await;
    let EventKind::QuestionRequested {
        request_id,
        questions: asked,
    } = seen.last().unwrap().clone()
    else {
        unreachable!()
    };
    assert_eq!(asked, questions);
    let answers = BTreeMap::from([("Color?".to_owned(), "Red".to_owned())]);
    s.answer_question(request_id, answers, "mac".into())
        .await
        .unwrap();
    until(&mut rx, idle).await;
    let response = &sim.report().responses[0]["response"];
    assert_eq!(response["behavior"], "allow");
    assert_eq!(
        response["updatedInput"]["answers"],
        json!({"Color?": "Red"})
    );
    assert_eq!(response["updatedInput"]["questions"], questions);
}

#[tokio::test]
async fn prompt_while_asked_stops_the_turn_and_starts_on_it() {
    let questions = json!([{"question": "Color?", "header": "Color", "multiSelect": false,
        "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}]}]);
    let sim = Simulator::new(
        Script::new()
            .turn(
                Turn::new()
                    .request(json!({"subtype": "can_use_tool", "tool_name": "AskUserQuestion", "input": {"questions": questions}}))
                    .text("asked"),
            )
            .turn(Turn::new().text("green it is")),
    );
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("ask me".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, |k| {
        matches!(k, EventKind::QuestionRequested { .. })
    })
    .await;
    s.prompt("green, actually".into(), vec![], vec![])
        .await
        .unwrap();
    let mut rest = until(&mut rx, |k| matches!(k, EventKind::RequestResolved { .. })).await;
    rest.extend(until(&mut rx, idle).await);
    assert!(rest.contains(&EventKind::UserPrompt {
        text: "green, actually".into(),
        images: vec![],
        files: vec![],
        from: None,
    }));
    assert!(rest.contains(&EventKind::Text {
        text: "green it is".into()
    }));
    assert!(!rest.contains(&EventKind::Text {
        text: "asked".into()
    }));
}

#[tokio::test]
async fn stopped_turn_ends_without_error() {
    let sim =
        Simulator::new(Script::new().turn(Turn::new().delay(Duration::from_secs(10)).text("late")));
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("a".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, |k| matches!(k, EventKind::UserPrompt { .. })).await;
    s.interrupt().await.unwrap();
    let tags: Vec<_> = until(&mut rx, idle).await.iter().map(tag).collect();
    assert_eq!(tags, ["status_changed", "done", "status_changed"]);
}

#[tokio::test]
async fn queued_prompt_runs_after_turn() {
    let sim = Simulator::new(
        Script::new()
            .turn(Turn::new().delay(Duration::from_millis(300)).text("one"))
            .turn(Turn::reply("two")),
    );
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("a".into(), vec![], vec![]).await.unwrap();
    s.prompt("b".into(), vec![], vec![]).await.unwrap();
    // One `Idle`, after the queue is empty: the session stays `Running` between the two turns.
    let kinds = until(&mut rx, idle).await;
    let talk: Vec<_> = kinds
        .into_iter()
        .filter(|k| matches!(k, EventKind::UserPrompt { .. } | EventKind::Text { .. }))
        .collect();
    assert_eq!(
        talk,
        [
            EventKind::UserPrompt {
                text: "a".into(),
                images: vec![],
                files: vec![],
                from: None,
            },
            EventKind::Text { text: "one".into() },
            EventKind::UserPrompt {
                text: "b".into(),
                images: vec![],
                files: vec![],
                from: None,
            },
            EventKind::Text { text: "two".into() },
        ]
    );
    assert_eq!(sim.report().prompts.len(), 2);
}

#[tokio::test]
async fn spawn_failure_is_reported() {
    let sim = Simulator::new(Script::new());
    let f = fixture(&sim, Some("claude: command not found"), None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("hi".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut rx, |k| {
        matches!(
            k,
            EventKind::StatusChanged {
                status: SessionStatus::Stopped,
                ..
            }
        )
    })
    .await;
    assert!(kinds.iter().any(|k| matches!(k, EventKind::Error { kind: ErrorKind::Generic, message } if message.contains("claude: command not found"))), "{kinds:?}");
    assert_eq!(s.status().await.unwrap(), (SessionStatus::Stopped, false));
}

#[tokio::test]
async fn restart_marks_stopped_and_resumes() {
    let sim = Simulator::new(Script::new().turn(Turn::reply("back")));
    let f = fixture(&sim, None, None, LONG);
    let record = f.record(None, Some("prev-1"));
    let id = record.info.id.clone();
    let s = f.start(record);
    assert_eq!(s.status().await.unwrap(), (SessionStatus::Stopped, false));
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("again".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, idle).await;
    assert_eq!(sim.report().launches[0].resume.as_deref(), Some("prev-1"));
    let stored = f.ctx.store.lock().unwrap().session(&id).unwrap();
    assert_eq!(stored.claude_session_id.as_deref(), Some("sim-session"));
}

#[tokio::test]
async fn restart_resolves_the_requests_its_log_left_open() {
    let sim = Simulator::new(Script::new());
    let f = fixture(&sim, None, None, LONG);
    let record = f.record(None, Some("prev-1"));
    let id = record.info.id.clone();
    let mut log = EventLog::open(f.state.path(), &id).unwrap();
    log.append(EventKind::QuestionRequested {
        request_id: cove_proto::RequestId("asked".into()),
        questions: json!([]),
    })
    .unwrap();
    drop(log);
    let s = f.start(record);
    assert_eq!(s.status().await.unwrap(), (SessionStatus::Stopped, false));
    let logged = EventLog::open(f.state.path(), &id).unwrap();
    assert!(logged.open_requests().is_empty());
    let kinds: Vec<EventKind> = logged
        .read_from(1)
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert!(
        kinds.iter().any(|k| matches!(k, EventKind::RequestResolved { request_id, by } if request_id.0 == "asked" && by == "stopped")),
        "{kinds:?}"
    );
}

#[tokio::test]
async fn stale_result_on_resume_does_not_end_the_turn() {
    // Seen live: a resumed CLI sent the previous turn's result (its duration, its cost) 10 ms
    // after the new prompt; it ended the new turn before the reply arrived.
    let stale = json!({"type": "result", "subtype": "success", "is_error": false, "duration_ms": 60_000,
        "total_cost_usd": 0.5, "result": "old", "session_id": "$session_id"});
    let sim = Simulator::new(Script::new().turn(Turn::new().emit(stale).text("fresh")));
    let f = fixture(&sim, None, None, LONG);
    let s = f.start(f.record(None, Some("prev-1")));
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("again".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut rx, idle).await;
    assert_eq!(
        kinds.iter().map(tag).collect::<Vec<_>>(),
        [
            "status_changed",
            "user_prompt",
            "status_changed",
            "text",
            "done",
            "status_changed"
        ]
    );
}

#[tokio::test]
async fn idle_stop_waits_for_background_tasks() {
    let running = json!({"type": "system", "subtype": "background_tasks_changed", "session_id": "$session_id",
        "tasks": [{"task_id": "t1", "task_type": "local_bash", "description": "build"}]});
    let finished = json!({"type": "system", "subtype": "background_tasks_changed", "session_id": "$session_id", "tasks": []});
    let sim = Simulator::new(
        Script::new()
            .turn(Turn::new().emit(running).text("started"))
            .turn(Turn::new().emit(finished).text("ok")),
    );
    let f = fixture(&sim, None, None, Duration::from_millis(200));
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("build in background".into(), vec![], vec![])
        .await
        .unwrap();
    let kinds = until(&mut rx, idle).await;
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::BackgroundTasks { tasks } if tasks.len() == 1)),
        "{kinds:?}"
    );
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(
        s.status().await.unwrap(),
        (SessionStatus::Idle, true),
        "a running task keeps claude alive"
    );
    s.prompt("check".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, idle).await;
    let mut closed = false;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if !s.status().await.unwrap().1 {
            closed = true;
            break;
        }
    }
    assert!(closed, "claude stops once no task runs");
    assert_eq!(s.status().await.unwrap().0, SessionStatus::Idle);
}

#[tokio::test]
async fn elicitation_round_trip() {
    let sim = Simulator::new(Script::new().turn(
        Turn::new()
            .request(json!({"subtype": "elicitation", "mcp_server_name": "github", "message": "Pick a repo",
                "requested_schema": {"type": "object", "properties": {"repo": {"type": "string"}}}}))
            .text("thanks"),
    ));
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("go".into(), vec![], vec![]).await.unwrap();
    let seen = until(&mut rx, |k| {
        matches!(k, EventKind::ElicitationRequested { .. })
    })
    .await;
    let EventKind::ElicitationRequested {
        request_id,
        server,
        message,
        ..
    } = seen.last().unwrap().clone()
    else {
        unreachable!()
    };
    assert_eq!(
        (server.as_str(), message.as_str()),
        ("github", "Pick a repo")
    );
    assert_eq!(s.status().await.unwrap().0, SessionStatus::WaitingForUser);
    let action = ElicitationAction::Accept {
        content: json!({"repo": "cove"}),
    };
    s.answer_elicitation(request_id.clone(), action.clone(), "mac".into())
        .await
        .unwrap();
    assert!(
        s.answer_elicitation(request_id, action, "phone".into())
            .await
            .is_err()
    );
    until(&mut rx, idle).await;
    let response = &sim.report().responses[0]["response"];
    assert_eq!(response["action"], "accept");
    assert_eq!(response["content"]["repo"], "cove");
}

#[tokio::test]
async fn auto_title_from_first_prompt() {
    let sim = Simulator::new(Script::new().fallback(Turn::reply("ok")));
    let mut f = fixture(&sim, None, None, LONG);
    let (a, sa) = f.session(None);
    let (b, sb) = f.session(Some("mine"));
    let mut ra = sa.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    let mut rb = sb.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    sa.prompt("fix login redirect\nsecond line".into(), vec![], vec![])
        .await
        .unwrap();
    until(&mut ra, idle).await;
    assert_eq!(f.title(&a), "fix login redirect");
    let mut pushed = false;
    while let Ok(p) = f.pushes.try_recv() {
        pushed |= p
            == ControlPush::SessionsChanged {
                project: f.project.clone(),
            };
    }
    assert!(pushed, "a title change is pushed");
    sa.prompt("something else".into(), vec![], vec![])
        .await
        .unwrap();
    until(&mut ra, idle).await;
    assert_eq!(f.title(&a), "fix login redirect");
    sb.prompt("anything".into(), vec![], vec![]).await.unwrap();
    until(&mut rb, idle).await;
    assert_eq!(f.title(&b), "mine");
}

#[tokio::test]
async fn open_elsewhere_refused() {
    let sim = Simulator::new(Script::new().fallback(Turn::reply("ok")));
    let f = fixture(&sim, None, Some(4242), LONG);
    let s = f.start(f.record(None, Some("prev-1")));
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("hi".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut rx, |k| matches!(k, EventKind::Error { .. })).await;
    let Some(EventKind::Error { kind, message }) = kinds.last() else {
        unreachable!()
    };
    assert_eq!(*kind, ErrorKind::OpenElsewhere);
    assert!(
        message.contains("4242") && message.contains("claude --resume prev-1"),
        "{message}"
    );
    assert_eq!(f.launcher.calls.load(Ordering::SeqCst), 0);
    assert_eq!(s.status().await.unwrap(), (SessionStatus::Stopped, false));
}

#[tokio::test]
async fn disk_full_stops_only_that_session() {
    let sim = Simulator::new(Script::new().fallback(Turn::reply("ok")));
    let mut f = fixture(&sim, None, None, LONG);
    let ra_record = f.record(None, None);
    let a = ra_record.info.id.clone();
    let sa = SessionHandle::spawn(
        f.ctx.clone(),
        ra_record,
        EventLog::with_sink(f.state.path(), &a, Box::new(FullDisk)).unwrap(),
        None,
    );
    let (_, sb) = f.session(None);
    let mut ra = sa.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    let mut rb = sb.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    sa.prompt("hi".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut ra, |k| matches!(k, EventKind::Error { .. })).await;
    assert!(
        matches!(
            kinds.last(),
            Some(EventKind::Error {
                kind: ErrorKind::Disk,
                ..
            })
        ),
        "{kinds:?}"
    );
    assert_eq!(sa.status().await.unwrap(), (SessionStatus::Stopped, false));
    sb.prompt("hi".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut rb, idle).await;
    assert!(kinds.contains(&EventKind::Text { text: "ok".into() }));
    let mut stopped = false;
    while let Ok(p) = f.pushes.try_recv() {
        stopped |= matches!(p, ControlPush::StatusChanged { session, status: SessionStatus::Stopped, reason: Some(ErrorKind::Disk), .. } if session == a);
    }
    assert!(stopped, "the disk failure is pushed");
}

#[tokio::test]
async fn rate_limited_account_hands_the_next_start_to_another() {
    let limited = json!({
        "type": "rate_limit_event",
        "rate_limit_info": {"status": "rejected", "resetsAt": 4_102_444_800_i64}
    });
    let sim = Simulator::new(
        Script::new()
            .turn(Turn::new().emit(limited))
            .turn(Turn::reply("ok")),
    );
    let f = fixture(&sim, None, None, LONG);
    let path = cove_host::accounts::file_path(f.state.path());
    let accounts = [("a", "token-a"), ("b", "token-b")]
        .into_iter()
        .map(|(id, t)| cove_host::accounts::Account::new(id, "", t).unwrap())
        .collect::<Vec<_>>();
    cove_host::accounts::save(&path, &accounts).unwrap();
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("one".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut rx, idle).await;
    assert!(
        kinds
            .iter()
            .any(|k| matches!(k, EventKind::RateLimited { .. })),
        "{kinds:?}"
    );
    s.prompt("two".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, idle).await;
    assert_eq!(
        *f.launcher.tokens.lock().unwrap(),
        [Some("token-a".to_owned()), Some("token-b".to_owned())]
    );
}

#[tokio::test]
async fn a_turn_refused_for_its_rate_limit_ends_rate_limited() {
    // What the CLI sends when the weekly limit is hit: the structured event, then a plain error.
    let refused = Turn::new()
        .emit(json!({
            "type": "rate_limit_event",
            "rate_limit_info": {"status": "rejected", "resetsAt": 4_102_444_800_i64}
        }))
        .result(json!({
            "subtype": "success", "is_error": true,
            "result": "You've hit your weekly limit · resets 2am (Asia/Saigon)"
        }));
    let sim = Simulator::new(Script::new().turn(refused));
    let mut f = fixture(&sim, None, None, LONG);
    let (a, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("hi".into(), vec![], vec![]).await.unwrap();
    let kinds = until(&mut rx, idle).await;
    assert!(
        kinds.iter().any(|k| matches!(
            k,
            EventKind::Error {
                kind: ErrorKind::RateLimited,
                ..
            }
        )),
        "{kinds:?}"
    );
    let mut reason = None;
    while let Ok(p) = f.pushes.try_recv() {
        if let ControlPush::StatusChanged {
            session,
            status: SessionStatus::Idle,
            reason: r,
            ..
        } = p
            && session == a
        {
            reason = r;
        }
    }
    assert_eq!(reason, Some(ErrorKind::RateLimited));
}

#[tokio::test]
async fn revoked_oauth_is_reported_on_the_assigned_seat() {
    let failure = Turn::new().result(json!({
        "subtype": "success", "is_error": true,
        "result": "Failed to authenticate: OAuth token revoked. Please log in again or contact your administrator."
    }));
    let sim = Simulator::new(Script::new().turn(failure));
    let f = fixture(&sim, None, None, LONG);
    let account = cove_host::accounts::Account::new("sample", "", "fixture-only").unwrap();
    cove_host::accounts::save(&cove_host::accounts::file_path(f.state.path()), &[account]).unwrap();
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("hi".into(), vec![], vec![]).await.unwrap();
    let events = until(&mut rx, idle).await;
    assert!(events.iter().any(|e| matches!(e, EventKind::StatusChanged {
        status: SessionStatus::Running, account: Some(cove_proto::SessionAccount::Seat(id))
    } if id == "sample")));
    assert!(
        events.iter().any(|e| matches!(
            e,
            EventKind::Error {
                kind: ErrorKind::AuthExpired,
                ..
            }
        )),
        "{events:?}"
    );
    assert!(
        !serde_json::to_string(&events)
            .unwrap()
            .contains("fixture-only")
    );
}

#[tokio::test]
async fn rejected_account_resends_the_prompt_on_another_and_the_owner_can_switch() {
    let failure = Turn::new().result(json!({
        "subtype": "success", "is_error": true,
        "result": "Failed to authenticate: OAuth token revoked. Please log in again or contact your administrator."
    }));
    let sim = Simulator::new(Script::new().turn(failure).turn(Turn::reply("ok")));
    let f = fixture(&sim, None, None, LONG);
    let accounts = [("a", "token-a"), ("b", "token-b"), ("c", "token-c")]
        .into_iter()
        .map(|(id, t)| cove_host::accounts::Account::new(id, "", t).unwrap())
        .collect::<Vec<_>>();
    cove_host::accounts::save(&cove_host::accounts::file_path(f.state.path()), &accounts).unwrap();
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("one".into(), vec![], vec![]).await.unwrap();
    let mut kinds = until(&mut rx, idle).await;
    if !kinds.contains(&EventKind::Text { text: "ok".into() }) {
        kinds.extend(until(&mut rx, idle).await);
    }
    assert!(
        kinds.contains(&EventKind::Text { text: "ok".into() }),
        "{kinds:?}"
    );
    let prompts = kinds
        .iter()
        .filter(|k| matches!(k, EventKind::UserPrompt { .. }))
        .count();
    assert_eq!(
        prompts, 1,
        "the resent prompt is not logged twice: {kinds:?}"
    );
    assert_eq!(
        *f.launcher.tokens.lock().unwrap(),
        [Some("token-a".to_owned()), Some("token-b".to_owned())]
    );
    s.set_account(Some("c".into())).await.unwrap();
    assert_eq!(
        f.launcher.tokens.lock().unwrap().len(),
        2,
        "the running claude switches in place, no restart"
    );
    until(&mut rx, |k| matches!(k, EventKind::StatusChanged { account: Some(cove_proto::SessionAccount::Seat(id)), .. } if id == "c")).await;
    assert!(
        s.set_account(Some("a".into())).await.is_err(),
        "a rejected seat is refused"
    );
}

fn subagent_started() -> serde_json::Value {
    json!({"type": "system", "subtype": "task_started", "session_id": "$session_id",
        "task_id": "t1", "tool_use_id": "tu1", "task_type": "local_agent", "description": "research"})
}

fn tasks_changed(task_type: &str) -> serde_json::Value {
    json!({"type": "system", "subtype": "background_tasks_changed", "session_id": "$session_id",
        "tasks": [{"task_id": "t1", "task_type": task_type, "description": "research"}]})
}

fn last_status(kinds: &[EventKind]) -> Option<SessionStatus> {
    kinds.iter().rev().find_map(|k| match k {
        EventKind::StatusChanged { status, .. } => Some(*status),
        _ => None,
    })
}

#[tokio::test]
async fn status_stays_running_while_a_subagent_runs() {
    let finished = json!({"type": "system", "subtype": "background_tasks_changed", "session_id": "$session_id", "tasks": []});
    let sim = Simulator::new(
        Script::new()
            .turn(
                Turn::new()
                    .emit(subagent_started())
                    .emit(tasks_changed("local_agent"))
                    .text("launched"),
            )
            .turn(Turn::new().emit(finished).text("ok")),
    );
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("research in background".into(), vec![], vec![])
        .await
        .unwrap();
    let kinds = until(&mut rx, |k| matches!(k, EventKind::Done { .. })).await;
    let task = kinds
        .iter()
        .find_map(|k| match k {
            EventKind::BackgroundTasks { tasks } => tasks.first().cloned(),
            _ => None,
        })
        .unwrap();
    assert_eq!(task.kind, TaskKind::Agent);
    assert_eq!(task.tool_use_id.as_deref(), Some("tu1"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        s.status().await.unwrap().0,
        SessionStatus::Running,
        "the subagent still runs"
    );
    s.prompt("check".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, idle).await;
    assert_eq!(s.status().await.unwrap().0, SessionStatus::Idle);
}

#[tokio::test]
async fn a_shell_task_does_not_hold_running() {
    let sim = Simulator::new(
        Script::new().turn(
            Turn::new()
                .emit(tasks_changed("local_bash"))
                .text("serving"),
        ),
    );
    let mut f = fixture(&sim, None, None, LONG);
    let (id, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("run the dev server".into(), vec![], vec![])
        .await
        .unwrap();
    let kinds = until(&mut rx, idle).await;
    assert_eq!(last_status(&kinds), Some(SessionStatus::Idle));
    assert_eq!(
        s.status().await.unwrap(),
        (SessionStatus::Idle, true),
        "the shell keeps claude alive"
    );
    let mut shells = None;
    while let Ok(p) = f.pushes.try_recv() {
        if let ControlPush::ShellsChanged {
            session, shells: n, ..
        } = p
            && session == id
        {
            shells = Some(n);
        }
    }
    assert_eq!(shells, Some(1), "the sidebar learns a shell still runs");
}

#[tokio::test]
async fn interrupt_stops_running_subagents() {
    let sim = Simulator::new(
        Script::new().turn(
            Turn::new()
                .emit(subagent_started())
                .emit(tasks_changed("local_agent"))
                .text("launched"),
        ),
    );
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("research in background".into(), vec![], vec![])
        .await
        .unwrap();
    until(&mut rx, |k| matches!(k, EventKind::Done { .. })).await;
    s.interrupt().await.unwrap();
    assert!(
        sim.report().requests.iter().any(|r| r == "stop_task"),
        "{:?}",
        sim.report().requests
    );
}

#[tokio::test]
async fn stop_task_reaches_the_cli() {
    let sim = Simulator::new(
        Script::new().turn(
            Turn::new()
                .emit(subagent_started())
                .emit(tasks_changed("local_agent"))
                .text("launched"),
        ),
    );
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("research in background".into(), vec![], vec![])
        .await
        .unwrap();
    until(&mut rx, |k| matches!(k, EventKind::Done { .. })).await;
    s.stop_task("t1".into()).await.unwrap();
    assert_eq!(
        sim.report()
            .requests
            .iter()
            .filter(|r| *r == "stop_task")
            .count(),
        1
    );
}

#[tokio::test]
async fn prompt_with_files_stores_them_and_names_them_to_claude() {
    use base64::Engine as _;
    use cove_proto::FileInput;
    let b64 = |s: &str| base64::engine::general_purpose::STANDARD.encode(s);
    let file = |name: &str, body: &str| FileInput {
        name: name.into(),
        data_base64: b64(body),
    };
    let sim = Simulator::new(Script::new().turn(Turn::reply("ok")));
    let f = fixture(&sim, None, None, LONG);
    let (id, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    let files = vec![
        file("report.txt", "hello"),
        file("../../evil.txt", "x"),
        file("report.txt", "hello"),
    ];
    s.prompt("look".into(), vec![], files).await.unwrap();
    let kinds = until(&mut rx, idle).await;
    let EventKind::UserPrompt { text, files, .. } = &kinds[0] else {
        panic!("{:?}", kinds[0]);
    };
    assert_eq!(text, "look", "the logged prompt keeps the user's own text");
    let names: Vec<&str> = files.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["report.txt", "evil.txt", "report.txt"]);
    assert_eq!(files[0].id, files[2].id, "the same file is stored once");
    assert_eq!((files[0].size, files[1].size), (5, 1));

    let dir = f.state.path().join("sessions").join(&id.0).join("files");
    let path = |r: &cove_proto::FileRef| dir.join(&r.id.0).join(&r.name);
    for r in files {
        assert!(path(r).is_file(), "{}", path(r).display());
    }
    let sent = sim.report().prompts[0].to_string();
    let block = format!(
        "look\\n\\nAttached files:\\n- {} (5 B)\\n- {} (1 B)\\n- {} (5 B)",
        path(&files[0]).display(),
        path(&files[1]).display(),
        path(&files[2]).display()
    );
    assert!(sent.contains(&block), "{sent}");

    let (name, bytes) = f.ctx.files.get(&id.0, &files[0].id).unwrap();
    assert_eq!(
        (name.as_str(), bytes.as_slice()),
        ("report.txt", b"hello".as_slice())
    );

    let many = (0..21).map(|i| file(&format!("f{i}"), "x")).collect();
    let err = s.prompt("too many".into(), vec![], many).await.unwrap_err();
    assert!(err.to_string().contains("at most 20"), "{err}");
}

#[tokio::test]
async fn restart_cli_ends_the_process_and_the_next_prompt_resumes() {
    let sim = Simulator::new(
        Script::new()
            .turn(Turn::reply("one"))
            .turn(Turn::reply("two")),
    );
    let f = fixture(&sim, None, None, LONG);
    let (_, s) = f.session(None);
    let mut rx = s.subscribe(AttachFrom::Seq { seq: 1 }).await.unwrap();
    s.prompt("first".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, idle).await;
    assert!(s.cli_process().await.unwrap().is_some());
    s.restart_cli().await.unwrap();
    assert_eq!(s.status().await.unwrap(), (SessionStatus::Idle, false));
    assert_eq!(s.cli_process().await.unwrap(), None);
    s.prompt("second".into(), vec![], vec![]).await.unwrap();
    until(&mut rx, idle).await;
    let launches = sim.report().launches;
    assert_eq!(launches.len(), 2);
    assert_eq!(launches[1].resume.as_deref(), Some("sim-session"));
}
