//! The dialogs: New project (with its Finder-style folder picker) and the Delete project confirmation.
use std::cell::Cell;

use gui::component::{dynamic_view, each, show};
use gui::prelude::*;
use gui::{
    Element, FocusHandle, Icon, Key, KeyEvent, NamedKey, ScrollHandle, div, icon, text, text_bound,
};
use shadcn::{ButtonSize, ButtonVariant, alert_dialog, button, dialog, input, theme};

use crate::app::{App, Listing, State, column, mono, row, send};
use crate::net::Cmd;
use crate::present;
use cove_proto::{Request, SessionStatus};

/// The height of a folder row in a column and the gap and padding around rows, fixed so a column can scroll
/// its selected row into view.
const ROW: f32 = 28.0;
const ROW_GAP: f32 = 1.0;
const COLUMN_PADDING: f32 = 6.0;
/// The width of one column.
const COLUMN: f32 = 200.0;
/// The home sub-folders the sidebar lists under Favorites when the host has them.
const FAVORITES: [(&str, Icon); 3] = [
    ("Desktop", Icon::Frame),
    ("Documents", Icon::FileText),
    ("Downloads", Icon::Download),
];

/// Makes a project on the dialog's host: a folder picked or typed (created when missing) and a name.
pub(crate) fn new_project(app: App) -> Element {
    let s = app.s;
    let (typed, picker, create) = (app.clone(), app.clone(), app.clone());
    dialog(
        text_bound(move || {
            format!(
                "New project on {}",
                crate::app::host_label(s, &s.form_host.get().unwrap_or_default())
            )
        }),
        |p| {
            p.named("new-project-dialog")
                .max_width(880.0)
                .width(pct(100.0))
                .description(
                    "A project is a folder on the host; its sessions run Claude Code there.",
                )
                .child(
                    column(6.0)
                        .min_width(0.0)
                        .child(text("Folder").text_size(13.0).font_weight(500))
                        .child(
                            input()
                                .model(s.pf_path)
                                .placeholder("/absolute/path/on/the/host")
                                .on_change(move |v: String| fetch(&typed, &v)),
                        ),
                )
                .child(folder_picker(picker))
                .child(
                    column(6.0)
                        .child(text("Name").text_size(13.0).font_weight(500))
                        .child(input().model(s.pf_name).placeholder(move || {
                            let folder =
                                present::folder_name(present::clean_path(&s.pf_path.get()));
                            if folder.is_empty() {
                                "Named after the folder".to_owned()
                            } else {
                                folder
                            }
                        })),
                )
                .child(show(
                    move || s.pf_error.get().is_some(),
                    move || {
                        row(6.0)
                            .child(
                                icon(Icon::CircleAlert)
                                    .size(14.0)
                                    .text_color(theme().destructive),
                            )
                            .child(
                                text_bound(move || s.pf_error.get().unwrap_or_default())
                                    .text_size(13.0)
                                    .text_color(theme().destructive),
                            )
                    },
                ))
                .footer(|f| {
                    f.close(button(ButtonVariant::Outline, ButtonSize::Sm).child("Cancel"))
                        .child(
                            button(ButtonVariant::Default, ButtonSize::Sm)
                                .child("Create project")
                                .disabled(move || s.pf_path.get().trim().is_empty())
                                .on_click(move |_| {
                                    let Some(host) = s.form_host.get_untracked() else {
                                        return;
                                    };
                                    s.pf_error.set(None);
                                    let path = s.pf_path.get_untracked().trim().to_owned();
                                    let name = s.pf_name.get_untracked().trim().to_owned();
                                    let name = if name.is_empty() {
                                        present::folder_name(&path)
                                    } else {
                                        name
                                    };
                                    send(
                                        &create,
                                        Cmd::CreateProject {
                                            host,
                                            name,
                                            path,
                                            create_dir: true,
                                        },
                                    );
                                }),
                        )
                })
        },
    )
    .open(s.pf_open)
    .into_element()
}

/// Asks the host for the home folder and the recent folders again, after that failed.
fn retry_home(app: &App) {
    if let Some(host) = app.s.form_host.get_untracked() {
        app.s.pf_home.set(None);
        send(app, Cmd::ListFolders { host, path: None });
    }
}

