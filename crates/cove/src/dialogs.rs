//! The dialogs: New project (with its folder picker) and the Delete project confirmation.
use gui::component::{dynamic_view, show};
use gui::prelude::*;
use gui::{Element, Icon, div, icon, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, alert_dialog, button, checkbox, dialog, input, theme};

use crate::app::{App, State, column, mono, row, send};
use crate::net::{Cmd, Folders};
use crate::present;

/// Makes a project on the dialog's host: a folder picked or typed, a name, and whether to create the folder.
pub(crate) fn new_project(app: App) -> Element {
    let s = app.s;
    let (picker, create) = (app.clone(), app.clone());
    dialog(
        text_bound(move || {
            format!(
                "New project on {}",
                present::host_label(&s.form_host.get().unwrap_or_default())
            )
        }),
        |p| {
            p.named("new-project-dialog")
                .max_width(560.0)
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
                                .placeholder("/absolute/path/on/the/host"),
                        )
                        .child(folder_picker(picker)),
                )
                .child(
                    column(6.0)
                        .child(text("Name").text_size(13.0).font_weight(500))
                        .child(
                            input()
                                .model(s.pf_name)
                                .placeholder("Named after the folder"),
                        ),
                )
                .child(
                    row(8.0)
                        .child(checkbox().model(s.pf_create))
                        .child(text("Create the folder if it is missing").text_size(13.0)),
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
                                            create_dir: s.pf_create.get_untracked(),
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

/// Lists `path` of the dialog's host in the picker (its home and the recent folders for `None`).
fn browse(app: &App, path: Option<String>) {
    if let Some(host) = app.s.form_host.get_untracked() {
        send(app, Cmd::ListFolders { host, path });
    }
}

/// Picks `path`: the Folder field shows it, the Name follows it unless the user named the project, and the
/// picker lists it.
fn pick(app: &App, path: &str) {
    let s = app.s;
    gui::batch(|| {
        let name = s.pf_name.get_untracked();
        let old = s.pf_path.get_untracked();
        if name.trim().is_empty() || name == present::folder_name(&old) {
            s.pf_name.set(present::folder_name(path));
        }
        s.pf_path.set(path.to_owned());
    });
    browse(app, Some(path.to_owned()));
}

/// The host's folders: recent ones, then the folder listed, its path as crumbs and its sub-folders.
fn folder_picker(app: App) -> Element {
    let s: State = app.s;
    dynamic_view(
        move || s.pf_browse.get(),
        move |listing: &Option<Result<Folders, String>>| {
            let t = theme();
            let frame = column(8.0)
                .min_width(0.0)
                .padding(10.0)
                .radius(8.0)
                .border(1.0)
                .border_color(t.border)
                .background(t.muted.opacity(0.35));
            let f = match listing {
                None => {
                    return frame
                        .child(
                            text("Loading folders…")
                                .text_size(13.0)
                                .text_color(t.muted_foreground),
                        )
                        .into_element();
                }
                Some(Err(e)) => {
                    let home = app.clone();
                    return frame
                        .child(text(e.clone()).text_size(13.0).text_color(t.destructive))
                        .child(
                            row(0.0).child(
                                button(ButtonVariant::Outline, ButtonSize::Xs)
                                    .child("Home folder")
                                    .on_click(move |_| browse(&home, None)),
                            ),
                        )
                        .into_element();
                }
                Some(Ok(f)) => f,
            };
            let folder_row =
                |label: String, path: String, detail: Option<String>, glyph: Icon, a: App| {
                    row(8.0)
                        .min_width(0.0)
                        .padding_x(8.0)
                        .padding_y(5.0)
                        .radius(6.0)
                        .cursor(Cursor::Pointer)
                        .on_click(move |_| pick(&a, &path))
                        .child(icon(glyph).size(14.0).text_color(theme().muted_foreground))
                        .child(
                            text(label)
                                .text_size(13.0)
                                .truncate(true)
                                .flex_shrink(0.0)
                                .max_width(pct(60.0)),
                        )
                        .when_some(detail, |r, d| {
                            r.child(
                                text(d)
                                    .text_size(12.0)
                                    .text_color(theme().muted_foreground)
                                    .truncate(true)
                                    .min_width(0.0)
                                    .flex_shrink(1.0),
                            )
                        })
                };
            let mut c = frame;
            if !f.recent.is_empty() {
                c = c.child(
                    text("Recent")
                        .text_size(11.0)
                        .font_weight(600)
                        .text_color(t.muted_foreground),
                );
                let mut recent = column(0.0).min_width(0.0);
                for r in f.recent.iter().take(5) {
                    recent = recent.child(folder_row(
                        present::folder_name(r),
                        r.clone(),
                        Some(r.clone()),
                        Icon::Clock,
                        app.clone(),
                    ));
                }
                c = c
                    .child(recent)
                    .child(div().height(1.0).background(t.border));
            }
            let up = app.clone();
            let parent = f.parent.clone();
            let mut crumbs = row(2.0).flex_wrap(true).flex_grow(1.0).min_width(0.0);
            let all = present::crumbs(&f.path);
            let last = all.len().saturating_sub(1);
            for (i, (label, path)) in all.into_iter().enumerate() {
                let a = app.clone();
                if i > 1 {
                    crumbs = crumbs.child(text("/").text_size(12.0).text_color(t.muted_foreground));
                }
                let current = i == last;
                crumbs = crumbs.child(
                    div()
                        .padding_x(4.0)
                        .padding_y(2.0)
                        .radius(4.0)
                        .cursor(Cursor::Pointer)
                        .on_click(move |_| pick(&a, &path))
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
            c = c.child(
                row(6.0)
                    .child(
                        button(ButtonVariant::Ghost, ButtonSize::IconXs)
                            .child(icon(Icon::ArrowUp).size(14.0))
                            .disabled(parent.is_none())
                            .on_click(move |_| {
                                if let Some(p) = parent.clone() {
                                    pick(&up, &p);
                                }
                            }),
                    )
                    .child(crumbs),
            );
            let mut list = column(0.0).min_width(0.0);
            if f.folders.is_empty() {
                list = list.child(
                    text("No sub-folders")
                        .text_size(13.0)
                        .text_color(t.muted_foreground)
                        .padding_x(8.0)
                        .padding_y(4.0),
                );
            }
            for name in &f.folders {
                list = list.child(folder_row(
                    name.clone(),
                    present::child_path(&f.path, name),
                    None,
                    Icon::Folder,
                    app.clone(),
                ));
            }
            c.child(
                div()
                    .max_height(180.0)
                    .overflow_y(Overflow::Scroll)
                    .child(list),
            )
            .into_element()
        },
    )
    .into_element()
}

/// Asks before deleting the project `deleting` names: its sessions and their history go with it.
pub(crate) fn delete_project(app: App) -> Element {
    let s = app.s;
    dynamic_view(move || s.deleting.get(), move |d: &Option<(String, cove_proto::ProjectId, String)>| {
        let Some((host, project, name)) = d.clone() else { return div().into_element() };
        let a = app.clone();
        let target = (host.clone(), project);
        alert_dialog(format!("Delete {name}?"), |p| {
            p.named("delete-project-dialog")
                .media(Icon::Trash2)
                .description(format!(
                    "Its sessions and their history on {} are deleted too. The folder and its files stay. This cannot be undone.",
                    present::host_label(&host)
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
