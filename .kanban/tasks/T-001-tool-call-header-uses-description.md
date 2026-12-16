# T-001: Tool call header uses the input's description
> When a tool call's input has a `description` field (Bash always sends one), show it beside the tool name instead of the raw command.

- **priority**: medium
- **effort**: XS

## Criteria
- [ ] Scenario: Describe the tool action
  - Given Bash or another tool with a nonblank string description
  - When the collapsed transcript row or agent pane shows the tool summary
  - Then the description appears beside the tool name, preserving any running task override
- [ ] Scenario: Keep existing fallbacks
  - Given an absent, blank or non-string description
  - When the tool summary renders
  - Then it keeps the existing command, file path, pattern, URL, query or other fallback
- [ ] Scenario: Inspect the full input
  - Given a Bash call with a description and command
  - When the user expands the transcript row
  - Then the input JSON still includes the full command and description
- [ ] Scenario: Review the command before approval
  - Given a Bash call with a description that requires permission
  - When the permission prompt opens
  - Then the user can see the command before approving it
- [ ] Scenario: Test summary selection
  - Given the tool_summary assertions in present.rs
  - When the focused unit test runs
  - Then it passes for Bash with and without a description and for non-Bash tools

## Notes
- Reference look: Remit's tool-call list. The expanded row shows the input carries `description` ("agentes-chat chat/agent tables") while the header shows the truncated command.

  ![Remit tool call](assets/T-001-remit-tool-call.png)
- Code: `crates/cove/src/present.rs:86` `tool_summary` picks a per-tool key; check `input["description"]` first.
- Open question: permission prompt — showing only the description hides what will actually run. Leaning toward description as title + command visible in that prompt.

## Next
Render a headless mockup of the collapsed row, expanded row and permission prompt for the same Bash input. Confirm the prompt layout with the user before implementation.
