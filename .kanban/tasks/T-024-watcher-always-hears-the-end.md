# T-024: A watcher always hears how its watch ended
> A watch that ends because the watcher's host restarted or the watched session was deleted tells the watcher, instead of going silent.

- **priority**: high
- **effort**: M

## Criteria
- [ ] The watcher's host restarts (update, `cove-host restart`, crash) while a watch runs → after it is back, the watcher gets a notice: the watch resumed, or it ended and why
- [ ] The watched session is deleted → the watcher gets `<target> was deleted.` and the watch ends
- [ ] Checked on the real surface: a `send` + `watch` across hosts, then the watcher's host restarted; a watched session deleted

## Notes
Found while checking T-023 (2026-12-17). Both break "the watcher always learns what happened", which is worse than T-023's duplicate: an agent waiting on a notice waits for nothing.

- `Watches` is an in-memory map (`crates/cove-host/src/agents.rs:115-118`); `crates/cove-host/src/restart.rs` does not carry watches across a restart. A restart that keeps the Claude processes (macOS, Linux) leaves the watcher session alive with its watch gone.
- `run_watch` returns on `AgentError::NotFound` without a notice: the `SessionsChanged` arm and the `Back` arm (`crates/cove-host/src/agents.rs`).
- Restart already hands over owed messages: `announce_restart` / `restart::Pending` (`agents.rs`). Carrying `(watcher, target, span, seen)` the same way would let the watch resume, `seen` included (T-023).
