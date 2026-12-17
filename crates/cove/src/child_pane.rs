//! A fork or side chat of the open session, in a tab of the right panel: its own chat and composer, shown through
//! the side panel's pane (`State::child`), beside its parent in the main pane.
use std::rc::Rc;

use cove_proto::{ChildKind, Request, SessionId};
use gui::prelude::*;
use gui::{Element, Icon, icon, text};
use shadcn::{ButtonSize, ButtonVariant, button, tooltip};

use crate::app::{App, Pane, row, send_open, show_child};
use crate::chat::{self, Side, Slot};
use crate::conversation::chat_props;
use crate::side_tabs::child_info;

/// The tab of child session `id` of `pane`'s session: its chat, without the title row and side panel the main
/// pane has. Showing it loads the child into the side panel's pane.
pub(crate) fn child_pane(app: App, pane: Pane, id: SessionId) -> Element {
    {
        let (app, id) = (app.clone(), id.clone());
        gui::Effect::new(move || {
            if let Some((host, _)) = pane.open.get() {
                show_child(&app, host, id.clone());
            }
        });
    }
    let none: Slot = Rc::new(|| Element::Empty);
    let mut props = chat_props(app.clone(), app.s.child);
    props.header = Rc::clone(&none);
    props.side_panel = none;
    props.side = Rc::new(|| Side::Closed);
    props.empty_title = "Nothing asked yet".to_owned();
    props.empty_description = "It knows this session's conversation up to where it started.".to_owned();
    chat::chat(props)
}

/// The child's buttons in the panel's top row: "Move to sidebar" on a fork, and the X that takes it off the bar.
pub(crate) fn heading_actions(app: &App, pane: Pane, id: &SessionId) -> Element {
    let st = app.s;
    let fork = child_info(st, pane, id)
        .and_then(|x| x.parent)
        .is_some_and(|p| p.kind == ChildKind::Fork);
    let close = {
        let id = id.clone();
        tooltip(
            button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("side-remove-child")
                .aria_label("Remove from the bar")
                .child(icon(Icon::X).size(14.0))
                .on_click(move |_| {
                    let session = pane.open.get_untracked();
                    pane.side.update(|s| s.remove_child(session.as_ref(), &id));
                }),
            text("Remove from the bar"),
        )
    };
    let move_out = fork.then(|| {
        let (app, id) = (app.clone(), id.clone());
        tooltip(
            button(ButtonVariant::Ghost, ButtonSize::Sm)
                .named("side-move-to-sidebar")
                .child("Move to sidebar")
                .on_click(move |_| {
                    send_open(&app, app.s.child, |session| Request::MoveToSidebar { session });
                    let session = pane.open.get_untracked();
                    pane.side.update(|s| s.remove_child(session.as_ref(), &id));
                }),
            text("Make this fork a session of its own"),
        )
    });
    row(4.0).children(move_out).child(close).into_element()
}
