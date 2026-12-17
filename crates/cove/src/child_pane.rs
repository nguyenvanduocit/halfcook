//! A side chat of the open session, in a tab of the right panel: its own chat and composer, shown through
//! the side panel's pane (`State::child`), beside its parent in the main pane.
use std::rc::Rc;

use cove_proto::{Request, SessionId};
use gui::prelude::*;
use gui::{Element, Icon, icon, text};
use shadcn::{ButtonSize, ButtonVariant, button, tooltip};

use crate::app::{App, Pane, send_open, show_child};
use crate::chat::{self, Side, Slot};
use crate::conversation::chat_props;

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
    // A child's own children are not offered: they would belong to no session on screen.
    props.actions.fork = None;
    props.empty_title = "Nothing asked yet".to_owned();
    props.empty_description =
        "It knows this session's conversation up to where it started.".to_owned();
    chat::chat(props)
}

/// The side chat's button in the panel's top row: Delete.
pub(crate) fn heading_actions(app: &App, pane: Pane, id: &SessionId) -> Element {
    let close = {
        let (app, id) = (app.clone(), id.clone());
        tooltip(
            button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("side-delete-child")
                .aria_label("Delete")
                .child(icon(Icon::Trash2).size(14.0))
                .on_click(move |_| {
                    send_open(&app, app.s.child, |session| Request::DeleteSession {
                        session,
                    });
                    let session = pane.open.get_untracked();
                    pane.side.update(|s| s.child_gone(session.as_ref(), &id));
                }),
            text("Delete"),
        )
    };
    close.into_element()
}
