# T-014: self_improve tool
> An agent reports a Cove problem; a new session opens in the Cove project on the receiving host with host debug data attached.
- **priority**: high
- **effort**: M

Spec: docs/superpowers/specs/2026-12-16-self-improve-design.md · Plan: Tasks 4-5

## Criteria
- [ ] Scenario: a report opens a session on the receiving host
  - Given `cove-host self-improve ~/projects/cove` ran on this Mac
  - When a session on any host calls `mcp__cove__self_improve` with text "send hangs"
  - Then a session titled `self-improve: send hangs` opens in the cove project, in bypass mode, its first prompt starts with `From: <reporter>` and lists host.txt, cove-host.log, session.json, transcript.txt, metrics.json
- [ ] Scenario: no receiving project
  - Given no host has run `cove-host self-improve`
  - When an agent calls `self_improve`
  - Then the tool fails and names the `cove-host self-improve` command, and no session opens
- [ ] Scenario: oversized report is trimmed, not dropped
  - Given a 20 MB cove-host.log
  - When an agent calls `self_improve`
  - Then the report arrives within 12 MB with a `trimmed.txt` naming cove-host.log

## Next
Waits for T-013's host part (plan Tasks 1-2).
