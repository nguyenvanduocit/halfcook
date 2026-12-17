//! The right side of a session, VS Code style: a bar of icons on the window's edge (the session's details, its
//! context window, its background tasks, its processes, then one icon per background agent and per side
//! chat the user opened) that opens the panel beside the chat on one of them.
use std::collections::BTreeMap;

use cove_proto::{SessionId, SessionInfo, SessionStatus};
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Element, Icon, div, icon, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, button, theme, tooltip};

use crate::agent_pane;
use crate::app::{App, Pane, State, column, find_session, row, title_row_height};

/// What the panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SideTab {
    Details,
    Context,
    Tasks,
    Processes,
    /// The background agent launched by this `Agent`/`Task` tool call.
    Agent(String),
    /// A file on the session's host that a reply cites, by its path.
    File(String),
    /// A side chat of the session.
    Child(SessionId),
}

/// The four views the bar always offers, in its order: icon, devtools name, label.
const FIXED: [(SideTab, Icon, &str, &str); 4] = [
    (SideTab::Details, Icon::Info, "side-details", "Details"),
    (SideTab::Context, Icon::PieChart, "side-context", "Context"),
    (
        SideTab::Tasks,
        Icon::Layers,
        "side-tasks",
        "Background tasks",
    ),
    (
        SideTab::Processes,
        Icon::Activity,
        "side-processes",
        "Processes",
    ),
];

/// A session, as the pane names it: its host and id.
type SessionKey = (String, cove_proto::SessionId);

/// Each session's view in the panel and agents in the bar. A session the user has not set a view in yet shows
/// the fixed view chosen last in any session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SideTabs {
    /// A session's view; `None`: its panel is closed.
    views: BTreeMap<SessionKey, Option<SideTab>>,
    /// The view of a session without one of its own: the last fixed view chosen, `None` after the panel closed.
    fallback: Option<SideTab>,
    agents: BTreeMap<SessionKey, Vec<String>>,
}

impl Default for SideTabs {
    /// Open, on the session's details.
    fn default() -> Self {
        SideTabs {
            views: BTreeMap::new(),
            fallback: Some(SideTab::Details),
            agents: BTreeMap::new(),
        }
    }
}

impl SideTabs {
    /// The view the panel shows in `session`; `None` while it is closed.
    pub(crate) fn shown(&self, session: Option<&SessionKey>) -> Option<&SideTab> {
        session
            .and_then(|k| self.views.get(k))
            .unwrap_or(&self.fallback)
            .as_ref()
    }

    /// The tool calls of `session`'s agents in the bar, in the order they were opened.
    pub(crate) fn agents(&self, session: Option<&SessionKey>) -> &[String] {
        session
            .and_then(|k| self.agents.get(k))
            .map_or(&[], Vec::as_slice)
    }

    /// Shows `view` (`None`: closes the panel) in `session`; a fixed view or a closed panel also becomes what a
    /// session without a view of its own shows.
    fn set(&mut self, session: Option<&SessionKey>, view: Option<SideTab>) {
        if !matches!(
            view,
            Some(SideTab::Agent(_) | SideTab::File(_) | SideTab::Child(_))
        ) {
            self.fallback = view.clone();
        }
        if let Some(k) = session {
            self.views.insert(k.clone(), view);
        }
    }

    /// Opens the panel on `tab` in `session`, adding an agent to the session's bar unless it is there already.
    pub(crate) fn open(&mut self, session: Option<&SessionKey>, tab: SideTab) {
        if let (Some(k), SideTab::Agent(id)) = (session, &tab) {
            let agents = self.agents.entry(k.clone()).or_default();
            if !agents.contains(id) {
                agents.push(id.clone());
            }
        }
        self.set(session, Some(tab));
    }

    /// A click on `tab`'s icon in `session`: opens the panel on it, or closes the panel when it shows it already.
    pub(crate) fn toggle(&mut self, session: Option<&SessionKey>, tab: SideTab) {
        if self.shown(session) == Some(&tab) {
            self.set(session, None);
        } else {
            self.open(session, tab);
        }
    }