/// Asks the host for each folder the columns show for `selected` that is not listed yet.
fn fetch(app: &App, selected: &str) {
    let s = app.s;
    let Some(host) = s.form_host.get_untracked() else {
        return;
    };
    let root = s.pf_root.get_untracked();
    if root.is_empty() {
        return;
    }
    let missing: Vec<String> = s.pf_listings.with_untracked(|m| {
        present::column_paths(&root, selected)
            .into_iter()
            .filter(|p| !m.contains_key(p))
            .collect()
    });
    if missing.is_empty() {
        return;
    }
    s.pf_listings.update(|m| {
        for p in &missing {
            m.insert(p.clone(), Listing::Loading);
        }
    });
    for path in missing {
        send(
            app,
            Cmd::ListFolders {
                host: host.clone(),
                path: Some(path),
            },
        );
    }
}

/// Picks `path`: the Folder field shows it (an empty Name follows it) and the columns open down to it.
fn pick(app: &App, path: &str) {
    app.s.pf_path.set(path.to_owned());
    fetch(app, path);
}

/// Opens `path` from the sidebar: the columns start at `root`.
fn open_place(app: &App, root: &str, path: &str) {
    app.s.pf_root.set(root.to_owned());
    pick(app, path);
}

/// Moves the picked folder by an arrow key, as Finder's columns do; other keys go on.
fn arrow(app: &App, e: &KeyEvent) -> bool {
    let s = app.s;
    let step = match e.key {
        Key::Named(NamedKey::ArrowUp) => present::Step::Up,
        Key::Named(NamedKey::ArrowDown) => present::Step::Down,
        Key::Named(NamedKey::ArrowLeft) => present::Step::Left,
        Key::Named(NamedKey::ArrowRight) => present::Step::Right,
        _ => return false,
    };
    let chain = present::column_paths(&s.pf_root.get_untracked(), &s.pf_path.get_untracked());
    let to = s.pf_listings.with_untracked(|m| {
        let listed = |p: &str| match m.get(p) {
            Some(Listing::Ready(folders)) => Some(folders.as_slice()),
            _ => None,
        };
        present::step(&chain, listed, step)
    });
    if let Some(to) = to {
        pick(app, &to);
    }
    true
}

/// The host's folders as Finder shows them: places on the left, a column per folder down to the one picked,
/// and its path below. A click in it gives it the keyboard, for the arrow keys.
fn folder_picker(app: App) -> Element {
    let s: State = app.s;
    let t = theme();
    let focus = FocusHandle::new();
    let frame = column(0.0)
        .min_width(0.0)
        .radius(8.0)
        .border(1.0)
        .border_color(t.border)
        .overflow_x(Overflow::Hidden);
    let body = dynamic_view(
        move || s.pf_home.get(),
        move |home: &Option<Result<String, String>>| {
            let t = theme();
            let center = |e: Element| {
                column(8.0)
                    .height(380.0)
                    .justify_content(Justify::Center)
                    .align_items(Align::Center)
                    .child(e)
            };
            match home {
                None => center(
                    text("Loading folders…")
                        .text_size(13.0)
                        .text_color(t.muted_foreground)
                        .into_element(),
                )
                .into_element(),
                Some(Err(e)) => {
                    let a = app.clone();
                    center(
                        text(e.clone())
                            .text_size(13.0)
                            .text_color(t.destructive)
                            .into_element(),
                    )
                    .child(
                        button(ButtonVariant::Outline, ButtonSize::Xs)
                            .child("Try again")
                            .on_click(move |_| retry_home(&a)),
                    )
                    .into_element()
                }
                Some(Ok(home)) => column(0.0)
                    .min_width(0.0)
                    .child({
                        let keys = app.clone();
                        row(0.0)
                            .align_items(Align::Stretch)
                            .height(380.0)
                            .track_focus(focus)
                            .tab_stop(false)
                            .on_key_down(move |e: &KeyEvent| arrow(&keys, e))
                            .child(sidebar(app.clone(), home.clone()))
                            .child(columns(app.clone()))
                    })
                    .child(path_bar(app.clone()))
                    .into_element(),
            }
        },
    );
    frame.child(body).into_element()
}

/// One sidebar place: picks on click, highlighted while `current`.
fn place(glyph: Icon, label: String, current: bool, on_click: impl Fn() + 'static) -> Element {
    let t = theme();
    row(8.0)
        .min_width(0.0)
        .padding_x(8.0)
        .padding_y(5.0)
        .radius(6.0)
        .cursor(Cursor::Pointer)
        .when(current, |r| r.background(t.accent))
        .on_click(move |_| on_click())
        .child(icon(glyph).size(14.0).text_color(if current {
            t.foreground
        } else {
            t.muted_foreground
        }))
        .child(text(label).text_size(13.0).truncate(true).min_width(0.0))
        .into_element()
}

