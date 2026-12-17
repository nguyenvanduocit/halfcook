//! The Open from Claude Code dialog: the Claude Code conversations on a host, by folder, each opened in cove by
//! taking it over, resuming it or forking it.
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Element, Icon, div, icon, text, text_bound};
use shadcn::{
    BadgeVariant, ButtonSize, ButtonVariant, ToggleSize, ToggleVariant, badge, button, dialog,
    input, scroll_area, theme, toggle_group, toggle_group_item,
};

use crate::app::{App, State, column, row, send};
use crate::net::Cmd;
use cove_proto::{ClaudeCodeSession, ClaudeCodeState, OpenHow};

/// What a host listed: the conversations, newest first, and how many it has; or why it could not.
pub(crate) type Listing = Result<(Vec<ClaudeCodeSession>, u32), String>;

/// The state filter's values.
pub(crate) const ALL: &str = "all";
const RUNNING: &str = "running";
const STOPPED: &str = "stopped";

/// Opens the dialog for `host` and asks it for its conversations.
pub(crate) fn open(app: &App, host: &str) {
    let s = app.s;
    gui::batch(|| {
        s.cc_host.set(Some(host.to_owned()));
        s.cc_list.set(None);
        s.cc_query.set(String::new());
        s.cc_filter.set(Some(ALL.to_owned()));
        s.cc_opening.set(false);
        s.cc_error.set(None);
        s.cc_open.set(true);
    });
    send(
        app,
        Cmd::ListClaudeCode {
            host: host.to_owned(),
        },
    );
}

fn for_this_dialog(s: State, host: &str) -> bool {
    s.cc_open.get_untracked() && s.cc_host.get_untracked().as_deref() == Some(host)
}

/// `Note::ClaudeCodeSessions`.
pub(crate) fn listed(s: State, host: &str, listing: Listing) {
    if for_this_dialog(s, host) {
        s.cc_list.set(Some(listing));
    }
}

/// `Note::ClaudeCodeOpened`: the dialog closes, and the session opens on its `Note::SessionCreated`.
pub(crate) fn opened(s: State, host: &str, error: Option<String>) {
    if !for_this_dialog(s, host) {
        return;
    }
    gui::batch(|| {
        s.cc_opening.set(false);
        match error {
            Some(e) => s.cc_error.set(Some(e)),
            None => s.cc_open.set(false),
        }
    });
}

/// Where a conversation is, which decides what opening it offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    Idle,
    Waiting,
    Working,
    NotRunning,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    claude_session: String,
    title: String,
    /// What runs it, its version and when it last changed.
    meta: String,
    found: Found,
    /// What Take over ends besides the conversation's own process.
    stops: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Group {
    folder: String,
    /// Cove has no project for the folder yet: opening makes one.
    new_project: bool,
    /// The folder is gone from the host: its conversations cannot be opened.
    missing: bool,
    items: Vec<Item>,
}

fn found(c: &ClaudeCodeSession) -> Found {
    match &c.running {
        None => Found::NotRunning,
        Some(p) => match p.state {
            ClaudeCodeState::Idle => Found::Idle,
            ClaudeCodeState::Waiting => Found::Waiting,
            ClaudeCodeState::Working => Found::Working,
        },
    }
}

/// What started a Claude Code process, as people call it.
fn runner(entrypoint: &str) -> &str {
    match entrypoint {
        "cli" => "terminal",
        "claude-vscode" => "VS Code",
        "sdk-cli" => "SDK",
        other => other,
    }
}

fn item(c: &ClaudeCodeSession, now: i64) -> Item {
    let ago = match crate::present::ago(&c.updated_at, now).as_str() {
        "" => String::new(),
        "now" => "just now".to_owned(),
        a => format!("{a} ago"),
    };
    let meta = c
        .running
        .iter()
        .flat_map(|p| [p.entrypoint.as_deref().map(runner), p.version.as_deref()])
        .flatten()
        .map(str::to_owned)
        .chain((!ago.is_empty()).then_some(ago))
        .collect::<Vec<_>>()
        .join(" · ");
    // `caffeinate` only keeps the Mac awake while Claude Code works: nothing of the person's.
    let stops = c.running.as_ref().and_then(|p| {
        let ended: Vec<&str> = p
            .children
            .iter()
            .filter(|x| x.name != "caffeinate")
            .map(|x| x.name.as_str())
            .collect();
        let mut names = ended.clone();
        names.dedup();
        match ended.len() {
            0 => None,
            1 => Some(format!("1 process ({}) stops on Take over", names.join(", "))),
            n => Some(format!("{n} processes ({}) stop on Take over", names.join(", "))),
        }
    });
    Item {
        claude_session: c.claude_session.clone(),
        title: c.title.clone(),
        meta,
        found: found(c),
        stops,
    }
}

