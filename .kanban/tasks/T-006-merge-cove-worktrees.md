# T-006: Merge Cove worktrees
> Consolidate the draft and both feature branches on main.
- **priority**: high
- **effort**: M
- **completed**: 2026-12-16

## Criteria
- [x] Scenario: Main includes all three histories
  - Given the cove-c1 draft and the coding agent and Windows branches
  - When the integration is complete
  - Then each tip is an ancestor of main
  - Proof: 2026-12-16, git merge-base --is-ancestor succeeded for 0f9b9a6, 2b367aa and b92fcd5 at 3b4c63b. Clippy completed and nextest passed 111 tests with 2 skipped.

## Next
Merged and verified on main.