    /// Takes the agent of tool call `id` off `session`'s bar, closing the panel if it showed it.
    pub(crate) fn remove_agent(&mut self, session: Option<&SessionKey>, id: &str) {
        if let Some(agents) = session.and_then(|k| self.agents.get_mut(k)) {
            agents.retain(|a| a != id);
        }
        if matches!(self.shown(session), Some(SideTab::Agent(a)) if a == id) {
            self.set(session, None);
        }
    }

    /// Closes the panel in `session` if it shows side chat `id`: it left the session's bar.
    pub(crate) fn child_gone(&mut self, session: Option<&SessionKey>, id: &SessionId) {
        if matches!(self.shown(session), Some(SideTab::Child(c)) if c == id) {
            self.set(session, None);
        }
    }
}

/// `pane`'s session's side chats as its host lists them, oldest first. Tracks `hosts`.
pub(crate) fn children_of(s: State, pane: Pane) -> Vec<SessionInfo> {
    let Some((host, parent)) = pane.open.get() else {
        return Vec::new();
    };
    let mut all: Vec<SessionInfo> = s.hosts.with(|hs| {
        hs.iter()
            .filter(|h| h.name == host)
            .flat_map(|h| h.projects.iter())
            .flat_map(|p| p.sessions.iter())
            .filter(|x| x.parent.as_ref().is_some_and(|p| p.session == parent) && !x.archived)
            .cloned()
            .collect()
    });
    all.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    all
}

/// Child session `id` of `pane`'s host, as its host lists it. Tracks `hosts`.
pub(crate) fn child_info(s: State, pane: Pane, id: &SessionId) -> Option<SessionInfo> {
    let (host, _) = pane.open.get()?;
    s.hosts
        .with(|hs| find_session(hs, &host, id))
        .map(|(x, _)| x)
}

/// Opens the agent of tool call `tool_id` in the panel, adding it to the open session's bar.
pub(crate) fn open_agent(pane: Pane, tool_id: String) {
    let session = pane.open.get_untracked();
    pane.side
        .update(|s| s.open(session.as_ref(), SideTab::Agent(tool_id)));
}

/// The view `pane`'s panel shows for its open session; `None` while it is closed. Tracks both.
pub(crate) fn shown(pane: Pane) -> Option<SideTab> {
    let session = pane.open.get();
    pane.side.with(|s| s.shown(session.as_ref()).cloned())
}

/// The bar on the window's right edge: the four fixed views, then the side chats and agents the user opened, a blue
/// dot on those still running.
pub(crate) fn rail(app: App, pane: Pane) -> Element {
    let t = theme();
    let st = app.s;
    column(6.0)
        .named("side-rail")
        .width(44.0)
        .height(pct(100.0))
        .flex_shrink(0.0)
        .align_items(Align::Center)
        // The first icon centres on the title row's line.
        .padding_top(move || (title_row_height() - 32.0) / 2.0)
        .background(t.sidebar)
        .border_left(1.0)
        .border_color(t.sidebar_border)
        .child(dynamic_view(
            move || {
                let session = pane.open.get();
                pane.side.with(|s| {
                    let agents: Vec<(String, bool)> = s
                        .agents(session.as_ref())
                        .iter()
                        .map(|id| (id.clone(), agent_pane::running_task(pane, id).is_some()))
                        .collect();
                    let children: Vec<(SessionId, bool)> = children_of(st, pane)
                        .into_iter()
                        .map(|x| (x.id, x.status == SessionStatus::Running))
                        .collect();
                    (s.shown(session.as_ref()).cloned(), agents, children)
                })
            },
            move |(shown, agents, children): &RailTabs| {
                let on = |tab: &SideTab| shown.as_ref() == Some(tab);
                column(6.0)
                    .align_items(Align::Center)
                    .children(FIXED.iter().map(|(tab, ic, name, label)| {
                        rail_icon(pane, tab.clone(), *ic, name, on(tab), false, text(*label))
                    }))
                    .children((!agents.is_empty()).then(|| {
                        div()
                            .height(1.0)
                            .width(20.0)
                            .margin_y(2.0)
                            .background(t.border)
                    }))
                    .children(children.iter().map(|(id, running)| {
                        let tab = SideTab::Child(id.clone());
                        let tip = {
                            let id = id.clone();
                            text_bound(move || {
                                child_info(st, pane, &id)
                                    .map(|x| x.title)
                                    .unwrap_or_default()
                            })
                            .max_width(260.0)
                        };
                        rail_icon(
                            pane,
                            tab.clone(),
                            Icon::MessageCircleDashed,
                            "side-child",
                            on(&tab),
                            *running,
                            tip,
                        )
                    }))
                    .children(agents.iter().map(|(id, running)| {
                        let tab = SideTab::Agent(id.clone());
                        let tip = {
                            let id = id.clone();
                            text_bound(move || agent_pane::title(pane, &id)).max_width(260.0)
                        };
                        rail_icon(
                            pane,
                            tab.clone(),
                            Icon::Bot,
                            "side-agent",
                            on(&tab),
                            *running,
                            tip,
                        )
                    }))
                    .into_element()
            },
        ))
        .into_element()
}

