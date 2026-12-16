---
name: mockup
description: Use when a cove task changes what the window shows (a new view, dialog, pane, row, spacing, colors) and the look must be agreed before the real code is written, or when the user asks for a mockup, preview, or screenshot of a proposed UI.
---

# Mockup

Render the proposed UI with shadcn-rs headless, show the PNG to the user, iterate until they agree, then write the real code. No window opens and no cove-host is needed.

## The shape of a mockup

An `#[ignore]` test in a `#[cfg(test)]` module of the file that will own the view (`dialogs.rs` uses `mod mock`, `app.rs` uses `mod tests`). It builds a component, wraps it in a `gui::app::Scenario`, and drives it with `gui::devtools::Session`:

```rust
#[test]
#[ignore = "development aid: writes a picture"]
fn mock_<name>() {
    let component = || {
        gui::component::once::component(|| {
            // Same theme as the app: dark scheme, VEGA style.
            let mut th = shadcn::Theme::default();
            th.scheme = shadcn::Scheme::Dark;
            shadcn::install(th, shadcn::VEGA);
            div()
                .width(pct(100.0))
                .height(pct(100.0))
                .background(theme().background)
                .child(/* the proposed UI, built from shadcn components and hard-coded data */)
        })
        .into_element()
    };
    // Logical width, height, scale. 2.0 gives a sharp picture for small details.
    let scenario = gui::app::Scenario::measuring(component, 1280, 900, 1.0).unwrap();
    let mut session = gui::devtools::Session::new(scenario).unwrap();
    println!("{}", session.run("screenshot target/mock-<name>.png").unwrap());
}
```

Run it with `cargo test -p cove mock_<name> -- --ignored --nocapture`, then open `crates/cove/target/mock-<name>.png` with the Read tool to see it yourself before you show it.

## Two kinds

| Proposal | Build | Example to copy |
|---|---|---|
| A standalone piece (dialog, picker, card) | Only shadcn components and literal data inside the closure | `mock_finder` in `crates/cove/src/dialogs.rs` |
| A change inside the real window (transcript, pane, sidebar) | `start(Some(PathBuf::from("/nonexistent/cove-mock.sock")), Channel::Dev)`, fill the signals with made-up data, return `root(app)`; also `chatcn::theme::install(chatcn::Preset::Ink.into())` | `mock_transcript` in `crates/cove/src/app.rs` |

For the second kind, the real window around the change shows how it sits next to everything else, which a standalone piece cannot show.

## Interaction states

A hover, an open menu, or a focused input is reached with devtools commands before the screenshot, run through the same `session.run(...)`:

```rust
session.run("click \"New project\"").unwrap();   // SEL: @PATH, #NAME, X,Y, or visible text
session.run("hover #sidebar-row:2").unwrap();
session.run("press cmd+k").unwrap();
session.run("screenshot target/mock-<name>-open.png").unwrap();
```

`session.run("help")` lists every command. `find TEXT` and `tree` print the nodes when a selector misses. `mock_transcript` also runs one extra command from `COVE_MOCK_RUN`, so you can try a command without editing the test.

## Loop

1. Write the mockup, run it, and look at the PNG yourself.
2. Show it to the user with what you chose and why (layout, spacing, which shadcn components).
3. Change the mockup to match their feedback, rerun it, and show it again. Keep going until they agree.
4. Write the real implementation with the same components and values. Then check it in the real window with the `headless` test in `crates/cove/src/app.rs`, which needs a running cove-host.

After you build the real view, delete the mockup test unless it still shows a state that is hard to reach in the real window.

## Common mistakes

- **Skipping the theme install**: without `shadcn::install`, components render unstyled and the picture misleads.
- **Showing the PNG unseen**: a selector miss or an empty signal gives a blank picture. Read it first.
- **Mocking with the real host**: mockups use hard-coded data. The `headless` test is the one that talks to cove-host.
- **Rebuilding for every pixel**: each run recompiles `cove`. Batch several visual changes into one run.
