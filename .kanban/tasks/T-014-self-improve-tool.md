# T-014: self_improve tool
> An agent reports a Cove problem; a new session opens in the Cove project on the receiving host with host debug data attached.
- **priority**: high
- **effort**: M
- **verify**: test self_improve_opens_a_report_session, then on this Mac's real host after `cove-host self-improve ~/projects/cove`

Spec: docs/superpowers/specs/2026-12-16-self-improve-design.md · Plan: Tasks 4-5

## Criteria
- [x] Scenario: a report opens a session on the receiving host
  - Given `cove-host self-improve ~/projects/cove` ran on this Mac
  - When a session on any host calls `mcp__cove__self_improve` with text "send hangs"
  - Then a session titled `self-improve: send hangs` opens in the cove project, in bypass mode, its first prompt starts with `From: <reporter>` and lists host.txt, cove-host.log, session.json, transcript.txt, metrics.json
  - Proof: test self_improve_opens_a_report_session PASS (f90224c); real host: `cove-host self-improve ~/projects/cove`, then `self_improve` opened `self-improve: end-to-end check (test, delete me)` in bypass mode, prompt starting `From: …/01M9ZRD6EPMRT4XP84JN8DYXTE`, with the five host files; its agent replied with `send` (2026-12-17). Review fixes in 7000653.
- [x] Scenario: no receiving project
  - Given no host has run `cove-host self-improve`
  - When an agent calls `self_improve`
  - Then the tool fails and names the `cove-host self-improve` command, and no session opens
  - Proof: test self_improve_opens_a_report_session PASS, its no-target and two-target cases (f90224c, 2026-12-16)
- [x] Scenario: oversized report is trimmed, not dropped
  - Given the caller's own files nearly fill the 12 MB budget
  - When an agent calls `self_improve` with them
  - Then the report arrives within 12 MB with a `trimmed.txt` naming the host files it cut
  - Proof: test self_improve_opens_a_report_session PASS, its near-budget case (f90224c, 2026-12-16)

- **completed**: 2026-12-17

## Next
Done. host.txt names the session's `claude` once this Mac's host runs 7000653 or later.
