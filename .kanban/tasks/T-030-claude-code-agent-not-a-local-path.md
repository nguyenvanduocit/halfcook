# T-030: The workspace builds without a sibling claude-code-agent folder
> The root `Cargo.toml` `[patch.crates-io]` points `claude-code-agent` at `../claude-code-agent`, so every build outside a machine with that folder next to cove (GitHub, a fresh clone) fails.

- **priority**: high
- **effort**: S

## Criteria
- [ ] Scenario: Fresh clone builds
  - Given a clean clone of cove with no `../claude-code-agent`
  - When `cargo build --locked --workspace` runs
  - Then it succeeds
- [ ] Scenario: Pinned like shadcn-rs
  - Given the workspace Cargo.toml
  - When a host is updated from a `git archive` export
  - Then claude-code-agent comes from a git rev, and no sibling folder is copied next to the export

## Notes
- `Cargo.toml:59` `claude-code-agent = { path = "../claude-code-agent" }`.
- Older than T-020. Fix before cove `main` is pushed (owner plan, 2026-12-17).
