//! The right side of a session, VS Code style: a bar of icons on the window's edge (the session's details, its
//! context window, its background tasks, its processes, then one icon per background agent the user opened)
//! that opens the panel beside the chat on one of them.
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Element, Icon, div, icon, text, text_bound};
use shadcn::{ButtonSize, ButtonVariant, button, theme, tooltip};

use crate::agent_pane;
use crate::app::{App, Pane, column, row, title_row_height};

/// What the panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SideTab {
    Details,
    Context,
    Tasks,
    Processes,
    /// The background agent launched by this `Agent`/`Task` tool call.
    Agent(String),
}

/// The four views the bar always offers, in its order: icon, devtools name, label.
const FIXED: [(SideTab, Icon, &str, &str); 4] = [
    (SideTab::Details, Icon::Info, "side-details", "Details"),
    (SideTab::Context, Icon::PieChart, "side-context", "Context"),
    (SideTab::Tasks, Icon::Layers, "side-tasks", "Background tasks"),
    (SideTab::Processes, Icon::Activity, "side-processes", "Processes"),
];

/// The agents the bar offers and the view the panel shows; `None` while the panel is closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SideTabs {
    shown: Option<SideTab>,
    agents: Vec<String>,
}

impl Default for SideTabs {
    /// Open, on the session's details.
    fn default() -> Self {
        SideTabs {
            shown: Some(SideTab::Details),
            agents: Vec::new(),
        }
    }
}

impl SideTabs {
    /// The view the panel shows; `None` while it is closed.
    pub(crate) fn shown(&self) -> Option<&SideTab> {
        self.shown.as_ref()
    }

    /// The tool calls of the agents in the bar, in the order they were opened.
    pub(crate) fn agents(&self) -> &[String] {
        &self.agents
    }

    /// Opens the panel on `tab`, adding an agent to the bar unless it is there already.
    pub(crate) fn open(&mut self, tab: SideTab) {
        if let SideTab::Agent(id) = &tab
            && !self.agents.contains(id)
        {
            self.agents.push(id.clone());
        }
        self.shown = Some(tab);
    }

    /// A click on `tab`'s icon: opens the panel on it, or closes the panel when it shows it already.
    pub(crate) fn toggle(&mut self, tab: SideTab) {
        if self.shown.as_ref() == Some(&tab) {
            self.shown = None;
        } else {
            self.open(tab);
        }
    }

    /// Takes the agent of tool call `id` off the bar, closing the panel if it showed it.
    pub(crate) fn remove_agent(&mut self, id: &str) {
        self.agents.retain(|a| a != id);
        if matches!(&self.shown, Some(SideTab::Agent(a)) if a == id) {
            self.shown = None;
        }
    }

    /// Drops the agents: they belong to the session the pane showed before. A panel on one of them shows the
    /// details instead.
    pub(crate) fn forget_agents(&mut self) {
        self.agents.clear();
        if matches!(self.shown, Some(SideTab::Agent(_))) {
            self.shown = Some(SideTab::Details);
        }
    }
}

/// Opens the agent of tool call `tool_id` in the panel, adding it to the bar.
pub(crate) fn open_agent(pane: Pane, tool_id: String) {
    pane.side.update(|s| s.open(SideTab::Agent(tool_id)));
}

/// The bar on the window's right edge: the four fixed views, then the agents the user opened, a blue dot on
/// those still running.
pub(crate) fn rail(pane: Pane) -> Element {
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
        .child(dynamic_view(
            move || {
                pane.side.with(|s| {
                    let agents: Vec<(String, bool)> = s
                        .agents()
                        .iter()
                        .map(|id| (id.clone(), agent_pane::running_task(pane, id).is_some()))
                        .collect();
                    (s.shown().cloned(), agents)
                })
            },
            move |(shown, agents): &(Option<SideTab>, Vec<(String, bool)>)| {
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
                    .children(agents.iter().map(|(id, running)| {
                        let tab = SideTab::Agent(id.clone());
                        let tip = {
                            let id = id.clone();
                            text_bound(move || agent_pane::title(pane, &id)).max_width(260.0)
                        };
                        rail_icon(pane, tab.clone(), Icon::Bot, "side-agent", on(&tab), *running, tip)
                    }))
                    .into_element()
            },
        ))
        .into_element()
}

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
            .on_click(move |_| pane.side.update(|s| s.toggle(tab.clone())))
            .child(icon(ic).size(16.0).text_color(if on { t.foreground } else { t.muted_foreground }))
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
            text_bound(move || match pane.side.with(|s| s.shown().cloned()) {
                Some(SideTab::Agent(id)) => agent_pane::title(pane, &id),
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
            move || match pane.side.with(|s| s.shown().cloned()) {
                Some(SideTab::Agent(id)) => Some(id),
                _ => None,
            },
            move |agent: &Option<String>| match agent {
                Some(id) => {
                    let id = id.clone();
                    tooltip(
                        button(ButtonVariant::Ghost, ButtonSize::IconSm)
                            .named("side-remove-agent")
                            .aria_label("Remove from the bar")
                            .child(icon(Icon::X).size(14.0))
                            .on_click(move |_| pane.side.update(|s| s.remove_agent(&id))),
                        text("Remove from the bar"),
                    )
                    .into_element()
                }
                None => Element::Empty,
            },
        ));
    column(0.0)
        .named("side-panel")
        .width(pct(100.0))
        .height(pct(100.0))
        .background(t.sidebar)
        .border_left(1.0)
        .border_color(t.sidebar_border)
        .child(heading)
        .child(
            column(0.0)
                .flex_grow(1.0)
                .min_height(0.0)
                .child(dynamic_view(
                    move || pane.side.with(|s| s.shown().cloned()),
                    move |tab: &Option<SideTab>| match tab {
                        Some(SideTab::Agent(id)) => {
                            agent_pane::agent_pane(app.clone(), pane, id.clone())
                        }
                        Some(SideTab::Details) => {
                            scrolled(crate::session_details::session_details(app.clone(), pane))
                        }
                        Some(SideTab::Context) => {
                            scrolled(crate::context_tab::context_tab(app.clone(), pane))
                        }
                        Some(SideTab::Tasks) => scrolled(crate::tasks_tab::tasks_tab(pane)),
                        Some(SideTab::Processes) => {
                            scrolled(crate::processes_tab::processes_tab(app.clone(), pane))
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

#[cfg(test)]
mod tests {
    use super::{SideTab, SideTabs};

    #[test]
    fn icons_open_toggle_and_agents_come_and_go() {
        let agent = |id: &str| SideTab::Agent(id.to_owned());
        let mut s = SideTabs::default();
        assert_eq!(s.shown(), Some(&SideTab::Details));

        s.toggle(SideTab::Details);
        assert_eq!(s.shown(), None, "a click on the shown view's icon closes the panel");
        s.toggle(SideTab::Context);
        assert_eq!(s.shown(), Some(&SideTab::Context));

        s.open(agent("a1"));
        s.open(agent("a2"));
        s.open(agent("a1"));
        assert_eq!(s.agents(), ["a1", "a2"], "an agent joins the bar once");
        assert_eq!(s.shown(), Some(&agent("a1")));

        s.remove_agent("a1");
        assert_eq!(s.agents(), ["a2"]);
        assert_eq!(s.shown(), None, "removing the shown agent closes the panel");

        s.open(agent("a2"));
        s.forget_agents();
        assert!(s.agents().is_empty());
        assert_eq!(s.shown(), Some(&SideTab::Details), "another session: its details instead");
    }
}
