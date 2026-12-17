# T-027: A terminal survives a host restart on Linux
> T-020 kept shells running across a cove-host restart on macOS and checked it on kiot. Linux (systemd) was never run, because no Linux host was available.

- **priority**: medium
- **effort**: S

## Criteria
- [ ] Scenario: A shell keeps running across a restart on Linux
  - Given a cove-host on Linux under systemd, with `keep_terminals_on_restart` on and `vim` open in a terminal
  - When the host restarts or updates
  - Then the terminal comes back with vim still open and taking keys, and `ps` shows no zombie shells
- [ ] Scenario: Ended terminals keep their last screen on Linux
  - Given a terminal whose shell has exited
  - When the host restarts
  - Then the terminal still shows its last screen

## Notes
- Hand-over code: `crates/cove-host/src/handover.rs` (SCM_RIGHTS), PTY masters after the session fds; count in restart.json.
- `tcgetpgrp(master)` was checked on macOS only (T-020 ledger, Task 4).
- Needs a Linux host on the tailnet.