/// A sidebar heading.
fn section(label: &str) -> Element {
    text(label.to_owned())
        .text_size(11.0)
        .font_weight(600)
        .text_color(theme().muted_foreground)
        .padding_x(8.0)
        .padding_top(10.0)
        .padding_bottom(2.0)
        .into_element()
}

/// The places: the host's recent folders, its home and the usual folders in it, and its root.
fn sidebar(app: App, home: String) -> Element {
    let s = app.s;
    let t = theme();
    let places = dynamic_view(
        move || {
            let favorites: Vec<String> = s.pf_listings.with(|m| match m.get(&home) {
                Some(Listing::Ready(folders)) => FAVORITES
                    .iter()
                    .filter(|(n, _)| folders.iter().any(|f| f == n))
                    .map(|(n, _)| (*n).to_owned())
                    .collect(),
                _ => Vec::new(),
            });
            let picked = present::clean_path(&s.pf_path.get()).to_owned();
            (
                home.clone(),
                s.pf_recent.get(),
                favorites,
                s.pf_root.get(),
                picked,
                s.form_host.get().unwrap_or_default(),
            )
        },
        move |(home, recent, favorites, root, picked, host): &(
            String,
            Vec<String>,
            Vec<String>,
            String,
            String,
            String,
        )| {
            let mut c = column(0.0).min_width(0.0);
            if !recent.is_empty() {
                c = c.child(section("Recent"));
                for r in recent.iter().take(5) {
                    let (a, r2, home) = (app.clone(), r.clone(), home.clone());
                    c = c.child(place(
                        Icon::Clock,
                        present::folder_name(r),
                        picked == r,
                        move || {
                            open_place(
                                &a,
                                if present::within(&r2, &home) {
                                    &home
                                } else {
                                    "/"
                                },
                                &r2,
                            );
                        },
                    ));
                }
            }
            c = c.child(section("Favorites"));
            let a = app.clone();
            let h = home.clone();
            c = c.child(place(
                Icon::House,
                present::folder_name(home),
                root == home,
                move || open_place(&a, &h, &h),
            ));
            for (name, glyph) in FAVORITES
                .iter()
                .filter(|(n, _)| favorites.iter().any(|f| f == n))
            {
                let path = present::child_path(home, name);
                let a = app.clone();
                let p = path.clone();
                c = c.child(place(
                    *glyph,
                    (*name).to_owned(),
                    *root == path,
                    move || open_place(&a, &p, &p),
                ));
            }
            let a = app.clone();
            c.child(section("Locations"))
                .child(place(
                    Icon::Slash,
                    crate::app::host_label(s, host),
                    root == "/",
                    move || open_place(&a, "/", "/"),
                ))
                .into_element()
        },
    );
    div()
        .width(180.0)
        .flex_shrink(0.0)
        .padding(6.0)
        .border_right(1.0)
        .border_color(t.border)
        .background(t.muted.opacity(0.35))
        .overflow_y(Overflow::Scroll)
        .child(places)
        .into_element()
}

/// The columns, one per folder from the root down to the folder picked; the newest is scrolled into view.
fn columns(app: App) -> Element {
    let s = app.s;
    let scroll = ScrollHandle::new();
    gui::watch(
        move || scroll.layout().map_or(0.0, |l| l.max.0),
        move |width, previous| {
            if *width > *previous + 0.5 {
                scroll.scroll_to((*width, 0.0));
            }
        },
    );
    let list = each(
        move || present::column_paths(&s.pf_root.get(), &s.pf_path.get()),
        |path: &String| path.clone(),
        move |r| folder_column(app.clone(), r.key()),
    );
    row(0.0)
        .align_items(Align::Stretch)
        .flex_grow(1.0)
        .min_width(0.0)
        .overflow_x(Overflow::Scroll)
        .track_scroll(&scroll)
        .child(list)
        .into_element()
}

