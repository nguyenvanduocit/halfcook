//! The actions under a message: copy and edit under a sent prompt; copy and retry under the end of a reply.
//! The latest reply keeps its row visible; every other row shows while the pointer is over its message. A reply's
//! cost sits at the right end of its row and stays visible.
use std::collections::{BTreeMap, BTreeSet};

use chatcn::conversation::{message_action, message_action_copy, message_actions};
use cove_proto::SessionStatus;
use gui::component::show;
use gui::prelude::*;
use gui::{Element, Icon, Interaction, div, text};
use shadcn::theme;

use crate::app::{App, Pane, Undelivered, row};
use crate::conversation::send_prompt;
use crate::items::Shown;
use crate::view::Item;

/// What a transcript item's action row offers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Actions {
    /// A sent prompt: copy its text, or put it back in the composer to edit and send again.
    Prompt { text: String },
    /// The last text of a reply: copy all the reply's text; `retry` is the prompt to send again, `None` when the
    /// prompt is not loaded or carried images (the host holds those, the client cannot resend them). `cost` is the
    /// turn's cost in USD, once it ended.
    Reply { text: String, retry: Option<String>, latest: bool, cost: Option<f64> },
}

/// `items` with the action row of each. A reply is the assistant text between one prompt and the next; its row sits
/// under its last text. A turn's cost joins its reply's row; a cost with no reply text stays an item of its own.
pub(crate) fn plan(items: &[Item]) -> Vec<Shown> {
    let mut found: BTreeMap<usize, Actions> = BTreeMap::new();
    // Positions of the costs shown on a reply's row.
    let mut joined: BTreeSet<usize> = BTreeSet::new();
    // The open turn: its prompt (when loaded, without images), its reply texts with their positions, and its cost.
    let mut prompt: Option<String> = None;
    let mut texts: Vec<(usize, &str)> = Vec::new();
    let mut cost: Option<(usize, f64)> = None;
    let close = |texts: &mut Vec<(usize, &str)>,
                 cost: &mut Option<(usize, f64)>,
                 prompt: &Option<String>,
                 found: &mut BTreeMap<usize, Actions>,
                 joined: &mut BTreeSet<usize>| {
        if let Some(&(at, _)) = texts.last() {
            let text = texts.iter().map(|(_, t)| *t).collect::<Vec<_>>().join("\n\n");
            joined.extend(cost.map(|(i, _)| i));
            found.insert(at, Actions::Reply { text, retry: prompt.clone(), latest: false, cost: cost.map(|(_, usd)| usd) });
        }
        texts.clear();
        *cost = None;
    };
    for (i, item) in items.iter().enumerate() {
        match item {
            Item::User { text, images } => {
                close(&mut texts, &mut cost, &prompt, &mut found, &mut joined);
                prompt = images.is_empty().then(|| text.clone()).filter(|t| !t.trim().is_empty());
                if !text.trim().is_empty() {
                    found.insert(i, Actions::Prompt { text: text.clone() });
                }
            }
            Item::Assistant { markdown } if !markdown.trim().is_empty() => texts.push((i, markdown)),
            Item::Cost { usd } => cost = Some((i, *usd)),
            _ => {}
        }
    }
    close(&mut texts, &mut cost, &prompt, &mut found, &mut joined);
    if let Some(Actions::Reply { latest, .. }) = found.values_mut().rev().find(|a| matches!(a, Actions::Reply { .. })) {
        *latest = true;
    }
    items
        .iter()
        .enumerate()
        .filter(|(i, _)| !joined.contains(i))
        .map(|(i, item)| Shown(item.clone(), found.remove(&i)))
        .collect()
}

/// `body` with its action row under it, when it has one.
pub(crate) fn with_actions(app: &App, pane: Pane, body: Element, actions: Option<&Actions>) -> Element {
    let Some(actions) = actions else { return body };
    let over = Interaction::new();
    let s = pane;
    let running = move || s.transcript.with(|t| t.header().status) == Some(SessionStatus::Running);
    let bar = match actions.clone() {
        Actions::Prompt { text } => {
            let edit = text.clone();
            let bar = message_actions()
                .visible(move || over.hovered() || over.focus_within())
                .child(message_action_copy("Copy", move || text.clone()))
                .child(message_action("Edit", Icon::Pencil, move || pane.composer.set(edit.clone())));
            row(0.0).justify_content(Justify::End).child(bar).into_element()
        }
        Actions::Reply { text, retry, latest, cost } => {
            let app = app.clone();
            let bar = move || {
                let (text, app) = (text.clone(), app.clone());
                let bar = message_actions()
                    .visible(move || latest || over.hovered() || over.focus_within())
                    .child(message_action_copy("Copy", move || text.clone()));
                match retry.clone() {
                    Some(prompt) => bar.child(message_action("Retry", Icon::RotateCcw, move || retry_prompt(&app, pane, &prompt))),
                    None => bar,
                }
            };
            // The latest reply may still be streaming: its buttons wait for the turn to end.
            row(0.0)
                .align_items(Align::Center)
                .child(show(move || !(latest && running()), bar))
                .child(div().flex_grow(1.0))
                .when_some(cost, |r, usd| r.child(cost_label(usd)))
                .into_element()
        }
    };
    div().interaction(over).child(body).child(bar).into_element()
}

/// A turn's cost in USD.
pub(crate) fn cost_label(usd: f64) -> Element {
    text(format!("${usd:.4}")).text_size(11.0).text_color(theme().muted_foreground).into_element()
}

/// Sends `prompt` again to `pane`'s session.
fn retry_prompt(app: &App, pane: Pane, prompt: &str) {
    let Some((host, session)) = pane.open.get_untracked() else { return };
    send_prompt(app, Undelivered { host, session, text: prompt.to_owned(), images: Vec::new(), error: String::new() });
}