/// What the rail shows: the panel's tab, the agents as `(id, running)`, and the side chats as `(id, running)`.
type RailTabs = (Option<SideTab>, Vec<(String, bool)>, Vec<(SessionId, bool)>);

/// One icon of the bar, highlighted while the panel shows its view; a click opens or closes it.
fn rail_icon(
    pane: Pane,
    tab: SideTab,
    ic: Icon,
    name: &'static str,
    on: bool,
    running: bool,
    tip: impl IntoElement,
) -> Element {
    let t = theme();
    let dot = running.then(|| {
        div()
            .position(Position::Absolute)
            .top(5.0)
            .right(5.0)
            .width(7.0)
            .height(7.0)
            .radius(3.5)
            .background(Color::hex(0x3b82f6))
    });
    tooltip(
        div()
            .named(name)
            .position(Position::Relative)
            .width(32.0)
            .height(32.0)
            .radius(8.0)
            .display(Display::Flex)
            .align_items(Align::Center)
            .justify_content(Justify::Center)
            .cursor(Cursor::Pointer)
            .background(if on { t.muted } else { Color::TRANSPARENT })
            .on_click(move |_| {
                let session = pane.open.get_untracked();
                pane.side
                    .update(|s| s.toggle(session.as_ref(), tab.clone()));
            })
            .child(icon(ic).size(16.0).text_color(if on {
                t.foreground
            } else {
                t.muted_foreground
            }))
            .children(dot),
        tip,
    )
    .side(gui::Side::Left)
    .into_element()
}