/// The conversations the search and filter keep, by folder, folders in order of their newest conversation; and how
/// many of those cove holds already, which the sidebar lists instead.
fn groups(list: &[ClaudeCodeSession], query: &str, filter: &str, now: i64) -> (Vec<Group>, usize) {
    let query = query.trim().to_lowercase();
    let mut out: Vec<Group> = Vec::new();
    let mut in_cove = 0;
    for c in list {
        let keep = match filter {
            RUNNING => c.running.is_some(),
            STOPPED => c.running.is_none(),
            _ => true,
        } && (query.is_empty()
            || c.title.to_lowercase().contains(&query)
            || c.cwd.to_lowercase().contains(&query));
        if !keep {
            continue;
        }
        if c.in_cove.is_some() {
            in_cove += 1;
            continue;
        }
        let it = item(c, now);
        match out.iter_mut().find(|g| g.folder == c.cwd) {
            Some(g) => g.items.push(it),
            None => out.push(Group {
                folder: c.cwd.clone(),
                new_project: c.project.is_none(),
                missing: c.missing,
                items: vec![it],
            }),
        }
    }
    (out, in_cove)
}

fn take(app: &App, claude_session: &str, how: OpenHow) {
    let s = app.s;
    let Some(host) = s.cc_host.get_untracked() else {
        return;
    };
    gui::batch(|| {
        s.cc_opening.set(true);
        s.cc_error.set(None);
    });
    send(
        app,
        Cmd::OpenClaudeCode {
            host,
            claude_session: claude_session.to_owned(),
            how,
        },
    );
}

fn actions(app: &App, it: &Item) -> Element {
    let s = app.s;
    let act = |label: &'static str, variant: ButtonVariant, how: OpenHow| {
        let (a, id) = (app.clone(), it.claude_session.clone());
        button(variant, ButtonSize::Sm)
            .child(label)
            .disabled(move || s.cc_opening.get())
            .on_click(move |_| take(&a, &id, how))
    };
    use ButtonVariant::{Default, Destructive, Outline};
    match it.found {
        Found::Idle | Found::Waiting => row(6.0)
            .child(act("Take over", Default, OpenHow::TakeOver))
            .child(act("Fork", Outline, OpenHow::Fork))
            .into_element(),
        Found::Working => row(6.0)
            .child(act("Take over", Destructive, OpenHow::TakeOver))
            .child(act("Fork", Default, OpenHow::Fork))
            .into_element(),
        Found::NotRunning => row(6.0)
            .child(act("Resume", Default, OpenHow::Resume))
            .child(act("Fork", Outline, OpenHow::Fork))
            .into_element(),
    }
}

/// A conversation's row; `openable` is false when its folder is gone, and the row then offers nothing.
fn session_row(app: &App, it: &Item, openable: bool) -> Element {
    let t = theme();
    let (label, variant) = match it.found {
        Found::Idle => ("Idle", BadgeVariant::Secondary),
        Found::Waiting => ("Waiting", BadgeVariant::Secondary),
        Found::Working => ("Working", BadgeVariant::Default),
        Found::NotRunning => ("Not running", BadgeVariant::Outline),
    };
    let mut info = column(2.0)
        .min_width(0.0)
        .flex_grow(1.0)
        .flex_shrink(1.0)
        .child(
            text(it.title.clone())
                .text_size(13.0)
                .font_weight(500)
                .truncate(true)
                .min_width(0.0),
        )
        .child(
            text(it.meta.clone())
                .text_size(12.0)
                .text_color(t.muted_foreground),
        );
    if let Some(stops) = &it.stops {
        info = info.child(
            row(6.0)
                .min_width(0.0)
                .child(icon(Icon::TriangleAlert).size(12.0).text_color(t.destructive))
                .child(
                    text(stops.clone())
                        .text_size(12.0)
                        .text_color(t.destructive)
                        .truncate(true)
                        .min_width(0.0),
                ),
        );
    }
    row(12.0)
        .min_width(0.0)
        .padding_x(12.0)
        .padding_y(10.0)
        .border_top(1.0)
        .border_color(t.border)
        .child(info)
        .child(div().flex_shrink(0.0).child(badge(variant).child(label)))
        .child(div().flex_shrink(0.0).child(if openable {
            actions(app, it)
        } else {
            Element::Empty
        }))
        .into_element()
}

