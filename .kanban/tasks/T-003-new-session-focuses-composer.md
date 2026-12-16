# T-003: New session focuses the composer
> When a new session opens, the keyboard focus lands in the composer input so the person can type the first prompt right away, without clicking.

- **priority**: medium
- **effort**: S

## Criteria
- [ ] Scenario: Type immediately in a new session
  - Given a focused pane in the running app
  - When the user creates a session from the sidebar or its shortcut
  - Then the composer shows a caret and receives typing without a click
- [ ] Scenario: Focus the new pane
  - Given an existing draft in the running app
  - When a newly created session opens in a new pane
  - Then typing goes to the new composer and leaves the previous draft intact
- [ ] Scenario: Preserve existing session behavior
  - Given a previously created session
  - When the user reopens it
  - Then opening it does not trigger the new-session focus request

## Notes
- Flow: `new_session` (`crates/cove/src/app.rs:701`) sends `Cmd::CreateSession` → host replies → `Note::SessionCreated` (`app.rs:377`) → `open_session(app, host, id)`. The focus request belongs at that point, scoped to the pane that now shows the new session.
- Composer: `composer()` in `crates/cove/src/chat.rs`, a `gui::text_input` on a `TextField` whose `focus` handle (`field.focus`) can be focused programmatically (gui focus scopes with `AutoFocus`, `crates/gui/src/focus.rs` in shadcn-rs).
- Open question: should opening any session (not only a new one) focus the composer too?
- Affects T-004: once a new session is a draft screen, the focus belongs to when that screen is shown, not to `Note::SessionCreated`.

## Next
Focus `field.focus` when the pane opens a new session. Mock up both pane layouts for approval before implementation.
