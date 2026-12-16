//! The right panel of a session: a strip of closable tabs (the session's details, its context window, its
//! background tasks, and one tab per background agent opened) over the active tab's view.
use gui::component::dynamic_view;
use gui::prelude::*;
use gui::{Color, Element, Icon, div, icon, text, text_bound};
use shadcn::{
    ButtonSize, ButtonVariant, MenuItem, button, dropdown_menu, dropdown_menu_content,
    dropdown_menu_item, dropdown_menu_trigger, theme, tooltip,
};

use crate::agent_pane;
use crate::app::{App, Pane, column, row};

/// What a tab of the right panel shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SideTab {
    Details,
    Context,
    Tasks,
    Processes,
    /// The background agent launched by this `Agent`/`Task` tool call.
    Agent(String),
}

/// The right panel's tabs, which one is active, and whether the panel shows. The active tab is always one of
/// the tabs; the panel closes with its last tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SideTabs {
    open: bool,
    tabs: Vec<SideTab>,
    active: usize,
}

impl Default for SideTabs {
    /// Open, on the session's details.
    fn default() -> Self {
        SideTabs {
            open: true,
            tabs: vec![SideTab::Details],
            active: 0,
        }
    }
}

impl SideTabs {
    pub(crate) fn tabs(&self) -> &[SideTab] {
        &self.tabs
    }

    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// The tab the panel shows; `None` while it is closed.
    pub(crate) fn shown(&self) -> Option<&SideTab> {
        self.tabs.get(self.active).filter(|_| self.open)
    }

    /// Opens the panel on `tab`, adding it at the end unless it is there already.
    pub(crate) fn open(&mut self, tab: SideTab) {
        self.active = match self.tabs.iter().position(|t| *t == tab) {
            Some(i) => i,
            None => {
                self.tabs.push(tab);
                self.tabs.len().saturating_sub(1)
            }
        };
        self.open = true;
    }

