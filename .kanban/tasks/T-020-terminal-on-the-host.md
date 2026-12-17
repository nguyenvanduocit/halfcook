# T-020: Terminal on the host
> A login shell on the host, opened from a project, shown as its own page; comes back exactly as it was and survives a cove-host restart
- **priority**: high
- **effort**: L

Spec: `docs/superpowers/specs/2026-12-17-terminal-design.md`. Plan: `docs/superpowers/plans/2026-12-17-terminal.md`. Research: `docs/terminal-research.md`.

## Criteria
- [ ] Scenario: open a terminal from a project
  - Given a project on a connected host
  - When the user picks "New terminal" in the project's "+" menu
  - Then a page shows a shell prompt in the project's folder on that host within 1 s on a LAN, and a terminal row appears under the project's sessions
  - Proof:
- [ ] Scenario: the screen comes back exactly
  - Given `top` running in a terminal
  - When the user switches to a chat and back, or opens the same terminal on another app
  - Then the screen is the same as before and keeps updating
  - Proof:
- [ ] Scenario: the shell survives a host restart
  - Given `vim` open at line 5 in a terminal
  - When `scripts/install-host.sh` replaces and restarts cove-host
  - Then the page shows vim at line 5 and it still takes keys
  - Proof:
- [ ] Scenario: a slow app does not slow the others
  - Given the same terminal open on the Mac and on a throttled iPhone
  - When `cat` prints a 50 MB file
  - Then the Mac's view stays live
  - Proof:
- [ ] Scenario: ports are reachable from the Mac
  - Given `python3 -m http.server 8123` running in a terminal
  - When the user clicks 8123 in the Ports tab
  - Then the Mac's browser shows the directory listing through cove's forward
  - Proof:
- [ ] Scenario: one answer per terminal query
  - Given a terminal with and without an app attached
  - When a program runs `printf '\e[6n'`
  - Then it receives exactly one cursor-position answer
  - Proof:

## Next
Choose the execution method for the plan, then start wave 1: Task 1 (`cove-term`), Task 2 (protocol), Task 8 (grid widget in shadcn-rs).
