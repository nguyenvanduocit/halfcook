//! The actions under a message: copy and edit under a sent prompt; copy and retry under the end of a reply.
//! The latest reply keeps its row visible; every other row shows while the pointer is over its message.
use std::collections::BTreeMap;

use chatcn::conversation::{message_action, message_action_copy, message_actions};
use cove_proto::SessionStatus;
use gui::component::show;
use gui::prelude::*;
use gui::{Element, Icon, Interaction, div};

use crate::app::{App, Pane, Undelivered, row};
use crate::conversation::send_prompt;
use crate::view::Item;

/// What a transcript item's action row offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Actions {
    /// A sent prompt: copy its text, or put it back in the composer to edit and send again.
    Prompt { text: String },
    /// The last text of a reply: copy all the reply's text; `retry` is the prompt to send again, `None` when the
    /// prompt is not loaded or carried images (the host holds those, the client cannot resend them).
    Reply { text: String, retry: Option<String>, latest: bool },
}

/// The action row of each item of `items`, by position. A reply is the assistant text between one prompt and the
/// next; its row sits under its last text.
pub(crate) fn plan(items: &[Item]) -> Vec<Option<Actions>> {
    let mut found: BTreeMap<usize, Actions> = BTreeMap::new();
    // The open turn: its prompt (when loaded, without images) and its reply texts with their positions.
    let mut prompt: Option<String> = None;
    let mut texts: Vec<(usize, &str)> = Vec::new();
    let close = |texts: &mut Vec<(usize, &str)>, prompt: &Option<String>, found: &mut BTreeMap<usize, Actions>| {
        if let Some(&(at, _)) = texts.last() {
            let text = texts.iter().map(|(_, t)| *t).collect::<Vec<_>>().join("\n\n");
            found.insert(at, Actions::Reply { text, retry: prompt.clone(), latest: false });
        }
        texts.clear();
    };
    for (i, item) in items.iter().enumerate() {
        match item {
            Item::User { text, images } => {
                close(&mut texts, &prompt, &mut found);
                prompt = images.is_empty().then(|| text.clone()).filter(|t| !t.trim().is_empty());
                if !text.trim().is_empty() {
                    found.insert(i, Actions::Prompt { text: text.clone() });
                }
            }
            Item::Assistant { markdown } if !markdown.trim().is_empty() => texts.push((i, markdown)),
            _ => {}
        }
    }
    close(&mut texts, &prompt, &mut found);
    if let Some(Actions::Reply { latest, .. }) = found.values_mut().rev().find(|a| matches!(a, Actions::Reply { .. })) {
        *latest = true;
    }
    (0..items.len()).map(|i| found.remove(&i)).collect()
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
        Actions::Reply { text, retry, latest } => {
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
            // The latest reply may still be streaming: its row waits for the turn to end.
            show(move || !(latest && running()), bar).into_element()
        }
    };
    div().interaction(over).child(body).child(bar).into_element()
}

/// Sends `prompt` again to `pane`'s session.
fn retry_prompt(app: &App, pane: Pane, prompt: &str) {
    let Some((host, session)) = pane.open.get_untracked() else { return };
    send_prompt(app, Undelivered { host, session, text: prompt.to_owned(), images: Vec::new(), error: String::new() });
}
