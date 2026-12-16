# Agent Guide

Notes for coding agents working in this repository.

<!-- kanban:start -->
## Task Board

!`bash .kanban/status.sh 2>/dev/null`

Board: `.kanban/board.md` (index) | Tasks: `.kanban/tasks/T-NNN-slug.md` | Archive: `.kanban/archive/`

**Lanes:** Backlog → Todo → Doing → Verify → Done, plus Blocked. Verify = finished, waiting on a check only a specific environment or person can make.
**Session start:** Read the status above (counts, cards in flight, lint). Open Doing task files and follow their `## Next`.
**Session end:** Update your cards (`## Next`, ticks with proof, lane), the board timestamp, then run `bash .kanban/lint.sh` until your cards show no errors.

**Board line format** (one per task, nothing after effort):
```
- [T-NNN](tasks/T-NNN-slug.md) Title — priority/effort
```

**Task file format** (`.kanban/tasks/T-NNN-slug.md`):
```
# T-NNN: Title
> One-line description
- **priority**: critical|high|medium|low
- **effort**: XS|S|M|L

## Criteria
- [ ] Scenario: <one observable behavior>
  - Given <concrete starting state>
  - When <action>
  - Then <outcome an outsider can check>
  - Proof: <evidence + date/commit, added when ticked>

## Next
<the next concrete step>
```

**Rules:** Criteria are Gherkin scenarios before a card leaves Backlog. WIP limit = 2 in Doing. Tick only with a Proof. Blocked needs `- **blocked-by**: T-NNN … | human: … | external: …`; Verify needs `- **verify**: where/how`; Done needs `- **completed**: YYYY-MM-DD`. Reference `T-NNN` in commits. Slug is kebab-case from title, ≤40 chars.
<!-- kanban:end -->

## Builds

Run Cargo commands below through `scripts/cargo` (for example, `scripts/cargo check -p cove`). It selects Cargo and rustc together using the repository toolchain. See [development builds](docs/builds.md) for local shadcn-rs changes and measurements.

- While iterating, build only what you changed: `cargo check -p <crate>` and `cargo test -p <crate> <filter>`. Run `cargo clippy --workspace --all-targets` and `cargo nextest run --workspace` once before committing. nextest runs every test binary in parallel and keeps going past a failure, so it finishes in the time of the slowest test.
- Run `scripts/install-app.sh dev|release` once, when the change is ready to try in the app, not after every edit.
- Start long builds with the Bash tool's `run_in_background`; you are notified when they finish. Do not write `until`/`sleep` loops that poll their output.
- Run cargo with the environment as it is. Do not prefix it with `RUSTC_WRAPPER=` or a custom `CARGO_BUILD_BUILD_DIR`: either one changes the build setup and makes cargo rebuild from scratch.

## UI changes

Any task that changes what the window shows starts with a mockup: render the proposed UI headless with shadcn-rs devtools, show the screenshot to the user, and write the real code only after they agree. The `/mockup` skill (`.claude/skills/mockup/SKILL.md`) has the steps.
