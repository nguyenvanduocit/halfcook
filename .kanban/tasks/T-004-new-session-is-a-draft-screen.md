# T-004: New session is a draft screen, not a real session
> Clicking "New session" only shows the empty new-session screen for a project; the host creates the session when the first prompt is sent, so empty sessions never pile up and nothing appears in the sidebar until then.

- **priority**: high
- **effort**: M

## Criteria
- [ ] Scenario: New session creates nothing
  - Given a project in the running app
  - When the user clicks "New session" (sidebar header, project row, or conversation button)
  - Then the pane shows the new-session screen for that project, the host has no new session, and the sidebar shows no new row
- [ ] Scenario: First prompt creates the session
  - Given the new-session screen for a project
  - When the user sends the first prompt
  - Then the host creates the session with the mode, model and effort picked on that screen, the prompt is delivered to it, and only then the session row appears in the sidebar
- [ ] Scenario: Leaving the draft leaves no trace
  - Given the new-session screen with nothing sent
  - When the user opens another session or clicks "New session" again
  - Then no session exists on the host and no row appears in the sidebar
- [ ] Scenario: Mode/model/effort pickers work before the session exists
  - Given the new-session screen
  - When the user changes mode, model or effort
  - Then the choice is kept for the draft and used when the session is created

## Notes
- Today: `new_session` (`crates/cove/src/app.rs:701`) sends `Cmd::CreateSession` immediately → `net.rs:376` calls `Request::CreateSession` → `Note::SessionCreated` → `open_session`. Every click makes a real host session and a sidebar row (`sidebar.rs:301` shows it as "New session" because its title is empty).
- Direction: a pane holds either an open session or a draft `(host, project)`; `new_session` sets the draft only. Sending from a draft = `CreateSession` then send the prompt. Model this as one enum in pane state so "draft" and "open session" cannot both be set (illegal states unrepresentable).
- Check: what the conversation view / composer reads from `open_info` (`app.rs:707`) and the mode/model/effort setters (`app.rs:712-740`) that assume a session exists.
- Open question: send-failure on create — keep the typed prompt in the composer?
- Affects T-003: the focus request moves from `Note::SessionCreated` to the moment the draft screen is shown.