/// The panel: its top row, which continues the thread's title row with the shown view's name, over the view. An
/// agent's top row has an X that takes it off the bar.
pub(crate) fn side_panel(app: App, pane: Pane) -> Element {
    let t = theme();
    let heading_app = app.clone();
    let st = app.s;
    let heading = row(8.0)
        .named("side-heading")
        .window_drag(true)
        .height(title_row_height)
        .flex_shrink(0.0)
        .border_bottom(1.0)
        .border_color(t.border)
        .padding_left(16.0)
        .padding_right(8.0)
        .child(
            text_bound(move || match shown(pane) {
                Some(SideTab::Agent(id)) => agent_pane::title(pane, &id),
                Some(SideTab::Child(id)) => child_info(st, pane, &id)
                    .map(|x| x.title)
                    .unwrap_or_default(),
                Some(SideTab::File(path)) => path,
                Some(tab) => FIXED
                    .iter()
                    .find(|(f, ..)| *f == tab)
                    .map_or("", |(.., label)| label)
                    .to_owned(),
                None => String::new(),
            })
            .text_size(13.0)
            .font_weight(600)
            .truncate(true)
            .min_width(0.0)
            .flex_grow(1.0),
        )
        .child(dynamic_view(
            move || match shown(pane) {
                tab @ Some(SideTab::Agent(_) | SideTab::File(_) | SideTab::Child(_)) => tab,
                _ => None,
            },
            move |tab: &Option<SideTab>| match tab {
                Some(SideTab::Child(id)) => {
                    crate::child_pane::heading_actions(&heading_app, pane, id)
                }
                Some(SideTab::Agent(id)) => {
                    let id = id.clone();
                    tooltip(
                        button(ButtonVariant::Ghost, ButtonSize::IconSm)
                            .named("side-remove-agent")
                            .aria_label("Remove from the bar")
                            .child(icon(Icon::X).size(14.0))
                            .on_click(move |_| {
                                let session = pane.open.get_untracked();
                                pane.side.update(|s| s.remove_agent(session.as_ref(), &id));
                            }),
                        text("Remove from the bar"),
                    )
                    .into_element()
                }
                Some(file @ SideTab::File(_)) => {
                    let file = file.clone();
                    button(ButtonVariant::Ghost, ButtonSize::IconSm)
                        .named("side-close-file")
                        .aria_label("Close")
                        .child(icon(Icon::X).size(14.0))
                        .on_click(move |_| {
                            let session = pane.open.get_untracked();
                            pane.side
                                .update(|s| s.toggle(session.as_ref(), file.clone()));
                        })
                        .into_element()
                }
                _ => Element::Empty,
            },
        ));
    column(0.0)
        .named("side-panel")
        .width(pct(100.0))
        .height(pct(100.0))
        .background(t.sidebar)
        .child(heading)
        .child(
            column(0.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .child(dynamic_view(
                    move || shown(pane),
                    move |tab: &Option<SideTab>| match tab {
                        Some(SideTab::Agent(id)) => {
                            agent_pane::agent_pane(app.clone(), pane, id.clone())
                        }
                        Some(SideTab::Child(id)) => {
                            crate::child_pane::child_pane(app.clone(), pane, id.clone())
                        }
                        Some(SideTab::Details) => {
                            scrolled(crate::session_details::session_details(app.clone(), pane))
                        }
                        Some(SideTab::Context) => {
                            scrolled(crate::context_tab::context_tab(app.clone(), pane))
                        }
                        Some(SideTab::Tasks) => {
                            scrolled(crate::tasks_tab::tasks_tab(app.clone(), pane))
                        }
                        Some(SideTab::Processes) => {
                            scrolled(crate::processes_tab::processes_tab(app.clone(), pane))
                        }
                        Some(SideTab::File(path)) => {
                            scrolled(crate::file_view::file_view(app.clone(), pane, path.clone()))
                        }
                        None => Element::Empty,
                    },
                )),
        )
        .into_element()
}

/// A view in the panel's scrolling body.
fn scrolled(view: Element) -> Element {
    div()
        .width(pct(100.0))
        .height(pct(100.0))
        .overflow_y(Overflow::Scroll)
        .padding(16.0)
        .child(view)
        .into_element()
}

// ── the bar and panel for any page ──────────────────────────────────────────
// A page with views of its own beside its main area (a terminal's Details, Processes, Ports) builds them from these,
// so its bar, panel and view menu are the session page's.

/// The bar on the window's right edge, empty: a page adds its icons ([`rail_button`]).
pub(crate) fn rail_frame() -> gui::Div {
    let t = theme();
    column(6.0)
        .named("side-rail")
        .width(44.0)
        .height(pct(100.0))
        .flex_shrink(0.0)
        .align_items(Align::Center)
        // The first icon centres on the title row's line.
        .padding_top(move || (title_row_height() - 32.0) / 2.0)
        .background(t.sidebar)
        .border_left(1.0)
        .border_color(t.sidebar_border)
}

/// One icon of a bar, highlighted while `on` (tracked) holds; a click runs `on_click`.
pub(crate) fn rail_button(
    name: &'static str,
    ic: Icon,
    tip: &'static str,
    on: impl Fn() -> bool + Copy + 'static,
    on_click: impl Fn() + 'static,
) -> Element {
    let t = theme();
    let (muted, fg, dim) = (t.muted, t.foreground, t.muted_foreground);
    tooltip(
        div()
            .named(name)
            .position(Position::Relative)
            .width(32.0)
            .height(32.0)
            .radius(8.0)
            .display(Display::Flex)
            .align_items(Align::Center)
            .justify_content(Justify::Center)
            .cursor(Cursor::Pointer)
            .background(move || if on() { muted } else { Color::TRANSPARENT })
            .on_click(move |_| on_click())
            .child(dynamic_view(on, move |on: &bool| {
                icon(ic).size(16.0).text_color(if *on { fg } else { dim }).into_element()
            })),
        text(tip),
    )
    .side(gui::Side::Left)
    .into_element()
}

/// A panel: its top row with the view's name (`heading`, tracked), which continues the page's title row, over
/// `body`, scrolling. A narrow page has no top row here: its own title row names the view.
pub(crate) fn panel_frame(heading: impl Fn() -> String + 'static, body: Element) -> Element {
    let t = theme();
    let (border, sidebar) = (t.border, t.sidebar);
    let heading = std::rc::Rc::new(heading);
    column(0.0)
        .named("side-panel")
        .width(pct(100.0))
        .height(pct(100.0))
        .background(sidebar)
        .child(gui::component::show(
            move || !crate::app::narrow(),
            move || {
                let heading = heading.clone();
                row(8.0)
                    .named("side-heading")
                    .window_drag(true)
                    .height(title_row_height)
                    .flex_shrink(0.0)
                    .border_bottom(1.0)
                    .border_color(border)
                    .padding_left(16.0)
                    .padding_right(8.0)
                    .child(
                        text_bound(move || heading())
                            .text_size(13.0)
                            .font_weight(600)
                            .truncate(true)
                            .min_width(0.0)
                            .flex_grow(1.0),
                    )
            },
        ))
        .child(column(0.0).flex_grow(1.0).min_height(0.0).child(scrolled(body)))
        .into_element()
}

/// On a narrow page, in place of the bar: a menu on the title row naming the view shown, `current` of `views`
/// (label, key), that picks another by its key.
pub(crate) fn view_picker(views: &[(String, String)], current: &str, on_pick: impl Fn(String) + 'static) -> Element {
    let name = views
        .iter()
        .find(|(_, key)| key == current)
        .map_or_else(String::new, |(label, _)| label.clone());
    shadcn::dropdown_menu()
        .child(shadcn::dropdown_menu_trigger(
            button(ButtonVariant::Ghost, ButtonSize::Sm)
                .named("view-menu")
                .max_width(pct(100.0))
                .child(
                    row(4.0)
                        .min_width(0.0)
                        .child(text(name).text_size(13.0).font_weight(600).truncate(true).min_width(0.0))
                        .child(icon(Icon::ChevronDown).size(14.0).flex_shrink(0.0)),
                ),
        ))
        .child(
            shadcn::dropdown_menu_content().child(
                shadcn::dropdown_menu_radio_group()
                    .default_value(current)
                    .on_change(on_pick)
                    .children(
                        views
                            .iter()
                            .map(|(label, key)| shadcn::dropdown_menu_radio_item(label, key, false)),
                    ),
            ),
        )
        .into_element()
}

#[cfg(test)]
mod tests {
    use cove_proto::SessionId;

    use super::{SideTab, SideTabs};

    #[test]
    fn each_session_keeps_its_view_and_agents() {
        let a = ("mac".to_owned(), SessionId("a".into()));
        let b = ("mac".to_owned(), SessionId("b".into()));
        let c = ("mac".to_owned(), SessionId("c".into()));
        let mut s = SideTabs::default();
        assert_eq!(s.shown(Some(&a)), Some(&SideTab::Details));

        s.toggle(Some(&a), SideTab::Context);
        s.toggle(Some(&b), SideTab::Tasks);
        assert_eq!(
            s.shown(Some(&a)),
            Some(&SideTab::Context),
            "a keeps its view"
        );
        assert_eq!(s.shown(Some(&b)), Some(&SideTab::Tasks));
        assert_eq!(
            s.shown(Some(&c)),
            Some(&SideTab::Tasks),
            "a new session: the view chosen last"
        );

        s.toggle(Some(&b), SideTab::Tasks);
        assert_eq!(
            s.shown(Some(&b)),
            None,
            "a click on the shown view's icon closes the panel"
        );
        assert_eq!(
            s.shown(Some(&a)),
            Some(&SideTab::Context),
            "only in that session"
        );

        let agent = SideTab::Agent("t1".into());
        s.open(Some(&a), agent.clone());
        s.open(Some(&a), agent.clone());
        assert_eq!(
            s.agents(Some(&a)),
            ["t1"],
            "an agent joins its session's bar once"
        );
        assert!(s.agents(Some(&b)).is_empty());
        assert_eq!(
            s.shown(Some(&c)),
            None,
            "an agent never becomes another session's view"
        );

        s.remove_agent(Some(&a), "t1");
        assert!(s.agents(Some(&a)).is_empty());
        assert_eq!(
            s.shown(Some(&a)),
            None,
            "removing the shown agent closes the panel"
        );
    }
}
