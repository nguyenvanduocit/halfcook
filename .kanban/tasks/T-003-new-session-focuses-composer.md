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
- Composer: `composer()` in `crates/cove/src/conversation.rs:342`, built on chatcn `prompt_input`. Check whether chatcn/gui exposes a way to focus the editor programmatically (gui has focus scopes with `AutoFocus`, `crates/gui/src/focus.rs` in shadcn-rs). If no such API exists, the change goes to shadcn-rs via kiot (see memory `shadcn-rs-changes-via-kiot`), not a workaround in cove.
- Open question: should opening any session (not only a new one) focus the composer too?
- Affects T-004: once a new session is a draft screen, the focus belongs to when that screen is shown, not to `Note::SessionCreated`.

## Next
Check the focus API exposed by PromptEditor and prompt_input. Mock up both pane layouts for approval before implementation.
