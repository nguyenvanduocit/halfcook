//! The composer's model and effort pickers. The models are the ones the pane's host offers (what its Claude Code
//! lists, what its settings.json names, the ids saved on it); "Custom…" takes any id, once or saved on the host.
//! The effort picker offers the levels the picked model takes.
use cove_proto::{Effort, ModelInfo, ModelSource};
use gui::component::{dynamic_view, each, show};
use gui::prelude::*;
use gui::{Computed, Element, Icon, Signal, icon, text, text_bound};
use shadcn::{
    ButtonSize, ButtonVariant, SelectSize, button, dialog, input, select, theme, tooltip,
};

use crate::app::{App, Pane, State, column, open_info, row, send, set_open_effort, set_open_model};
use crate::net::Cmd;
use crate::present;

/// The picker item that opens the custom model dialog; never a model id.
const CUSTOM: &str = "\u{0}custom";

const ALL_EFFORTS: [Effort; 5] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::Xhigh,
    Effort::Max,
];

/// The model and effort pickers for `pane`'s session, and the custom model dialog they open. While `compact`,
/// the pickers show only their glyphs.
pub(crate) fn model_settings(app: App, pane: Pane, compact: Computed<bool>) -> Element {
    let st = app.s;
    let custom_open = Signal::new(false);
    let (pick_app, effort_app, dialog_app) = (app.clone(), app.clone(), app);
    let current = move || current_model(st, pane);
    // Wraps with the composer's toolbar: in a narrow pane the effort picker goes under the model picker.
    row(0.0)
        .flex_wrap(true)
        .min_width(0.0)
        .child(dynamic_view(
            move || model_groups(&offered(st, pane), &current()),
            move |groups: &Vec<Group>| {
                let a = pick_app.clone();
                quiet_select(
                    Icon::Sparkles,
                    "Model",
                    groups.clone(),
                    true,
                    compact,
                    current,
                    move |v| {
                        if v == CUSTOM {
                            custom_open.set(true);
                        } else {
                            set_open_model(&a, pane, present::model_of(v));
                        }
                    },
                )
            },
        ))
        .child(dynamic_view(
            move || efforts_of(&offered(st, pane), &current()),
            move |efforts: &Vec<Effort>| {
                if efforts.is_empty() {
                    return Element::Empty;
                }
                let items = present::EFFORTS
                    .iter()
                    .filter(|(e, _, _)| e.is_none_or(|e| efforts.contains(&e)))
                    .map(|(_, v, label)| ((*v).to_owned(), (*label).to_owned()))
                    .collect();
                let a = effort_app.clone();
                quiet_select(
                    Icon::Brain,
                    "Effort",
                    vec![(None, items)],
                    false,
                    compact,
                    move || {
                        present::effort_value(open_info(st, pane).and_then(|x| x.effort)).to_owned()
                    },
                    move |v| {
                        if let Some(effort) = present::effort_of(v) {
                            set_open_effort(&a, pane, effort);
                        }
                    },
                )
            },
        ))
        .child(custom_model_dialog(dialog_app, pane, custom_open))
        .into_element()
}

/// The models `pane`'s host offers; Claude's aliases while the host has not said, or cannot.
fn offered(st: State, pane: Pane) -> Vec<ModelInfo> {
    host_models(st, pane).unwrap_or_else(|| {
        present::MODELS
            .iter()
            .map(|(id, label)| ModelInfo {
                id: (*id).to_owned(),
                label: (*label).to_owned(),
                efforts: ALL_EFFORTS.to_vec(),
                source: ModelSource::Claude,
                default: false,
                older: false,
            })
            .collect()
    })
}

/// The picker value of `pane`'s session's model: its id, or for Claude's default the model the host marks as it.
fn current_model(st: State, pane: Pane) -> String {
    match open_info(st, pane).and_then(|x| x.model) {
        Some(model) => model,
        None => offered(st, pane)
            .into_iter()
            .find(|m| m.default)
            .map_or_else(|| present::model_value(None), |m| m.id),
    }
}

/// What `pane`'s host said it offers; `None` until it says, or from a host older than model lists.
fn host_models(st: State, pane: Pane) -> Option<Vec<ModelInfo>> {
    let host = pane.open.with(|o| o.as_ref().map(|(h, _)| h.clone()))?;
    st.hosts.with(|hs| {
        hs.iter()
            .find(|h| h.name == host)
            .and_then(|h| h.models.as_ref().map(|m| m.models.clone()))
    })
}

/// The efforts model `current` takes; every level for an id the host does not describe.
fn efforts_of(models: &[ModelInfo], current: &str) -> Vec<Effort> {
    models
        .iter()
        .find(|m| m.id == current)
        .map_or_else(|| ALL_EFFORTS.to_vec(), |m| m.efforts.clone())
}