/// The column listing `path`: its sub-folders, the one open in the next column highlighted (strongly when it
/// is the folder picked) and kept in view. A folder its parent does not have is one Create project makes.
fn folder_column(app: App, path: String) -> Element {
    let s = app.s;
    let t = theme();
    let scroll = ScrollHandle::new();
    let at = path.clone();
    let contents = gui::Computed::new(move || {
        let chain = present::column_paths(&s.pf_root.get(), &s.pf_path.get());
        let next = chain
            .iter()
            .position(|p| *p == at)
            .and_then(|i| chain.get(i + 1));
        let open = next.map(|p| present::folder_name(p));
        let picked = next.is_some() && next == chain.last();
        let parent = chain
            .iter()
            .position(|p| *p == at)
            .and_then(|i| i.checked_sub(1))
            .and_then(|i| chain.get(i));
        let missing = s.pf_listings.with(|m| match parent.and_then(|p| m.get(p)) {
            Some(Listing::Ready(siblings)) => !siblings.contains(&present::folder_name(&at)),
            _ => false,
        });
        (
            s.pf_listings
                .with(|m| m.get(&at).cloned())
                .unwrap_or(Listing::Loading),
            open,
            picked,
            missing,
        )
    });
    // Reveal a new selection once its row has been laid out. Manual scrolling
    // afterwards must not snap the reader back to the selected folder.
    let selected = gui::Computed::new(move || {
        contents.with(|(listing, open, _, missing)| match (listing, open) {
            (Listing::Ready(folders), Some(name)) if !missing => {
                folders.iter().position(|f| f == name)
            }
            _ => None,
        })
    });
    let shown = Cell::new(None);
    gui::Effect::new(move || {
        let Some(i) = selected.get() else {
            shown.set(None);
            return;
        };
        if shown.get() == Some(i) {
            return;
        }
        let Some(l) = scroll.layout() else { return };
        #[expect(
            clippy::cast_precision_loss,
            reason = "a row index is far below f32's exact range"
        )]
        let top = COLUMN_PADDING + i as f32 * (ROW + ROW_GAP);
        let (offset, height) = (l.offset.1, l.bounds.height);
        if top + ROW > l.max.1 + height + 0.5 {
            return;
        }
        shown.set(Some(i));
        if top < offset {
            scroll.scroll_to((0.0, top - COLUMN_PADDING));
        } else if top + ROW > offset + height {
            scroll.scroll_to((0.0, top + ROW + COLUMN_PADDING - height));
        }
    });
    let view = dynamic_view(
        move || contents.get(),
        move |(listing, open, picked, missing): &(Listing, Option<String>, bool, bool)| {
            let t = theme();
            let note = |label: String, color| {
                text(label)
                    .text_size(12.0)
                    .text_color(color)
                    .padding(8.0)
                    .into_element()
            };
            if *missing {
                return note(
                    "A new folder: Create project makes it.".to_owned(),
                    t.muted_foreground,
                );
            }
            let folders = match listing {
                Listing::Loading => return note("Loading…".to_owned(), t.muted_foreground),
                Listing::Failed(e) => return note(e.clone(), t.muted_foreground),
                Listing::Ready(folders) if folders.is_empty() => {
                    return note("No sub-folders".to_owned(), t.muted_foreground);
                }
                Listing::Ready(folders) => folders,
            };
            let mut list = column(ROW_GAP).padding(COLUMN_PADDING).min_width(0.0);
            for name in folders {
                let current = open.as_deref() == Some(name.as_str());
                let (bg, fg) = match (current, *picked) {
                    (true, true) => (Some(t.primary), t.primary_foreground),
                    (true, false) => (Some(t.accent), t.foreground),
                    _ => (None, t.foreground),
                };
                let glyph_color = if current { fg } else { t.muted_foreground };
                let (a, child) = (app.clone(), present::child_path(&path, name));
                list = list.child(
                    row(8.0)
                        .height(ROW)
                        .flex_shrink(0.0)
                        .padding_x(8.0)
                        .radius(6.0)
                        .cursor(Cursor::Pointer)
                        .when_some(bg, |r, b| r.background(b))
                        .on_click(move |_| pick(&a, &child))
                        .child(icon(Icon::Folder).size(14.0).text_color(glyph_color))
                        .child(
                            text(name.clone())
                                .text_size(13.0)
                                .text_color(fg)
                                .truncate(true)
                                .min_width(0.0)
                                .flex_grow(1.0),
                        )
                        .child(icon(Icon::ChevronRight).size(12.0).text_color(glyph_color)),
                );
            }
            list.into_element()
        },
    );
    div()
        .width(COLUMN)
        .flex_shrink(0.0)
        .border_right(1.0)
        .border_color(t.border)
        .overflow_y(Overflow::Scroll)
        .track_scroll(&scroll)
        .child(view)
        .into_element()
}

