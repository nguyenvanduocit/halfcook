# T-030: The workspace builds without a sibling claude-code-agent folder
> The root `Cargo.toml` `[patch.crates-io]` points `claude-code-agent` at `../claude-code-agent`, so every build outside a machine with that folder next to cove (GitHub, a fresh clone) fails.

- **priority**: high
- **effort**: S
- **completed**: 2026-12-18

## Criteria
- [x] Scenario: Fresh clone builds
  - Given a clean clone of cove with no `../claude-code-agent`
  - When `cargo build --locked --workspace` runs
  - Then it succeeds
  - Proof: 2026-12-18, `git archive HEAD` export in /tmp with no claude-code-agent folder anywhere next to it: `cargo check --workspace --all-targets` finished in 3m 20s; the lock gained only the git source line for claude-code-agent
- [x] Scenario: Pinned like shadcn-rs
  - Given the workspace Cargo.toml
  - When a host is updated from a `git archive` export
  - Then claude-code-agent comes from a git rev, and no sibling folder is copied next to the export
  - Proof: `Cargo.toml` `[patch.crates-io]` pins `claude-code-agent` to rev f1d1d646 (pushed to github.com/nguyenvanduocit/claude-code-agent main); the export above built without the folder

## Notes
- `Cargo.toml` `[patch.crates-io]` pins `claude-code-agent` to a git rev; bump the rev when cove needs a newer claude-code-agent commit, and push that commit first.