fn group(app: &App, g: &Group) -> Element {
    let t = theme();
    let mut header = row(8.0)
        .min_width(0.0)
        .padding_x(12.0)
        .padding_y(8.0)
        .background(t.muted.opacity(0.35))
        .child(icon(Icon::Folder).size(14.0).text_color(t.muted_foreground))
        .child(
            text(g.folder.clone())
                .font_family(gui::FontFamily::GEIST_MONO)
                .text_size(12.0)
                .font_weight(600)
                .truncate(true)
                .min_width(0.0),
        );
    if g.missing {
        header = header.child(
            div()
                .flex_shrink(0.0)
                .child(badge(BadgeVariant::Destructive).child("folder missing")),
        );
    } else if g.new_project {
        header = header.child(
            div()
                .flex_shrink(0.0)
                .child(badge(BadgeVariant::Outline).child("new project")),
        );
    }
    let mut out = column(0.0)
        .min_width(0.0)
        .radius(8.0)
        .border(1.0)
        .border_color(t.border)
        .overflow_x(Overflow::Hidden)
        .child(header);
    for it in &g.items {
        out = out.child(session_row(app, it, !g.missing));
    }
    out.into_element()
}

/// A muted line in place of the list.
fn note(message: String) -> Element {
    row(0.0)
        .padding(12.0)
        .child(
            text(message)
                .text_size(13.0)
                .text_color(theme().muted_foreground),
        )
        .into_element()
}

/// The list as it stands: asked, failed, or the conversations the search and filter keep.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Shown {
    Asking,
    Failed(String),
    /// The groups, and how many conversations cove holds already.
    Groups(Vec<Group>, usize),
}

fn list(app: App) -> Element {
    let s = app.s;
    dynamic_view(
        move || {
            s.cc_list.with(|l| match l {
                None => Shown::Asking,
                Some(Err(e)) => Shown::Failed(e.clone()),
                Some(Ok((sessions, _))) => {
                    let (gs, in_cove) = groups(
                    sessions,
                    &s.cc_query.get(),
                    s.cc_filter.get().as_deref().unwrap_or(ALL),
                    s.now.get(),
                    );
                    Shown::Groups(gs, in_cove)
                }
            })
        },
        move |shown| match shown {
            Shown::Asking => note("Reading the Claude Code sessions…".to_owned()),
            Shown::Failed(e) => note(e.clone()),
            Shown::Groups(gs, in_cove) => {
                let mut out = column(12.0).min_width(0.0).padding_right(8.0);
                if gs.is_empty() {
                    out = out.child(note("No Claude Code session matches.".to_owned()));
                }
                for g in gs {
                    out = out.child(group(&app, g));
                }
                match in_cove {
                    0 => {}
                    1 => out = out.child(note("1 conversation already open in cove is not listed.".to_owned())),
                    n => out = out.child(note(format!("{n} conversations already open in cove are not listed."))),
                }
                out.into_element()
            }
        },
    )
    .into_element()
}

/// The dialog, for the host `open` gave it.
pub(crate) fn view(app: App) -> Element {
    let s = app.s;
    dialog(
        text_bound(move || {
            format!(
                "Open from Claude Code on {}",
                crate::app::host_label(s, &s.cc_host.get().unwrap_or_default())
            )
        }),
        |p| {
            p.named("open-from-claude-code-dialog")
                .max_width(860.0)
                .width(pct(100.0))
                .description(text_bound(move || match s.cc_list.get() {
                    Some(Ok((shown, total))) if (shown.len() as u64) < u64::from(total) => format!(
                        "The {} newest of the host's {total} Claude Code conversations.",
                        shown.len()
                    ),
                    _ => "Claude Code conversations on the host, newest first.".to_owned(),
                }))
                .child(
                    row(8.0)
                        .min_width(0.0)
                        .child(
                            div().flex_grow(1.0).flex_shrink(1.0).min_width(0.0).child(
                                input()
                                    .model(s.cc_query)
                                    .placeholder("Search title or folder"),
                            ),
                        )
                        .child(
                            toggle_group()
                                .model(s.cc_filter)
                                .variant(ToggleVariant::Outline)
                                .size(ToggleSize::Sm)
                                .spacing(0.0)
                                .child(toggle_group_item(ALL).child("All"))
                                .child(toggle_group_item(RUNNING).child("Running"))
                                .child(toggle_group_item(STOPPED).child("Not running")),
                        ),
                )
                .child(
                    div()
                        .min_width(0.0)
                        .child(scroll_area().height(440.0).child(list(app.clone()))),
                )
                .child(show(
                    move || s.cc_error.get().is_some(),
                    move || {
                        row(6.0)
                            .child(
                                icon(Icon::CircleAlert)
                                    .size(14.0)
                                    .text_color(theme().destructive),
                            )
                            .child(
                                text_bound(move || s.cc_error.get().unwrap_or_default())
                                    .text_size(13.0)
                                    .text_color(theme().destructive),
                            )
                    },
                ))
                .child(
                    text("Take over ends the process in its terminal and continues the conversation here. Fork leaves it running and starts a copy here.")
                        .text_size(12.0)
                        .text_color(theme().muted_foreground),
                )
        },
    )
    .open(s.cc_open)
    .into_element()
}