/// The folder picked as a path of crumbs; a crumb picks its folder.
fn path_bar(app: App) -> Element {
    let s = app.s;
    let crumbs = dynamic_view(
        move || {
            let picked = present::clean_path(&s.pf_path.get()).to_owned();
            if picked.starts_with('/') {
                picked
            } else {
                s.pf_root.get()
            }
        },
        move |path: &String| {
            let t = theme();
            let all = present::crumbs(path);
            let last = all.len().saturating_sub(1);
            let mut r = row(2.0).min_width(0.0).overflow_x(Overflow::Hidden);
            for (i, (label, at)) in all.into_iter().enumerate() {
                if i > 0 {
                    r = r.child(
                        icon(Icon::ChevronRight)
                            .size(12.0)
                            .text_color(t.muted_foreground),
                    );
                }
                let current = i == last;
                let a = app.clone();
                r = r.child(
                    div()
                        .padding_x(4.0)
                        .padding_y(2.0)
                        .radius(4.0)
                        .cursor(Cursor::Pointer)
                        .flex_shrink(0.0)
                        .on_click(move |_| pick(&a, &at))
                        .child(
                            mono(label)
                                .text_color(if current {
                                    t.foreground
                                } else {
                                    t.muted_foreground
                                })
                                .font_weight(if current { 600 } else { 400 }),
                        ),
                );
            }
            r.into_element()
        },
    );
    row(0.0)
        .padding_x(8.0)
        .padding_y(4.0)
        .border_top(1.0)
        .border_color(theme().border)
        .child(crumbs)
        .into_element()
}

/// Asks before restarting the host `restarting` names: every Claude process on it stops, and the sessions it
/// cuts off are told to continue once it is back.
pub(crate) fn restart_host(app: App) -> Element {
    let s = app.s;
    dynamic_view(move || s.restarting.get(), move |h: &Option<String>| {
        let Some(host) = h.clone() else { return div().into_element() };
        let a = app.clone();
        let busy = s.statuses.with(|m| {
            m.iter()
                .filter(|((h, _), st)| {
                    *h == host && matches!(st, SessionStatus::Running | SessionStatus::WaitingForUser)
                })
                .count()
        });
        let cut = match busy {
            0 => "No session is running on it now.".to_owned(),
            1 => "The running session keeps going. A host on Windows, or one older than this app, cuts it off and tells it to continue once it is back.".to_owned(),
            n => format!("The {n} running sessions keep going. A host on Windows, or one older than this app, cuts them off and tells each to continue once it is back."),
        };
        alert_dialog(format!("Restart {}?", crate::app::host_label(s, &host)), |p| {
            p.named("restart-host-dialog")
                .media(Icon::RotateCw)
                .description(format!(
                    "cove-host starts again, running the cove-host installed there now. {cut}"
                ))
                .footer(|f| {
                    f.cancel("Cancel").action("Restart host", move |()| {
                        crate::app::request(&a, host.clone(), Request::RestartHost { notify: None, fresh: false });
                    })
                })
        })
        .default_open(true)
        .on_open_change(move |open: bool| {
            if !open {
                s.restarting.set(None);
            }
        })
        .into_element()
    })
    .into_element()
}

/// Asks before deleting the project `deleting` names: its sessions and their history go with it.
pub(crate) fn delete_project(app: App) -> Element {
    let s = app.s;
    dynamic_view(move || s.deleting.get(), move |d: &Option<(String, cove_proto::ProjectId, String)>| {
        let Some((host, project, name)) = d.clone() else { return div().into_element() };
        let a = app.clone();
        let running: Vec<String> = s.hosts.with_untracked(|hs| {
            hs.iter()
                .filter(|h| h.name == host)
                .flat_map(|h| &h.projects)
                .filter(|p| p.project.id == project)
                .flat_map(|p| &p.terminals)
                .filter(|x| x.status == cove_proto::TerminalStatus::Running)
                .map(|x| x.title.clone())
                .collect()
        });
        let closing = match running.len() {
            0 => String::new(),
            1 => format!(" Its running terminal ({}) is closed.", running.join(", ")),
            n => format!(" Its {n} running terminals ({}) are closed.", running.join(", ")),
        };
        let target = (host.clone(), project);
        alert_dialog(format!("Delete {name}?"), |p| {
            p.named("delete-project-dialog")
                .media(Icon::Trash2)
                .description(format!(
                    "Its sessions and their history on {} are deleted too.{closing} The folder and its files stay. This cannot be undone.",
                    crate::app::host_label(s, &host)
                ))
                .footer(|f| {
                    f.cancel("Cancel").action("Delete project", move |()| {
                        let (host, project) = target.clone();
                        send(&a, Cmd::DeleteProject { host, project });
                    })
                })
        })
        .default_open(true)
        .on_open_change(move |open: bool| {
            if !open {
                s.deleting.set(None);
            }
        })
        .into_element()
    })
    .into_element()
}
