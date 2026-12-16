//! `/self-improve` in the composer: the prompt goes to the open session with this app's debug data attached, and
//! asks its agent to report the problem to Cove with `mcp__cove__self_improve`.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cove_proto::FileInput;
use gui::devtools::Local;

use shadcn::{Toast, ToastKind, toast};

use crate::app::{App, HostView, Picked, Undelivered, fail};
use crate::attach_files::AttachedFile;
use crate::conversation::send_prompt;

const COMMAND: &str = "/self-improve";
/// A screenshot larger than this is left out: the prompt's files share `FILE_BUDGET`.
const MAX_SCREENSHOT: usize = 5 * 1024 * 1024;
/// How long one devtools answer may take; a screenshot waits for a frame.
const ANSWER: Duration = Duration::from_secs(15);

/// What the user wrote after `/self-improve`, or `None` when `text` is not that command.
pub(crate) fn command(text: &str) -> Option<&str> {
    text.strip_prefix(COMMAND)
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        .map(str::trim)
}

/// The prompt that carries the report of `what` to the session's agent.
pub(crate) fn prompt(what: &str) -> String {
    format!(
        "{what}\n\nReport this to Cove with mcp__cove__self_improve: describe what went wrong in your own words and \
         pass every attached file path in `files`."
    )
}

/// `app.txt`: this build, the hosts it knows and the session the report is sent from.
pub(crate) fn about(hosts: &[HostView], host: &str, session: &str) -> String {
    let build = gui::field::app!();
    let mut out = format!(
        "cove {} ({})\nos {} {}\nreported from session {session} on host {host}\n\nhosts:\n",
        build.version,
        build.commit.unwrap_or("commit unknown"),
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    for h in hosts {
        out.push_str(&format!(
            "- {} ({}) {} {}{}\n",
            h.label,
            h.name,
            if h.up { "up" } else { "down" },
            h.platform,
            if h.local { " local" } else { "" },
        ));
    }
    out
}

/// The window's debug files, asked of its devtools: `screenshot.png`, `components.txt`, `memory.txt` and `perf.txt`
/// (its frame log's slow frames and hangs), then `app.txt` from `about`. A part the window did not answer is named in
/// `app.txt` instead. Blocks until the window answers: call it off the UI thread.
pub(crate) fn collect(devtools: &Local, mut about: String) -> Vec<Picked> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let shot = std::env::temp_dir().join(format!(
        "cove-self-improve-{}-{nanos}.png",
        std::process::id()
    ));
    // Each line has its own receiver: the screenshot answers after the lines asked after it.
    let asked = [
        devtools.ask(format!("screenshot {}", shot.display())),
        devtools.ask("components"),
        devtools.ask("memory"),
        devtools.ask("perf"),
        devtools.ask("hangs"),
    ];
    let [wrote, components, memory, perf, hangs] = asked.map(|answer| {
        answer
            .recv_timeout(ANSWER)
            .unwrap_or_else(|e| format!("error: no answer: {e}"))
    });
    let mut missing = Vec::new();
    let mut parts = Vec::new();
    match std::fs::read(&shot) {
        Ok(png) if png.len() <= MAX_SCREENSHOT => parts.push(("screenshot.png".to_owned(), png)),
        Ok(png) => missing.push(format!(
            "screenshot.png: {} bytes, over the {MAX_SCREENSHOT} limit",
            png.len()
        )),
        Err(e) => missing.push(format!("screenshot.png: {} ({e})", wrote.trim())),
    }
    // Written by the window for this report only.
    let _ = std::fs::remove_file(&shot);
    for (name, text) in [
        ("components.txt", components),
        ("memory.txt", memory),
        ("perf.txt", format!("{perf}\n\n{hangs}")),
    ] {
        if text.starts_with("error:") {
            missing.push(format!("{name}: {}", text.trim()));
        } else {
            parts.push((name.to_owned(), text.into_bytes()));
        }
    }
    if !missing.is_empty() {
        about.push_str("\nleft out:\n");
        for m in missing {
            about.push_str(&format!("- {m}\n"));
        }
    }
    parts.push(("app.txt".to_owned(), about.into_bytes()));
    parts
}

/// The composer's own `files`, then each of `parts` that still fits `MAX_FILES` and `FILE_BUDGET`; a part that does
/// not fit is left out.
pub(crate) fn with_parts(files: Vec<AttachedFile>, parts: Vec<Picked>) -> Vec<FileInput> {
    let mut total: usize = files.iter().map(|f| f.bytes.len()).sum();
    let mut out: Vec<FileInput> = files.into_iter().map(AttachedFile::into_input).collect();
    for (name, bytes) in parts {
        if out.len() < cove_proto::MAX_FILES
            && total.saturating_add(bytes.len()) <= cove_proto::FILE_BUDGET
        {
            total = total.saturating_add(bytes.len());
            out.push(AttachedFile { id: 0, name, bytes }.into_input());
        }
    }
    out
}

/// Sends prompt `p` once this window's debug data is collected (on its own thread) and attached after the composer's
/// `files`.
pub(crate) fn start(app: &App, p: Undelivered, files: Vec<AttachedFile>) {
    let (label, session) = (
        crate::app::host_label(app.s, &p.host),
        p.session.to_string(),
    );
    let app_txt = app.s.hosts.with_untracked(|hs| about(hs, &label, &session));
    let (devtools, sender) = (app.devtools.clone(), app.clone());
    let collected = gui::mailbox(move |(p, files): (Undelivered, Vec<FileInput>)| {
        send_prompt(&sender, Undelivered { files, ..p });
    });
    let spawned = std::thread::Builder::new()
        .name("self-improve".to_owned())
        .spawn(move || {
            let parts = collect(&devtools, app_txt);
            // The window closed: no session to send the report to.
            let _ = collected.send((p, with_parts(files, parts)));
        });
    match spawned {
        Ok(_) => {
            toast(Toast::new(ToastKind::Info, "Collecting debug data…"));
        }
        Err(e) => fail(format!("Could not collect debug data: {e}")),
    }
}