/// A select's items (value, label) under an optional heading.
pub(crate) type Group = (Option<&'static str>, Vec<(String, String)>);

/// The picker's groups: Claude's current models with the settings and saved ids (and the session's own id when
/// the host does not list it), then the earlier versions.
fn model_groups(models: &[ModelInfo], current: &str) -> Vec<Group> {
    let item = |m: &ModelInfo| (m.id.clone(), m.label.clone());
    let mut main: Vec<(String, String)> = models.iter().filter(|m| !m.older).map(item).collect();
    if !models.iter().any(|m| m.id == current) {
        main.push((current.to_owned(), current.to_owned()));
    }
    vec![
        (Some("Claude"), main),
        (
            Some("Older"),
            models.iter().filter(|m| m.older).map(item).collect(),
        ),
    ]
}

/// A quiet select in the composer's toolbar: `glyph`, then the chosen item's label. While `compact`, only the
/// glyph shows and the label moves into a tooltip. Empty groups are left out; `custom` adds "Custom…" under a
/// separator, picked as [`CUSTOM`].
pub(crate) fn quiet_select(
    glyph: Icon,
    placeholder: &'static str,
    groups: Vec<Group>,
    custom: bool,
    compact: Computed<bool>,
    value: impl Fn() -> String + Clone + 'static,
    on_change: impl Fn(&str) + 'static,
) -> Element {
    let label = {
        let (groups, value) = (groups.clone(), value.clone());
        move || {
            let v = value();
            groups
                .iter()
                .flat_map(|(_, items)| items)
                .find(|(item, _)| *item == v)
                .map_or(v.clone(), |(_, label)| label.clone())
        }
    };
    let picker = select(
        gui::Bind::value(move || Some(value())).on_change(move |v: Option<String>| {
            if let Some(v) = v {
                on_change(&v);
            }
        }),
        move |cx| {
            let groups = groups.clone();
            let s = cx.primitive();
            vec![
                cx.display(icon(glyph).size(14.0)),
                cx.display(show(
                    move || !compact.get(),
                    move || {
                        text_bound(move || s.shown().unwrap_or_else(|| placeholder.to_owned()))
                            .truncate(true)
                            .nowrap(true)
                            .min_width(0.0)
                    },
                )),
                cx.content(move |c| {
                    let mut parts = Vec::new();
                    for (heading, items) in groups.iter().filter(|(_, items)| !items.is_empty()) {
                        match heading {
                            Some(heading) => parts.push(c.group(*heading, |g, slots| {
                                for (v, label) in items {
                                    slots.push(g.item(v.clone(), label.clone()).finish());
                                }
                            })),
                            None => parts.extend(
                                items
                                    .iter()
                                    .map(|(v, label)| c.item(v.clone(), label.clone()).finish()),
                            ),
                        }
                    }
                    if custom {
                        parts.push(c.separator());
                        parts.push(c.item(CUSTOM, "Custom…").finish());
                    }
                    parts
                })
                .min_width(200.0)
                .finish(),
            ]
        },
    )
    .size(SelectSize::Sm)
    .border(0.0)
    .background(None::<gui::Color>)
    .text_size(13.0)
    .font_weight(500)
    .text_color(theme().muted_foreground);
    tooltip(gui::div().child(picker), text_bound(label))
        .enabled_when(move || compact.get())
        .into_element()
}

/// Takes a model id for `pane`'s session: used once, or saved on its host first. Lists the host's saved ids,
/// each removable. A host older than model lists cannot save.
fn custom_model_dialog(app: App, pane: Pane, open: Signal<bool>) -> Element {
    let st = app.s;
    let typed = Signal::new(String::new());
    let saves = move || host_models(st, pane).is_some();
    let saved = move || {
        host_models(st, pane)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.source == ModelSource::Saved)
            .map(|m| m.id)
            .collect::<Vec<_>>()
    };
    let (once_app, save_app, remove_app) = (app.clone(), app.clone(), app);
    let host = move || {
        pane.open
            .with_untracked(|o| o.as_ref().map(|(h, _)| h.clone()))
    };
    dialog("Custom model", move |p| {
        let (once_app, save_app, remove_app) =
            (once_app.clone(), save_app.clone(), remove_app.clone());
        p.named("custom-model-dialog")
            .max_width(460.0)
            .width(pct(100.0))
            .child(input().model(typed).placeholder("Model id"))
            .child(show(
                move || !saved().is_empty(),
                move || {
                    let remove_app = remove_app.clone();
                    column(2.0).child(each(
                        saved,
                        |id: &String| id.clone(),
                        move |r| {
                            let remove_app = remove_app.clone();
                            let id = r.item_untracked();
                            row(6.0)
                                .child(
                                    text(id.clone())
                                        .text_size(13.0)
                                        .flex_grow(1.0)
                                        .min_width(0.0)
                                        .truncate(true),
                                )
                                .child(
                                    button(ButtonVariant::Ghost, ButtonSize::IconXs)
                                        .aria_label(format!("Remove {id}"))
                                        .child(icon(Icon::X).size(14.0))
                                        .on_click(move |_| {
                                            let Some(host) = host() else { return };
                                            let ids =
                                                saved().into_iter().filter(|x| *x != id).collect();
                                            send(&remove_app, Cmd::SaveModels { host, ids });
                                        }),
                                )
                        },
                    ))
                },
            ))
            .footer(move |f| {
                let (once_app, save_app) = (once_app.clone(), save_app.clone());
                let empty = move || typed.get().trim().is_empty();
                f.close(
                    button(ButtonVariant::Outline, ButtonSize::Sm)
                        .child("Use once")
                        .disabled(empty)
                        .on_click(move |_| {
                            let id = typed.get_untracked().trim().to_owned();
                            set_open_model(&once_app, pane, Some(id));
                            typed.set(String::new());
                        }),
                )
                .close(
                    button(ButtonVariant::Default, ButtonSize::Sm)
                        .child("Save")
                        .disabled(move || empty() || !saves())
                        .on_click(move |_| {
                            let Some(host) = host() else { return };
                            let id = typed.get_untracked().trim().to_owned();
                            let mut ids = saved();
                            ids.push(id.clone());
                            send(&save_app, Cmd::SaveModels { host, ids });
                            set_open_model(&save_app, pane, Some(id));
                            typed.set(String::new());
                        }),
                )
            })
    })
    .open(open)
    .into_element()
}
