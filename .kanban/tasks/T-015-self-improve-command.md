# T-015: /self-improve command
> Typing `/self-improve <text>` in the composer attaches app debug data and asks the agent to report it.
- **priority**: medium
- **effort**: M
- **blocked-by**: T-012

Spec: docs/superpowers/specs/2026-12-16-self-improve-design.md · Plan: Tasks 6-7

## Criteria
- [ ] Scenario: the command sends app data
  - Given the dev app on an updated host
  - When the user types `/self-improve the sidebar flickers`
  - Then the prompt carries screenshot.png, components.txt, memory.txt, incidents.txt, app.txt, and the agent calls `self_improve`

## Next
Wait for T-012 (uncommitted shadcn-rs devtools work) to be committed, then plan Task 6.
