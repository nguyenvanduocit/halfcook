//! A terminal on the host, opened from a project in the sidebar and shown in the main area.

#[cfg(test)]
mod mock {
    use gui::prelude::*;
    use gui::{Color, Div, Element, FontFamily, Icon, div, icon, span, text};
    use shadcn::{ButtonSize, ButtonVariant, MenuItem, button, dropdown_menu, dropdown_menu_content, dropdown_menu_item, dropdown_menu_trigger, spinner, theme};

    use crate::app::{AMBER, BLUE, column, cove_theme, row};

    // An xterm-like palette on the app's dark background.
    const FG: u32 = 0xd4d4d8;
    const DIM: u32 = 0x71717a;
    const GREEN: u32 = 0x4ade80;
    const RED: u32 = 0xf87171;
    const YELLOW: u32 = 0xfacc15;
    const CYAN: u32 = 0x22d3ee;
    const TBLUE: u32 = 0x60a5fa;
    const MAGENTA: u32 = 0xc084fc;

    type Line = &'static [(&'static str, u32)];

    const PROMPT: Line = &[("~/projects/cove", CYAN), (" on ", DIM), (" main", MAGENTA), (" ❯ ", GREEN)];

    fn wide_screen() -> Vec<Line> {
        vec![
            &[("~/projects/cove", CYAN), (" on ", DIM), (" main", MAGENTA), (" ❯ ", GREEN), ("ls", FG)],
            &[("AGENTS.md  Cargo.lock  Cargo.toml  ", FG), ("crates", TBLUE), ("  ", FG), ("docs", TBLUE), ("  README.md  ", FG), ("scripts", TBLUE), ("  ", FG), ("site", TBLUE), ("  ", FG), ("target", TBLUE)],
            &[],
            &[("~/projects/cove", CYAN), (" on ", DIM), (" main", MAGENTA), (" ❯ ", GREEN), ("git status --short", FG)],
            &[(" M ", RED), ("crates/cove-host/src/daemon.rs", FG)],
            &[(" M ", RED), ("crates/cove/src/sidebar.rs", FG)],
            &[("?? ", RED), ("crates/cove/src/terminal_page.rs", FG)],
            &[("?? ", RED), ("docs/terminal-research.md", FG)],
            &[],
            &[("~/projects/cove", CYAN), (" on ", DIM), (" main", MAGENTA), (" ❯ ", GREEN), ("scripts/cargo check -p cove-host", FG)],
            &[("    Checking ", GREEN), ("cove-proto v0.1.0 (/Users/me/projects/cove/crates/cove-proto)", FG)],
            &[("    Checking ", GREEN), ("cove-host v0.1.0 (/Users/me/projects/cove/crates/cove-host)", FG)],
            &[("warning", YELLOW), (": unused variable: `cols`", FG)],
            &[("   --> ", TBLUE), ("crates/cove-host/src/terminal.rs:42:9", FG)],
            &[("    |", TBLUE)],
            &[("42", TBLUE), ("  |     let cols = size.cols;", FG)],
            &[("    |", TBLUE), ("         ^^^^ ", YELLOW), ("help: if this is intentional, prefix it with an underscore: `_cols`", YELLOW)],
            &[],
            &[("    Finished ", GREEN), ("`dev` profile [unoptimized + debuginfo] target(s) in 4.21s", FG)],
            &[],
        ]
    }

    /// The same session reflowed for about 46 columns, as the host's terminal would be at a phone's width.
    fn narrow_screen() -> Vec<Line> {
        vec![
            &[("~/projects/cove", CYAN), (" on ", DIM), (" main", MAGENTA), (" ❯ ", GREEN), ("ls", FG)],
            &[("AGENTS.md   Cargo.lock  Cargo.toml  ", FG), ("crates", TBLUE)],
            &[("docs", TBLUE), ("        README.md   ", FG), ("scripts", TBLUE), ("     ", FG), ("site", TBLUE)],
            &[("target", TBLUE)],
            &[],
            &[("~/projects/cove", CYAN), (" on ", DIM), (" main", MAGENTA), (" ❯ ", GREEN), ("git status -s", FG)],
            &[(" M ", RED), ("crates/cove-host/src/daemon.rs", FG)],
            &[(" M ", RED), ("crates/cove/src/sidebar.rs", FG)],
            &[("?? ", RED), ("crates/cove/src/terminal_page.rs", FG)],
            &[("?? ", RED), ("docs/terminal-research.md", FG)],
            &[],
            &[("~/projects/cove", CYAN), (" on ", DIM), (" main", MAGENTA), (" ❯ ", GREEN), ("cargo check", FG)],
            &[("    Finished ", GREEN), ("`dev` profile [unoptimized", FG)],
            &[(" + debuginfo] target(s) in 4.21s", FG)],
            &[],
        ]
    }

    fn line(segs: Line) -> Element {
        let mut t = text("");
        for (s, c) in segs {
            t = t.span(span(*s).text_color(Color::hex(*c)));
        }
        if segs.is_empty() {
            t = t.span(" ");
        }
        t.nowrap(true).into_element()
    }

    /// The prompt line with a block cursor after it.
    fn prompt_with_cursor() -> Element {
        let mut t = text("");
        for (s, c) in PROMPT {
            t = t.span(span(*s).text_color(Color::hex(*c)));
        }
        t.span(span(" ").background(Color::hex(FG))).nowrap(true).into_element()
    }

    fn grid(lines: Vec<Line>, size: f32, height: f32) -> Div {
        let mut g = column(0.0)
            .named("terminal-grid")
            .flex_grow(1.0)
            .min_height(0.0)
            .padding_x(14.0)
            .padding_y(10.0)
            .font_family(FontFamily::GEIST_MONO)
            .text_size(size)
            .line_height(height)
            .text_color(Color::hex(FG))
            .overflow(Overflow::Hidden);
        for l in lines {
            g = g.child(line(l));
        }
        g.child(prompt_with_cursor())
    }

    fn ghost(glyph: Icon, label: &'static str) -> Element {
        button(ButtonVariant::Ghost, ButtonSize::IconXs)
            .aria_label(label)
            .child(icon(glyph).size(14.0))
            .into_element()
    }

    /// One "+" on the project row; it opens a menu with what can start in the project.
    fn add_menu() -> Element {
        dropdown_menu()
            .child(dropdown_menu_trigger(
                button(ButtonVariant::Ghost, ButtonSize::IconXs)
                    .named("project-add")
                    .aria_label("New")
                    .child(icon(Icon::Plus).size(14.0)),
            ))
            .child(
                dropdown_menu_content()
                    .child(dropdown_menu_item("New session", MenuItem::default())
                        .child(icon(Icon::Pencil).size(14.0)).child("New session"))
                    .child(dropdown_menu_item("New terminal", MenuItem::default())
                        .child(icon(Icon::SquareTerminal).size(14.0)).child("New terminal")),
            )
            .into_element()
    }

    fn session_row(glyph: Element, title: &'static str, ago: &'static str) -> Div {
        let t = theme();
        row(8.0)
            .padding_left(6.0)
            .padding_right(8.0)
            .height(34.0)
            .radius(8.0)
            .border(1.0)
            .border_color(Color::TRANSPARENT)
            .child(div().size(20.0).display(Display::Flex).align_items(Align::Center).justify_content(Justify::Center).child(glyph))
            .child(text(title).text_size(13.0).truncate(true).min_width(0.0).flex_grow(1.0))
            .child(text(ago).text_size(11.0).text_color(t.muted_foreground))
    }

    /// A terminal's row: the terminal glyph, the program in front (or the shell), the folder muted after it.
    fn terminal_row(title: &'static str, detail: &'static str, selected: bool, ended: bool) -> Div {
        let t = theme();
        let glyph_color = if ended { t.muted_foreground } else { Color::hex(0x4ade80) };
        row(8.0)
            .named("terminal-row")
            .padding_left(6.0)
            .padding_right(8.0)
            .height(34.0)
            .radius(8.0)
            .border(1.0)
            .border_color(if selected { t.sidebar_border } else { Color::TRANSPARENT })
            .background(if selected { t.sidebar_accent } else { Color::TRANSPARENT })
            .child(
                div().size(20.0).display(Display::Flex).align_items(Align::Center).justify_content(Justify::Center)
                    .child(icon(Icon::SquareTerminal).size(15.0).text_color(glyph_color)),
            )
            .child(
                row(6.0).flex_grow(1.0).min_width(0.0)
                    .child(text(title).text_size(13.0).font_family(FontFamily::GEIST_MONO)
                        .text_color(if ended { t.muted_foreground } else { t.foreground }))
                    .child(text(detail).text_size(11.0).text_color(t.muted_foreground).truncate(true).min_width(0.0)),
            )
    }

    fn sidebar() -> Div {
        let t = theme();
        let muted = t.muted_foreground;
        column(0.0)
            .width(280.0)
            .flex_shrink(0.0)
            .height(pct(100.0))
            .background(t.sidebar)
            .border_right(1.0)
            .border_color(t.sidebar_border)
            .child(row(8.0).height(44.0).padding_left(16.0).padding_right(10.0).margin_bottom(6.0)
                .child(text("cove").font_weight(600).text_size(15.0).flex_grow(1.0))
                .child(ghost(Icon::Pencil, "New session")))
            .child(
                column(1.0).padding_x(8.0)
                    .child(row(8.0).padding_left(8.0).padding_right(4.0).height(30.0).margin_top(10.0)
                        .child(icon(Icon::Cloud).size(15.0).text_color(muted))
                        .child(text("macmini").text_size(13.0).font_weight(600).flex_grow(1.0)))
                    // The project row as it looks under the pointer: the new action sits beside New session.
                    .child(row(6.0).padding_left(8.0).padding_right(4.0).height(26.0).margin_top(6.0)
                        .child(text("cove").text_size(12.0).font_weight(500).text_color(muted).flex_grow(1.0))
                        .child(add_menu())
                        .child(ghost(Icon::Ellipsis, "Project actions")))
                    .child(session_row(spinner().size(15.0).text_color(Color::hex(BLUE)).into_element(), "Terminal on the host", "2m"))
                    .child(session_row(icon(Icon::CircleAlert).size(15.0).text_color(Color::hex(AMBER)).into_element(), "Model picker per host", "1h"))
                    .child(session_row(icon(Icon::CircleCheck).size(15.0).text_color(muted).into_element(), "Select chat text", "3h"))
                    .child(terminal_row("zsh", "~/projects/cove", true, false))
                    .child(terminal_row("cargo watch", "~/projects/cove", false, false))
                    .child(terminal_row("zsh", "exited · 12m", false, true))
                    .child(row(6.0).padding_left(8.0).padding_right(4.0).height(26.0).margin_top(6.0)
                        .child(text("shadcn-rs").text_size(12.0).font_weight(500).text_color(muted).flex_grow(1.0)))
                    .child(session_row(icon(Icon::CircleCheck).size(15.0).text_color(muted).into_element(), "Grid widget for terminals", "1d")),
            )
    }

    /// The page's top row for a terminal: what runs in it, the project and host, and the actions.
    fn title_row(back: bool) -> Div {
        let t = theme();
        let mut r = row(8.0).height(44.0).flex_shrink(0.0).padding_x(12.0).border_bottom(1.0).border_color(t.border);
        if back {
            r = r.child(ghost(Icon::ChevronLeft, "Back"));
        }
        r.child(icon(Icon::SquareTerminal).size(15.0).text_color(Color::hex(0x4ade80)))
            .child(text("zsh").text_size(13.0).font_weight(600).font_family(FontFamily::GEIST_MONO))
            .child(text("~/projects/cove · macmini").text_size(12.0).text_color(t.muted_foreground).truncate(true).min_width(0.0).flex_grow(1.0))
            .child(text(if back { "46×30" } else { "132×40" }).text_size(11.0).text_color(t.muted_foreground).font_family(FontFamily::GEIST_MONO))
            .child(ghost(Icon::X, "Close terminal"))
    }

    /// Keys a phone keyboard lacks, in a bar over the keyboard.
    fn key_bar() -> Div {
        let t = theme();
        let mut r = row(6.0).height(44.0).flex_shrink(0.0).padding_x(8.0).border_top(1.0).border_color(t.border).background(t.card);
        for k in ["esc", "tab", "ctrl", "↑", "↓", "←", "→", "|", "~", "/"] {
            r = r.child(
                div().padding_x(10.0).height(32.0).display(Display::Flex).align_items(Align::Center)
                    .radius(6.0).background(t.muted)
                    .child(text(k).text_size(13.0).font_family(FontFamily::GEIST_MONO)),
            );
        }
        r
    }

    fn shoot(name: &str, w: u32, h: u32, body: fn() -> Div) {
        shoot_after(name, w, h, body, &[]);
    }

    fn shoot_after(name: &str, w: u32, h: u32, body: fn() -> Div, before: &[&str]) {
        let component = move || {
            gui::component::once::component(move || {
                shadcn::install(cove_theme(), shadcn::VEGA);
                div().width(pct(100.0)).height(pct(100.0)).background(theme().background).text_color(theme().foreground).child(body())
            })
            .into_element()
        };
        let scenario = gui::app::Scenario::measuring(component, w, h, 2.0).unwrap();
        let mut session = gui::devtools::Session::new(scenario).unwrap();
        for c in before {
            println!("{}", session.run(c).unwrap());
        }
        println!("{}", session.run(&format!("screenshot target/mock-{name}.png")).unwrap());
    }

    #[test]
    #[ignore = "development aid: writes a picture"]
    fn mock_terminal() {
        shoot_after("terminal-desktop", 1280, 760, || {
            row(0.0).size(pct(100.0)).align_items(Align::Stretch)
                .child(sidebar())
                .child(column(0.0).flex_grow(1.0).min_width(0.0).height(pct(100.0))
                    .child(title_row(false))
                    .child(grid(wide_screen(), 13.0, 19.0)))
        }, &["click #project-add"]);
        shoot("terminal-phone", 390, 844, || {
            column(0.0).size(pct(100.0)).padding_top(47.0)
                .child(title_row(true))
                .child(grid(narrow_screen(), 12.0, 17.0))
                .child(key_bar())
                // Where the keyboard sits.
                .child(div().height(291.0).flex_shrink(0.0).background(Color::hex(0x1c1c1f)))
        });
    }
}
