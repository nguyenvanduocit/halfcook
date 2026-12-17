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

## Work order

Make it work, make it right, make it fast later.

- Unfinished user-visible behavior (bugs, missing basics in Doing/Todo) comes before refactors and build or runtime speed work.
- Optimize only when a measurement shows a real bottleneck or a task states a performance requirement. Record the baseline and the result in the task's Proof.
- Refactor when a task needs to change that code, not on its own.

## Peer research

Before designing a behavior another agent client already has (driving `claude`, reconnect and catch-up, permissions, terminals, the iPhone app), read how two or three peers in `docs/references/` do it, with their tests and bug reports. Cite them as `docs/references/<repo>/<path>:a-b` in the task card or a `docs/` note.

Search the peers with [refx](https://github.com/nguyenvanduocit/refindex) (MCP server `refindex`, or the CLI `refx`) before grep. It finds code by meaning and by our vocabulary as well as by name: `refx peers <problem> -a <area>` for the best hits of each peer, `refx s <query> --evidence` for tests and bug-linked code, `refx related <path:line>` for what a hit uses and who uses it. `refx areas` lists the areas in `refx.toml`. Use grep for exact strings.

After cloning a new peer into `docs/references/`, or committing new docs, run `refx index && refx embed` (incremental, resumable).

## Builds

Run Cargo commands below through `scripts/cargo` (for example, `scripts/cargo check -p cove`). It selects Cargo and rustc together using the repository toolchain. See [development builds](docs/builds.md) for local shadcn-rs changes and measurements.

- While iterating, build only what you changed: `cargo check -p <crate>` and `cargo test -p <crate> <filter>`. Run `cargo clippy --workspace --all-targets` and `cargo nextest run --workspace` once before committing. nextest runs every test binary in parallel and keeps going past a failure, so it finishes in the time of the slowest test.
- Install a new cove-host with `scripts/install-host.sh`, never by copying onto `~/.cargo/bin/cove-host`: macOS kills every start of a program file rewritten in place, and the host stays down.
- Run `scripts/install-app.sh dev` (or `release`) once, when the change is ready to try in the app, not after every edit. `dev` installs into whichever of cove Dev A and cove Dev B is not running, so the app you work in stays open; switch to the new one to try it. The dev apps build gui and shadcn from `../shadcn-rs` as it is on disk; release builds the pinned revision.
- To try a change yourself, drive the installed dev app with devtools. cove Dev A and cove Dev B start with `GUI_DEVTOOLS=1` and listen on `$TMPDIR/gui-devtools-<pid>.sock` (pid from `pgrep -xf "/Applications/cove Dev B.app/Contents/MacOS/cove"`). Send one command per line: `printf 'components\nclick #open-settings\nscreenshot /tmp/shot.png\n' | nc -U <socket>`, then Read the PNG. `help` lists every command. Prefer `#NAME` selectors: a text selector also matches text inside transcripts and inputs.
- Start long builds with the Bash tool's `run_in_background`; you are notified when they finish. Do not write `until`/`sleep` loops that poll their output.
- Run cargo with the environment as it is. Do not prefix it with `RUSTC_WRAPPER=` or a custom `CARGO_BUILD_BUILD_DIR`: either one changes the build setup and makes cargo rebuild from scratch.

## UI changes

Any task that changes what the window shows starts with a mockup: render the proposed UI headless with shadcn-rs devtools, show the screenshot to the user, and write the real code only after they agree. The `/mockup` skill (`.claude/skills/mockup/SKILL.md`) has the steps.
