# T-015: /self-improve command
> Typing `/self-improve <text>` in the composer attaches app debug data and asks the agent to report it.
- **priority**: medium
- **effort**: M
- **verify**: cove Dev B through devtools, on this Mac's host

Spec: docs/superpowers/specs/2026-12-16-self-improve-design.md · Plan: Tasks 6-7

## Criteria
- [x] Scenario: the command sends app data
  - Given the dev app on an updated host
  - When the user types `/self-improve the sidebar flickers`
  - Then the prompt carries screenshot.png, components.txt, memory.txt, perf.txt, app.txt, and the agent calls `self_improve`
  - Proof (partial): cove Dev B, `/self-improve` in a scratch session → bubble shows the five chips (screenshot.png 173.5 KB …); the host stored each file under its own name with matching content (perf.txt frame stats, memory.txt `process resident`, components.txt `#sidebar`, a 2940×1714 PNG, app.txt build and hosts) (e673f2a, 2026-12-17). End to end (cove Dev A at 7000653, reloaded host): `/self-improve` in a scratch session → the agent called `self_improve` → a report session in the cove project held 10 files: the app's five and the host's five (2026-12-17).

- [x] Scenario: nothing to report
  - Given an open session
  - When the user sends `/self-improve` with no text
  - Then a toast says "Say what went wrong after /self-improve" and nothing is sent
  - Proof: cove Dev B devtools screenshot shows the toast "Nothing sent / Say what went wrong after /self-improve", no queued prompt, the text left in the composer (e673f2a, 2026-12-17)

- **completed**: 2026-12-17

## Next
Done.
