# T-008: Speed up Cove builds
> Reduce the cost of compiling the client and keep measurements isolated.
- **priority**: high
- **effort**: M
- **completed**: 2026-12-16

## Criteria
- [x] Scenario: Rebuild a warm development app
  - Given the pinned Rust toolchain and UI sources
  - When the same dev-app build runs twice
  - Then the second run compiles no packages and chatcn uses only the coding-agent feature closure
  - Proof: 2026-12-16, Timing report 072714074Z showed 636 fresh, zero dirty, 0.39 s wall time. Cargo tree showed ten features at ae3c0df8. Clippy finished and nextest passed 111 with two skipped.
- [x] Scenario: Work on a local UI checkout
  - Given a compatible shadcn-rs directory
  - When the developer requests a local build
  - Then all seven UI packages resolve locally and the tracked lockfile remains unchanged
  - Proof: 2026-12-16, COVE_SHADCN_PATH with scripts/cargo tree showed all seven local sources and identical before/after shasum. The patched checkout passed cargo check -p cove.
- [x] Scenario: Keep the folder picker working with the updated GUI
  - Given more rows and columns than fit
  - When a deep folder is selected and the reader scrolls back
  - Then the selection is revealed once and the reader can scroll away
  - Proof: 2026-12-16, Headless picker probe with 60 rows at 420 x 220 reached x=580 and y=1531, then retained y=0 after manual scrolling.

## Next
Complete. See docs/builds.md for the measurements and local workflow.
