//! Temporary check: a turn keeps running across `RestartHost`. Usage: survive_check <state-dir>
use std::path::PathBuf;
use std::time::Duration;

use cove_net::client::{Attachment, Control, Dialer};
use cove_proto::{AttachFrom, EventKind, PermissionMode, Request, Response};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let state = PathBuf::from(std::env::args().nth(1).ok_or("state dir")?);
    let dialer = Dialer::local(cove_host::daemon::socket_path(&state));
    let control = Control::connect(&dialer).await?;
    let Response::Project { project } = control
        .call(Request::CreateProject { name: "survive".into(), path: "/tmp/cove-survive-proj".into(), create_dir: true })
        .await?
    else {
        return Err("no project".into());
    };
    let Response::Session { session } = control
        .call(Request::CreateSession {
            project: project.id,
            title: Some("survive".into()),
            mode: PermissionMode::BypassPermissions,
            model: Some("haiku".into()),
            effort: None,
            parent: None,
        })
        .await?
    else {
        return Err("no session".into());
    };
    let id = session.id;
    let mut events = Attachment::open(&control, &dialer, &id, AttachFrom::Seq { seq: 1 }).await?;
    control
        .call(Request::Prompt {
            session: id.clone(),
            text: "Run exactly this Bash command and nothing else: sleep 15; echo survive-done. Then reply with only the word FINISHED.".into(),
            images: vec![],
            files: vec![],
        })
        .await?;
    let mut last = 0;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(120), events.recv()).await?.ok_or("stream ended before the tool")?;
        last = ev.seq;
        println!("before {:>3} {}", ev.seq, short(&ev.kind));
        if matches!(ev.kind, EventKind::ToolUse { .. }) {
            break;
        }
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    println!("--- RestartHost while the tool runs");
    control.call(Request::RestartHost { notify: None, fresh: false }).await?;
    drop(events);
    drop(control);
    tokio::time::sleep(Duration::from_secs(2)).await;
    let control = loop {
        if let Ok(c) = Control::connect(&dialer).await {
            break c;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    println!("--- host is back");
    let mut events = Attachment::open(&control, &dialer, &id, AttachFrom::Seq { seq: last + 1 }).await?;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(120), events.recv()).await?.ok_or("stream ended")?;
        println!("after  {:>3} {}", ev.seq, short(&ev.kind));
        if matches!(ev.kind, EventKind::Done { .. } | EventKind::Error { .. }) {
            break;
        }
    }
    Ok(())
}

fn short(kind: &EventKind) -> String {
    format!("{kind:?}").chars().take(130).collect()
}