    /// Removes `tab`; the active one passes to its right neighbour (else its left), and the panel closes with
    /// its last tab.
    pub(crate) fn close(&mut self, tab: &SideTab) {
        let Some(i) = self.tabs.iter().position(|t| t == tab) else {
            return;
        };
        self.tabs.remove(i);
        if i < self.active {
            self.active -= 1;
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        if self.tabs.is_empty() {
            self.open = false;
        }
    }

    pub(crate) fn hide(&mut self) {
        self.open = false;
    }

    /// Opens the panel on the tabs it had, or on the details when none are left.
    pub(crate) fn reveal(&mut self) {
        if self.tabs.is_empty() {
            self.tabs.push(SideTab::Details);
            self.active = 0;
        }
        self.open = true;
    }

    /// Drops the agent tabs: they belong to the session the pane showed before. The details take their place
    /// when nothing else is left.
    pub(crate) fn forget_agents(&mut self) {
        let active = self.tabs.get(self.active).cloned();
        self.tabs.retain(|t| !matches!(t, SideTab::Agent(_)));
        if self.tabs.is_empty() {
            self.tabs.push(SideTab::Details);
        }
        self.active = active
            .and_then(|a| self.tabs.iter().position(|t| *t == a))
            .unwrap_or(0);
    }
}

/// Opens the agent of tool call `tool_id` in its tab, or brings its tab forward.
pub(crate) fn open_agent(pane: Pane, tool_id: String) {
    pane.side.update(|s| s.open(SideTab::Agent(tool_id)));
}

/// The panel: the tab strip over the active tab's view.
pub(crate) fn side_panel(app: App, pane: Pane) -> Element {
    let t = theme();
    let strip = row(4.0)
        .min_height(44.0)
        .flex_shrink(0.0)
        .padding_x(8.0)
        .border_bottom(1.0)
        .border_color(t.sidebar_border)
        .child(
            div()
                .flex_grow(1.0)
                .min_width(0.0)
                .overflow_x(Overflow::Scroll)
                .child(dynamic_view(
                    move || pane.side.with(|s| (s.tabs().to_vec(), s.shown().cloned())),
                    move |(tabs, active): &(Vec<SideTab>, Option<SideTab>)| {
                        row(4.0)
                            .children(tabs.iter().map(|tab| {
                                tab_pill(pane, tab.clone(), active.as_ref() == Some(tab))
                            }))
                            .into_element()
                    },
                )),
        )
        .child(add_menu(pane))
        .child(tooltip(
            button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("side-close")
                .aria_label("Close panel")
                .child(icon(Icon::X).size(14.0))
                .on_click(move |_| pane.side.update(SideTabs::hide)),
            text("Close panel"),
        ));
    column(0.0)
        .named("side-panel")
        .width(pct(100.0))
        .height(pct(100.0))
        .background(t.sidebar)
        .border_left(1.0)
        .border_color(t.sidebar_border)
        .child(strip)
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

/// A tab's view in the panel's scrolling body.
fn scrolled(view: Element) -> Element {
    div()
        .width(pct(100.0))
        .height(pct(100.0))
        .overflow_y(Overflow::Scroll)
        .padding(16.0)
        .child(view)
        .into_element()
}

/// One tab: its icon and label, which bring it forward, and an X that closes it.
fn tab_pill(pane: Pane, tab: SideTab, on: bool) -> Element {
    let t = theme();
    let fg = if on { t.foreground } else { t.muted_foreground };
    let (ic, name) = match &tab {
        SideTab::Details => (Icon::Info, "tab-details"),
        SideTab::Context => (Icon::PieChart, "tab-context"),
        SideTab::Tasks => (Icon::Layers, "tab-tasks"),
        SideTab::Processes => (Icon::Activity, "tab-processes"),
        SideTab::Agent(_) => (Icon::Bot, "tab-agent"),
    };
    let label = {
        let tab = tab.clone();
        text_bound(move || match &tab {
            SideTab::Details => "Details".to_owned(),
            SideTab::Context => "Context".to_owned(),
            SideTab::Tasks => "Background tasks".to_owned(),
            SideTab::Processes => "Processes".to_owned(),
            SideTab::Agent(id) => agent_pane::title(pane, id),
        })
    };
    let (focus, close) = (tab.clone(), tab);
    row(6.0)
        .named(name)
        .flex_shrink(0.0)
        .height(28.0)
        .padding_right(6.0)
        .radius(8.0)
        .border(1.0)
        .border_color(if on { t.border } else { Color::TRANSPARENT })
        .background(if on { t.muted } else { Color::TRANSPARENT })
        .child(
            row(6.0)
                .height(pct(100.0))
                .padding_left(8.0)
                .cursor(Cursor::Pointer)
                .on_click(move |_| pane.side.update(|s| s.open(focus.clone())))
                .child(icon(ic).size(14.0).text_color(fg))
                .child(
                    label
                        .max_width(140.0)
                        .truncate(true)
                        .text_size(12.0)
                        .font_weight(500)
                        .nowrap(true)
                        .text_color(fg),
                ),
        )
        .child(
            div()
                .named("tab-close")
                .cursor(Cursor::Pointer)
                .on_click(move |_| pane.side.update(|s| s.close(&close)))
                .child(icon(Icon::X).size(12.0).text_color(t.muted_foreground)),
        )
        .into_element()
}

/// `+`: opens (or brings forward) the details, context or background tasks tab.
fn add_menu(pane: Pane) -> Element {
    let t = theme();
    let item = move |label: &str, ic: Icon, tab: SideTab| {
        dropdown_menu_item(label, MenuItem::default())
            .on_select(move |_| pane.side.update(|s| s.open(tab.clone())))
            .child(icon(ic).size(14.0).text_color(t.muted_foreground))
            .child(label.to_owned())
    };
    dropdown_menu()
        .child(dropdown_menu_trigger(
            button(ButtonVariant::Ghost, ButtonSize::IconSm)
                .named("side-add")
                .aria_label("Open a tab")
                .child(icon(Icon::Plus).size(14.0)),
        ))
        .child(
            dropdown_menu_content()
                .width(220.0)
                .child(item("Details", Icon::Info, SideTab::Details))
                .child(item("Context", Icon::PieChart, SideTab::Context))
                .child(item("Background tasks", Icon::Layers, SideTab::Tasks))
                .child(item("Processes", Icon::Activity, SideTab::Processes)),
        )
        .into_element()
}

#[cfg(test)]
mod tests {
    use super::{SideTab, SideTabs};

    #[test]
    fn tabs_open_focus_close_and_forget_agents() {
        let agent = |id: &str| SideTab::Agent(id.to_owned());
        let mut s = SideTabs::default();
        assert_eq!(s.shown(), Some(&SideTab::Details));

        s.open(SideTab::Context);
        s.open(agent("a1"));
        s.open(SideTab::Context);
        assert_eq!(s.tabs(), [SideTab::Details, SideTab::Context, agent("a1")]);
        assert_eq!(
            s.shown(),
            Some(&SideTab::Context),
            "opening a tab already there focuses it"
        );

        s.close(&SideTab::Context);
        assert_eq!(
            s.shown(),
            Some(&agent("a1")),
            "the right neighbour takes over, else the left"
        );
        s.close(&SideTab::Details);
        assert_eq!(
            s.shown(),
            Some(&agent("a1")),
            "closing a tab left of the active one keeps it"
        );

        s.hide();
        assert_eq!(s.shown(), None);
        s.open(agent("a2"));
        assert_eq!(
            s.shown(),
            Some(&agent("a2")),
            "opening an agent opens the panel"
        );

        s.forget_agents();
        assert_eq!(
            s.tabs(),
            [SideTab::Details],
            "another session: its details instead"
        );
        s.close(&SideTab::Details);
        assert!(!s.is_open(), "the panel closes with its last tab");
        s.reveal();
        assert_eq!(s.shown(), Some(&SideTab::Details));
    }
}
